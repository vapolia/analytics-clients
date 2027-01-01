# Rust client

A Rust client for the collector (`POST {endpoint}/{source}`), for developers who measure a server or a desktop app.

## Summary

A server forwards the install id and the country its app reported:

```rust
let client = Client::new(Options::new("https://analytics.example.com/<sourceName>"))?;

let session = client
    .session(install_id, Device::new("FR"))
    .with_context([("plan", "free")]); // what the app reported about the installation
session.track("game_end", Props::new().with("result", "win").with("moves", 34));

client.close(Duration::from_secs(5))?;
```

A desktop app (Tauri, egui, iced…) enables the `desktop` feature, and the client holds the install id, the person's answer and the events
that could not be sent:

```rust
let analytics = DesktopAnalytics::start(Options {
    app: AppOptions::new("com.example.myapp"),
    ..Options::new("https://analytics.example.com/<sourceName>")
})?;

analytics.track("app_open", Props::new());

analytics.stop(Duration::from_secs(2))?;
```

- `track` returns no error and never waits for the network. Events are grouped per (install id, country, context), batched, and sent by one
  background thread.
- Event names, property keys and context keys must be on the source's whitelist in the collector's configuration. The collector drops
  anything else silently.
- `close` and `stop` send what is pending. Call them before the process exits.
- A desktop app shows the welcome popup and wires the opt-out switch: see [Consent and opt-out](#consent-and-opt-out).

## Install

The crate is not on crates.io yet. Take it from the repository:

```toml
[dependencies]
vapolia-analytics = { git = "https://github.com/vapolia/analytics-clients" }

# For a desktop app:
vapolia-analytics = { git = "https://github.com/vapolia/analytics-clients", features = ["desktop"] }
```

Rust 1.89+, edition 2024. The TLS library compiles C code: the build needs a C compiler.

The crate needs no async runtime and works inside one. `track` can be called from async code. `flush`, `close` and `stop` block the calling
thread: call them through `tokio::task::spawn_blocking` or its equivalent.

| Dependency | Used for |
|---|---|
| `ureq` with `rustls` | HTTP and TLS. |
| `chrono`, `desktop` only | The UTC offset of the system at the time of an event. |
| `getrandom`, `desktop` only | The random bits of the install id. |
| `serde_json`, `desktop` only | Reading back the files of the client. |
| `windows-registry`, `desktop` on Windows | The region setting. |
| `objc2-foundation`, `desktop` on macOS | The region setting. |

## Server

An RPC is the usual entry point: the app sends its own install id and country in the payload, and the server forwards them. The server has
no country of its own: do not make one up.

`first_open` and `app_open` belong to the app, which alone knows an installation's first run and its returns to the foreground. The server
client has no lifecycle and stores nothing. The right of opposition belongs to the app as well: an opposed installation stops calling the
RPC.

### Server API

| | |
|---|---|
| `Client::new(Options) -> Result<Client, NewClientError>` | Starts the client and its thread. Cloning a `Client` shares it. |
| `track(install_id, device, name, props)` | Queues one event. Drops on a full queue rather than blocking. |
| `session(install_id, device) -> Session`, then `Session::track(name, props)` | Same, with the installation bound once. |
| `server_session() -> Session` | A session for the server's own events. See [Server events](#server-events). |
| `Session::with_context(props)` | What is true of the installation: a plan, a finished tutorial. |
| `Session::with_time_zone(minutes)` | The user's UTC offset, in minutes east of UTC, as the app reported it. |
| `Session::with_client_address(ip)` | The end client's IP address. See [Client address](#client-address). |
| `flush(timeout)` | Sends what is queued and waits for it. |
| `close(timeout)` | One last flush, then stops the thread. Can be called twice. |
| `stats() -> Stats` | `accepted`, `rejected`, `dropped`, `sent` and `requests` counters. |

Dropping the last `Client` and `Session` does not block. The thread sends what is queued and stops, but the process may exit before that:
call `close`.

The batch context is part of the batch key: two contexts never share a request. `Options::context` gives the context of the sessions that
have none.

An offset outside UTC−12:00 to UTC+14:00 is not sent.

### Server events

A server that counts what happens on its own side, such as a wake-up sent or a season closed, sends these events without an install id,
under its server token:

```rust
client.server_session().track("season_closed", Props::new());
```

They belong to no installation: never put a player's install id in their properties. Without `Options::token` nor
`Options::token_provider`, the client refuses them and counts them in `rejected`.

### A server token renewed by itself

On Kubernetes, or another platform that gives the process an OIDC token, `OidcTokenProvider` exchanges it for a server token of 24 hours and renews it. The source needs an `issuance.oidc` rule, and the pod a projected `serviceAccountToken` whose audience is the collector's host.

It needs the `oidc` feature:

```toml
vapolia-analytics = { version = "1.0", features = ["oidc"] }
```

```rust
use std::sync::Arc;
use vapolia_analytics::{Client, OidcOptions, OidcTokenProvider, OidcTokenType, Options};

let tokens = OidcTokenProvider::new(OidcOptions {
    fallback_token: None, // a fixed token, used while the exchange gives none
    ..OidcOptions::new(
        "https://analytics.example.com/tokens/<sourceName>",
        "/var/run/secrets/analytics/token",
        OidcTokenType::Server { os: "web".to_owned(), build: "2.4.1".to_owned() },
    )
})?;
let client = Client::new(Options {
    token_provider: Some(Arc::new(tokens)),
    ..Options::new("https://analytics.example.com/<sourceName>")
})?;
```

`token_provider` replaces `token`. Nothing is requested before the first event is sent. Events are kept, within `queue_capacity`, while no
token is available, and after a `401` that a new token does not fix. `close` drops those it still cannot send.

To call the read server, use a second provider with `OidcTokenType::Read`: send `token()` as the `Bearer`, and after a `401` call
`invalidate(&token)`, then retry once. `token` returns `None` when it has no token: send no request then. It blocks for the time of an
exchange: in async code, call it through `spawn_blocking` or its equivalent.

### Client address

Under a `token`, the client sends the end client's IP address in `X-Analytics-Client-Address`, one address per request. The collector
checks it against public blocklists, answers `204` and stores nothing when it is listed, and never stores nor logs the header. Without a
token, the header is not sent.

```rust
client.session(install_id, device).with_client_address(address.ip().to_string()).track("game_end", props);
```

An IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) is sent in its IPv4 form. An invalid address is not sent.

