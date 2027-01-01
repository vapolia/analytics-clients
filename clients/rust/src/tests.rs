use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value as Json, json};

use crate::client::Pause;
use crate::*;

pub(crate) const INSTALL_ID: &str = "11111111-0000-0000-0000-000011111111";
pub(crate) const OTHER_INSTALL_ID: &str = "22222222-0000-0000-0000-000022222222";
/// A bound for a test that hangs, never a wait.
pub(crate) const LIMIT: Duration = Duration::from_secs(10);

pub(crate) struct Received {
    pub headers: Vec<(&'static str, String)>,
    pub body: Json,
}

impl Received {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| *key == name).map(|(_, value)| value.as_str())
    }

    pub fn events(&self) -> &Vec<Json> {
        self.body["events"].as_array().unwrap()
    }
}

/// Records what the client posted and plays the answers in order, then 204.
#[derive(Default)]
pub(crate) struct Collector {
    pub received: Mutex<Vec<Received>>,
    answers: Mutex<VecDeque<Result<Response, &'static str>>>,
    on_request: Mutex<Option<Sender<()>>>,
    /// When set, each request waits for one message before it is answered.
    gate: Mutex<Option<Receiver<()>>>,
}

impl Transport for Collector {
    fn send(&self, request: &Request<'_>) -> Result<Response, BoxError> {
        assert_eq!(request.url, "https://analytics.example.com/testsource");
        self.received
            .lock()
            .unwrap()
            .push(Received { headers: request.headers.to_vec(), body: serde_json::from_slice(request.body).unwrap() });
        if let Some(on_request) = &*self.on_request.lock().unwrap() {
            let _ = on_request.send(());
        }
        if let Some(gate) = &*self.gate.lock().unwrap() {
            gate.recv_timeout(LIMIT).unwrap();
        }
        match self.answers.lock().unwrap().pop_front() {
            Some(answer) => answer.map_err(Into::into),
            None => Ok(status(204)),
        }
    }
}

impl Collector {
    pub fn answer(&self, answers: impl IntoIterator<Item = Result<Response, &'static str>>) {
        self.answers.lock().unwrap().extend(answers);
    }

    pub fn requests(&self) -> Receiver<()> {
        let (sender, receiver) = mpsc::channel();
        *self.on_request.lock().unwrap() = Some(sender);
        receiver
    }

    pub fn close_gate(&self) -> Sender<()> {
        let (sender, receiver) = mpsc::channel();
        *self.gate.lock().unwrap() = Some(receiver);
        sender
    }

    pub fn count(&self) -> usize {
        self.received.lock().unwrap().len()
    }
}

pub(crate) fn status(status: u16) -> Response {
    Response { status, retry_after: None }
}

fn retry_after(value: &str) -> Response {
    Response { status: 429, retry_after: Some(value.to_owned()) }
}

pub(crate) type Pauses = Arc<Mutex<Vec<Duration>>>;

/// Records the waits before a retry instead of spending them.
pub(crate) fn recorded_pauses() -> (Pauses, Pause) {
    let pauses = Pauses::default();
    let recorder = pauses.clone();
    let pause = move |_: &_, delay| {
        recorder.lock().unwrap().push(delay);
        true
    };
    (pauses, Box::new(pause))
}

fn options(collector: &Arc<Collector>) -> Options {
    Options {
        advanced: AdvancedOptions {
            transport: Some(collector.clone()),
            flush_interval: Duration::from_secs(3600), // the tests flush explicitly
            ..Default::default()
        },
        ..Options::new("https://analytics.example.com/testsource")
    }
}

fn start_with(configure: impl FnOnce(&mut Options)) -> (Client, Arc<Collector>, Pauses) {
    let collector = Arc::new(Collector::default());
    let mut options = options(&collector);
    configure(&mut options);
    let (pauses, pause) = recorded_pauses();
    (Client::start(options, pause, None).unwrap(), collector, pauses)
}

fn start() -> (Client, Arc<Collector>) {
    let (client, collector, _) = start_with(|_| {});
    (client, collector)
}

