use std::any::Any;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{process, thread};

use super::SeedFn;
use crate::clean;
use crate::options::NowFn;

/// Where the install id and the person's answer are kept: one small text, read before each event.
///
/// An error of [`read`](Self::read) means that a refusal may be stored and cannot be read: nothing is measured until the person answers.
pub trait Storage: Send + Sync {
    /// Returns the stored text, or `None` when there is none.
    fn read(&self) -> io::Result<Option<String>>;

    /// Replaces the stored text, entirely or not at all.
    fn write(&self, text: &str) -> io::Result<()>;

    /// Returns a guard held during a read followed by a write, when several processes share the storage.
    fn lock(&self) -> Option<Box<dyn Any>> {
        None
    }
}

/// An installation this client did not create: the identity of an app that another implementation measured before.
#[derive(Clone)]
pub struct InstallSeed {
    /// The existing id, in canonical UUID form. Anything else is ignored.
    pub install_id: String,
    /// When that id was created. Its renewal counts from there.
    pub issued_at: SystemTime,
    /// When the installation was first measured.
    pub first_seen: SystemTime,
}

/// The age of an installation as a bucket for a batch context: `0`, `1-7`, `8-30`, `31-90` or `90+` days.
pub fn install_age_bucket(first_seen: SystemTime, now: SystemTime) -> &'static str {
    match now.duration_since(first_seen).unwrap_or_default().as_secs() / DAY.as_secs() {
        0 => "0",
        1..8 => "1-7",
        8..31 => "8-30",
        31..91 => "31-90",
        _ => "90+",
    }
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

// The names and the format of the .NET client: an app rewritten from .NET keeps its installations when `app_id` is the name of the .NET
// entry assembly.
const INSTALL_ID: &str = "vapolia.analytics.installId";
const ISSUED_AT: &str = "vapolia.analytics.installIdIssuedAt";
const FIRST_SEEN: &str = "vapolia.analytics.firstSeen";
const OPTED_OUT: &str = "vapolia.analytics.optedOut";
const OPTED_OUT_AT: &str = "vapolia.analytics.optedOutAt";
/// Survives a refusal, unlike the first-seen date: it holds no identifier.
const FIRST_RUN_DONE: &str = "vapolia.analytics.firstRunDone";

type Stored = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    Measured,
    Refused,
    /// Not answered, under a regime that asks first.
    Unanswered,
}

pub(super) struct Identity {
    storage: Arc<dyn Storage>,
    now: NowFn,
    pub requires_prior_consent: bool,
    install_id_lifetime: Duration,
    opt_out_lifetime: Duration,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// What was read or written last.
    known: Option<Stored>,
    /// The last write failed: `known` holds for the rest of the process.
    is_unsaved: bool,
    seed: Option<SeedFn>,
}

impl Identity {
    pub fn new(
        storage: Arc<dyn Storage>,
        now: NowFn,
        requires_prior_consent: bool,
        install_id_lifetime: Duration,
        opt_out_lifetime: Duration,
        seed: Option<SeedFn>,
    ) -> Self {
        let state = Mutex::new(State { seed, ..State::default() });
        Self { storage, now, requires_prior_consent, install_id_lifetime, opt_out_lifetime, state }
    }

    pub fn standing(&self) -> Standing {
        self.standing_in(&mut self.lock())
    }

    pub fn consent_answer(&self) -> Option<bool> {
        let mut state = self.lock();
        // First: it forgets a refusal that lapsed.
        self.standing_in(&mut state);
        self.read(&mut state)?.get(OPTED_OUT).map(|answer| answer != "true")
    }

    /// Records the answer. On an error, it applies to this process only.
    pub fn answer(&self, is_opted_out: bool) -> io::Result<()> {
        self.update(&mut self.lock(), |stored, now| {
            stored.insert(OPTED_OUT.to_owned(), is_opted_out.to_string());
            if is_opted_out {
                set_time(stored, OPTED_OUT_AT, now);
                for key in [INSTALL_ID, ISSUED_AT, FIRST_SEEN] {
                    stored.remove(key);
                }
            } else {
                stored.remove(OPTED_OUT_AT);
            }
        })
    }