## Desktop

Create one `DesktopAnalytics` at launch and keep it for the life of the process. Cloning it is cheap and shares everything.

`app_id` names the directory of the client's files. Changing it later makes every installation a new one.

### Consent and opt-out

[OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md) lists the regime of each country and the
popup each one calls for.

```rust
// Show the welcome popup while the question is unanswered.
if analytics.consent_answer().is_none() {
    show_welcome_popup(analytics.requires_prior_consent()); // whether it asks the question
}

// The two buttons of the popup, and the switch in the settings.
analytics.set_opted_out(false); // accept
analytics.set_opted_out(true); // refuse
```

- Until the answer, where the regime asks first, nothing is written to disk and nothing is sent. `track` holds at most 100 events in memory.
  An acceptance sends them with their original time, without a restart. A refusal, or the end of the process, drops them.
- A refusal forgets the install id, the queue and the spool, in every running process of the app. An acceptance after it starts a new
  installation, which is not a first run.
- A refusal is remembered for 390 days after the last use of the app. The question is then unanswered again.

`requires_prior_consent` comes from the option of the same name. Left `None`, it comes from the region setting and the list in
OBLIGATIONS.md, and it is `true` when the region cannot be read. This default is a convenience and not a legal basis: the choice stays yours.

### Tauri

The client stays on the Rust side. The page calls commands that name what they measure, and holds neither the token nor the URL.