fn with_token(options: &mut Options) {
    options.token = Some("server-token".to_owned());
}

pub(crate) type Losses = Arc<Mutex<Vec<(Option<String>, String, bool)>>>;

pub(crate) fn record_losses(options: &mut Options) -> Losses {
    let losses = Losses::default();
    let recorder = losses.clone();
    options.advanced.on_error = Some(Arc::new(move |error, reason, permanent| {
        recorder.lock().unwrap().push((error.map(ToString::to_string), reason.to_owned(), permanent));
    }));
    losses
}

pub(crate) fn top_level_keys(body: &Json) -> Vec<&str> {
    let mut keys: Vec<_> = body.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

// --- The contract ---

/// Pins the contract's closed list: the platform, the build, the OS version, the device class, the store and the locale come from the
/// Authorization token, never from the body.
#[test]
fn body_carries_the_contracts_fields_and_nothing_else() {
    let (client, collector) = start();

    let session = client.session(INSTALL_ID, Device::new("FR")).with_context([("plan", "free")]);
    session.with_time_zone(120).track("app_open", [("mode", "solo")]);
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(top_level_keys(&received[0].body), ["context", "country", "events", "installId"]);
    assert_eq!(top_level_keys(&received[0].events()[0]), ["name", "props", "ts", "tz"]);
}

#[test]
fn server_event_carries_no_install_id() {
    let (client, collector, _) = start_with(with_token);

    client.server_session().with_context([("region", "eu")]).track("season_closed", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(top_level_keys(&received[0].body), ["context", "events"]);
}

#[test]
fn server_event_needs_a_token() {
    let (client, collector) = start();

    client.server_session().track("season_closed", Props::new());
    client.flush(LIMIT).unwrap();

    assert_eq!(collector.count(), 0);
    assert_eq!(client.stats().rejected, 1);
}

/// An absent field, never a null one.
#[test]
fn unknown_country_and_empty_context_are_absent() {
    let (client, collector) = start();

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.track(INSTALL_ID, Device::new("GERMANY"), "app_open", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(top_level_keys(&received[0].body), ["events", "installId"]);
    assert_eq!(top_level_keys(&received[0].events()[0]), ["name", "ts"]);
}

#[test]
fn sends_the_token_and_the_content_type() {
    let (client, collector, _) = start_with(|options| options.token = Some(" server-token\n".to_owned()));

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received[0].header("Content-Type"), Some("application/json"));
    assert_eq!(received[0].header("Authorization"), Some("Bearer server-token"));
}

#[test]
fn sends_no_authorization_without_a_token() {
    let (client, collector, _) = start_with(|options| options.token = Some(String::new()));

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.flush(LIMIT).unwrap();

    assert_eq!(collector.received.lock().unwrap()[0].header("Authorization"), None);
}

// --- Batching ---

#[test]
fn sends_a_batch_with_its_context() {
    let now = UNIX_EPOCH + Duration::from_millis(1_788_948_000_250);
    let (client, collector, _) = start_with(|options| options.advanced.now = Some(Arc::new(move || now)));

    let session = client.session(INSTALL_ID, Device::new("fr")).with_context([("plan", "premium")]);
    session.track("app_open", Props::new());
    session.track("game_start", Props::new().with("mode", "solo").with("moves", 12).with("ratio", 0.5).with("won", true));
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(
        received[0].body,
        json!({
            "installId": INSTALL_ID,
            "country": "FR",
            "context": { "plan": "premium" },
            "events": [
                { "name": "app_open", "ts": "2026-09-09T10:00:00.250Z" },
                {
                    "name": "game_start",
                    "ts": "2026-09-09T10:00:00.250Z",
                    "props": { "mode": "solo", "moves": 12, "ratio": 0.5, "won": true }
                }
            ]
        })
    );
    assert_eq!(client.stats(), Stats { accepted: 2, sent: 2, requests: 1, ..Default::default() });
}

#[test]
fn groups_by_install_country_and_context() {
    let (client, collector) = start();

    let session = client.session(INSTALL_ID, Device::new("FR"));
    session.track("app_open", Props::new());
    session.track("game_start", Props::new());
    session.clone().with_context([("plan", "free")]).track("app_open", Props::new());
    client.track(INSTALL_ID, Device::new("DE"), "app_open", Props::new());
    client.track(OTHER_INSTALL_ID, Device::new("FR"), "app_open", Props::new());
    client.flush(LIMIT).unwrap();

    assert_eq!(collector.count(), 4);
}

#[test]
fn the_session_context_wins_over_the_options() {
    let (client, collector, _) = start_with(|options| options.context = Some(Arc::new(|| Props::from([("plan", "default")]))));

    client.track(INSTALL_ID, Device::default(), "a", Props::new());
    client.session(OTHER_INSTALL_ID, Device::default()).with_context([("plan", "own")]).track("b", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received[0].body["context"], json!({ "plan": "default" }));
    assert_eq!(received[1].body["context"], json!({ "plan": "own" }));
}

#[test]
fn sends_when_a_batch_is_full() {
    let (client, collector, _) = start_with(|options| options.advanced.batch_size = 5);
    let requests = collector.requests();

    for _ in 0..5 {
        client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    }
    requests.recv_timeout(LIMIT).unwrap();

    assert_eq!(collector.received.lock().unwrap()[0].events().len(), 5);
}

#[test]
fn sends_when_the_flush_interval_elapses() {
    let (client, collector, _) = start_with(|options| options.advanced.flush_interval = Duration::from_millis(1));
    let requests = collector.requests();

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());

    requests.recv_timeout(LIMIT).unwrap();
}

#[test]
fn sends_early_when_many_installations_fill_the_buffers() {
    let (client, collector, _) = start_with(|options| options.advanced.queue_capacity = 1);
    let requests = collector.requests();

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());

    requests.recv_timeout(LIMIT).unwrap();
}

