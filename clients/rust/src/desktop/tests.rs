use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, io, process, thread};

use serde_json::{Value as Json, json};

use super::consent::split;
use super::device::{Locale, posix_locale, utc_offset};
use super::*;
use crate::tests::{Collector, INSTALL_ID, LIMIT, record_losses, recorded_pauses, status, top_level_keys};
use crate::{AdvancedOptions, Stats};

const DAY: u64 = 24 * 60 * 60;
/// 2026-09-09T10:00:00Z
const START: u64 = 1_788_948_000;

/// One machine: a data directory, a clock and a collector, on which the app starts as often as a test needs.
struct Machine {
    directory: PathBuf,
    seconds: Arc<AtomicU64>,
    collector: Arc<Collector>,
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

impl Machine {
    fn new() -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let name = format!("vapolia-analytics-{}-{}", process::id(), COUNT.fetch_add(1, Relaxed));
        Self { directory: env::temp_dir().join(name), seconds: Arc::new(AtomicU64::new(START)), collector: Arc::new(Collector::default()) }
    }

    fn start_with(&self, region: &str, configure: impl FnOnce(&mut Options)) -> DesktopAnalytics {
        let seconds = self.seconds.clone();
        let mut options = Options {
            app: AppOptions {
                data_directory: Some(self.directory.clone()),
                time_zone: Some(Arc::new(|_| Some(120))),
                ..AppOptions::new("com.example.myapp")
            },
            advanced: AdvancedOptions {
                transport: Some(self.collector.clone()),
                flush_interval: Duration::from_secs(3600), // the tests flush explicitly
                now: Some(Arc::new(move || UNIX_EPOCH + Duration::from_secs(seconds.load(Relaxed)))),
                ..Default::default()
            },
            ..Options::new("https://analytics.example.com/testsource")
        };
        configure(&mut options);
        let locale = Locale { language: Some("fr".to_owned()), region: Some(region.to_owned()) };
        DesktopAnalytics::start_with(options, recorded_pauses().1, locale).unwrap()
    }

    /// In France, where the measurement needs no consent.
    fn start(&self) -> DesktopAnalytics {
        self.start_with("FR", |_| {})
    }

    /// In Germany, where it does.
    fn start_asking(&self) -> DesktopAnalytics {
        self.start_with("DE", |_| {})
    }

    fn advance(&self, seconds: u64) {
        self.seconds.fetch_add(seconds, Relaxed);
    }

    fn go_offline(&self) {
        self.collector.answer((0..3).map(|_| Err("no network")));
    }

    fn files(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.directory) else { return Vec::new() };
        let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn spool_path(&self) -> PathBuf {
        self.directory.join("vapolia-analytics-spool.json")
    }

    fn spooled(&self) -> Vec<String> {
        let Ok(text) = fs::read_to_string(self.spool_path()) else { return Vec::new() };
        let file: Json = serde_json::from_str(&text).unwrap();
        file["items"].as_array().unwrap().iter().map(|item| item["name"].as_str().unwrap().to_owned()).collect()
    }

    /// The names of the events of each request.
    fn sent(&self) -> Vec<Vec<String>> {
        let received = self.collector.received.lock().unwrap();
        received.iter().map(|request| request.events().iter().map(|event| event["name"].as_str().unwrap().to_owned()).collect()).collect()
    }
}

fn track(analytics: &DesktopAnalytics, name: &str) {
    analytics.track(name, Props::new());
}

// --- Identity ---

#[test]
fn starting_writes_nothing_and_the_first_event_creates_the_id() {
    let machine = Machine::new();
    let analytics = machine.start();
    analytics.flush(LIMIT).unwrap();

    assert!(analytics.is_first_run());
    assert_eq!(analytics.first_seen(), None);
    assert!(machine.files().is_empty());

    track(&analytics, "app_open");
    analytics.flush(LIMIT).unwrap();

    assert!(machine.files().contains(&"vapolia-analytics-identity.json".to_owned()));
    let id = analytics.install_id().unwrap();
    assert_eq!((id.len(), &id[14..15]), (36, "4"));
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
    let received = machine.collector.received.lock().unwrap();
    assert_eq!(received[0].body["installId"], id);
    assert_eq!(received[0].body["country"], "FR");
}

