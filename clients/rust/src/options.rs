use std::error::Error;
use std::fmt;
#[cfg(feature = "desktop")]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::clean::MAX_EVENTS_PER_BATCH;
#[cfg(feature = "desktop")]
use crate::desktop::{AppOptions, SeedFn};
use crate::props::Props;
use crate::transport::{TokenProvider, Transport};

/// Returns the batch context, asked for again on every event.
pub type ContextFn = Arc<dyn Fn() -> Props + Send + Sync>;

/// Receives every loss: the transport error when there is one, what happened in a sentence, and whether it is permanent.
///
/// It runs on the thread that called `track` for a refusal or a full queue, and on the client's own thread for a failed request. It must
/// not call `track`.
pub type ErrorHandler = Arc<dyn Fn(Option<&(dyn Error + 'static)>, &str, bool) + Send + Sync>;

/// Returns the current time.
pub type NowFn = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// 13 months is the legal ceiling of an install id, with no extension. The margin absorbs clock drift.
#[cfg(feature = "desktop")]
const LIFETIME: Duration = Duration::from_secs(390 * 24 * 60 * 60);

/// What the client reports losses and retries to.
pub trait Logger: Send + Sync {
    /// A retry, or a loss that may not happen again.
    fn warn(&self, message: &str);
    /// A loss that will repeat until something is fixed.
    fn error(&self, message: &str);
}

/// What the body says about the device: its region, and nothing else.
///
/// The platform, the build, the OS version, the device class and the store come from the `Authorization` token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// ISO 3166-1 alpha-2, from the device's region setting. Never a geolocation of the client address.
    pub country: Option<String>,
}

impl Device {
    /// Returns a device of that country. Use [`Device::default`] when the app reported none.
    pub fn new(country: impl Into<String>) -> Self {
        Self { country: Some(country.into()) }
    }
}

/// Configures a [`Client`](crate::Client). Only [`ingestion_url`](Self::ingestion_url) is required.
///
/// ```
/// use vapolia_analytics::{AdvancedOptions, Options};
///
/// let options = Options {
///     token: std::env::var("ANALYTICS_TOKEN").ok(),
///     advanced: AdvancedOptions { queue_capacity: 10_000, ..Default::default() },
///     ..Options::new("https://analytics.example.com/myapp")
/// };
/// ```
#[derive(Clone, Default)]
pub struct Options {
    /// The collector's ingestion URL, `https://baseUrl/sourceName`. The last path segment is the source.
    pub ingestion_url: String,

    /// The credential sent as `Authorization: Bearer`: a server token, or a build token. The collector tells them apart from the token
    /// itself. `Debug` never shows it.
    pub token: Option<String>,

    /// Gives the server token instead of [`token`](Self::token), and renews it. While it gives none, events are kept within
    /// [`queue_capacity`](AdvancedOptions::queue_capacity).
    pub token_provider: Option<Arc<dyn TokenProvider>>,

    /// `true` measures nothing at all: the client accepts and drops everything. Set it from `cfg!(debug_assertions)`.
    pub is_debug_build: bool,

    /// ISO 3166-1 alpha-2 countries excluded from the collection. Should be a copy of the exclusion list of the collector.
    pub excluded_countries: Vec<String>,

    /// The batch context of the events whose session has none. Every key must be on the source's context whitelist.
    pub context: Option<ContextFn>,

    /// Whether nothing may be stored or sent before the person accepts. `None`, the default, reads the regime of the system's region: see
    /// [`locale_requires_prior_consent`](crate::locale_requires_prior_consent). Desktop only.
    #[cfg(feature = "desktop")]
    pub requires_prior_consent: Option<bool>,

    /// The identity a previous implementation stored, asked for once, when there is none yet and the person is not opted out. Desktop
    /// only.
    #[cfg(feature = "desktop")]
    pub seed_install_id: Option<SeedFn>,

    /// The uncommon options.
    pub advanced: AdvancedOptions,

    /// The options of a desktop app.
    #[cfg(feature = "desktop")]
    pub app: AppOptions,
}

impl Options {
    /// Returns the default options for one ingestion URL.
    pub fn new(ingestion_url: impl Into<String>) -> Self {
        Self { ingestion_url: ingestion_url.into(), ..Self::default() }
    }
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("ingestion_url", &self.ingestion_url)
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .field("is_debug_build", &self.is_debug_build)
            .field("excluded_countries", &self.excluded_countries)
            .field("advanced", &self.advanced)
            .finish_non_exhaustive()
    }
}

/// The uncommon options. A zero restores the default, unless the option says otherwise.
#[derive(Clone)]
pub struct AdvancedOptions {
    /// How long events are buffered before they go out. Default 30 s, maximum 30 days.
    pub flush_interval: Duration,

    /// Events accepted per [`rate_window`](Self::rate_window). Zero disables the ceiling. `None`, the default, is zero for a server, where
    /// one process speaks for every visitor, and 30 for a desktop app.
    pub max_events_per_window: Option<usize>,

    /// The window [`max_events_per_window`](Self::max_events_per_window) counts in. Fixed, not sliding. Default 60 s.
    pub rate_window: Duration,

    /// Events sent in one request. Default and maximum 100, the collector's own ceiling.
    pub batch_size: usize,