#[test]
fn never_exceeds_the_collectors_batch_ceiling() {
    let (client, collector, _) = start_with(|options| options.advanced.batch_size = 5000);

    for _ in 0..250 {
        client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    }
    client.flush(LIMIT).unwrap();

    let sizes: Vec<_> = collector.received.lock().unwrap().iter().map(|request| request.events().len()).collect();
    assert_eq!(sizes, [100, 100, 50]);
}

// --- Cleaning ---

#[test]
fn rejects_unusable_input() {
    let (client, collector, _) = start_with(|options| options.excluded_countries = vec!["kr".to_owned()]);

    let cases = [
        ("", None, "app_open"),
        ("not-a-uuid", None, "app_open"),
        ("00000000-0000-0000-0000-000000000000", None, "app_open"),
        ("11111111000000000000000011111111", None, "app_open"),
        (INSTALL_ID, Some("KR"), "app_open"),
        (INSTALL_ID, Some(" kr "), "app_open"),
        (INSTALL_ID, None, "   "),
    ];
    for (install_id, country, name) in cases {
        client.track(install_id, Device { country: country.map(str::to_owned) }, name, Props::new());
    }
    client.flush(LIMIT).unwrap();

    assert_eq!(collector.count(), 0);
    assert_eq!(client.stats(), Stats { rejected: cases.len() as u64, ..Default::default() });
}

#[test]
fn caps_the_props_and_the_context() {
    let (client, collector) = start();

    let many: Props = (0..MAX_PROPS_PER_EVENT + 5).map(|i| (format!("key{i:02}"), i as u32)).collect();
    client.session(INSTALL_ID, Device::default()).with_context(many.clone()).track("game_end", many);
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received[0].body["context"].as_object().unwrap().len(), MAX_CONTEXT_KEYS);
    assert_eq!(received[0].events()[0]["props"].as_object().unwrap().len(), MAX_PROPS_PER_EVENT);
}

