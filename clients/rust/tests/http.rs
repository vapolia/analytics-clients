//! The built-in HTTP client against a server on the loopback interface.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use vapolia_analytics::{AdvancedOptions, Client, Device, Options, Props, Stats};

const LIMIT: Duration = Duration::from_secs(10);

/// Answers one connection per element, and returns the requests as text.
fn serve(answers: Vec<&'static str>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/testsource", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut request).unwrap(), 0);
            }
            let length = request
                .to_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length: ").map(|value| value.parse().unwrap()))
                .unwrap();
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(&String::from_utf8(body).unwrap());
            requests.push(request);
            write!(stream, "HTTP/1.1 {answer}\r\nConnection: close\r\n\r\n").unwrap();
        }
        requests
    });
    (url, server)
}

fn send_one(url: String, max_attempts: u32) -> Stats {
    let client = Client::new(Options {
        token: Some("server-token".to_owned()),
        advanced: AdvancedOptions { max_attempts, ..Default::default() },
        ..Options::new(url)
    })
    .unwrap();
    client
        .session("11111111-0000-0000-0000-000011111111", Device::new("FR"))
        .with_client_address("203.0.113.7")
        .track("app_open", Props::new());
    client.close(LIMIT).unwrap();
    client.stats()
}

#[test]
fn posts_the_batch() {
    let (url, server) = serve(vec!["204 No Content"]);

    assert_eq!(send_one(url, 1), Stats { accepted: 1, sent: 1, requests: 1, ..Default::default() });

    let request = server.join().unwrap().remove(0);
    let lower = request.to_lowercase();
    assert!(request.starts_with("POST /testsource HTTP/1.1\r\n"), "{request}");
    assert!(lower.contains("\r\ncontent-type: application/json\r\n"), "{request}");
    assert!(lower.contains("\r\nauthorization: bearer server-token\r\n"), "{request}");
    assert!(lower.contains("\r\nx-analytics-client-address: 203.0.113.7\r\n"), "{request}");
    assert!(request.ends_with("}]}"), "{request}");
}

/// `close` cuts the wait short, so the retry leaves at once.
#[test]
fn reads_an_error_status_as_an_answer() {
    let (url, server) = serve(vec!["429 Too Many Requests\r\nRetry-After: 5\r\nContent-Length: 0", "204 No Content"]);

    assert_eq!(send_one(url, 2), Stats { accepted: 1, sent: 1, requests: 2, ..Default::default() });
    assert_eq!(server.join().unwrap().len(), 2);
}

/// The token and the client address never leave for another URL.
#[test]
fn does_not_follow_a_redirect() {
    let (url, server) = serve(vec!["307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/elsewhere\r\nContent-Length: 0"]);

    assert_eq!(send_one(url, 1), Stats { accepted: 1, dropped: 1, requests: 1, ..Default::default() });
    server.join().unwrap();
}

#[test]
fn an_unreachable_collector_only_counts_a_loss() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();

    let stats = send_one(format!("http://127.0.0.1:{port}/testsource"), 1);

    assert_eq!(stats, Stats { accepted: 1, dropped: 1, requests: 1, ..Default::default() });
}