/// Pins the contract's closed list on the desktop too.
#[test]
fn body_carries_the_contracts_fields_and_nothing_else() {
    let machine = Machine::new();
    let analytics = machine.start_with("FR", |options| {
        options.context = Some(Arc::new(|| Props::from([("plan", "free")])));
        options.token = Some("build-token".to_owned());
    });

    analytics.track("app_open", [("mode", "solo")]);
    analytics.flush(LIMIT).unwrap();

    let received = machine.collector.received.lock().unwrap();
    assert_eq!(top_level_keys(&received[0].body), ["context", "country", "events", "installId"]);
    assert_eq!(
        received[0].events()[0],
        json!({ "name": "app_open", "ts": "2026-09-09T10:00:00.000Z", "tz": 120, "props": { "mode": "solo" } })
    );
    assert_eq!(received[0].header("Authorization"), Some("Bearer build-token"));
}

#[test]
fn the_id_survives_a_restart_and_is_not_shared_by_two_machines() {
    let machine = Machine::new();
    let id = machine.start().install_id();

    assert_eq!(machine.start().install_id(), id);
    assert_ne!(Machine::new().start().install_id(), id);
}

#[test]
fn the_id_is_renewed_after_390_days_and_the_first_seen_date_is_not() {
    let machine = Machine::new();
    let analytics = machine.start();
    let id = analytics.install_id();
    let first_seen = analytics.first_seen();
    assert_eq!(first_seen, Some(UNIX_EPOCH + Duration::from_secs(START)));

    machine.advance(390 * DAY - 1);
    assert_eq!(analytics.install_id(), id);

    machine.advance(1);
    assert_ne!(analytics.install_id(), id);
    assert_eq!(analytics.first_seen(), first_seen);
    assert!(!analytics.is_first_run());
}

#[test]
fn the_life_of_the_id_can_only_be_shortened() {
    let machine = Machine::new();
    let analytics = machine.start_with("FR", |options| options.advanced.install_id_lifetime = Duration::MAX);
    let id = analytics.install_id();

    machine.advance(390 * DAY);

    assert_ne!(analytics.install_id(), id);
}

#[test]
fn a_clock_set_back_renews_the_id() {
    let machine = Machine::new();
    let analytics = machine.start();
    let id = analytics.install_id();

    machine.seconds.store(START - DAY, Relaxed);
    assert_eq!(analytics.install_id(), id);
    machine.seconds.store(START - DAY - 1, Relaxed);
    assert_ne!(analytics.install_id(), id);
}

#[test]
fn the_first_run_ends_with_the_first_event_and_for_good() {
    let machine = Machine::new();
    let analytics = machine.start();
    assert!(analytics.is_first_run());

    track(&analytics, "first_open");
    assert!(!analytics.is_first_run());

    analytics.set_opted_out(true);
    analytics.set_opted_out(false);
    assert!(!analytics.is_first_run());
    assert!(!machine.start().is_first_run());
}

#[test]
fn a_seed_is_adopted_once_and_before_any_id() {
    let seed = |id: &str| InstallSeed {
        install_id: id.to_owned(),
        issued_at: UNIX_EPOCH + Duration::from_secs(START - DAY),
        first_seen: UNIX_EPOCH + Duration::from_secs(START - 500 * DAY),
    };
    let machine = Machine::new();
    let analytics = machine.start();

    assert!(!analytics.seed(&seed("not-a-uuid")));
    assert!(!analytics.seed(&seed("00000000-0000-0000-0000-000000000000")));
    assert!(analytics.seed(&seed(INSTALL_ID)));
    assert!(!analytics.seed(&seed("33333333-0000-0000-0000-000033333333")));

    assert_eq!(analytics.install_id().as_deref(), Some(INSTALL_ID));
    assert_eq!(analytics.first_seen(), Some(seed("").first_seen));
    assert!(!analytics.is_first_run());
}