#[test]
fn drops_unusable_values() {
    let props = Props::new()
        .with("nan", f64::NAN)
        .with("infinite", f64::INFINITY)
        .with("negative_infinite", f32::NEG_INFINITY)
        .with("blank", " \n ")
        .with("ok", true);

    let kept = clean::scalars(props, MAX_PROPS_PER_EVENT);

    assert_eq!(kept.into_iter().collect::<Vec<_>>(), [("ok".to_owned(), Value::Bool(true))]);
}

#[test]
fn cleans_keys_like_values() {
    let long = "k".repeat(MAX_VALUE_LENGTH + 10);
    let props = Props::new().with(long.clone(), long.clone()).with(" mo\0de ", "x\u{85}y").with("   ", 2);

    let kept = clean::scalars(props, MAX_PROPS_PER_EVENT);

    let cut = &long[..MAX_VALUE_LENGTH];
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[cut], Value::from(cut));
    assert_eq!(kept["mode"], Value::from("xy"));
}

/// Two keys that clean to the same one would make the collector refuse the whole body.
#[test]
fn never_repeats_a_key() {
    let kept = clean::scalars(Props::new().with("mode", 1).with(" mode ", 2), MAX_PROPS_PER_EVENT);

    assert_eq!(kept.len(), 1);
}

#[test]
fn cuts_text_as_the_collector_counts_it() {
    assert_eq!(clean::text(&"é".repeat(70)).unwrap(), "é".repeat(64));
    // Two UTF-16 units each: the character that would straddle the limit is left out whole.
    assert_eq!(clean::text(&format!("a{}", "😀".repeat(40))).unwrap(), format!("a{}", "😀".repeat(31)));
}

#[test]
fn json_survives_any_text_and_number() {
    let text = "quote \" backslash \\ accent é emoji 😀 separator \u{2028} end";
    let props = Props::new()
        .with("text", text)
        .with("quo\"ted", 1)
        .with("big", 1e300)
        .with("small", 1.5e-9)
        .with("exact", 9_007_199_254_740_991_i64)
        .with("negative", -3);

    let parsed: Json = serde_json::from_str(&wire::encode_scalars(&clean::scalars(props, MAX_PROPS_PER_EVENT))).unwrap();

    assert_eq!(
        parsed,
        json!({
            "text": text, "quo\"ted": 1, "big": 1e300, "small": 1.5e-9, "exact": 9_007_199_254_740_991_i64, "negative": -3
        })
    );
}

