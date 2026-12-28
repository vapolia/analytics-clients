//! Several processes of the same app, which share one data directory. Each child is this test binary, started again.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use std::{env, io, process};

use vapolia_analytics::{AdvancedOptions, AppOptions, BoxError, DesktopAnalytics, Options, Props, Request, Response, Transport};

const LIMIT: Duration = Duration::from_secs(20);
const DIRECTORY: &str = "VAPOLIA_TEST_DIRECTORY";
/// The number of an offline child, or nothing for an online one.
const OFFLINE: &str = "VAPOLIA_TEST_OFFLINE";
const EVENTS: usize = 50;

/// Appends each body to a log shared by every child, or fails.
struct FileCollector {
    log: PathBuf,
    is_offline: bool,
}

impl Transport for FileCollector {
    fn send(&self, request: &Request<'_>) -> Result<Response, BoxError> {
        if self.is_offline {
            return Err("no network".into());
        }
        let mut line = request.body.to_vec();
        line.push(b'\n');
        OpenOptions::new().create(true).append(true).open(&self.log)?.write_all(&line)?;
        Ok(Response { status: 204, retry_after: None })
    }
}

/// Not a test on its own: what a child process runs.
#[test]
#[ignore = "started by the other tests"]
fn child() {
    let Some(directory) = env::var_os(DIRECTORY).map(PathBuf::from) else { return };
    let offline = env::var(OFFLINE).ok();

    let analytics = DesktopAnalytics::start(Options {
        app: AppOptions { data_directory: Some(directory.join("data")), ..Default::default() },
        requires_prior_consent: Some(false),
        advanced: AdvancedOptions {
            transport: Some(Arc::new(FileCollector { log: directory.join("log"), is_offline: offline.is_some() })),
            max_attempts: 1,
            max_events_per_window: Some(0),
            ..Default::default()
        },
        ..Options::new("https://analytics.example.com/testsource")
    })
    .unwrap();

    if let Some(number) = offline {
        for i in 0..EVENTS {
            analytics.track(&format!("event_{number}_{i}"), Props::new());
        }
    }
    analytics.flush(LIMIT).unwrap();

    println!("\nready");
    // Until the parent closes the pipe.
    let _ = io::stdin().read(&mut [0]);
    analytics.stop(LIMIT).unwrap();
}

fn spawn(directory: &Path, offline: Option<usize>) -> Child {
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["child", "--exact", "--ignored", "--nocapture"]).env(DIRECTORY, directory);
    if let Some(number) = offline {
        command.env(OFFLINE, number.to_string());
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap()
}

/// Returns once the child has flushed. It keeps running.
fn wait_until_ready(child: &mut Child) {
    let mut lines = BufReader::new(child.stdout.as_mut().unwrap()).lines();
    assert!(lines.any(|line| line.unwrap() == "ready"));
}

#[test]
fn each_event_of_several_processes_is_sent_once() {
    let directory = env::temp_dir().join(format!("vapolia-analytics-processes-{}", process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();

    // Three processes run at once without a network. The last one is killed.
    let mut offline: Vec<_> = (0..3).map(|number| spawn(&directory, Some(number))).collect();
    offline.iter_mut().for_each(wait_until_ready);
    let mut killed = offline.pop().unwrap();
    killed.kill().unwrap();
    killed.wait().unwrap();
    for mut child in offline {
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }

    // Three others start at once with a network, and share what was left.
    let mut online: Vec<_> = (0..3).map(|_| spawn(&directory, None)).collect();
    online.iter_mut().for_each(wait_until_ready);
    for mut child in online {
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }

    let mut sent = BTreeMap::<String, usize>::new();
    let mut install_ids = BTreeSet::new();
    for line in fs::read_to_string(directory.join("log")).unwrap().lines() {
        let body: serde_json::Value = serde_json::from_str(line).unwrap();
        install_ids.insert(body["installId"].as_str().unwrap().to_owned());
        for event in body["events"].as_array().unwrap() {
            *sent.entry(event["name"].as_str().unwrap().to_owned()).or_default() += 1;
        }
    }
    let expected: BTreeMap<_, _> = (0..3).flat_map(|number| (0..EVENTS).map(move |i| (format!("event_{number}_{i}"), 1))).collect();
    assert_eq!(sent, expected);
    assert_eq!(install_ids.len(), 1, "the first processes created one id between them");

    fs::remove_dir_all(&directory).unwrap();
}
