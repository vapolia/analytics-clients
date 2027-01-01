//! The token provider against an exchange endpoint on the loopback interface.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vapolia_analytics::{Logger, OidcOptions, OidcOptionsError, OidcTokenProvider, OidcTokenType, TokenProvider};

const HOUR: Duration = Duration::from_secs(3600);

/// Hands out token-1, token-2… for 24 hours, or plays the queued answers.
struct Exchange {
    url: String,
    file: PathBuf,
    now: Mutex<SystemTime>,
    requests: Mutex<Vec<String>>,
    answers: Mutex<VecDeque<&'static str>>,
    warnings: Mutex<Vec<String>>,
}

impl Logger for Exchange {
    fn warn(&self, message: &str) {
        self.warnings.lock().unwrap().push(message.to_owned());
    }
    fn error(&self, message: &str) {
        self.warn(message);
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

impl Exchange {
    fn start() -> Arc<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let file = std::env::temp_dir().join(format!("oidc-{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed)));
        std::fs::write(&file, "pod-token\n").unwrap();
        let exchange = Arc::new(Self {
            url: format!("http://{}/tokens/testsource", listener.local_addr().unwrap()),
            file,
            now: Mutex::new(UNIX_EPOCH + Duration::from_secs(1_800_000_000)),
            requests: Mutex::default(),
            answers: Mutex::default(),
            warnings: Mutex::default(),
        });
        let server = Arc::downgrade(&exchange);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, Some(server)) = (stream.unwrap(), server.upgrade()) else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut request).unwrap(), 0);
                }
                let length = request.to_lowercase().lines().find_map(|line| line.strip_prefix("content-length: ")?.parse().ok()).unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                request.push_str(&String::from_utf8(body).unwrap());

                let count = {
                    let mut requests = server.requests.lock().unwrap();
                    requests.push(request);
                    requests.len()
                };
                let queued = server.answers.lock().unwrap().pop_front();
                let answer = queued.map(str::to_owned).unwrap_or_else(|| {
                    let expires_at: chrono::DateTime<chrono::Utc> = (server.now() + 24 * HOUR).into();
                    ok(&format!(r#"{{"token":"token-{count}","jti":"x","expiresAt":"{}"}}"#, expires_at.to_rfc3339()))
                });
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        exchange
    }

    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap()
    }