#[test]
fn formats_timestamps() {
    let at = |seconds| wire::rfc3339(UNIX_EPOCH + Duration::from_secs(seconds));

    assert_eq!(at(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(at(951_782_399), "2000-02-28T23:59:59.000Z");
    assert_eq!(at(951_782_400), "2000-02-29T00:00:00.000Z");
    assert_eq!(at(951_868_800), "2000-03-01T00:00:00.000Z");
    assert_eq!(at(1_798_761_599), "2026-12-31T23:59:59.000Z");
    assert_eq!(at(4_107_542_400), "2100-03-01T00:00:00.000Z");
}

#[test]
fn sends_the_time_zone_of_the_user() {
    let (client, collector) = start();

    let session = client.session(INSTALL_ID, Device::default());
    session.clone().with_time_zone(120).track("a", Props::new());
    session.track("b", Props::new());
    session.with_time_zone(7200).track("seconds_for_minutes", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    let time_zones: Vec<_> = received[0].events().iter().map(|event| event.get("tz").cloned()).collect();
    assert_eq!(time_zones, [Some(json!(120)), None, None]);
}

// --- Client address ---

#[test]
fn sends_one_request_per_client_address() {
    let (client, collector, _) = start_with(with_token);

    for (address, name) in [("203.0.113.7", "a"), ("2001:db8::1", "b"), ("203.0.113.7", "c")] {
        client.session(INSTALL_ID, Device::default()).with_client_address(address).track(name, Props::new());
    }
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    let addresses: Vec<_> = received.iter().map(|request| request.header(CLIENT_ADDRESS_HEADER)).collect();
    assert_eq!(addresses, [Some("203.0.113.7"), Some("2001:db8::1")]);
}

#[test]
fn normalises_client_addresses() {
    let clean = |address| clean::client_address(address).map(|address| address.to_string());

    assert_eq!(clean(" ::FFFF:198.51.100.4 ").as_deref(), Some("198.51.100.4"));
    assert_eq!(clean("fe80::1%eth0").as_deref(), Some("fe80::1"));
    assert_eq!(clean("not-an-ip"), None);
    assert_eq!(clean("203.0.113.7:443"), None);
    assert_eq!(clean(""), None);
}

#[test]
fn client_address_needs_a_token() {
    let (client, collector) = start();

    client.session(INSTALL_ID, Device::default()).with_client_address("203.0.113.7").track("a", Props::new());
    client.flush(LIMIT).unwrap();

    assert_eq!(collector.received.lock().unwrap()[0].header(CLIENT_ADDRESS_HEADER), None);
}

// --- Failures ---

#[test]
fn retries_then_gives_up() {
    let mut losses = Losses::default();
    let (client, collector, pauses) = start_with(|options| losses = record_losses(options));
    collector.answer([Ok(status(500)), Err("connection refused"), Ok(status(503))]);

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.flush(LIMIT).unwrap();

    assert_eq!(client.stats(), Stats { accepted: 1, dropped: 1, requests: 3, ..Default::default() });
    assert_eq!(*pauses.lock().unwrap(), [Duration::from_millis(250), Duration::from_millis(500)]);
    assert_eq!(
        *losses.lock().unwrap(),
        [
            (None, "retrying 1 event(s), attempt 1: collector answered 500".to_owned(), false),
            (Some("connection refused".to_owned()), "retrying 1 event(s), attempt 2: no answer".to_owned(), false),
            (None, "dropping 1 event(s): collector answered 503 after 3 attempt(s)".to_owned(), true),
        ]
    );
}

#[test]
fn a_retry_succeeds() {
    let (client, collector, _) = start_with(|_| {});
    collector.answer([Ok(status(500))]);

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received[0].body, received[1].body);
    assert_eq!(client.stats(), Stats { accepted: 1, sent: 1, requests: 2, ..Default::default() });
}

#[test]
fn honours_retry_after_up_to_five_seconds() {
    let (client, collector, pauses) = start_with(|options| options.advanced.max_attempts = 5);
    collector.answer([Ok(retry_after("2")), Ok(retry_after("60")), Ok(retry_after("Wed, 21 Oct 2026 07:28:00 GMT")), Ok(status(429))]);

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.flush(LIMIT).unwrap();

    let expected = [2000, 5000, 1000, 2000].map(Duration::from_millis);
    assert_eq!(*pauses.lock().unwrap(), expected);
    assert_eq!(client.stats().sent, 1);
}

#[test]
fn a_refusal_is_not_retried() {
    for (code, reason) in
        [(400, "refused with 400"), (401, "token missing, expired or revoked (401)"), (404, "unknown source \"testsource\" (404)")]
    {
        let mut losses = Losses::default();
        let (client, collector, _) = start_with(|options| losses = record_losses(options));
        collector.answer([Ok(status(code))]);

        client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
        client.flush(LIMIT).unwrap();

        assert_eq!(client.stats(), Stats { accepted: 1, dropped: 1, requests: 1, ..Default::default() });
        assert_eq!(*losses.lock().unwrap(), [(None, format!("dropping 1 event(s): {reason} after 1 attempt(s)"), true)]);
    }
}

#[test]
fn drops_stale_events() {
    let hours = Arc::new(AtomicU64::new(0));
    let clock = hours.clone();
    let start = SystemTime::now();
    let (client, collector, _) = start_with(|options| {
        options.advanced.now = Some(Arc::new(move || start + Duration::from_secs(3600 * clock.load(Relaxed))));
    });

    client.track(INSTALL_ID, Device::default(), "stale", Props::new());
    hours.store(7 * 24, Relaxed);
    client.track(INSTALL_ID, Device::default(), "fresh", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    assert_eq!(received[0].events().len(), 1);
    assert_eq!(received[0].events()[0]["name"], "fresh");
    assert_eq!(client.stats(), Stats { accepted: 2, dropped: 1, sent: 1, requests: 1, ..Default::default() });
}

#[test]
fn a_full_queue_drops_instead_of_blocking() {
    let (client, collector, _) = start_with(|options| {
        options.advanced.batch_size = 1;
        options.advanced.queue_capacity = 3;
    });
    let requests = collector.requests();
    let gate = collector.close_gate();

    client.track(INSTALL_ID, Device::default(), "sending", Props::new());
    requests.recv_timeout(LIMIT).unwrap(); // the thread is now held by the transport
    for _ in 0..5 {
        client.track(INSTALL_ID, Device::default(), "waiting", Props::new());
    }

    assert_eq!(client.stats(), Stats { accepted: 4, dropped: 2, requests: 1, ..Default::default() });
    for _ in 0..4 {
        gate.send(()).unwrap();
    }
    client.flush(LIMIT).unwrap();
    assert_eq!(client.stats().sent, 4);
}

#[test]
fn the_rate_window_drops_until_it_ends() {
    let seconds = Arc::new(AtomicU64::new(1000));
    let clock = seconds.clone();
    let (client, _, _) = start_with(|options| {
        options.advanced.max_events_per_window = Some(2);
        options.advanced.now = Some(Arc::new(move || UNIX_EPOCH + Duration::from_secs(clock.load(Relaxed))));
    });
    let track_three = || {
        for _ in 0..3 {
            client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
        }
    };

    track_three();
    assert_eq!(client.stats(), Stats { accepted: 2, dropped: 1, ..Default::default() });
    seconds.store(1060, Relaxed);
    track_three();
    assert_eq!(client.stats(), Stats { accepted: 4, dropped: 2, ..Default::default() });
}

#[test]
fn concurrent_callers_lose_nothing() {
    let (client, collector, _) = start_with(|options| options.advanced.queue_capacity = 10_000);

    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for i in 0..500 {
                    client.track(INSTALL_ID, Device::new("FR"), "app_open", [("i", i)]);
                }
            });
        }
        scope.spawn(|| client.flush(LIMIT).unwrap());
    });
    client.flush(LIMIT).unwrap();

    let stats = client.stats();
    assert_eq!((stats.accepted, stats.sent, stats.dropped), (4000, 4000, 0));
    let received = collector.received.lock().unwrap();
    assert_eq!(received.iter().map(|request| request.events().len()).sum::<usize>(), 4000);
    assert!(received.iter().all(|request| request.events().len() <= MAX_EVENTS_PER_BATCH));
}