    /// Events that may wait for the background thread. Beyond it `track` drops rather than blocks. Default 4000.
    pub queue_capacity: usize,

    /// How many times one request is tried before its events are dropped. Default 3.
    pub max_attempts: u32,

    /// How long one request may take. Default 10 s. A custom [`transport`](Self::transport) applies its own.
    pub request_timeout: Duration,

    /// What the requests are issued with. `None` uses the built-in HTTP client.
    pub transport: Option<Arc<dyn Transport>>,

    /// Receives losses and retries.
    pub logger: Option<Arc<dyn Logger>>,

    /// Called on every loss and every retry, next to the log.
    pub on_error: Option<ErrorHandler>,

    /// The clock events are stamped with. `None` uses [`SystemTime::now`].
    pub now: Option<NowFn>,

    /// The file unsent events are written to. `None` puts it in the app's data directory. Desktop only.
    #[cfg(feature = "desktop")]
    pub spool_path: Option<PathBuf>,

    /// Events kept in the spool file. Zero disables it. Default 1000. Desktop only.
    #[cfg(feature = "desktop")]
    pub spool_capacity: usize,

    /// How long an install id lives before it is replaced. Default and maximum 390 days: 13 months minus a margin for clock drift. Desktop
    /// only.
    #[cfg(feature = "desktop")]
    pub install_id_lifetime: Duration,

    /// How long a refusal is remembered after the last use of the app. Default 390 days. Desktop only.
    #[cfg(feature = "desktop")]
    pub opt_out_lifetime: Duration,
}

impl Default for AdvancedOptions {
    fn default() -> Self {
        Self {
            flush_interval: Duration::from_secs(30),
            max_events_per_window: None,
            rate_window: Duration::from_secs(60),
            batch_size: MAX_EVENTS_PER_BATCH,
            queue_capacity: 4000,
            max_attempts: 3,
            request_timeout: Duration::from_secs(10),
            transport: None,
            logger: None,
            on_error: None,
            now: None,
            #[cfg(feature = "desktop")]
            spool_path: None,
            #[cfg(feature = "desktop")]
            spool_capacity: 1000,
            #[cfg(feature = "desktop")]
            install_id_lifetime: LIFETIME,
            #[cfg(feature = "desktop")]
            opt_out_lifetime: LIFETIME,
        }
    }
}

impl AdvancedOptions {
    pub(crate) fn normalized(mut self) -> Self {
        let defaults = Self::default();
        if self.flush_interval.is_zero() {
            self.flush_interval = defaults.flush_interval;
        }
        self.flush_interval = self.flush_interval.min(Duration::from_secs(30 * 24 * 60 * 60));
        if self.rate_window.is_zero() {
            self.rate_window = defaults.rate_window;
        }
        if self.batch_size == 0 || self.batch_size > MAX_EVENTS_PER_BATCH {
            self.batch_size = MAX_EVENTS_PER_BATCH;
        }
        if self.queue_capacity == 0 {
            self.queue_capacity = defaults.queue_capacity;
        }
        if self.max_attempts == 0 {
            self.max_attempts = defaults.max_attempts;
        }
        if self.request_timeout.is_zero() {
            self.request_timeout = defaults.request_timeout;
        }
        #[cfg(feature = "desktop")]
        {
            if self.install_id_lifetime.is_zero() || self.install_id_lifetime > LIFETIME {
                self.install_id_lifetime = LIFETIME;
            }
            if self.opt_out_lifetime.is_zero() {
                self.opt_out_lifetime = LIFETIME;
            }
        }
        self
    }
}

impl fmt::Debug for AdvancedOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdvancedOptions")
            .field("flush_interval", &self.flush_interval)
            .field("max_events_per_window", &self.max_events_per_window)
            .field("rate_window", &self.rate_window)
            .field("batch_size", &self.batch_size)
            .field("queue_capacity", &self.queue_capacity)
            .field("max_attempts", &self.max_attempts)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

/// Why [`Client::new`](crate::Client::new) refused its options.
#[derive(Debug)]
#[non_exhaustive]
pub enum NewClientError {
    /// `ingestion_url` is not `https://baseUrl/sourceName`.
    InvalidIngestionUrl,
    /// `token` holds a character no HTTP header can carry.
    InvalidToken,
    /// `app.app_id` cannot name a directory.
    #[cfg(feature = "desktop")]
    InvalidAppId,
    /// The system gives no per-user data directory, and `app.data_directory` is not set.
    #[cfg(feature = "desktop")]
    NoDataDirectory,
    /// The system refused the background thread.
    Thread(std::io::Error),
}

impl fmt::Display for NewClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIngestionUrl => f.write_str("analytics: ingestion_url must be https://baseUrl/sourceName"),
            Self::InvalidToken => f.write_str("analytics: token holds a character that is not allowed in a header"),
            #[cfg(feature = "desktop")]
            Self::InvalidAppId => f.write_str("analytics: app.app_id must hold letters, digits, dots, dashes, underscores or spaces only"),
            #[cfg(feature = "desktop")]
            Self::NoDataDirectory => f.write_str("analytics: no per-user data directory, set app.data_directory"),
            Self::Thread(_) => f.write_str("analytics: the background thread could not start"),
        }
    }
}

impl Error for NewClientError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Thread(error) => Some(error),
            _ => None,
        }
    }
}
