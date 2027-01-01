use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::clean::{self, MAX_CONTEXT_KEYS, MAX_EVENT_AGE, MAX_PROPS_PER_EVENT};
use crate::options::{AdvancedOptions, ContextFn, Device, NewClientError, Options};
use crate::props::Props;
use crate::transport::{BoxError, CLIENT_ADDRESS_HEADER, HttpTransport, Request, TokenProvider, Transport};
use crate::wire::{BatchKey, Event, encode_batch, encode_scalars};

/// Caps the wait before a retry. It is spent on the thread that empties the queue, so a long wait is paid in dropped events.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(5);
const FIRST_RETRY_DELAY: Duration = Duration::from_millis(250);

/// A snapshot of what the client did since it was created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Events queued by `track`.
    pub accepted: u64,
    /// Events refused by `track`: bad install id, excluded country, unusable event name, server event without a token.
    pub rejected: u64,
    /// Events lost: full queue, saturated rate window, closed client, too old, or a request that failed every attempt.
    pub dropped: u64,
    /// Events the collector answered 2xx for.
    pub sent: u64,
    /// Requests issued, retries included.
    pub requests: u64,
}

/// Why a [`Client::flush`] or a [`Client::close`] did not finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FlushError {
    /// The client is already closed.
    Closed,
    /// The timeout elapsed. The background thread goes on sending.
    Timeout,
}

impl fmt::Display for FlushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "analytics: client closed",
            Self::Timeout => "analytics: timeout while sending the queued events",
        })
    }
}

impl Error for FlushError {}

/// Queues events and sends them from one background thread.
///
/// Cloning is cheap and shares the queue. Create one client per process.
///
/// Call [`close`](Self::close) before the process exits. Dropping the last clone, sessions included, does not block: it tells the
/// background thread to send what is queued and to stop, and the process may exit before that.
#[derive(Clone)]
pub struct Client {
    handle: Arc<Handle>,
}

/// Owned by the clients and the sessions, and not by the thread, so that its drop marks the last of them.
struct Handle {
    shared: Arc<Shared>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").field("source", &self.handle.shared.source).field("stats", &self.stats()).finish_non_exhaustive()
    }
}

impl Client {
    /// Starts a client and its background thread.
    pub fn new(options: Options) -> Result<Self, NewClientError> {
        Self::start(options, Box::new(Shared::wait_unless_interrupted), None)
    }