/// The app's callbacks and transport may panic: neither the caller of track nor the background thread may stop for it.
#[test]
fn survives_the_panics_of_the_app() {
    struct Panicking;
    impl Transport for Panicking {
        fn send(&self, _: &Request<'_>) -> Result<Response, BoxError> {
            panic!("transport")
        }
    }
    let (client, _, _) = start_with(|options| {
        options.context = Some(Arc::new(|| panic!("context")));
        options.advanced.transport = Some(Arc::new(Panicking));
        options.advanced.on_error = Some(Arc::new(|_, _, _| panic!("on_error")));
    });

    for _ in 0..2 {
        client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
        client.track("not-a-uuid", Device::default(), "app_open", Props::new());
        client.flush(LIMIT).unwrap();
    }

    assert_eq!(client.stats(), Stats { accepted: 2, rejected: 2, dropped: 2, requests: 6, ..Default::default() });
}

// --- Flush, close and drop ---

#[test]
fn flush_gives_up_at_its_timeout() {
    let (client, collector) = start();
    let gate = collector.close_gate();

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    assert_eq!(client.flush(Duration::from_millis(1)), Err(FlushError::Timeout));
    assert_eq!(client.close(Duration::ZERO), Err(FlushError::Timeout));

    gate.send(()).unwrap();
    client.close(Duration::MAX).unwrap();
    assert_eq!(client.stats().sent, 1);
}

