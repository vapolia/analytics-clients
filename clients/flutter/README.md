# Flutter client

A Dart client for the collector (`POST {endpoint}/{source}`), for Flutter apps on iOS and Android.

## Summary

```dart
import 'package:vapolia_analytics/vapolia_analytics.dart';

// once, as early as possible
// context: what is true of the installation, read again for every event
await Analytics.start(AnalyticsOptions(
  ingestionUrl: Uri.parse('https://analytics.example.com/<sourceName>'),
  context: () => {'plan': user.plan},
));

// your own opens: the client names no event
if (Analytics.isFirstRun) Analytics.track('first_open');
Analytics.onForeground = () => Analytics.track('app_open'); // the launch included

// anywhere
Analytics.track('game_end', {'result': 'win', 'moves': 34});

// the opposition switch, in the settings screen
await Analytics.setOptedOut(true);
```

The client generates and renews the installation id, reads the region setting, sends in the background, and writes the queue to
storage a few hundred milliseconds after an event, so the next launch sends what a killed process left.

**It emits no event of its own.** `first_open` and `app_open` are yours to name and to place, from `isFirstRun` and `onForeground`
as above.

- `track` never blocks, never throws, never reports an error. Losses show up in `Analytics.stats`.
- Events tracked before `start` completes are held, at most 100, and sent under the id once storage has answered.
- Read `isFirstRun` after `start` completes and before the first `track`: it turns false with the first measured event.
- Event names and property keys must be on the source's whitelist in the collector's configuration. The collector drops anything else
  silently.
- Before you ship, follow [OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md): the
  welcome popup, the privacy policy, the store declarations and the excluded countries.

## Install

```yaml
dependencies:
  vapolia_analytics: ^1.0.0
```

It needs Flutter 3.24 or later, and depends on `shared_preferences` only.

**Android**: the release build needs the network permission in `android/app/src/main/AndroidManifest.xml`. The Flutter template declares
it for the debug and profile builds only.

```xml
<uses-permission android:name="android.permission.INTERNET" />
```

**iOS**: this package holds no native code and therefore no privacy manifest. `shared_preferences` declares its use of `UserDefaults`
in its own. Declare the collected data in your app's `PrivacyInfo.xcprivacy`: *Product Interaction*, not linked to the user, not used for
tracking, for the *Analytics* purpose.

**Web**: not supported. An app that also targets the web compiles, and `start` logs a line and measures nothing there. Desktop is not
tested.

An app that has its own key/value store passes it as `advanced.storage`. It implements `AnalyticsStorage`: `getItem`, `setItem` and
`removeItem`.

Call `start` from the main isolate only. Two clients on the same storage would overwrite each other's unsent events.

## What it does for you