#[test]
fn the_seed_option_waits_for_an_acceptance() {
    let calls = Arc::new(AtomicU64::new(0));
    let counter = calls.clone();
    let machine = Machine::new();
    let analytics = machine.start_with("DE", |options| {
        options.seed_install_id = Some(Arc::new(move || {
            counter.fetch_add(1, Relaxed);
            let now = UNIX_EPOCH + Duration::from_secs(START);
            Some(InstallSeed { install_id: INSTALL_ID.to_owned(), issued_at: now, first_seen: now })
        }));
    });

    track(&analytics, "app_open");
    assert_eq!(calls.load(Relaxed), 0);
    analytics.set_opted_out(false);
    analytics.flush(LIMIT).unwrap();

    assert_eq!(calls.load(Relaxed), 1);
    assert_eq!(machine.collector.received.lock().unwrap()[0].body["installId"], INSTALL_ID);
}

/// An app rewritten from .NET keeps its installations and its refusals.
#[test]
fn reads_the_file_of_the_dotnet_client() {
    let write = |machine: &Machine, content: Json| {
        fs::create_dir_all(&machine.directory).unwrap();
        fs::write(machine.directory.join("vapolia-analytics-identity.json"), content.to_string()).unwrap();
    };

    let machine = Machine::new();
    write(
        &machine,
        json!({
            "vapolia.analytics.installId": INSTALL_ID,
            "vapolia.analytics.installIdIssuedAt": ((START - DAY) * 1000).to_string(),
            "vapolia.analytics.firstSeen": ((START - 9 * DAY) * 1000).to_string(),
            "vapolia.analytics.firstRunDone": "true"
        }),
    );
    let analytics = machine.start();
    assert_eq!(analytics.install_id().as_deref(), Some(INSTALL_ID));
    assert_eq!(install_age_bucket(analytics.first_seen().unwrap(), UNIX_EPOCH + Duration::from_secs(START)), "8-30");

    let machine = Machine::new();
    write(&machine, json!({ "vapolia.analytics.optedOut": "true" }));
    let analytics = machine.start();
    assert_eq!(analytics.consent_answer(), Some(false));
    machine.advance(390 * DAY - 1);
    assert_eq!(analytics.consent_answer(), Some(false));
}

#[test]
fn install_age_buckets() {
    let at = |days: f64| UNIX_EPOCH + Duration::from_secs_f64(days * DAY as f64);
    let expected = [
        (0.0, "0"),
        (0.9, "0"),
        (1.0, "1-7"),
        (7.9, "1-7"),
        (8.0, "8-30"),
        (30.9, "8-30"),
        (31.0, "31-90"),
        (90.9, "31-90"),
        (91.0, "90+"),
    ];
    for (days, bucket) in expected {
        assert_eq!(install_age_bucket(at(0.0), at(days)), bucket, "{days}");
    }
}

// --- Consent and refusal ---

#[test]
fn an_unanswered_question_writes_and_sends_nothing() {
    let machine = Machine::new();
    let analytics = machine.start_asking();

    assert!(analytics.requires_prior_consent());
    assert!(analytics.is_opted_out());
    assert_eq!(analytics.consent_answer(), None);
    track(&analytics, "first_open");
    assert_eq!(analytics.install_id(), None);
    assert_eq!(analytics.first_seen(), None);
    assert!(analytics.is_first_run());
    analytics.background();
    analytics.stop(LIMIT).unwrap();

    assert_eq!(machine.collector.count(), 0);
    assert!(!machine.directory.exists());
}