    pub(crate) fn start(options: Options, pause: Pause, keeper: Option<Box<dyn Keeper>>) -> Result<Self, NewClientError> {
        let endpoint = options.ingestion_url.trim().trim_end_matches('/').to_owned();
        let source = source_name(&endpoint).ok_or(NewClientError::InvalidIngestionUrl)?.to_owned();

        let token = options.token.map(|token| token.trim().to_owned()).filter(|token| !token.is_empty());
        if token.iter().any(|token| !token.bytes().all(|b| b.is_ascii_graphic())) {
            return Err(NewClientError::InvalidToken);
        }

        let mut advanced = options.advanced.normalized();
        let transport = advanced.transport.take().unwrap_or_else(|| Arc::new(HttpTransport::new(advanced.request_timeout)));

        let shared = Arc::new(Shared {
            endpoint,
            source,
            token,
            token_provider: options.token_provider,
            enabled: !options.is_debug_build,
            excluded: options.excluded_countries.iter().filter_map(|country| clean::country(country)).collect(),
            context: options.context,
            advanced,
            transport,
            pause,
            keeps_unsent: keeper.is_some(),
            state: Mutex::default(),
            wake: Condvar::new(),
            progress: Condvar::new(),
            rate: Mutex::new((None, 0)),
            waiting: AtomicUsize::new(0),
            accepted: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            requests: AtomicU64::new(0),
        });

        let worker = Worker { shared: shared.clone(), keeper, buffers: BTreeMap::new(), buffered: 0, is_offline: false };
        thread::Builder::new().name("vapolia-analytics".to_owned()).spawn(move || worker.run()).map_err(NewClientError::Thread)?;

        Ok(Self { handle: Arc::new(Handle { shared }) })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn shared(&self) -> &Shared {
        &self.handle.shared
    }

    /// Queues one event. It never blocks and returns no error: use [`stats`](Self::stats) to see what was refused or lost.
    ///
    /// `install_id` must be the UUID the device generated, and `name` must be on the source's whitelist, which this crate cannot know.
    pub fn track(&self, install_id: &str, device: Device, name: &str, props: impl Into<Props>) {
        self.session(install_id, device).track(name, props);
    }

    /// Binds an installation and its device, so that call sites only carry the event.
    pub fn session(&self, install_id: impl Into<String>, device: Device) -> Session {
        Session { install_id: Some(install_id.into()), device, ..self.server_session() }
    }

    /// Returns a session for what happens on the server's own side. Its events carry no install id and belong to no installation.
    ///
    /// The collector accepts them under a server token only, so they are refused when neither [`Options::token`] nor
    /// [`Options::token_provider`] is set.
    pub fn server_session(&self) -> Session {
        Session { client: self.clone(), install_id: None, device: Device::default(), context: None, time_zone: None, client_address: None }
    }

    /// Sends everything queued so far and waits for it, at most `timeout`.
    ///
    /// It blocks the calling thread. In async code, call it through `spawn_blocking` or its equivalent.
    pub fn flush(&self, timeout: Duration) -> Result<(), FlushError> {
        let shared = &self.handle.shared;
        let mut state = shared.lock();
        if state.stopping {
            return Err(FlushError::Closed);
        }
        state.flush_requested += 1;
        let ticket = state.flush_requested;
        shared.wake.notify_one();
        shared.wait_for(state, timeout, |state| state.flush_done >= ticket)
    }

    /// Sends everything queued so far, stops the background thread and waits for it, at most `timeout`. Calling it twice is safe.
    ///
    /// Past the timeout, the background thread goes on until everything was tried or the process exits. It blocks the calling thread, as
    /// [`flush`](Self::flush) does.
    pub fn close(&self, timeout: Duration) -> Result<(), FlushError> {
        let shared = &self.handle.shared;
        shared.stop();
        shared.wait_for(shared.lock(), timeout, |state| state.done)
    }

    /// Returns a snapshot of the counters.
    pub fn stats(&self) -> Stats {
        let shared = &self.handle.shared;
        Stats {
            accepted: shared.accepted.load(Relaxed),
            rejected: shared.rejected.load(Relaxed),
            dropped: shared.dropped.load(Relaxed),
            sent: shared.sent.load(Relaxed),
            requests: shared.requests.load(Relaxed),
        }
    }
}

/// An installation, its device and its batch context, or the server itself. It keeps the client alive.
#[derive(Clone)]
pub struct Session {
    client: Client,
    install_id: Option<String>,
    device: Device,
    context: Option<Props>,
    time_zone: Option<i32>,
    client_address: Option<String>,
}

/// Leaves out the install id and the client address, which must not reach a log.
impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").field("device", &self.device).finish_non_exhaustive()
    }
}

impl Session {
    /// Returns the same session carrying a batch context: what is true of the installation rather than of one event. It replaces
    /// [`Options::context`].
    #[must_use]
    pub fn with_context(mut self, context: impl Into<Props>) -> Self {
        self.context = Some(context.into());
        self
    }

    /// Returns the same session carrying the user's UTC offset, in minutes east of UTC, as the app or the page reported it. An offset
    /// outside UTC−12:00 to UTC+14:00 is not sent.
    #[must_use]
    pub fn with_time_zone(mut self, minutes: i32) -> Self {
        self.time_zone = Some(minutes);
        self
    }

    /// Returns the same session carrying the end client's IPv4 or IPv6 address. It is sent as [`CLIENT_ADDRESS_HEADER`] when the client
    /// has a token. An invalid address is not sent.
    #[must_use]
    pub fn with_client_address(mut self, address: impl Into<String>) -> Self {
        self.client_address = Some(address.into());
        self
    }

    /// Queues one event. It never blocks and returns no error.
    pub fn track(&self, name: &str, props: impl Into<Props>) {
        let shared = &self.client.handle.shared;
        if !shared.enabled || !shared.within_rate(name) {
            return;
        }

        let draft = Draft {
            name: name.to_owned(),
            props: props.into(),
            country: self.device.country.clone(),
            context: self.context.clone().unwrap_or_else(|| shared.current_context()),
            time_zone: self.time_zone,
            client_address: self.client_address.clone(),
            at: shared.now(),
        };
        shared.submit(draft, || match &self.install_id {
            Some(id) => clean::install_id(id).map(Some).ok_or("unusable install id"),
            None if !shared.has_credential() => Err("an event without an install id needs a server token"),
            None => Ok(None),
        });
    }
}