#[test]
fn close_sends_what_is_pending() {
    let (client, collector) = start();

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.close(LIMIT).unwrap();

    assert_eq!(collector.count(), 1);
    assert_eq!(client.flush(LIMIT), Err(FlushError::Closed));
    assert_eq!(client.close(LIMIT), Ok(()));

    client.track(INSTALL_ID, Device::default(), "late", Props::new());
    assert_eq!(client.stats(), Stats { accepted: 1, sent: 1, dropped: 1, requests: 1, ..Default::default() });
}

/// With the real wait: an hour of Retry-After, cut to 5 s, is not spent when the client closes.
#[test]
fn close_interrupts_a_retry_for_one_last_attempt() {
    for (last, sent) in [(204, 1), (500, 0)] {
        let collector = Arc::new(Collector::default());
        let requests = collector.requests();
        collector.answer([Ok(retry_after("3600")), Ok(status(last))]);
        let client = Client::new(options(&collector)).unwrap();

        client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
        assert_eq!(client.flush(Duration::ZERO), Err(FlushError::Timeout));
        requests.recv_timeout(LIMIT).unwrap();
        client.close(Duration::from_secs(4)).unwrap();

        assert_eq!(client.stats(), Stats { accepted: 1, sent, dropped: 1 - sent, requests: 2, ..Default::default() });
    }
}

#[test]
fn dropping_the_last_handle_sends_what_is_pending_without_waiting() {
    let (client, collector) = start();
    let requests = collector.requests();
    let gate = collector.close_gate();

    let session = client.session(INSTALL_ID, Device::default());
    drop(client);
    session.track("app_open", Props::new());
    drop(session);

    requests.recv_timeout(LIMIT).unwrap();
    gate.send(()).unwrap();
}

#[test]
fn a_debug_build_measures_nothing() {
    let (client, collector, _) = start_with(|options| options.is_debug_build = true);

    client.track(INSTALL_ID, Device::default(), "app_open", Props::new());
    client.close(LIMIT).unwrap();

    assert_eq!(collector.count(), 0);
    assert_eq!(client.stats(), Stats::default());
}

// --- Options ---

#[test]
fn new_validates_the_options() {
    for url in [
        "",
        "myapp",
        "ftp://analytics.example.com/myapp",
        "https://analytics.example.com",
        "https:///myapp",
        "https://analytics.example.com/myapp?a=b",
    ] {
        assert!(matches!(Client::new(Options::new(url)), Err(NewClientError::InvalidIngestionUrl)), "{url}");
    }
    for url in ["https://analytics.example.com/myapp", " http://localhost:8080/base/myapp/ "] {
        assert!(Client::new(Options::new(url)).is_ok(), "{url}");
    }

    let options = Options { token: Some("two words".to_owned()), ..Options::new("https://analytics.example.com/myapp") };
    let error = Client::new(options).unwrap_err();
    assert!(!format!("{error} {error:?}").contains("words"));
}