    /// The current id, created when there is none and replaced at the end of its life. `None` when opted out.
    pub fn install_id(&self) -> Option<String> {
        let mut state = self.lock();
        if self.standing_in(&mut state) != Standing::Measured {
            return None;
        }
        self.seed_if_empty(&mut state);

        let stored = self.read(&mut state)?;
        if let Some(id) = self.valid_id(&stored, (self.now)()) {
            return Some(id);
        }

        let fresh = random_uuid()?;
        let mut current = None;
        // An error leaves the id in memory for this process.
        let _ = self.update(&mut state, |stored, now| {
            // Another process may have answered or created the id meanwhile.
            if stored.get(OPTED_OUT).is_some_and(|answer| answer == "true") {
                return;
            }
            let id = self.valid_id(stored, now).unwrap_or_else(|| {
                stored.insert(INSTALL_ID.to_owned(), fresh.clone());
                set_time(stored, ISSUED_AT, now);
                fresh
            });
            // A renewal leaves it: an installation that has run for 13 months is not a new one.
            if time(stored, FIRST_SEEN).is_none() {
                set_time(stored, FIRST_SEEN, now);
            }
            stored.insert(FIRST_RUN_DONE.to_owned(), "true".to_owned());
            current = Some(id);
        });
        current
    }

    pub fn is_first_run(&self) -> bool {
        let mut state = self.lock();
        self.seed_if_empty(&mut state);
        self.read(&mut state).is_some_and(|stored| !stored.contains_key(FIRST_RUN_DONE) && time(&stored, FIRST_SEEN).is_none())
    }

    pub fn first_seen(&self) -> Option<SystemTime> {
        let mut state = self.lock();
        if self.standing_in(&mut state) != Standing::Measured {
            return None;
        }
        self.seed_if_empty(&mut state);
        time(&self.read(&mut state)?, FIRST_SEEN)
    }

    pub fn seed(&self, seed: &InstallSeed) -> bool {
        self.seed_in(&mut self.lock(), seed)
    }

    fn seed_in(&self, state: &mut State, seed: &InstallSeed) -> bool {
        let Some(id) = clean::install_id(&seed.install_id) else { return false };
        if self.standing_in(state) != Standing::Measured || self.has_id(state) {
            return false;
        }

        let _ = self.update(state, |stored, _| {
            stored.insert(INSTALL_ID.to_owned(), id);
            set_time(stored, ISSUED_AT, seed.issued_at);
            set_time(stored, FIRST_SEEN, seed.first_seen);
            stored.insert(FIRST_RUN_DONE.to_owned(), "true".to_owned());
        });
        true
    }

    /// Asks the app for its previous identity, once. While opted out, the question waits for an acceptance.
    fn seed_if_empty(&self, state: &mut State) {
        if state.seed.is_none() || self.standing_in(state) != Standing::Measured || self.has_id(state) {
            return;
        }
        let seed = state.seed.take().and_then(|seed| {
            // The app's own code must not take down the caller of track.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| seed())).unwrap_or_default()
        });
        if let Some(seed) = seed {
            self.seed_in(state, &seed);
        }
    }

    fn has_id(&self, state: &mut State) -> bool {
        self.read(state).is_none_or(|stored| stored.get(INSTALL_ID).is_some_and(|id| clean::install_id(id).is_some()))
    }

    fn valid_id(&self, stored: &Stored, now: SystemTime) -> Option<String> {
        let id = clean::install_id(stored.get(INSTALL_ID)?)?;
        let is_valid = match now.duration_since(time(stored, ISSUED_AT)?) {
            Ok(age) => age < self.install_id_lifetime,
            // A clock moved backwards would otherwise freeze the id.
            Err(ahead) => ahead.duration() <= DAY,
        };
        is_valid.then_some(id)
    }