/// An event as the app gave it.
pub(crate) struct Draft {
    pub name: String,
    pub props: Props,
    pub country: Option<String>,
    pub context: Props,
    pub time_zone: Option<i32>,
    pub client_address: Option<String>,
    pub at: SystemTime,
}

/// The events of an app that outlive a failed request and the process. A server has none: it drops them.
pub(crate) trait Keeper: Send {
    /// Whether nothing may be sent or written, whatever was queued before.
    fn is_opted_out(&mut self) -> bool;
    /// Returns what the previous processes left.
    fn load(&mut self) -> Vec<(BatchKey, Event)>;
    /// Replaces what is on disk, and returns how many events did not fit.
    fn save(&mut self, events: &BTreeMap<BatchKey, Vec<Event>>) -> usize;
    /// Deletes what is on disk.
    fn clear(&mut self);
}

/// How long the events of an app wait before they are written to disk, so that a burst makes one write.
const SAVE_DELAY: Duration = Duration::from_millis(250);

/// Waits before a retry, and returns false if the client is closing.
pub(crate) type Pause = Box<dyn Fn(&Shared, Duration) -> bool + Send + Sync>;

pub(crate) struct Shared {
    endpoint: String,
    source: String,
    token: Option<String>,
    token_provider: Option<Arc<dyn TokenProvider>>,
    enabled: bool,
    excluded: BTreeSet<String>,
    context: Option<ContextFn>,
    advanced: AdvancedOptions,
    transport: Arc<dyn Transport>,
    pause: Pause,
    /// Whether a [`Keeper`] keeps what could not be sent.
    keeps_unsent: bool,

    state: Mutex<State>,
    /// Wakes the background thread, its only waiter.
    wake: Condvar,
    /// Wakes the callers of `flush` and `close`.
    progress: Condvar,
    /// When the current rate window started, and how many events it took.
    rate: Mutex<(Option<SystemTime>, usize)>,
    /// Events accepted and neither sent nor dropped yet.
    waiting: AtomicUsize,

    accepted: AtomicU64,
    rejected: AtomicU64,
    dropped: AtomicU64,
    sent: AtomicU64,
    requests: AtomicU64,
}