#[test]
fn an_acceptance_sends_what_was_tracked_meanwhile_without_a_restart() {
    let machine = Machine::new();
    let analytics = machine.start_asking();

    track(&analytics, "first_open");
    machine.advance(60);
    track(&analytics, "app_open");
    machine.advance(60);
    analytics.set_opted_out(false);
    track(&analytics, "next");
    analytics.flush(LIMIT).unwrap();

    assert_eq!(analytics.consent_answer(), Some(true));
    assert_eq!(machine.sent(), [["first_open", "app_open", "next"]]);
    let received = machine.collector.received.lock().unwrap();
    assert_eq!(received[0].events()[0]["ts"], "2026-09-09T10:00:00.000Z");
    assert_eq!(received[0].events()[1]["ts"], "2026-09-09T10:01:00.000Z");
    assert!(!machine.start_asking().is_opted_out(), "the acceptance survives a restart");
}

#[test]
fn a_refusal_drops_what_was_tracked_meanwhile() {
    let machine = Machine::new();
    let analytics = machine.start_asking();

    track(&analytics, "app_open");
    analytics.set_opted_out(true);
    assert_eq!(analytics.consent_answer(), Some(false));
    track(&analytics, "refused");
    analytics.set_opted_out(false);
    analytics.flush(LIMIT).unwrap();

    assert_eq!(machine.collector.count(), 0);
    assert_eq!(analytics.stats(), Stats { rejected: 1, ..Default::default() });
}

#[test]
fn an_unanswered_question_holds_100_events() {
    let machine = Machine::new();
    let analytics = machine.start_with("DE", |options| options.advanced.max_events_per_window = Some(0));

    for _ in 0..150 {
        track(&analytics, "app_open");
    }
    analytics.set_opted_out(false);
    analytics.flush(LIMIT).unwrap();

    assert_eq!(analytics.stats().sent, 100);
}

#[test]
fn a_refusal_forgets_the_id_the_queue_and_the_spool() {
    let machine = Machine::new();
    let analytics = machine.start();
    let id = analytics.install_id();
    machine.go_offline();
    track(&analytics, "spooled");
    analytics.flush(LIMIT).unwrap();
    assert_eq!(machine.spooled(), ["spooled"]);
    track(&analytics, "queued");

    analytics.set_opted_out(true);
    analytics.flush(LIMIT).unwrap();

    assert!(analytics.is_opted_out());
    assert_eq!(analytics.install_id(), None);
    assert_eq!(analytics.first_seen(), None);
    assert!(!machine.spool_path().exists());
    let identity = fs::read_to_string(machine.directory.join("vapolia-analytics-identity.json")).unwrap();
    assert!(!identity.contains("installId"), "{identity}");
    assert_eq!(machine.collector.count(), 3, "the attempts made before the refusal");
    assert_eq!(analytics.stats().dropped, 2);

    analytics.set_opted_out(false);
    assert_ne!(analytics.install_id(), id);
}

/// The refusal comes during the wait before a retry.
#[test]
fn a_refusal_stops_the_retries() {
    let machine = Machine::new();
    machine.go_offline();
    let requests = machine.collector.requests();
    let options = Options {
        app: AppOptions { data_directory: Some(machine.directory.clone()), ..Default::default() },
        requires_prior_consent: Some(false),
        advanced: AdvancedOptions { transport: Some(machine.collector.clone()), max_attempts: 1000, ..Default::default() },
        ..Options::new("https://analytics.example.com/testsource")
    };
    let analytics = DesktopAnalytics::start(options).unwrap();

    machine.collector.answer((0..100).map(|_| Ok(status(500))));
    track(&analytics, "app_open");
    analytics.background();
    requests.recv_timeout(LIMIT).unwrap();
    analytics.set_opted_out(true);
    analytics.flush(LIMIT).unwrap();

    assert!(machine.collector.count() < 5);
    assert_eq!(analytics.stats().dropped, 1);
}

