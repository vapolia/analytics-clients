//! The client of a desktop app: the install id, the person's answer, the spool and the region setting.

mod consent;
mod device;
mod identity;
mod spool;
#[cfg(test)]
mod tests;

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use crate::clean::MAX_EVENTS_PER_BATCH;
use crate::client::{Client, Draft, FlushError, Keeper, Pause, Shared, Stats};
use crate::options::{NewClientError, Options};
use crate::props::Props;

pub use consent::{PRIOR_CONSENT_COUNTRIES, locale_requires_prior_consent};
use identity::{FileStorage, Identity, Standing};
pub use identity::{InstallSeed, Storage, install_age_bucket};
use spool::Spool;

/// Returns the identity a previous implementation stored, if any. It must not call the client.
pub type SeedFn = Arc<dyn Fn() -> Option<InstallSeed> + Send + Sync>;

/// Returns the UTC offset at an instant, in minutes east of UTC.
pub type TimeZoneFn = Arc<dyn Fn(SystemTime) -> Option<i32> + Send + Sync>;

/// Events accepted per window when [`AdvancedOptions::max_events_per_window`](crate::AdvancedOptions::max_events_per_window) is `None`.
const MAX_EVENTS_PER_WINDOW: usize = 30;

/// The options of a desktop app.
#[derive(Clone, Default)]
pub struct AppOptions {
    /// Names the app's directory under the per-user data directory, for example `com.example.myapp`. Required.
    pub app_id: String,

    /// The directory that holds the client's files. `None` uses `app_id` under `%LOCALAPPDATA%` on Windows, `~/Library/Application Support`
    /// on macOS, and `$XDG_DATA_HOME` or `~/.local/share` elsewhere.
    pub data_directory: Option<PathBuf>,

    /// Where the install id and the person's answer are kept. `None` uses a file in the data directory.
    pub storage: Option<Arc<dyn Storage>>,

    /// The time zone the events are dated against. `None` uses the system's.
    pub time_zone: Option<TimeZoneFn>,
}

impl AppOptions {
    /// Returns the default options for one app.
    pub fn new(app_id: impl Into<String>) -> Self {
        Self { app_id: app_id.into(), ..Self::default() }
    }
}

/// Measures a desktop app. It holds the install id, the person's answer and the events that could not be sent.
///
/// Create one at startup and keep it for the life of the process. Cloning is cheap and shares everything.
///
/// It emits no event of its own: the app tracks its `first_open` and its `app_open`.
///
/// ```no_run
/// use std::time::Duration;
/// use vapolia_analytics::{AppOptions, DesktopAnalytics, Options, Props};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let analytics = DesktopAnalytics::start(Options {
///     app: AppOptions::new("com.example.myapp"),
///     is_debug_build: cfg!(debug_assertions),
///     ..Options::new("https://analytics.example.com/<sourceName>")
/// })?;
///
/// if analytics.is_first_run() {
///     analytics.track("first_open", Props::new());
/// }
/// analytics.track("app_open", Props::new());
///
/// analytics.stop(Duration::from_secs(2))?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct DesktopAnalytics {
    /// `None` in a debug build, which measures nothing.
    inner: Option<Arc<Inner>>,
}

struct Inner {
    client: Client,
    identity: Arc<Identity>,
    time_zone: TimeZoneFn,
    country: Mutex<Option<String>>,
    /// What was tracked while the consent question is unanswered, in memory only. An acceptance sends it. A refusal or the end of the
    /// process drops it.
    held: Mutex<Vec<Draft>>,
}

impl fmt::Debug for DesktopAnalytics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopAnalytics").field("client", &self.inner.as_ref().map(|inner| &inner.client)).finish_non_exhaustive()
    }
}

impl DesktopAnalytics {
    /// Starts the client. It writes nothing to disk: the install id is created by the first event measured.
    pub fn start(options: Options) -> Result<Self, NewClientError> {
        Self::start_with(options, Box::new(Shared::wait_unless_interrupted), device::locale())
    }