#[test]
fn debug_shows_no_secret() {
    let (client, _, _) = start_with(with_token);
    let mut options = Options::new("https://analytics.example.com/myapp");
    with_token(&mut options);
    let session = client.session(INSTALL_ID, Device::new("FR")).with_client_address("203.0.113.7");
    let headers = [("Authorization", "Bearer server-token".to_owned()), (CLIENT_ADDRESS_HEADER, "203.0.113.7".to_owned())];
    let request = Request { url: "", headers: &headers, body: INSTALL_ID.as_bytes() };

    let shown = format!("{client:?} {options:?} {session:?} {request:?}");

    for secret in ["server-token", INSTALL_ID, "203.0.113.7"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}

#[test]
fn client_and_session_cross_threads() {
    fn check<T: Send + Sync + Clone + 'static>() {}
    check::<Client>();
    check::<Session>();
}

/// Returns its tokens in order, then none.
#[derive(Default)]
struct Tokens {
    values: Mutex<VecDeque<&'static str>>,
    invalidated: Mutex<Vec<String>>,
}

impl TokenProvider for Tokens {
    fn token(&self) -> Option<String> {
        self.values.lock().unwrap().pop_front().map(str::to_owned)
    }
    fn invalidate(&self, token: &str) {
        self.invalidated.lock().unwrap().push(token.to_owned());
    }
}

fn with_tokens(collector: &Arc<Collector>, values: &[&'static str]) -> (Arc<Tokens>, Options) {
    let tokens = Arc::new(Tokens { values: Mutex::new(values.iter().copied().collect()), ..Default::default() });
    (tokens.clone(), Options { token_provider: Some(tokens), ..options(collector) })
}

#[test]
fn a_401_is_retried_once_with_another_token() {
    let collector = Arc::new(Collector::default());
    collector.answer([Ok(status(401))]);
    let (tokens, options) = with_tokens(&collector, &["a", "b"]);
    let client = Client::new(options).unwrap();
    client.server_session().with_client_address("203.0.113.7").track("season_closed", Props::new());
    client.flush(LIMIT).unwrap();

    let received = collector.received.lock().unwrap();
    let sent: Vec<_> = received.iter().map(|r| (r.header("Authorization"), r.header(CLIENT_ADDRESS_HEADER))).collect();
    assert_eq!(sent, [(Some("Bearer a"), Some("203.0.113.7")), (Some("Bearer b"), Some("203.0.113.7"))]);
    assert_eq!(*tokens.invalidated.lock().unwrap(), ["a"]);
    assert_eq!(client.stats(), Stats { accepted: 1, sent: 1, requests: 2, ..Default::default() });
}

#[test]
fn events_are_kept_after_a_second_401() {
    let collector = Arc::new(Collector::default());
    collector.answer([Ok(status(401)), Ok(status(401))]);
    let client = Client::new(with_tokens(&collector, &["a", "b", "c"]).1).unwrap();
    client.track(INSTALL_ID, Device::default(), "x", Props::new());
    client.flush(LIMIT).unwrap();
    assert_eq!(client.stats(), Stats { accepted: 1, requests: 2, ..Default::default() });

    client.track(INSTALL_ID, Device::default(), "y", Props::new());
    client.flush(LIMIT).unwrap();
    assert_eq!(collector.received.lock().unwrap()[2].events().len(), 2);
    assert_eq!(client.stats(), Stats { accepted: 2, sent: 2, requests: 3, ..Default::default() });
}

#[test]
fn events_without_a_token_are_kept_within_the_capacity() {
    let collector = Arc::new(Collector::default());
    let (tokens, mut options) = with_tokens(&collector, &[]);
    options.advanced.batch_size = 2;
    options.advanced.queue_capacity = 5;
    let client = Client::new(options).unwrap();
    for _ in 0..3 {
        client.track(INSTALL_ID, Device::default(), "x", Props::new());
    }
    client.flush(LIMIT).unwrap();
    for _ in 0..4 {
        client.track(INSTALL_ID, Device::default(), "x", Props::new());
    }
    client.flush(LIMIT).unwrap();
    assert_eq!(client.stats(), Stats { accepted: 5, dropped: 2, ..Default::default() });

    tokens.values.lock().unwrap().extend(["a", "a", "a"]);
    client.flush(LIMIT).unwrap();
    assert_eq!(client.stats(), Stats { accepted: 5, dropped: 2, sent: 5, requests: 3, ..Default::default() });
    assert!(collector.received.lock().unwrap().iter().all(|request| request.events().len() <= 2));
}

#[test]
fn closing_without_a_token_counts_the_loss() {
    let collector = Arc::new(Collector::default());
    let client = Client::new(with_tokens(&collector, &[]).1).unwrap();
    client.track(INSTALL_ID, Device::default(), "x", Props::new());
    client.flush(LIMIT).unwrap();
    client.close(LIMIT).unwrap();
    assert_eq!(client.stats(), Stats { accepted: 1, dropped: 1, ..Default::default() });
}
