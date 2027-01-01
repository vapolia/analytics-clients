use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::options::{Logger, NowFn};
use crate::transport::{BoxError, TokenProvider};

const MIN_INTERVAL: Duration = Duration::from_secs(60);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);
/// A token about to expire would be refused on arrival.
const EXPIRY_MARGIN: Duration = Duration::from_secs(30);

/// The token an [`OidcTokenProvider`] asks for. The source needs an `issuance.oidc` rule of this type for this workload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OidcTokenType {
    /// Posts events to the collector from a server.
    Server {
        /// Stored as the platform of every event.
        os: String,
        /// Stored as the build of every event.
        build: String,
    },
    /// Reads the source's views on the read server.
    Read,
}

/// Configures an [`OidcTokenProvider`].
#[derive(Clone)]
pub struct OidcOptions {
    /// The exchange endpoint, `https://baseUrl/tokens/sourceName`. Https, except on the local machine.
    pub token_url: String,

    /// The file holding the OIDC token the platform gives this process, such as a Kubernetes projected `serviceAccountToken` whose audience
    /// is the collector's host. It is read again at each exchange, since the platform renews it.
    pub oidc_token_path: PathBuf,

    /// The token to ask for.
    pub token_type: OidcTokenType,

    /// A fixed token, returned while the exchange gives none.
    pub fallback_token: Option<String>,

    /// Receives the failed exchanges, never a token.
    pub logger: Option<Arc<dyn Logger>>,

    /// The clock. `None` uses [`SystemTime::now`].
    pub now: Option<NowFn>,
}

impl OidcOptions {
    /// Returns the default options for one endpoint, one file and one type.
    pub fn new(token_url: impl Into<String>, oidc_token_path: impl Into<PathBuf>, token_type: OidcTokenType) -> Self {
        Self {
            token_url: token_url.into(),
            oidc_token_path: oidc_token_path.into(),
            token_type,
            fallback_token: None,
            logger: None,
            now: None,
        }
    }
}

impl fmt::Debug for OidcOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcOptions")
            .field("token_url", &self.token_url)
            .field("oidc_token_path", &self.oidc_token_path)
            .field("token_type", &self.token_type)
            .field("fallback_token", &self.fallback_token.as_ref().map(|_| "<hidden>"))
            .finish_non_exhaustive()
    }
}

/// Why [`OidcTokenProvider::new`] refused its options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OidcOptionsError {
    /// `token_url` is not an absolute https URL.
    InvalidTokenUrl,
    /// `oidc_token_path` is empty.
    NoTokenPath,
    /// `os` or `build` is empty.
    NoOsOrBuild,
}

impl fmt::Display for OidcOptionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidTokenUrl => "analytics: token_url must be an absolute https URL",
            Self::NoTokenPath => "analytics: oidc_token_path is required",
            Self::NoOsOrBuild => "analytics: os and build are required for a server token",
        })
    }
}

impl std::error::Error for OidcOptionsError {}

/// Exchanges the process's OIDC token for a read or server token, keeps it in memory, and renews it at half its life or after a 401.
///
/// Create one per source and type: cloning shares it. Nothing is requested before the first [`token`](TokenProvider::token), which blocks
/// for the time of an exchange. One exchange runs at a time, and two exchanges start at least a minute apart. A renewal at half-life runs on
/// a thread of its own while the current token is returned.
#[derive(Clone)]
pub struct OidcTokenProvider {
    inner: Arc<Inner>,
}

struct Inner {
    options: OidcOptions,
    body: String,
    agent: ureq::Agent,
    state: Mutex<State>,
    finished: Condvar,
}

#[derive(Default)]
struct State {
    current: Option<Token>,
    next_exchange: Option<SystemTime>,
    is_exchanging: bool,
}

struct Token {
    value: String,
    renew_at: SystemTime,
    usable_until: SystemTime,
}

impl fmt::Debug for OidcTokenProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcTokenProvider").field("options", &self.inner.options).finish_non_exhaustive()
    }
}

impl OidcTokenProvider {
    /// Validates the options. It requests nothing.
    pub fn new(options: OidcOptions) -> Result<Self, OidcOptionsError> {
        if !is_secure(&options.token_url) {
            return Err(OidcOptionsError::InvalidTokenUrl);
        }
        if options.oidc_token_path.as_os_str().is_empty() {
            return Err(OidcOptionsError::NoTokenPath);
        }
        let body = match &options.token_type {
            OidcTokenType::Read => serde_json::json!({ "type": "read" }),
            OidcTokenType::Server { os, build } if os.is_empty() || build.is_empty() => return Err(OidcOptionsError::NoOsOrBuild),
            OidcTokenType::Server { os, build } => serde_json::json!({ "type": "server", "os": os, "build": build }),
        };

        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(EXCHANGE_TIMEOUT))
            .http_status_as_error(false)
            // A redirect would hand the OIDC token to another URL.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .user_agent(concat!("vapolia-analytics-rust/", env!("CARGO_PKG_VERSION")))
            .build()
            .new_agent();
        let inner = Inner { options, body: body.to_string(), agent, state: Mutex::default(), finished: Condvar::new() };
        Ok(Self { inner: Arc::new(inner) })
    }
}