/// Locked only for the time of a push or a swap: nothing is encoded, sent or called back under it.
#[derive(Default)]
struct State {
    queue: VecDeque<(BatchKey, Event)>,
    /// Flushes are numbered. Every flush up to `flush_done` is complete.
    flush_requested: u64,
    flush_done: u64,
    stopping: bool,
    done: bool,
    /// The person opposed: the background thread forgets what it holds.
    purging: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        self.lock().stopping = true;
        self.wake.notify_one();
    }

    /// Waits for the background thread to reach a state. A timeout too long for the clock waits without limit.
    fn wait_for(&self, mut state: MutexGuard<'_, State>, timeout: Duration, reached: impl Fn(&State) -> bool) -> Result<(), FlushError> {
        let deadline = Instant::now().checked_add(timeout);
        while !reached(&state) {
            state = match deadline.map(|deadline| deadline.saturating_duration_since(Instant::now())) {
                Some(Duration::ZERO) => return Err(FlushError::Timeout),
                Some(left) => self.progress.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0,
                None => self.progress.wait(state).unwrap_or_else(PoisonError::into_inner),
            };
        }
        Ok(())
    }

    /// The [`Pause`] of every client outside the tests.
    pub fn wait_unless_interrupted(&self, delay: Duration) -> bool {
        let state = self.lock();
        let (state, _) =
            self.wake.wait_timeout_while(state, delay, |state| !state.stopping && !state.purging).unwrap_or_else(PoisonError::into_inner);
        !state.stopping && !state.purging
    }

    /// Forgets every event queued, retained or saved. A request in progress still leaves.
    #[cfg(feature = "desktop")]
    pub fn purge(&self) {
        let purged = {
            let mut state = self.lock();
            state.purging = true;
            std::mem::take(&mut state.queue).len()
        };
        self.forget(purged);
        self.wake.notify_one();
    }

    /// Asks for a flush without waiting for it.
    #[cfg(feature = "desktop")]
    pub fn request_flush(&self) {
        self.lock().flush_requested += 1;
        self.wake.notify_one();
    }

    /// Cleans and queues one event. The install id is asked for last, so that a refused event never creates one.
    pub fn submit(&self, draft: Draft, install_id: impl FnOnce() -> Result<Option<String>, &'static str>) {
        let name = draft.name.clone();
        let (key, event) = match self.prepare(draft, install_id) {
            Ok(prepared) => prepared,
            Err(reason) => return self.reject(&name, reason),
        };

        let refusal = {
            let mut state = self.lock();
            let waiting = if self.keeps_unsent || self.token_provider.is_some() { self.waiting.load(Relaxed) } else { state.queue.len() };
            if state.stopping {
                Some("the client is closed")
            } else if waiting >= self.advanced.queue_capacity {
                // The collector is unreachable, or slower than we emit.
                Some("the queue is full")
            } else {
                self.waiting.fetch_add(1, Relaxed);
                state.queue.push_back((key, event));
                None
            }
        };

        match refusal {
            None => {
                self.accepted.fetch_add(1, Relaxed);
                self.wake.notify_one();
            }
            Some(reason) => {
                self.dropped.fetch_add(1, Relaxed);
                self.report(None, &format!("dropping {name:?}: {reason}"), false);
            }
        }
    }

    pub fn reject(&self, name: &str, reason: &str) {
        self.rejected.fetch_add(1, Relaxed);
        self.report(None, &format!("refusing {name:?}: {reason}"), true);
    }

    fn has_credential(&self) -> bool {
        self.token.is_some() || self.token_provider.is_some()
    }

    pub fn is_excluded(&self, country: Option<&str>) -> bool {
        country.is_some_and(|country| self.excluded.contains(country))
    }

    fn prepare(
        &self,
        draft: Draft,
        install_id: impl FnOnce() -> Result<Option<String>, &'static str>,
    ) -> Result<(BatchKey, Event), &'static str> {
        let name = clean::text(&draft.name).ok_or("unusable name")?;
        let country = draft.country.as_deref().and_then(clean::country);
        if self.is_excluded(country.as_deref()) {
            return Err("excluded country");
        }

        let key = BatchKey {
            install_id: install_id()?,
            country,
            context: encode_scalars(&clean::scalars(draft.context, MAX_CONTEXT_KEYS)),
            client_address: draft.client_address.as_deref().filter(|_| self.has_credential()).and_then(clean::client_address),
        };
        let event = Event {
            name,
            ts: draft.at,
            tz: draft.time_zone.and_then(clean::time_zone),
            props: clean::scalars(draft.props, MAX_PROPS_PER_EVENT),
        };
        Ok((key, event))
    }

    /// The context of the options. A panic of the app's own code must not reach the caller of track.
    pub fn current_context(&self) -> Props {
        self.context.as_ref().map_or_else(Props::new, |context| catch_unwind(AssertUnwindSafe(|| context())).unwrap_or_default())
    }

    /// The client's own ceiling, counted in a fixed window. Once it is full, everything is dropped until the window ends.
    pub fn within_rate(&self, name: &str) -> bool {
        let max = self.advanced.max_events_per_window.unwrap_or(0);
        if max == 0 {
            return true;
        }

        let now = self.now();
        let is_first_drop = {
            let mut rate = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
            // A clock set back starts a new window.
            let elapsed = rate.0.and_then(|start| now.duration_since(start).ok());
            if elapsed.is_none_or(|elapsed| elapsed >= self.advanced.rate_window) {
                *rate = (Some(now), 0);
            }
            rate.1 = rate.1.saturating_add(1);
            if rate.1 <= max {
                return true;
            }
            rate.1 == max.saturating_add(1)
        };

        self.dropped.fetch_add(1, Relaxed);
        if is_first_drop {
            self.report(None, &format!("dropping {name:?} and the next events: the rate window is saturated"), false);
        }
        false
    }

    pub fn now(&self) -> SystemTime {
        self.advanced.now.as_ref().map_or_else(SystemTime::now, |now| now())
    }

    pub fn report(&self, error: Option<&(dyn Error + 'static)>, reason: &str, permanent: bool) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(logger) = &self.advanced.logger {
                let message = match error {
                    Some(error) => format!("analytics: {reason}: {error}"),
                    None => format!("analytics: {reason}"),
                };
                if permanent { logger.error(&message) } else { logger.warn(&message) }
            }
        }));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(on_error) = &self.advanced.on_error {
                on_error(error, reason, permanent);
            }
        }));
    }
}