    fn advance(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn answer(&self, answer: &'static str) {
        self.answers.lock().unwrap().push_back(answer);
    }

    fn options(self: &Arc<Self>, token_type: OidcTokenType) -> OidcOptions {
        let clock = self.clone();
        OidcOptions {
            logger: Some(self.clone()),
            now: Some(Arc::new(move || clock.now())),
            ..OidcOptions::new(&self.url, &self.file, token_type)
        }
    }

    fn provider(self: &Arc<Self>) -> OidcTokenProvider {
        OidcTokenProvider::new(self.options(server())).unwrap()
    }
}

fn server() -> OidcTokenType {
    OidcTokenType::Server { os: "web".to_owned(), build: "2.4.1".to_owned() }
}

fn ok(body: &str) -> String {
    format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

const REFUSED: &str = "HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

/// Waits for a background renewal.
fn eventually(reached: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !reached() {
        assert!(Instant::now() < deadline, "timeout");
        thread::sleep(Duration::from_millis(1));
    }
}

fn token(value: &str) -> Option<String> {
    Some(value.to_owned())
}

#[test]
fn sends_the_contract_request_at_the_first_use() {
    let exchange = Exchange::start();
    let provider = exchange.provider();
    assert_eq!(exchange.count(), 0);

    assert_eq!(provider.token(), token("token-1"));
    let request = exchange.requests.lock().unwrap()[0].clone();
    assert!(request.starts_with("POST /tokens/testsource HTTP/1.1\r\n"), "{request}");
    assert!(request.to_lowercase().contains("\r\nauthorization: bearer pod-token\r\n"), "{request}");
    assert!(request.ends_with(r#"{"build":"2.4.1","os":"web","type":"server"}"#), "{request}");

    OidcTokenProvider::new(exchange.options(OidcTokenType::Read)).unwrap().token();
    assert!(exchange.requests.lock().unwrap()[1].ends_with(r#"{"type":"read"}"#));
}

#[test]
fn parallel_callers_share_one_exchange() {
    let exchange = Exchange::start();
    let provider = exchange.provider();
    let callers: Vec<_> = (0..16).map(|_| provider.clone()).map(|provider| thread::spawn(move || provider.token())).collect();
    for caller in callers {
        assert_eq!(caller.join().unwrap(), token("token-1"));
    }
    assert_eq!(exchange.count(), 1);
}

#[test]
fn renews_at_half_life_in_the_background() {
    let exchange = Exchange::start();
    let provider = exchange.provider();
    provider.token();
    exchange.advance(12 * HOUR - Duration::from_secs(1));
    assert_eq!(provider.token(), token("token-1"));
    assert_eq!(exchange.count(), 1);

    std::fs::write(&exchange.file, "pod-token-2").unwrap();
    exchange.advance(Duration::from_secs(1));
    assert_eq!(provider.token(), token("token-1"));
    eventually(|| provider.token() == token("token-2"));
    assert!(exchange.requests.lock().unwrap()[1].contains("Bearer pod-token-2\r\n"));
}

#[test]
fn keeps_the_token_when_its_renewal_fails() {
    let exchange = Exchange::start();
    let provider = exchange.provider();
    provider.token();
    exchange.answer(REFUSED);
    exchange.answer(REFUSED);
    exchange.advance(12 * HOUR);
    assert_eq!(provider.token(), token("token-1"));
    eventually(|| exchange.warnings.lock().unwrap().len() == 1);
    assert_eq!(provider.token(), token("token-1"));
    exchange.advance(12 * HOUR - Duration::from_secs(30));
    eventually(|| provider.token().is_none() && exchange.count() == 3);
}

#[test]
fn waits_a_minute_between_two_exchanges() {
    let exchange = Exchange::start();
    let provider = OidcTokenProvider::new(OidcOptions { fallback_token: token("fixed"), ..exchange.options(server()) }).unwrap();
    exchange.answer(REFUSED);
    assert_eq!(provider.token(), token("fixed"));
    exchange.advance(Duration::from_secs(59));
    assert_eq!(provider.token(), token("fixed"));
    assert_eq!(exchange.count(), 1);
    exchange.advance(Duration::from_secs(1));
    assert_eq!(provider.token(), token("token-2"));
}

#[test]
fn forgets_a_refused_token_and_only_that_one() {
    let exchange = Exchange::start();
    let provider = exchange.provider();
    provider.token();
    provider.invalidate("another");
    assert_eq!(provider.token(), token("token-1"));
    exchange.advance(Duration::from_secs(60));
    provider.invalidate("token-1");
    assert_eq!(provider.token(), token("token-2"));
}

#[test]
fn a_bad_answer_gives_no_token_and_logs_no_secret() {
    for answer in [
        REFUSED,
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: /elsewhere\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 11\r\n\r\nsecret-body",
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 23\r\n\r\n{\"token\":\"secret-body\"}",
    ] {
        let exchange = Exchange::start();
        exchange.answer(answer);
        assert_eq!(exchange.provider().token(), None, "{answer}");
        assert_eq!(exchange.count(), 1);
        let warnings = exchange.warnings.lock().unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(!warnings[0].contains("pod-token") && !warnings[0].contains("secret-body"), "{}", warnings[0]);
    }

    let exchange = Exchange::start();
    std::fs::write(&exchange.file, " \n").unwrap();
    assert_eq!(exchange.provider().token(), None);
    assert_eq!(exchange.count(), 0);
}

#[test]
fn refuses_unusable_options() {
    let error = |url: &str, path: &str, kind| OidcTokenProvider::new(OidcOptions::new(url, path, kind)).err();
    let url = "https://a.example.com/tokens/x";
    for bad in ["http://a.example.com/tokens/x", "nope", "https:///tokens/x", "http://localhost@a.example.com/"] {
        assert_eq!(error(bad, "/t", OidcTokenType::Read), Some(OidcOptionsError::InvalidTokenUrl), "{bad}");
    }
    assert_eq!(error(url, "", OidcTokenType::Read), Some(OidcOptionsError::NoTokenPath));
    let no_build = OidcTokenType::Server { os: "web".to_owned(), build: String::new() };
    assert_eq!(error(url, "/t", no_build), Some(OidcOptionsError::NoOsOrBuild));
    assert_eq!(error(url, "/t", server()), None);
    assert_eq!(error("http://[::1]:8080/tokens/x", "/t", server()), None);
}

#[test]
fn debug_hides_the_fallback_token() {
    let options =
        OidcOptions { fallback_token: token("secret"), ..OidcOptions::new("https://a.example.com/t/x", "/t", OidcTokenType::Read) };
    assert!(!format!("{options:?}").contains("secret"));
}