impl TokenProvider for OidcTokenProvider {
    /// Returns the current token, or the fallback token when the exchange gives none.
    fn token(&self) -> Option<String> {
        let inner = &self.inner;
        let mut state = inner.lock();
        let now = inner.now();
        if let Some(token) = state.usable(now) {
            let value = token.value.clone();
            if now >= token.renew_at && state.begin_exchange(now) {
                drop(state);
                let renewing = inner.clone();
                if thread::Builder::new().name("vapolia-analytics-token".to_owned()).spawn(move || renewing.exchange()).is_err() {
                    inner.lock().is_exchanging = false;
                }
            }
            return Some(value);
        }

        if state.begin_exchange(now) {
            drop(state);
            inner.exchange();
            state = inner.lock();
        } else {
            state = inner.finished.wait_while(state, |state| state.is_exchanging).unwrap_or_else(PoisonError::into_inner);
        }
        state
            .usable(inner.now())
            .map(|token| token.value.clone())
            .or_else(|| inner.options.fallback_token.clone().filter(|token| !token.is_empty()))
    }

    fn invalidate(&self, token: &str) {
        let mut state = self.inner.lock();
        if state.current.as_ref().is_some_and(|current| current.value == token) {
            state.current = None;
        }
    }
}

impl State {
    fn usable(&self, now: SystemTime) -> Option<&Token> {
        self.current.as_ref().filter(|token| now < token.usable_until)
    }

    /// Whether the caller must run the exchange. False when one runs, or when the last one started less than a minute ago.
    fn begin_exchange(&mut self, now: SystemTime) -> bool {
        if self.is_exchanging || self.next_exchange.is_some_and(|next| now < next) {
            return false;
        }
        self.next_exchange = Some(now + MIN_INTERVAL);
        self.is_exchanging = true;
        true
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> SystemTime {
        self.options.now.as_ref().map_or_else(SystemTime::now, |now| now())
    }

    fn exchange(&self) {
        let answer = catch_unwind(AssertUnwindSafe(|| self.request())).unwrap_or_else(|_| Err("the exchange panicked".into()));
        if let (Err(error), Some(logger)) = (&answer, &self.options.logger) {
            let kind = if self.options.token_type == OidcTokenType::Read { "read" } else { "server" };
            let message = format!("analytics: no {kind} token from {}: {error}", self.options.token_url);
            let _ = catch_unwind(AssertUnwindSafe(|| logger.warn(&message)));
        }

        let now = self.now();
        let mut state = self.lock();
        if let Ok((value, expires_at)) = answer {
            let life = expires_at.duration_since(now).unwrap_or_default();
            state.current = Some(Token { value, renew_at: now + life / 2, usable_until: now + life.saturating_sub(EXPIRY_MARGIN) });
        }
        state.is_exchanging = false;
        self.finished.notify_all();
    }

    fn request(&self) -> Result<(String, SystemTime), BoxError> {
        let path = &self.options.oidc_token_path;
        let file = std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let oidc_token = file.trim();
        if oidc_token.is_empty() {
            return Err(format!("{} is empty", path.display()).into());
        }

        let mut response = self
            .agent
            .post(&self.options.token_url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {oidc_token}"))
            .send(&self.body)?;
        let status = response.status();
        let body = response.body_mut().with_config().limit(64 * 1024).read_to_vec();
        if !status.is_success() {
            return Err(format!("the exchange was refused with {}", status.as_u16()).into());
        }

        // The body holds the token: a parse error could quote it.
        let answer: serde_json::Value = serde_json::from_slice(&body?).unwrap_or_default();
        let token = answer["token"].as_str().filter(|token| !token.is_empty());
        let expires_at = answer["expiresAt"].as_str().and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok());
        match (token, expires_at) {
            (Some(token), Some(expires_at)) => Ok((token.to_owned(), expires_at.into())),
            _ => Err("the exchange answered without a token".into()),
        }
    }
}

fn is_secure(url: &str) -> bool {
    let (rest, is_https) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(rest), _) => (rest, true),
        (_, Some(rest)) => (rest, false),
        _ => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if authority.starts_with('[') {
        authority.split_inclusive(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let is_usable = !host.is_empty() && !authority.contains('@') && !url.contains(char::is_whitespace);
    is_usable && (is_https || matches!(host, "localhost" | "127.0.0.1" | "[::1]"))
}