    /// A refusal is refreshed while the app is used, and forgotten once unused for its whole lifetime. The question is then unanswered.
    fn standing_in(&self, state: &mut State) -> Standing {
        // What cannot be read may be a refusal.
        let Some(stored) = self.read(state) else { return Standing::Refused };
        match stored.get(OPTED_OUT).map(String::as_str) {
            Some("true") => {}
            Some(_) => return Standing::Measured,
            None => return self.unanswered(),
        }

        // The .NET client stores a refusal without a date: it starts now.
        let age = time(&stored, OPTED_OUT_AT).map(|at| (self.now)().duration_since(at).unwrap_or_default());
        if age.is_some_and(|age| age >= self.opt_out_lifetime) {
            let _ = self.update(state, |stored, _| {
                stored.remove(OPTED_OUT);
                stored.remove(OPTED_OUT_AT);
            });
            return self.unanswered();
        }
        // At most one write a day.
        if age.is_none_or(|age| age >= DAY.min(self.opt_out_lifetime / 10)) {
            let _ = self.update(state, |stored, now| {
                if stored.get(OPTED_OUT).is_some_and(|answer| answer == "true") {
                    set_time(stored, OPTED_OUT_AT, now);
                }
            });
        }
        Standing::Refused
    }

    fn unanswered(&self) -> Standing {
        if self.requires_prior_consent { Standing::Unanswered } else { Standing::Measured }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the storage each time, so that an answer given in another process of the app applies here. `None` when it cannot be read and
    /// never was.
    fn read(&self, state: &mut State) -> Option<Stored> {
        if !state.is_unsaved {
            match self.storage.read() {
                Ok(None) => state.known = Some(Stored::new()),
                Ok(Some(text)) => {
                    if let Ok(stored) = serde_json::from_str(&text) {
                        state.known = Some(stored);
                    }
                }
                Err(_) => {}
            }
        }
        state.known.clone()
    }

    fn update(&self, state: &mut State, change: impl FnOnce(&mut Stored, SystemTime)) -> io::Result<()> {
        let _guard = self.storage.lock();
        let mut stored = self.read(state).unwrap_or_default();
        change(&mut stored, (self.now)());
        let saved = serde_json::to_string(&stored).map_err(io::Error::from).and_then(|text| self.storage.write(&text));
        state.known = Some(stored);
        state.is_unsaved = saved.is_err();
        saved
    }
}

/// Milliseconds since 1970.
fn time(stored: &Stored, key: &str) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_millis(stored.get(key)?.parse().ok()?))
}

fn set_time(stored: &mut Stored, key: &str, at: SystemTime) {
    stored.insert(key.to_owned(), at.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis().to_string());
}

/// A version 4 UUID, from the random generator of the system and nothing else.
fn random_uuid() -> Option<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).ok()?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;

    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

/// One file, replaced by a rename.
pub(super) struct FileStorage {
    path: PathBuf,
}

impl FileStorage {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Storage for FileStorage {
    fn read(&self) -> io::Result<Option<String>> {
        read_file(&self.path)
    }

    fn write(&self, text: &str) -> io::Result<()> {
        write_file(&self.path, text)
    }

    /// Gives up after 100 ms: the caller of track is not blocked by another process that hangs.
    fn lock(&self) -> Option<Box<dyn Any>> {
        for _ in 0..50 {
            match lock_file(&with_suffix(&self.path, ".lock")) {
                Ok(Some(lock)) => return Some(Box::new(lock)),
                Ok(None) => thread::sleep(Duration::from_millis(2)),
                Err(_) => return None,
            }
        }
        None
    }
}

pub(super) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

pub(super) fn read_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Writes a file next to the target and renames it, so that a reader or a crash never sees half of it.
pub(super) fn write_file(path: &Path, text: &str) -> io::Result<()> {
    let temporary = with_suffix(path, &format!(".{}.tmp", process::id()));
    let written = open_private(&temporary, true).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        file.sync_all()
    });
    let mut renamed = written.and_then(|()| fs::rename(&temporary, path));
    // Windows refuses the rename while another process, an antivirus for example, reads the target.
    for _ in 0..5 {
        if !matches!(&renamed, Err(error) if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied) {
            break;
        }
        thread::sleep(Duration::from_millis(2));
        renamed = fs::rename(&temporary, path);
    }
    if renamed.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    renamed
}

/// Locks a file until the returned handle is dropped or the process ends, however it ends. `None` when another handle holds it.
pub(super) fn lock_file(path: &Path) -> io::Result<Option<File>> {
    let file = open_private(path, false)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Opens a file only its owner can read, and creates its directory.
fn open_private(path: &Path, truncate: bool) -> io::Result<File> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(truncate);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}
