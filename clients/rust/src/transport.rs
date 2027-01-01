use std::fmt;
use std::time::Duration;

/// Any transport failure.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Carries the end client's IP address. The collector reads it under a server token only, so it is not sent without one.
pub const CLIENT_ADDRESS_HEADER: &str = "X-Analytics-Client-Address";

/// One request to issue as a `POST`.
pub struct Request<'a> {
    /// The ingestion URL.
    pub url: &'a str,
    /// Every header to set, the credential included. Never log them.
    pub headers: &'a [(&'static str, String)],
    /// The JSON body.
    pub body: &'a [u8],
}

/// Shows the header names only: the values hold the token and the end client's address.
impl fmt::Debug for Request<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.headers.iter().map(|(name, _)| name).collect();
        f.debug_struct("Request").field("url", &self.url).field("headers", &names).field("body_length", &self.body.len()).finish()
    }
}

/// What the collector answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    /// The HTTP status.
    pub status: u16,
    /// The `Retry-After` header as received.
    pub retry_after: Option<String>,
}

/// Issues the requests. Replace it through [`AdvancedOptions::transport`](crate::AdvancedOptions::transport).
///
/// It runs on the client's own thread and may block, for a bounded time: nothing else is sent meanwhile. It returns every HTTP answer as
/// a [`Response`], whatever the status, and an error when there was none. It should not follow redirects.
pub trait Transport: Send + Sync {
    /// Issues one request.
    fn send(&self, request: &Request<'_>) -> Result<Response, BoxError>;
}

/// Gives the token of each request, through [`Options::token_provider`](crate::Options::token_provider).
///
/// It runs on the client's own thread and may block, for a bounded time: nothing else is sent meanwhile.
pub trait TokenProvider: Send + Sync {
    /// Returns the token to send now, or `None` when none is available.
    fn token(&self) -> Option<String>;
    /// Forgets a token the server answered 401 to.
    fn invalidate(&self, token: &str);
}

/// The default transport.
pub(crate) struct HttpTransport {
    agent: ureq::Agent,
}

impl HttpTransport {
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            // A redirect would hand the token and the client address to another URL.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .user_agent(concat!("vapolia-analytics-rust/", env!("CARGO_PKG_VERSION")))
            .build()
            .new_agent();
        Self { agent }
    }
}

impl Transport for HttpTransport {
    fn send(&self, request: &Request<'_>) -> Result<Response, BoxError> {
        let mut post = self.agent.post(request.url);
        for (name, value) in request.headers {
            post = post.header(*name, value);
        }

        let mut response = post.send(request.body)?;
        // The collector answers 204 with no body. Reading out anything else lets the connection be reused.
        let _ = response.body_mut().with_config().limit(4096).read_to_vec();

        Ok(Response {
            status: response.status().as_u16(),
            retry_after: response.headers().get("Retry-After").and_then(|value| value.to_str().ok()).map(str::to_owned),
        })
    }
}