    fn start_with(mut options: Options, pause: Pause, locale: device::Locale) -> Result<Self, NewClientError> {
        if options.is_debug_build {
            return Ok(Self { inner: None });
        }

        let app = std::mem::take(&mut options.app);
        let directory = match app.data_directory {
            Some(directory) => directory,
            None => {
                let is_usable = app.app_id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
                    && app.app_id.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && !app.app_id.ends_with(['.', ' ']);
                if !is_usable {
                    return Err(NewClientError::InvalidAppId);
                }
                device::data_directory().ok_or(NewClientError::NoDataDirectory)?.join(app.app_id)
            }
        };

        options.advanced = options.advanced.normalized();
        options.advanced.max_events_per_window.get_or_insert(MAX_EVENTS_PER_WINDOW);

        let identity = Arc::new(Identity::new(
            app.storage.unwrap_or_else(|| Arc::new(FileStorage::new(directory.join("vapolia-analytics-identity.json")))),
            options.advanced.now.clone().unwrap_or_else(|| Arc::new(SystemTime::now)),
            options.requires_prior_consent.unwrap_or_else(|| locale_requires_prior_consent(locale.tag().as_deref())),
            options.advanced.install_id_lifetime,
            options.advanced.opt_out_lifetime,
            options.seed_install_id.take(),
        ));
        let spool_path = options.advanced.spool_path.take().unwrap_or_else(|| directory.join("vapolia-analytics-spool.json"));
        let keeper = AppKeeper { identity: identity.clone(), spool: Spool::new(spool_path, options.advanced.spool_capacity) };

        Ok(Self {
            inner: Some(Arc::new(Inner {
                client: Client::start(options, pause, Some(Box::new(keeper)))?,
                identity,
                time_zone: app.time_zone.unwrap_or_else(|| Arc::new(device::utc_offset)),
                country: Mutex::new(locale.region),
                held: Mutex::default(),
            })),
        })
    }

    /// Queues one event. It never waits for the network and returns no error: use [`stats`](Self::stats) to see what was refused or lost.
    ///
    /// `name` and every key of `props` must be on the source's whitelist, which this crate cannot know.
    ///
    /// While the consent question is unanswered, the event is held in memory, at most 100 of them. An acceptance sends it with its original
    /// time.
    pub fn track(&self, name: &str, props: impl Into<Props>) {
        if let Some(inner) = &self.inner {
            inner.track(name, props.into());
        }
    }

    /// Whether nothing is measured: the person refused, or has not answered under a regime that asks first.
    pub fn is_opted_out(&self) -> bool {
        self.inner.as_ref().is_none_or(|inner| inner.identity.standing() != Standing::Measured)
    }

    /// Records the person's answer, which applies at once and to every running process of the app.
    ///
    /// `true` forgets the install id and every event that has not left. `false` starts the measurement, without a restart, and sends what
    /// was tracked while the question was unanswered.
    pub fn set_opted_out(&self, is_opted_out: bool) {
        let Some(inner) = &self.inner else { return };

        if let Err(error) = inner.identity.answer(is_opted_out) {
            inner.shared().report(Some(&error), "the person's answer could not be saved and applies to this process only", true);
        }
        if is_opted_out {
            inner.lock_held().clear();
            inner.shared().purge();
        } else {
            inner.release_held();
        }
    }

    /// The person's answer to the consent question: `Some(true)` accepted, `Some(false)` refused, `None` not answered yet. Show the welcome
    /// popup while it is `None`.
    pub fn consent_answer(&self) -> Option<bool> {
        self.inner.as_ref().map_or(Some(false), |inner| inner.identity.consent_answer())
    }

    /// Whether the regime requires consent before anything is stored, whatever the person answered. It decides whether the welcome popup
    /// asks the question.
    pub fn requires_prior_consent(&self) -> bool {
        self.inner.as_ref().is_some_and(|inner| inner.identity.requires_prior_consent)
    }

    /// Whether this installation was never measured. It decides the app's own `first_open`, and turns false when that event is accepted.
    /// Neither a renewed install id nor a refusal followed by an acceptance counts as a new installation.
    pub fn is_first_run(&self) -> bool {
        self.inner.as_ref().is_some_and(|inner| inner.identity.is_first_run())
    }

    /// When this installation was first measured, kept across the renewals of the install id. `None` before the first event and when opted
    /// out. See [`install_age_bucket`].
    pub fn first_seen(&self) -> Option<SystemTime> {
        self.inner.as_ref()?.identity.first_seen()
    }