#[test]
fn starting_opted_out_clears_the_spool() {
    let machine = Machine::new();
    let first = machine.start();
    machine.go_offline();
    track(&first, "app_open");
    first.stop(LIMIT).unwrap();
    assert_eq!(machine.spooled(), ["app_open"]);
    let spool = fs::read(machine.spool_path()).unwrap();

    // Not answered, under a regime that asks first.
    machine.start_asking().stop(LIMIT).unwrap();
    assert!(!machine.spool_path().exists());

    let analytics = machine.start();
    analytics.set_opted_out(true);
    analytics.stop(LIMIT).unwrap();
    fs::write(machine.spool_path(), spool).unwrap();
    machine.start().stop(LIMIT).unwrap();
    assert!(!machine.spool_path().exists());
    assert_eq!(machine.collector.count(), 3, "the attempts of the first client");
}

#[test]
fn a_refusal_is_refreshed_by_the_use_of_the_app_and_lapses_without() {
    let machine = Machine::new();
    let analytics = machine.start_asking();
    analytics.set_opted_out(true);

    machine.advance(300 * DAY);
    assert_eq!(analytics.consent_answer(), Some(false));
    machine.advance(300 * DAY);
    assert_eq!(analytics.consent_answer(), Some(false), "the previous read refreshed it");

    machine.advance(390 * DAY);
    assert_eq!(analytics.consent_answer(), None);
    assert!(analytics.is_opted_out(), "the regime asks first again");
}

#[test]
fn the_answer_given_in_another_process_applies_here() {
    let machine = Machine::new();
    let first = machine.start_asking();
    let second = machine.start_asking();

    track(&first, "held");
    second.set_opted_out(false);
    track(&first, "tracked");
    first.flush(LIMIT).unwrap();
    assert_eq!(machine.sent(), [["held", "tracked"]]);
    assert_eq!(first.install_id(), second.install_id());

    track(&first, "queued");
    second.set_opted_out(true);
    first.flush(LIMIT).unwrap();
    assert_eq!(machine.collector.count(), 1);
}

#[test]
fn the_option_wins_over_the_region() {
    let machine = Machine::new();

    assert!(!machine.start_with("DE", |options| options.requires_prior_consent = Some(false)).is_opted_out());
    assert!(machine.start_with("FR", |options| options.requires_prior_consent = Some(true)).is_opted_out());
}

/// The list and the rules of OBLIGATIONS.md.
#[test]
fn the_regime_follows_the_locale() {
    for locale in ["de-DE", "fr-BE", "fr_LU", "en-ie", "fr-CA", "und-PL", "zh-Hant-SE", "nb_NO.UTF-8"] {
        assert!(locale_requires_prior_consent(Some(locale)), "{locale}");
    }
    for locale in ["fr-FR", "it-IT", "es-ES", "nl-NL", "en-GB", "en-CA", "en-US", "pt-BR", "de-CH", "ja-JP", "und-CA"] {
        assert!(!locale_requires_prior_consent(Some(locale)), "{locale}");
    }
    for unknown in [None, Some(""), Some("fr"), Some("es-419"), Some("C.UTF-8"), Some("POSIX")] {
        assert!(locale_requires_prior_consent(unknown), "{unknown:?}");
    }
}

// --- Region ---

#[test]
fn an_excluded_country_creates_no_id() {
    let machine = Machine::new();
    let analytics = machine.start_with("KR", |options| options.excluded_countries = vec!["KR".to_owned()]);

    track(&analytics, "app_open");
    analytics.flush(LIMIT).unwrap();
    assert_eq!(analytics.stats().rejected, 1);
    assert_eq!(analytics.install_id(), None);
    assert!(machine.files().is_empty());

    assert_eq!(analytics.country().as_deref(), Some("KR"));
    analytics.set_country(Some("jp".to_owned()));
    track(&analytics, "app_open");
    analytics.set_country(None);
    track(&analytics, "app_open");
    analytics.flush(LIMIT).unwrap();

    let received = machine.collector.received.lock().unwrap();
    let countries: Vec<_> = received.iter().map(|request| request.body.get("country").cloned()).collect();
    assert_eq!(countries, [None, Some(json!("JP"))]);
}

