# Go client

A dependency-free Go client for the collector (`POST {endpoint}/{source}`), in two packages:

| Package | For |
|---|---|
| [`clients/go`](#server) | Server-side callers, which pass the install id and the device of their app. |
| [`clients/go/desktop`](#desktop) | Desktop apps on Windows, macOS and Linux (Wails, Fyne...). It holds the install id and the opt-out. |

## Summary

Server:

```go
client, _ := analytics.New(analytics.Options{IngestionUrl: "https://analytics.example.com/<sourceName>"})
defer client.Close(ctx)

session := client.
	For(installID, analytics.Device{Country: "FR"}).
	WithContext(map[string]any{"plan": "free"}) // what the app reported about the installation
session.Track("game_end", map[string]any{"result": "win", "moves": 34})
```

- `Track` never blocks and never returns an error. Events are grouped per (install id, device,
  context), batched, and sent by one background goroutine.
- `installID` is the UUID **the device generated**.
- Event names and property keys must be on the source's whitelist in
  the collector's configuration; anything else is dropped, silently, by
  the collector.
- `Close(ctx)` flushes what is pending. Without it, in-flight events are lost.

Desktop:

```go
client, err := desktop.New(desktop.Options{
	IngestionUrl: "https://analytics.example.com/<sourceName>",
	AppId:        "com.example.myapp",
})
defer client.Close(ctx)

if client.ConsentAnswer() == nil {
	showWelcomePopup(client.RequiresPriorConsent()) // its buttons call client.SetOptedOut(true or false)
}
if client.IsFirstRun() {
	client.Track("first_open", nil)
}
client.Track("app_open", nil)
```

- Wire `SetOptedOut` to a visible switch in the settings.
- Pass `ExcludedCountries` and, if the source requires it, the build token as `Token`.
- Name the stored id in the privacy policy: see [What is stored](#what-is-stored).

## Install

```bash
go get github.com/vapolia/analytics-clients/clients/go
```

Go 1.24+, standard library only, no cgo.

## Server

An RPC is the usual entry point: the app sends its own install id and device context in the payload,
and the module forwards them. The server has no device context of its own — do not fabricate one.

`first_open` and `app_open` belong to the app, which alone knows an installation's first run and its
returns to the foreground. The server client has no lifecycle and no stored identity: it sends what the app
tells it to. The right of opposition belongs to the app as well — the server client stores nothing to
oppose, so an opposed installation simply stops calling the RPC.

### API

| | |
|---|---|
| `New(Options) (*Client, error)` | Starts the client and its sender. |
| `Track(installID string, device Device, name string, props map[string]any)` | Queues one event. Drops on a full queue rather than blocking. |
| `For(installID, device) Session` → `Session.Track(name, props)` | Same, with the install and device bound once. |
| `ServerSession() Session` | A session for the server's own events. See [Server events](#server-events). |
| `Session.WithClientAddress(ip)` | The end client's IP address. See [Client address](#client-address). |
| `Flush(ctx) error` | Sends what is queued and waits for it. |
| `Close(ctx) error` | One last flush, then stops the sender. Idempotent. |
| `Stats() Stats` | Accepted / Rejected / Dropped / Sent / Requests counters. |

`Options` mirrors the .NET client, which is this repository's reference: `IngestionUrl`
(`https://baseUrl/sourceName`, required), `Token`, `TokenProvider` (see
[A server token renewed by itself](#a-server-token-renewed-by-itself)), `IsDebugBuild`, `ExcludedCountries`, `Context` — and
the rest under `Advanced`:

```go
client, _ := analytics.New(analytics.Options{
	IngestionUrl: "https://analytics.example.com/myapp",
	Token:        os.Getenv("ANALYTICS_TOKEN"),
	Advanced:     analytics.AdvancedOptions{QueueCapacity: 4000, Logger: myLogger},
})
```

`Advanced`: `FlushInterval` (30s), `MaxEventsPerWindow` (**0 here**, disabled — one server process
speaks for every visitor, so a per-process ceiling would throttle a whole site; the mobile clients
default to 30), `RateWindow` (60s), `BatchSize` (100, the collector's ceiling), `QueueCapacity`
(4000), `MaxAttempts` (3), `HTTPClient` (10s timeout — its `Timeout` is this client's
`RequestTimeout`), `Logger`, `OnError` (`(err, reason, permanent)`, called on every loss next to the
log), `Now`.

There is no `SpoolPath`, `SpoolCapacity`, `InstallIdLifetime`, `OptOutLifetime` or `SeedInstallId`
in the server client: a server has no installation of its own, and no process death worth spooling across. The names
that *are* here are the ones the other clients use.

`Device` is `Country` alone — the region setting the app reported, never derived from the client
address. The platform, the build, the OS version, the device class and the store come from the
`Authorization` token; see the [contract](https://github.com/vapolia/analytics-clients/blob/main/clients/README.md#payload). It stays comparable, so it can key
the batching.

What is true of the *installation* — a plan, a finished tutorial, an install-age bucket — is the batch
context: `Session.WithContext(map[string]any{...})`, or `Client.TrackContext(...)`. Its keys are
whitelisted per source under `context:`, exactly like property keys, and it is part of the batch key:
two contexts never share a request. The server has none of this of its own — the app sends it in the
RPC payload, like the install id and the device.

A server knows no time zone of its users either: `Session.WithTimeZone(minutes)` sends the offset its app or page reported, in minutes east of UTC, with each event. An offset outside UTC−12:00..UTC+14:00 is dropped.

### Server events

What happens on the server's own side, a season closed or a wake-up sent, carries no install id and needs a server token:

```go
client.ServerSession().Track("season_closed", nil)
```

These events belong to no installation: never put a player's install id in their properties. Without `Options.Token` nor
`Options.TokenProvider`, the client refuses them and counts them in `Rejected`.

### A server token renewed by itself

On Kubernetes, or another platform that gives the process an OIDC token, `OidcTokenProvider` exchanges it for a server token of 24 hours and renews it. The source needs an `issuance.oidc` rule, and the pod a projected `serviceAccountToken` whose audience is the collector's host.

```go
tokens, err := analytics.NewOidcTokenProvider(analytics.OidcOptions{
	TokenUrl:      "https://analytics.example.com/tokens/<sourceName>",
	OidcTokenPath: "/var/run/secrets/analytics/token",
	Type:          analytics.OidcTokenServer,
	Os:            "web",
	Build:         "2.4.1",
	FallbackToken: "", // a fixed token, used while the exchange gives none
	Logger:        myLogger,
})
if err != nil {
	return err
}
client, err := analytics.New(analytics.Options{
	IngestionUrl:  "https://analytics.example.com/<sourceName>",
	TokenProvider: tokens,
})
```

`TokenProvider` replaces `Token`. Nothing is requested before the first event is sent. Events are kept, within `QueueCapacity`, while no token is available, and after a `401` that a new token does not fix. `Close` drops those it still cannot send.

To call the read server, use a second provider with `OidcTokenRead`: send `Token(ctx)` as the `Bearer`, and after a `401` call `Invalidate(token)`, then retry once. `Token` returns an error when it has no token: send no request then.

### Client address

Under a `Token`, the client sends the end client's IP address in `X-Analytics-Client-Address`, one address per request. The collector checks it against public blocklists, answers `204` and stores nothing when it is listed, and never stores nor logs the header. Without a token, the header is not sent.

In a Nakama RPC, the address is in the context:

```go
ip, _ := ctx.Value(runtime.RUNTIME_CTX_CLIENT_IP).(string)
client.For(installID, device).WithClientAddress(ip).Track("game_end", props)
```

An IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) is sent in its IPv4 form. An invalid address is not sent.

### Failure behaviour

Measurement must never fail a game action, so nothing here surfaces an error to the caller:

- **Full queue** — the newest event is dropped, `Track` returns. Counted in `Stats().Dropped`.
- **5xx, network error, 429** — retried up to `MaxAttempts`, honouring `Retry-After`, then dropped.
  Backoff is capped at 5s because the sender shares the goroutine that drains the queue.
- **404 / 4xx** — permanent (unknown source, malformed payload); dropped without a retry and logged
  through `Logger`.
- **No token from `TokenProvider`** — kept for the next flush, within `QueueCapacity`.
- **Events older than 7 days** — dropped before being sent; the collector refuses them anyway.

Rate limiting is per client address, and a game server is one address for all its players: the
collector's default is 60 requests per minute per pod. Batching is what keeps this within reach —
100 events per request, one request per (install, device) group — so prefer a larger `FlushInterval`
over a smaller one, and raise `RateLimit:PermitsPerWindow` if a server legitimately needs more.

### What the server client cannot check for you

- `installID` must be the device's own rotated random id. A user id, a session id, or a hash
  of either would create the join to a person that the whole design avoids — see [OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md).
- `Country` is the device's region setting. Never geolocate the client address.
- `excludedCountries` is empty by default: pass the list that applies to your app. What is in it is
  refused here as well as by the collector — see [OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md).

## Desktop

The package `desktop` measures one installation. It emits no event of its own: the app names
`first_open` and `app_open`.

### Wails

Keep the client on the Go side and bind methods of the app, so the page never sees the token, the
install id or the ingestion URL. The page calls `Track("game_end", {result: "win"})` through the
generated binding.

```go
type App struct{ analytics *desktop.Client }

func (a *App) startup(ctx context.Context) {
	client, err := desktop.New(desktop.Options{
		IngestionUrl:      "https://analytics.example.com/<sourceName>",
		AppId:             "com.example.myapp",
		Token:             buildToken, // set by the build: -ldflags "-X main.buildToken=..."
		IsDebugBuild:      debugBuild, // a constant set by a build tag
		ExcludedCountries: []string{"KR"},
	})
	if err != nil {
		log.Println(err) // a nil client drops everything
	}
	a.analytics = client

	if client.IsFirstRun() {
		client.Track("first_open", nil)
	}
	client.Track("app_open", nil)
}

func (a *App) shutdown(context.Context) {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	_ = a.analytics.Close(ctx)
}

// Bound to the page.
func (a *App) Track(name string, props map[string]any) { a.analytics.Track(name, props) }
func (a *App) AsksWelcome() bool                       { return a.analytics.ConsentAnswer() == nil }
func (a *App) AsksConsent() bool                       { return a.analytics.RequiresPriorConsent() }
func (a *App) IsOptedOut() bool                        { return a.analytics.IsOptedOut() }
func (a *App) SetOptedOut(value bool) error            { return a.analytics.SetOptedOut(value) }

// Called by the page on visibilitychange.
func (a *App) Visible(visible bool) {
	if visible {
		a.analytics.OnForeground()
	} else {
		a.analytics.OnBackground()
	}
}
```

Pass `startup` and `shutdown` as `OnStartup` and `OnShutdown` of `options.App`, and the app in `Bind`.

### Desktop API

| | |
|---|---|
| `New(Options) (*Client, error)` | Starts the client and its sender. Writes no install id. |
| `Track(name, props)` | Queues one event with the context, the time and the time zone of the device. |
| `IsOptedOut()`, `SetOptedOut(bool) error` | The opposition. The error means the answer could not be stored: a refusal then holds until the process ends. |
| `ConsentAnswer() *bool`, `RequiresPriorConsent() bool` | The answer, nil while there is none, and whether the popup asks the question. |
| `IsFirstRun()`, `FirstSeen()` | Whether the installation was never measured, and the date of its first event. An id renewal changes neither. |
| `InstallId()` | The id, for an app that passes it to its own server. Creates it if needed. |
| `Seed(InstallSeed) bool`, `Options.SeedInstallId` | Adopts the id an app used before this client. |
| `Country()`, `SetCountry(string)` | The region setting, and its correction by the app. |
| `OnBackground()`, `OnForeground()` | Send what is queued without waiting. See [Lifecycle](#lifecycle). |
| `Flush(ctx)`, `Close(ctx)`, `Stats()` | As in the server client. `Close` also leaves the unsent events on disk. |

`Options`: `IngestionUrl`, `AppId`, `Token`, `SeedInstallId`, `IsDebugBuild`, `RequiresPriorConsent`,
`ExcludedCountries`, `Context`, and under `Advanced`:

| Option | Default |
|---|---|
| `FlushInterval`, `RateWindow`, `BatchSize`, `QueueCapacity`, `MaxAttempts` | 30s, 60s, 100, 4000, 3 |
| `MaxEventsPerWindow` | 30. Negative disables it. |
| `SpoolCapacity` | 1000. Negative disables the spool. |
| `InstallIdLifetime`, `OptOutLifetime` | 390 days |
| `DataDirectory` | The app's folder: see [What is stored](#what-is-stored). |
| `SpoolPath`, `Storage` | A file in that folder. `Storage` replaces the one holding the id and the answer. |
| `HTTPClient` | A client with a 10s timeout. Its `Timeout` is this client's `RequestTimeout`. |
| `Logger`, `OnError`, `Now` | As in the server client. |

With `IsDebugBuild`, `New` returns a client that measures nothing and touches no file.
`IsOptedOut()` then answers true, and `ConsentAnswer()` false, so no popup is shown.

### Consent and opt-out

`RequiresPriorConsent` applies while the person has not answered. Left nil, it is computed at start
from the language and the region of the system, with the list in [OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md).
**That default must not be taken as a legal basis: the choice stays yours, and so does the liability for it.**

| Answer | Effect |
|---|---|
| None, consent required | Up to 100 events wait in memory. Nothing is written or sent. |
| None, consent not required | Measured. |
| `SetOptedOut(false)` | Applies without a restart. The waiting events leave with their original time. |
| `SetOptedOut(true)` | Forgets the id and every unsent event. A request already on the network completes. |

A refusal is remembered for 390 days after the last use of the app, then the question is asked again.
Accepting after a refusal starts another installation, and `IsFirstRun` stays false.

### What is stored

The folder is named after `AppId`, in `%LOCALAPPDATA%` on Windows, `~/Library/Application Support` on
macOS, and `$XDG_DATA_HOME` or `~/.local/share` on Linux.

| File | Content |
|---|---|
| `vapolia-analytics-identity.json` | A random UUID created by the first event and renewed after 390 days, its dates, and the answer. Never derived from the machine or the user. |
| `vapolia-analytics-spool.json`, `.json.1` to `.json.7` | The unsent events, one file per running process. |
| `*.lock` | Empty. |

Uninstalling the app leaves this folder unless the uninstaller deletes it.

### Unsent events

- Each event is written to disk by the sender as soon as it is queued, and stays there while the
  collector is unreachable. The oldest 1000 are kept, for 7 days.
- A batch leaves the disk before its request. A crash during the request loses the batch rather than
  sending it twice.
- After a failed request, the other batches wait for the next flush.
- A `401`, a `404` or another `4xx` except `429` drops the batch.

Several processes of one app share the id and the answer. Each writes its own spool file, under a lock
the system releases when the process ends, and the next start sends the files of the ended ones.
Beyond 8 processes at once, the next ones keep their unsent events in memory only. A refusal given in
one process applies in the others at their next event or flush.

### Lifecycle

Desktop systems share no foreground event, so the app calls:

- `OnBackground()` when its window is hidden, minimized or loses the focus.
- `OnForeground()` when the window comes back, next to its own `app_open`.
- `Close(ctx)` before exiting. When `ctx` expires, the request in progress is cancelled and its events
  go back to disk.

### Region and time zone

| System | Source | Limits |
|---|---|---|
| Windows | The "Country or region" setting and the display language. | Before Windows 10 1709, the region of the formats. |
| macOS | `defaults read -g AppleLocale`, run once per process. | The language is the one of the formats. If the command fails, the environment as on Linux, which an app started from the Finder does not have. |
| Linux | `LC_ALL`, `LC_MONETARY`, `LANG` for the region. `LC_ALL`, `LC_MESSAGES`, `LANG` for the language. | The environment of the process: a service or a container often has `C`, which names no region. |

When the region cannot be read, the client asks for consent first and sends no `country`, so
`ExcludedCountries` excludes nothing. An app that knows the country calls `SetCountry` before the first
`Track`, and sets `RequiresPriorConsent`, which `SetCountry` does not change. Never use the IP address.

Each event carries the UTC offset of the device at its time. Go reads the time zone of the system once
per process: a zone changed while the app runs applies after a restart.

## Tests

```bash
cd clients/go && go test ./...
```

## Versioning

There is no registry: the module proxy reads the repository, so a release is a tag and there is no
workflow. The module lives in a subdirectory, so Go requires the tag to carry that path — with the
module path of `go.mod` as it stands:

```bash
git tag clients/go/v1.0.1 && git push origin clients/go/v1.0.1
```

A pre-release is the same thing with a suffix. `@latest` skips pre-releases, so a consumer names it:

```bash
go get github.com/vapolia/analytics-clients/clients/go@v1.1.0-beta.1
```

The repository is public, which the module proxy requires: a tag is distributed as soon as it is
pushed, with no gate.