/// Runs on the background thread and owns every buffer. A single sender keeps one installation's requests in order.
struct Worker {
    shared: Arc<Shared>,
    keeper: Option<Box<dyn Keeper>>,
    buffers: BTreeMap<BatchKey, Vec<Event>>,
    buffered: usize,
    /// The last request failed and its events were kept. A full batch then waits for the next flush instead of trying again at once.
    is_offline: bool,
}

/// What woke the background thread.
struct Work {
    queue: VecDeque<(BatchKey, Event)>,
    /// The last flush requested, when one is.
    flush: Option<u64>,
    stopping: bool,
    purging: bool,
}

/// Releases the callers of `flush` and `close` when the thread ends, however it ends.
struct DoneGuard(Arc<Shared>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.stopping = true;
        state.done = true;
        state.flush_done = state.flush_requested;
        self.0.progress.notify_all();
    }
}

impl Worker {
    fn run(mut self) {
        let _done = DoneGuard(self.shared.clone());
        let interval = self.shared.advanced.flush_interval;
        let mut next_flush = Instant::now() + interval;
        let mut next_save: Option<Instant> = None;
        self.restore();

        loop {
            let work = self.next_work(next_save.map_or(next_flush, |save| save.min(next_flush)));
            if work.purging {
                self.forget_all();
            }
            if !work.queue.is_empty() && self.keeper.is_some() {
                next_save.get_or_insert_with(|| Instant::now() + SAVE_DELAY);
            }
            for (key, event) in work.queue {
                self.buffer(key, event);
            }

            let is_due = Instant::now() >= next_flush;
            // Bounds the memory of a server whose events are spread over many installations.
            let is_full = self.keeper.is_none() && self.buffered >= self.shared.advanced.queue_capacity;
            let is_flushing = work.stopping || work.flush.is_some() || is_due || is_full;
            if is_flushing {
                self.send_all();
            }
            if is_due {
                next_flush = Instant::now() + interval;
            }

            if is_flushing || next_save.is_some_and(|save| Instant::now() >= save) {
                next_save = None;
                self.forget_if_opted_out();
                let discarded = self.save();
                if work.stopping && discarded > 0 {
                    self.shared.drop_events(discarded, "the spool is full", None);
                }
            }

            if work.stopping {
                if self.keeper.is_none() && self.buffered > 0 {
                    self.buffers.clear();
                    self.shared.drop_events(std::mem::take(&mut self.buffered), "closed without a token", None);
                }
                // Before the callers of `close` are released: a client started next finds the spool free.
                self.keeper = None;
                return;
            }
            if let Some(flush) = work.flush {
                self.shared.lock().flush_done = flush;
                self.shared.progress.notify_all();
            }
        }
    }

    fn next_work(&self, deadline: Instant) -> Work {
        let state = self.shared.lock();
        let (mut state, _) = self
            .shared
            .wake
            .wait_timeout_while(state, deadline.saturating_duration_since(Instant::now()), |state| {
                state.queue.is_empty() && !state.stopping && !state.purging && state.flush_requested == state.flush_done
            })
            .unwrap_or_else(PoisonError::into_inner);

        Work {
            queue: std::mem::take(&mut state.queue),
            flush: (state.flush_requested > state.flush_done).then_some(state.flush_requested),
            stopping: state.stopping,
            purging: std::mem::take(&mut state.purging),
        }
    }

    fn buffer(&mut self, key: BatchKey, event: Event) {
        let events = self.buffers.entry(key.clone()).or_default();
        events.push(event);
        self.buffered += 1;

        if events.len() >= self.shared.advanced.batch_size && !self.is_offline {
            self.send_group(&key);
        }
    }

    fn send_all(&mut self) {
        self.is_offline = false;
        for key in self.buffers.keys().cloned().collect::<Vec<_>>() {
            self.send_group(&key);
            // The other groups go to the same collector.
            if self.is_offline {
                return;
            }
        }
    }