#[test]
fn reads_the_region_of_a_posix_locale() {
    let locale = |variables: &'static [(&str, &str)]| {
        let find = |name: &str| variables.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned());
        posix_locale(find).tag()
    };

    assert_eq!(locale(&[("LANG", "fr_FR.UTF-8")]).as_deref(), Some("fr-FR"));
    // A system in English whose region setting is Belgium.
    assert_eq!(locale(&[("LANG", "en_US.UTF-8"), ("LC_MONETARY", "fr_BE.UTF-8@euro")]).as_deref(), Some("en-BE"));
    assert_eq!(locale(&[("LC_ALL", "de_AT"), ("LC_MONETARY", "fr_BE"), ("LANG", "en_US")]).as_deref(), Some("de-AT"));
    assert_eq!(locale(&[("LC_ALL", ""), ("LANG", "sv_SE")]).as_deref(), Some("sv-SE"));
    assert_eq!(locale(&[("LANG", "C.UTF-8")]), None);
    assert_eq!(locale(&[]), None);
}

#[test]
fn reads_the_system_without_failing() {
    let locale = super::device::locale();
    assert!(locale.region.is_none_or(|region| region.len() == 2));
    assert!(locale.language.is_none_or(|language| split(&language).0.is_some()));

    let offset = utc_offset(SystemTime::now()).unwrap();
    assert!((-12 * 60..=14 * 60).contains(&offset));
    assert!(super::device::data_directory().is_none_or(|directory| directory.is_absolute()));
}

// --- Spool ---

#[test]
fn events_tracked_offline_leave_at_the_next_start() {
    let machine = Machine::new();
    let first = machine.start_with("FR", |options| options.context = Some(Arc::new(|| Props::from([("plan", "premium")]))));
    machine.go_offline();
    first.track("game_end", Props::new().with("result", "win").with("moves", 34).with("ratio", 0.5).with("ok", true));
    first.flush(LIMIT).unwrap();
    let id = first.install_id().unwrap();
    assert_eq!(first.stats(), Stats { accepted: 1, requests: 3, ..Default::default() }, "kept, not dropped");
    machine.go_offline();
    first.stop(LIMIT).unwrap();

    machine.advance(60);
    let second = machine.start();
    second.flush(LIMIT).unwrap();

    let received = machine.collector.received.lock().unwrap();
    assert_eq!(
        received.last().unwrap().body,
        json!({
            "installId": id,
            "country": "FR",
            "context": { "plan": "premium" },
            "events": [{
                "name": "game_end",
                "ts": "2026-09-09T10:00:00.000Z",
                "tz": 120,
                "props": { "moves": 34, "ok": true, "ratio": 0.5, "result": "win" }
            }]
        })
    );
    assert!(!machine.spool_path().exists());
}