```rust
use std::time::Duration;
use tauri::{Manager, RunEvent, State, WindowEvent};
use vapolia_analytics::{AppOptions, DesktopAnalytics, Options, Props};

#[tauri::command]
fn export_done(analytics: State<DesktopAnalytics>, format: String) {
    analytics.track("export_done", [("format", format)]);
}

/// Whether the page shows the welcome popup, and whether the popup asks the consent question.
#[tauri::command]
fn consent_state(analytics: State<DesktopAnalytics>) -> (bool, bool) {
    (analytics.consent_answer().is_none(), analytics.requires_prior_consent())
}

#[tauri::command]
fn answer_consent(analytics: State<DesktopAnalytics>, accepted: bool) {
    analytics.set_opted_out(!accepted);
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let analytics = DesktopAnalytics::start(Options {
                app: AppOptions::new(app.config().identifier.clone()),
                token: option_env!("ANALYTICS_BUILD_TOKEN").map(str::to_owned),
                is_debug_build: cfg!(debug_assertions),
                ..Options::new("https://analytics.example.com/<sourceName>")
            })?;
            if analytics.is_first_run() {
                analytics.track("first_open", Props::new());
            }
            analytics.track("app_open", Props::new());
            app.manage(analytics);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![export_done, consent_state, answer_consent])
        .build(tauri::generate_context!())
        .expect("the app could not start")
        .run(|app, event| match event {
            RunEvent::WindowEvent { event: WindowEvent::Focused(false), .. } => app.state::<DesktopAnalytics>().background(),
            RunEvent::Exit => {
                let _ = app.state::<DesktopAnalytics>().stop(Duration::from_secs(2));
            }
            _ => {}
        });
}
```

An egui or an iced app keeps the `DesktopAnalytics` in its state, and calls `stop` once its event loop returned.

### Lifecycle

No event common to every desktop tells that an app comes to the foreground or leaves it. The app calls the client:

| When | Call |
|---|---|
| The app starts or comes back to the foreground | `track` with your own `app_open`, if your source declares it |
| The window loses the focus, is minimized or hidden to the tray, or the system goes to sleep | `background()`, which sends what is queued and returns at once |
| The process is about to exit | `stop(timeout)`, which sends what is queued and writes the rest to disk |

### What is stored, and where

The files are in a directory named after `app_id`, under `%LOCALAPPDATA%` on Windows, `~/Library/Application Support` on macOS, and
`$XDG_DATA_HOME` or `~/.local/share` on Linux. `AppOptions::data_directory` replaces the whole path. Starting the client creates none of them.

| File | Content |
|---|---|
| `vapolia-analytics-identity.json` | The install id, a random UUID created by the first event and replaced after 390 days. The date it was created, the date of the first event, and the person's answer. |
| `vapolia-analytics-spool.json` | The events that could not be sent, at most 1000. |
| `*.lock` | Empty files that keep two processes of the app apart. |

Your privacy policy has to name the install id and its lifetime. An uninstaller removes the directory.

The names and the format of the identity file are those of the .NET client on Windows. An app rewritten from .NET keeps its installations
and its refusals when `app_id` is the name of the .NET entry assembly. For any other implementation, `Options::seed_install_id` gives the
id it stored.

Set `AppOptions::storage` to keep the identity elsewhere.

**Several processes.** Processes of the same app share the install id and the answer. Each one has its own spool file, up to 8, and holds a
lock on it. A process that starts takes over the files whose process ended.

**Crash.** An event is on disk about 250 ms after `track`, and the next start sends it. A batch leaves the disk before its request starts: if
the process dies during the request, the batch is lost rather than counted twice.

### Country and time zone

`country` is the region setting of the system: *Country or region* on Windows, *Region* on macOS, `LC_ALL`, `LC_MONETARY` or `LANG` on
Linux. It is never read from the IP address. When the system gives none, the events carry no country and consent is asked first.
`set_country` corrects it.

Each event carries the UTC offset of the system at its time.

### Desktop API