    fn send_group(&mut self, key: &BatchKey) {
        while !self.forget_if_opted_out()
            && let Some(mut batch) = self.buffers.remove(key)
        {
            if batch.len() > self.shared.advanced.batch_size {
                let rest = batch.split_off(self.shared.advanced.batch_size);
                self.buffers.insert(key.clone(), rest);
            }
            self.buffered -= batch.len();
            // The batch leaves the disk before it leaves the machine: if the process dies meanwhile, it is lost rather than sent twice.
            self.save();

            if let Some(mut unsent) = self.shared.send(key, batch) {
                self.is_offline = true;
                self.buffered += unsent.len();
                let events = self.buffers.entry(key.clone()).or_default();
                unsent.append(events);
                *events = unsent;
                return;
            }
        }
    }

    fn restore(&mut self) {
        let Some(keeper) = &mut self.keeper else { return };
        if keeper.is_opted_out() {
            return keeper.clear();
        }
        for (key, event) in keeper.load() {
            self.shared.waiting.fetch_add(1, Relaxed);
            self.buffered += 1;
            self.buffers.entry(key).or_default().push(event);
        }
    }

    fn save(&mut self) -> usize {
        self.keeper.as_mut().map_or(0, |keeper| keeper.save(&self.buffers))
    }

    /// The refusal may come from another process of the app.
    fn forget_if_opted_out(&mut self) -> bool {
        let is_opted_out = self.buffered > 0 && self.keeper.as_mut().is_some_and(|keeper| keeper.is_opted_out());
        if is_opted_out {
            self.forget_all();
        }
        is_opted_out
    }

    fn forget_all(&mut self) {
        self.buffers.clear();
        self.shared.forget(std::mem::take(&mut self.buffered));
        if let Some(keeper) = &mut self.keeper {
            keeper.clear();
        }
    }
}

const UNAUTHORIZED: &str = "token missing, expired or revoked (401)";

struct Failure {
    reason: String,
    error: Option<BoxError>,
    retry: Retry,
}

impl Failure {
    fn after(&self, attempt: u32) -> String {
        format!("{} after {attempt} attempt(s)", self.reason)
    }
}

enum Retry {
    Never,
    /// After the server's `Retry-After`, when it sent one.
    After(Option<Duration>),
    /// Once, with another token of the provider. It never leaves `post`.
    WithAnotherToken,
    /// At the next flush: the token provider has no token the collector accepts.
    NextFlush,
}

impl Shared {
    /// Posts one batch and accounts for what happened. Returns the events to keep, if any.
    fn send(&self, key: &BatchKey, mut events: Vec<Event>) -> Option<Vec<Event>> {
        let now = self.now();
        let before = events.len();
        events.retain(|event| now.duration_since(event.ts).map_or(true, |age| age < MAX_EVENT_AGE));
        if events.len() < before {
            self.drop_events(before - events.len(), "older than 7 days", None);
        }
        if events.is_empty() {
            return None;
        }

        let count = events.len();
        let body = encode_batch(key, &events);

        let mut attempt = 1;
        let mut is_last = false;
        loop {
            let Err(failure) = self.post(key, body.as_bytes()) else {
                self.sent.fetch_add(count as u64, Relaxed);
                self.waiting.fetch_sub(count, Relaxed);
                return None;
            };

            let delay = match failure.retry {
                Retry::Never | Retry::WithAnotherToken => {
                    self.drop_events(count, &failure.after(attempt), failure.error);
                    return None;
                }
                Retry::NextFlush => return self.keep(events, &failure, attempt),
                Retry::After(_) if is_last || attempt >= self.advanced.max_attempts => {
                    if self.keeps_unsent {
                        return self.keep(events, &failure, attempt);
                    }
                    self.drop_events(count, &failure.after(attempt), failure.error);
                    return None;
                }
                Retry::After(delay) => delay,
            };

            self.report(as_dyn(&failure.error), &format!("retrying {count} event(s), attempt {attempt}: {}", failure.reason), false);
            is_last = !(self.pause)(self, retry_delay(attempt, delay));
            if is_last && self.keeps_unsent {
                return self.keep(events, &failure, attempt);
            }
            // A closing server gives the batch one last chance rather than waiting through the shutdown.
            attempt += 1;
        }
    }