#[test]
fn an_event_reaches_the_disk_without_a_flush() {
    let machine = Machine::new();
    let analytics = machine.start();

    track(&analytics, "app_open");

    let deadline = std::time::Instant::now() + LIMIT;
    while machine.spooled().is_empty() {
        assert!(std::time::Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(machine.collector.count(), 0);
}

/// If the process dies during the request, the batch is lost rather than counted twice.
#[test]
fn a_batch_in_flight_is_not_on_disk() {
    let machine = Machine::new();
    let analytics = machine.start_with("FR", |options| options.advanced.batch_size = 2);
    // Once for the full batch, once for the flush.
    machine.go_offline();
    machine.go_offline();
    for name in ["a", "b", "c"] {
        track(&analytics, name);
    }
    analytics.flush(LIMIT).unwrap();
    assert_eq!(machine.spooled(), ["a", "b", "c"]);

    let requests = machine.collector.requests();
    let gate = machine.collector.close_gate();
    analytics.background();
    requests.recv_timeout(LIMIT).unwrap();
    assert_eq!(machine.spooled(), ["c"]);

    gate.send(()).unwrap();
    gate.send(()).unwrap();
    analytics.flush(LIMIT).unwrap();
    assert_eq!(analytics.stats().sent, 3);
    assert!(!machine.spool_path().exists());
}

#[test]
fn an_offline_client_waits_for_the_next_flush() {
    let machine = Machine::new();
    let analytics = machine.start_with("FR", |options| options.advanced.batch_size = 1);
    machine.go_offline();

    for name in ["a", "b", "c"] {
        track(&analytics, name);
    }
    analytics.flush(LIMIT).unwrap();

    // One failed series of three attempts, then one request per event, in order.
    let sent: Vec<_> = machine.sent().into_iter().skip(3).collect();
    assert_eq!(sent, [["a"], ["b"], ["c"]]);
}

#[test]
fn the_spool_keeps_the_oldest_events_up_to_its_capacity() {
    let machine = Machine::new();
    let analytics = machine.start_with("FR", |options| options.advanced.spool_capacity = 2);
    machine.go_offline();
    for name in ["first", "second", "third"] {
        machine.advance(1);
        track(&analytics, name);
    }
    analytics.stop(LIMIT).unwrap();

    assert_eq!(machine.spooled(), ["first", "second"]);
    assert_eq!(analytics.stats().dropped, 1);
}

#[test]
fn a_zero_capacity_disables_the_spool() {
    let machine = Machine::new();
    let analytics = machine.start_with("FR", |options| options.advanced.spool_capacity = 0);
    machine.go_offline();
    track(&analytics, "app_open");
    analytics.stop(LIMIT).unwrap();

    assert!(machine.files().iter().all(|name| !name.contains("spool")), "{:?}", machine.files());
    assert_eq!(analytics.stats().dropped, 1);
}

#[test]
fn an_unusable_spool_is_ignored() {
    let machine = Machine::new();
    let first = machine.start();
    machine.go_offline();
    track(&first, "app_open");
    first.stop(LIMIT).unwrap();
    let text = fs::read_to_string(machine.spool_path()).unwrap();
    let requests = machine.collector.count();

    for content in [&text[..text.len() / 2], "", "[]", r#"{"version":2,"items":[]}"#, r#"{"version":1,"items":[{"name":"a"},3]}"#] {
        fs::write(machine.spool_path(), content).unwrap();
        let analytics = machine.start();
        analytics.stop(LIMIT).unwrap();
        assert_eq!(analytics.stats(), Stats::default(), "{content}");
        assert!(!machine.spool_path().exists());
    }
    assert_eq!(machine.collector.count(), requests);
}

#[test]
fn a_full_client_drops_the_newest_events() {
    let machine = Machine::new();
    let analytics = machine.start_with("FR", |options| options.advanced.queue_capacity = 2);
    machine.go_offline();
    track(&analytics, "a");
    analytics.flush(LIMIT).unwrap();

    track(&analytics, "b");
    track(&analytics, "c");
    analytics.flush(LIMIT).unwrap();

    assert_eq!(machine.sent().last().unwrap(), &["a", "b"]);
    assert_eq!(analytics.stats().dropped, 1);
    track(&analytics, "d");
    assert_eq!(analytics.stats().dropped, 1, "there is room again");
}

#[test]
fn a_refused_batch_is_dropped() {
    let machine = Machine::new();
    let analytics = machine.start();
    machine.collector.answer([Ok(status(401))]);
    track(&analytics, "app_open");
    analytics.stop(LIMIT).unwrap();

    assert_eq!(analytics.stats().dropped, 1);
    assert!(!machine.spool_path().exists());
}

#[test]
fn two_running_clients_do_not_share_a_spool() {
    let machine = Machine::new();
    let first = machine.start();
    let second = machine.start();
    for _ in 0..3 {
        machine.go_offline();
    }
    track(&first, "from_first");
    first.flush(LIMIT).unwrap();
    track(&second, "from_second");
    second.flush(LIMIT).unwrap();
    assert!(machine.files().contains(&"vapolia-analytics-spool.json.1".to_owned()));
    second.stop(LIMIT).unwrap();

    // The first still runs: only what the second left is taken over.
    machine.start().flush(LIMIT).unwrap();
    first.stop(LIMIT).unwrap();

    let sent: Vec<_> = machine.sent().into_iter().skip(9).collect();
    assert_eq!(sent, [["from_second"], ["from_first"]]);
}

// --- The rest ---

#[test]
fn an_app_sends_30_events_per_window() {
    let machine = Machine::new();
    let analytics = machine.start();

    for _ in 0..40 {
        track(&analytics, "app_open");
    }
    assert_eq!(analytics.stats(), Stats { accepted: 30, dropped: 10, ..Default::default() });
    machine.advance(60);
    track(&analytics, "app_open");
    assert_eq!(analytics.stats().accepted, 31);
}

/// Never writes, and may refuse to read.
#[derive(Default)]
struct BrokenStorage {
    cannot_read: bool,
}

impl Storage for BrokenStorage {
    fn read(&self) -> io::Result<Option<String>> {
        if self.cannot_read { Err(io::ErrorKind::PermissionDenied.into()) } else { Ok(None) }
    }

    fn write(&self, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::StorageFull.into())
    }
}

#[test]
fn a_storage_that_cannot_write_keeps_the_state_in_memory() {
    let machine = Machine::new();
    let mut losses = Default::default();
    let analytics = machine.start_with("DE", |options| {
        options.app.storage = Some(Arc::new(BrokenStorage::default()));
        losses = record_losses(options);
    });

    analytics.set_opted_out(false);
    assert_eq!(losses.lock().unwrap().len(), 1, "the app is told");
    assert!(analytics.install_id().is_some());
    assert_eq!(analytics.install_id(), analytics.install_id());
    analytics.set_opted_out(true);
    assert!(analytics.is_opted_out());
}

#[test]
fn a_storage_that_cannot_be_read_may_hold_a_refusal() {
    let machine = Machine::new();
    let storage = BrokenStorage { cannot_read: true };
    let analytics = machine.start_with("FR", |options| options.app.storage = Some(Arc::new(storage)));

    assert!(analytics.is_opted_out());
    assert_eq!(analytics.consent_answer(), None, "the app asks again");
    analytics.set_opted_out(false);
    assert!(!analytics.is_opted_out());
}

#[test]
fn a_debug_build_measures_nothing() {
    let machine = Machine::new();
    let analytics = machine.start_with("DE", |options| options.is_debug_build = true);

    track(&analytics, "app_open");
    analytics.set_opted_out(false);
    analytics.background();
    analytics.stop(LIMIT).unwrap();

    assert!(analytics.is_opted_out());
    assert_eq!(analytics.consent_answer(), Some(false));
    assert!(!analytics.requires_prior_consent() && !analytics.is_first_run());
    assert_eq!(machine.collector.count(), 0);
    assert!(!machine.directory.exists());
}

#[test]
fn the_app_id_must_name_a_directory() {
    for app_id in ["", ".", "..", "a/b", r"a\b", ".hidden", "trailing.", "C:"] {
        let options = Options { app: AppOptions::new(app_id), ..Options::new("https://analytics.example.com/testsource") };
        assert!(matches!(DesktopAnalytics::start(options), Err(NewClientError::InvalidAppId)), "{app_id}");
    }
}