| | |
|---|---|
| Installation id | A random v4 UUID in `UserDefaults` on iOS and in the app's preferences DataStore on Android, created by the first event and renewed after 390 days. A device backup can restore it. **Not** in the Keychain, where it would outlive the installation. |
| `isFirstRun` | Whether the installation has never been measured, so *your* `first_open` fires once. It is stored apart from the id: a renewal is not a new install. |
| `onForeground` / `onBackground` | The lifecycle the client already listens to. `onForeground` fires for the launch too, and a launch raised before you set the handler is handed to it. A process started in the background fires it only when the app is opened. |
| Country | The **region setting**, never a geolocation. It is the only thing the body says about the device. The platform and the build come from the `Authorization` token: see the [contract](https://github.com/vapolia/analytics-clients/blob/main/clients/README.md#payload). |
| Time zone | Each event carries the device offset in minutes east of UTC (`tz`), read at the instant of the event, apart from its UTC `ts`. |
| Spool | The unsent queue is in storage ~500 ms after an event. The next launch reads it back once. |

## API

| | |
|---|---|
| `start(options)` | Starts the client. A second call keeps the first configuration. Throws an `ArgumentError` when `ingestionUrl` is not `https://baseUrl/sourceName`. |
| `track(name, [props])` | A value is a string (≤64 chars), a finite number or a boolean. An enum is stored by name, a `DateTime` as UTC text. Max 12 per event. |
| `flush()` | Sends what is queued. |
| `setOptedOut(value)` / `isOptedOut` | The right of opposition. Before any answer it follows `requiresPriorConsent`. Opting out drops the queue and forgets the id. |
| `consentAnswer` | True accepted, false refused, null not answered yet. Null until `start` completes. |
| `requiresPriorConsent` | Whether the regime asks first, whatever the person answered. |
| `localeRequiresPriorConsent(locale)` | The default for `requiresPriorConsent`, from a BCP-47 tag. |
| `installId` | The current id, for a support screen. Null when opted out. |
| `isFirstRun`, `onForeground`, `onBackground` | What an app needs to name its own opens. |
| `firstSeen`, `installAgeBucket(firstSeen)` | The installation's age, in buckets, for a whitelisted `context` key. |
| `country` | The detected region. Set it to correct the detection. |
| `stats` | `accepted` / `rejected` / `dropped` / `sent` / `requests`. |
| `stop()` | One last flush, then the client stops. Rarely needed. |

`AnalyticsOptions` has the names and the defaults of the .NET client: `ingestionUrl` (required), `token`, `seedInstallId`, `isDebugBuild`,
`requiresPriorConsent`, `excludedCountries`, `context`, and the rest under `advanced` and `app`.

`advanced`: `flushInterval` (30 s), `maxEventsPerWindow` (30), `rateWindow` (60 s), `batchSize` (100, the collector's ceiling),
`queueCapacity` (4000), `maxAttempts` (3), `requestTimeout` (10 s), `spoolCapacity` (1000, zero disables the spool), `spoolDebounce`
(500 ms), `installIdLifetime` and `optOutLifetime` (390 days each), `storage`, `logger`, `onError` (`(error, reason, permanent)`, called on
losses next to the log). `app`: `flushesOnBackground` (true).

### A build that measures nothing

```dart
import 'package:flutter/foundation.dart';

AnalyticsOptions(ingestionUrl: url, isDebugBuild: kDebugMode)
```

### The build token

A source that requires one refuses any batch without it. Pass it at build time:

```bash
flutter build appbundle --dart-define=ANALYTICS_TOKEN=$BUILD_TOKEN
```

```dart
AnalyticsOptions(ingestionUrl: url, token: const String.fromEnvironment('ANALYTICS_TOKEN'))
```

### Migrating from another SDK

`seedInstallId` hands over the id the previous SDK stored. The client asks for it at start when it has never measured this installation, and
keeps it with its dates. It must be a random id: never an account id, nor a device id.

```dart
seedInstallId: () async {
  final id = await oldStore.read('install_id');
  return id == null
      ? null
      : InstallSeed(installId: id, issuedAt: await oldStore.issuedAt(), firstSeen: await oldStore.firstSeen());
},
```

## requiresPriorConsent and isOptedOut

Depending on the country, consent may need to be given before the client starts collecting data. This is controlled by the
`requiresPriorConsent` option. Which countries require this prior consent, and what the popup says, are in
[OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md).
This option is only used while the person has not answered, which `consentAnswer` reports as null.

When `requiresPriorConsent` is null, the client answers with a built-in default, as a convenience.
**That default must not be taken as a legal basis: the choice stays yours, and so does the liability for it.**

```dart
await Analytics.start(AnalyticsOptions(
  ingestionUrl: url,
  excludedCountries: {'KR'},
  requiresPriorConsent: null, // or your own choice
));

// show the popup while the question is unanswered, with the question if the regime asks first
if (Analytics.consentAnswer == null) {
  showWelcomePopup(asksConsent: Analytics.requiresPriorConsent);
}

// the popup's two buttons
Future<void> onAccept() => Analytics.setOptedOut(false);
Future<void> onRefuse() => Analytics.setOptedOut(true);
```

Until the answer, every `track` is held in memory, at most 100 events, and nothing is written or sent. An acceptance sends them with their
original time, without a restart. They count in the rate window when they are tracked, not when they are sent. A refusal, or the end of the process before any answer, drops them. The app tracks its `first_open` and `app_open` the same way in every regime and
sends nothing again after the answer. Once the person has refused, every `track` is dropped.

A refusal is remembered for 390 days from the last start. After that, the question is unanswered again.

With `requiresPriorConsent` left null, an app that has no popup yet collects nothing in the countries that require prior consent.

## Failure behaviour

- **Full queue or saturated rate window**: the newest event is dropped, `track` returns. Counted in `dropped`.
- **5xx, network error, 429**: retried up to `maxAttempts`, honouring `Retry-After` up to 5 s, then **kept** for the next flush.
- **401, 404 and other 4xx**: dropped without a retry. A `401` means the build token is missing, expired or revoked. A `404` means the
  source is unknown.
- **Events older than 7 days**: dropped before being sent. The collector refuses them.
- **Process killed**: the spool goes out on the next launch. A batch the collector accepted just before the process died goes out twice.
- **Unreadable storage**: nothing is measured until the next start, because the storage may hold a refusal.

When the app goes to the background, the client writes the queue to storage, then sends it. The system suspends the Dart isolate shortly
after, which can cut the request: the events then leave at the next flush.

## What this client cannot check for you

- Event names, property keys and context keys are whitelisted on the collector. A typo is not an error, it is silence.
- A context value must stay a bucket, never a birth date, an account id, or anything derived from one.
- `excludedCountries` is empty by default: pass the list that applies to your app. The client stores and sends nothing there.
- `SharedPreferencesAsync().clear()` without an `allowList` also erases the person's refusal. Keep the keys starting with
  `vapolia.analytics.`.
- The privacy policy, the store declarations, the opposition switch and the list of excluded countries are the app's obligations: see
  [OBLIGATIONS.md](https://github.com/vapolia/analytics-clients/blob/main/clients/OBLIGATIONS.md).

## Build and test

```bash
flutter pub get
dart format .
flutter analyze
flutter test     # no emulator, no simulator, no network
```