    fn keep(&self, events: Vec<Event>, failure: &Failure, attempt: u32) -> Option<Vec<Event>> {
        self.report(as_dyn(&failure.error), &format!("keeping {} event(s): {}", events.len(), failure.after(attempt)), false);
        Some(events)
    }

    /// Issues one request, or two when the collector refuses the provider's first token.
    fn post(&self, key: &BatchKey, body: &[u8]) -> Result<(), Failure> {
        let Some(provider) = &self.token_provider else {
            return self.post_with(self.token.as_deref(), key, body);
        };

        let wait = |reason: &str| Failure { reason: reason.to_owned(), error: None, retry: Retry::NextFlush };
        for _ in 0..2 {
            // Without its token a server's request would count as an anonymous client's.
            let token = catch_unwind(AssertUnwindSafe(|| provider.token())).map_err(|_| wait("the token provider panicked"))?;
            let token = token.filter(|token| !token.is_empty()).ok_or_else(|| wait("no token available"))?;
            match self.post_with(Some(&token), key, body) {
                Err(Failure { retry: Retry::WithAnotherToken, .. }) => {
                    let _ = catch_unwind(AssertUnwindSafe(|| provider.invalidate(&token)));
                }
                answer => return answer,
            }
        }
        Err(wait(UNAUTHORIZED))
    }

    fn post_with(&self, token: Option<&str>, key: &BatchKey, body: &[u8]) -> Result<(), Failure> {
        self.requests.fetch_add(1, Relaxed);

        let mut headers = vec![("Content-Type", "application/json".to_owned())];
        if let Some(token) = token {
            headers.push(("Authorization", format!("Bearer {token}")));
            if let Some(address) = key.client_address {
                headers.push((CLIENT_ADDRESS_HEADER, address.to_string()));
            }
        }
        let request = Request { url: &self.endpoint, headers: &headers, body };

        let answer =
            catch_unwind(AssertUnwindSafe(|| self.transport.send(&request))).unwrap_or_else(|_| Err("the transport panicked".into()));
        let response = answer.map_err(|error| Failure { reason: "no answer".to_owned(), error: Some(error), retry: Retry::After(None) })?;

        let (reason, retry) = match response.status {
            200..=299 => return Ok(()),
            401 if self.token_provider.is_some() => (UNAUTHORIZED.to_owned(), Retry::WithAnotherToken),
            401 => (UNAUTHORIZED.to_owned(), Retry::Never),
            404 => (format!("unknown source {:?} (404)", self.source), Retry::Never),
            429 => {
                let seconds = response.retry_after.and_then(|value| value.trim().parse().ok());
                ("rate limited (429)".to_owned(), Retry::After(seconds.map(Duration::from_secs)))
            }
            status @ 400..=499 => (format!("refused with {status}"), Retry::Never),
            status => (format!("collector answered {status}"), Retry::After(None)),
        };
        Err(Failure { reason, error: None, retry })
    }

    /// Counts as lost events that were accepted.
    fn forget(&self, count: usize) {
        self.dropped.fetch_add(count as u64, Relaxed);
        self.waiting.fetch_sub(count, Relaxed);
    }

    fn drop_events(&self, count: usize, reason: &str, error: Option<BoxError>) {
        self.forget(count);
        self.report(as_dyn(&error), &format!("dropping {count} event(s): {reason}"), true);
    }
}

fn as_dyn(error: &Option<BoxError>) -> Option<&(dyn Error + 'static)> {
    error.as_deref().map(|error| error as &(dyn Error + 'static))
}

fn retry_delay(attempt: u32, retry_after: Option<Duration>) -> Duration {
    retry_after.filter(|delay| !delay.is_zero()).unwrap_or_else(|| FIRST_RETRY_DELAY * (1 << (attempt - 1).min(10))).min(MAX_RETRY_DELAY)
}

/// The last segment of the URL's path. `None` when the URL is not `https://baseUrl/sourceName`.
fn source_name(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let source = path.rsplit('/').next()?;
    let is_usable = !host.is_empty() && !source.is_empty() && !url.contains(|c: char| c.is_whitespace() || matches!(c, '?' | '#'));
    is_usable.then_some(source)
}