    /// The current install id, for a support screen. `None` when opted out or in an excluded country. Reading it creates the id when there is none yet.
    pub fn install_id(&self) -> Option<String> {
        let inner = self.inner.as_ref()?;
        let country = inner.lock_country().as_deref().and_then(crate::clean::country);
        if inner.shared().is_excluded(country.as_deref()) {
            return None;
        }
        inner.identity.install_id()
    }

    /// Adopts an installation this client did not create. Ignored when opted out or as soon as an id is stored. Returns whether the seed was
    /// taken.
    pub fn seed(&self, seed: &InstallSeed) -> bool {
        self.inner.as_ref().is_some_and(|inner| inner.identity.seed(seed))
    }

    /// The country sent with the events, read once from the system's region setting. `None` when the system gives none.
    pub fn country(&self) -> Option<String> {
        self.inner.as_ref().and_then(|inner| inner.lock_country().clone())
    }

    /// Corrects the detected country, for the events tracked from now on. Never set it from a geolocation of the address. It does not
    /// change [`requires_prior_consent`](Self::requires_prior_consent).
    pub fn set_country(&self, country: Option<String>) {
        if let Some(inner) = &self.inner {
            *inner.lock_country() = country;
        }
    }

    /// Sends what is queued without waiting for it. Call it when the app leaves the foreground, is minimized or hidden to the tray, and when
    /// the system is about to sleep.
    pub fn background(&self) {
        if let Some(inner) = &self.inner {
            inner.shared().request_flush();
        }
    }

    /// Sends what is queued and waits for it, at most `timeout`. What cannot be sent is kept for the next flush.
    pub fn flush(&self, timeout: Duration) -> Result<(), FlushError> {
        self.inner.as_ref().map_or(Ok(()), |inner| inner.client.flush(timeout))
    }

    /// Sends what is queued, writes the rest to disk for the next start, and waits for it, at most `timeout`. Call it before the process
    /// exits. Calling it twice is safe.
    pub fn stop(&self, timeout: Duration) -> Result<(), FlushError> {
        self.inner.as_ref().map_or(Ok(()), |inner| inner.client.close(timeout))
    }

    /// Returns a snapshot of the counters.
    pub fn stats(&self) -> Stats {
        self.inner.as_ref().map(|inner| inner.client.stats()).unwrap_or_default()
    }
}

impl Inner {
    fn shared(&self) -> &Shared {
        self.client.shared()
    }

    fn lock_held(&self) -> MutexGuard<'_, Vec<Draft>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_country(&self) -> MutexGuard<'_, Option<String>> {
        self.country.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn track(&self, name: &str, props: Props) {
        let shared = self.shared();
        if !shared.within_rate(name) {
            return;
        }

        let at = shared.now();
        let draft = Draft {
            name: name.to_owned(),
            props,
            country: self.lock_country().clone(),
            context: shared.current_context(),
            time_zone: catch_unwind(AssertUnwindSafe(|| (self.time_zone)(at))).unwrap_or_default(),
            client_address: None,
            at,
        };

        match self.identity.standing() {
            Standing::Measured => {
                // Another process of the app may have received the acceptance.
                self.release_held();
                self.submit(draft);
            }
            Standing::Refused => {
                self.lock_held().clear();
                shared.reject(name, "the person opposed");
            }
            Standing::Unanswered => {
                let mut held = self.lock_held();
                if held.len() < MAX_EVENTS_PER_BATCH {
                    held.push(draft);
                }
            }
        }
    }

    fn release_held(&self) {
        let held = std::mem::take(&mut *self.lock_held());
        for draft in held {
            self.submit(draft);
        }
    }

    fn submit(&self, draft: Draft) {
        self.shared().submit(draft, || self.identity.install_id().map(Some).ok_or("no install id"));
    }
}

struct AppKeeper {
    identity: Arc<Identity>,
    spool: Spool,
}

impl Keeper for AppKeeper {
    fn is_opted_out(&mut self) -> bool {
        self.identity.standing() != Standing::Measured
    }

    fn load(&mut self) -> Vec<spool::Item> {
        self.spool.load()
    }

    fn save(&mut self, events: &spool::Buffers) -> usize {
        self.spool.save(events)
    }

    fn clear(&mut self) {
        self.spool.clear();
    }
}