| | |
|---|---|
| `DesktopAnalytics::start(Options) -> Result<DesktopAnalytics, NewClientError>` | Starts the client. |
| `track(name, props)` | Queues one event. |
| `is_opted_out()`, `set_opted_out(bool)` | The opt-out switch. |
| `consent_answer() -> Option<bool>` | `Some(true)` accepted, `Some(false)` refused, `None` not answered. |
| `requires_prior_consent() -> bool` | Whether the regime asks first, whatever the answer. |
| `is_first_run() -> bool` | Decides your own `first_open`. It turns false with the first event accepted. |
| `first_seen() -> Option<SystemTime>` | When the installation was first measured, kept when the id is replaced. |
| `install_age_bucket(first_seen, now)` | `0`, `1-7`, `8-30`, `31-90` or `90+` days, for your own context. |
| `install_id() -> Option<String>` | The current id, for a support screen. `None` when opted out or in an excluded country. |
| `seed(&InstallSeed) -> bool` | Adopts an installation measured by another implementation, once. |
| `country()`, `set_country(Option<String>)` | The detected country, and its correction. |
| `background()`, `flush(timeout)`, `stop(timeout)` | See [Lifecycle](#lifecycle). |
| `stats() -> Stats` | The same counters as the server client. |

With `is_debug_build`, `start` returns a client that measures nothing: it is opted out, and the question counts as answered.

## Options

`Options` has the names of the other clients:

| Option | Default |
|---|---|
| `ingestion_url` (`https://baseUrl/sourceName`) | required |
| `token` | none. `Debug` never shows it. |
| `token_provider` | none. It replaces `token`. |
| `is_debug_build` | `false` |
| `excluded_countries` | empty |
| `context` | none |
| `requires_prior_consent`, desktop | from the region setting |
| `seed_install_id`, desktop | none |
| `app.app_id`, desktop | required, unless `app.data_directory` is set |
| `app.data_directory`, `app.storage`, `app.time_zone`, desktop | from the system |
| `advanced.flush_interval` | 30 s |
| `advanced.max_events_per_window` | 0 (disabled) for a server, 30 for a desktop app |
| `advanced.rate_window` | 60 s |
| `advanced.batch_size` | 100, the collector's ceiling |
| `advanced.queue_capacity` | 4000 |
| `advanced.max_attempts` | 3 |
| `advanced.request_timeout` | 10 s |
| `advanced.transport` | the built-in HTTP client |
| `advanced.logger`, `advanced.on_error`, `advanced.now` | none |
| `advanced.spool_path`, desktop | in the data directory |
| `advanced.spool_capacity`, desktop | 1000. Zero disables the spool. |
| `advanced.install_id_lifetime`, desktop | 390 days, which is also the maximum |
| `advanced.opt_out_lifetime`, desktop | 390 days |

`on_error` receives `(error, reason, permanent)` on every loss and every retry, next to the log.

The built-in HTTP client trusts the Mozilla root certificates, reads the proxy from the environment and follows no redirect. Implement
`Transport` for a private certificate authority or to reuse your own HTTP client.

A property or a context value is a string, a number or a boolean. `Props::new().with(key, value)` mixes them, and an array such as
`[("mode", "duel")]` is enough when they have one type. At most 12 keys are kept, in alphabetical order.

## Failure behaviour

Measurement must never fail an action of the app, so nothing here surfaces an error to the caller:

- **Full queue**: the newest event is dropped and `track` returns. Counted in `dropped`.
- **5xx, network error, 429**: retried up to `max_attempts`, honouring `Retry-After` up to 5 s. A server then drops the events. A desktop app
  keeps them for the next flush and for the next start.
- **401, 404 and other 4xx**: dropped without a retry, and reported as permanent.
- **No token from `token_provider`**: kept for the next flush, within `queue_capacity`.
- **Events older than 7 days**: dropped before being sent. The collector refuses them anyway.
- **A panic in your callbacks or your transport**: contained. The client goes on.
- **An identity file that cannot be read**: it may hold a refusal, so nothing is measured until the person answers again.

The collector limits the rate per client address, and a server is one address for all its users. A server token gives it a limit of its own.
Never put a server token in a desktop app: whoever extracts it spends the quota of the server. A desktop app carries a build token.

## What this client cannot check for you

- On a server, the install id must be the random id the device generated. A user id, a session id, or a hash of either would create the
  join to a person that the whole design avoids: see
  [OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md).
- The country is the region setting of the device. Never geolocate the client address.
- `excluded_countries` is empty by default: pass the list that applies to your app. The client refuses these countries, and so does the
  collector.
- The privacy policy, the welcome popup and the opt-out switch are the app's.

## Tests

```bash
cd clients/rust && cargo test --all-features
```
