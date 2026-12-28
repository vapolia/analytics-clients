import 'dart:async';
import 'dart:math';

import 'clean.dart';
import 'storage.dart';

/// Where the client's own failures go.
abstract interface class AnalyticsLogger {
  void warn(String message, [Object? error]);
  void error(String message, [Object? error]);
}

/// Receives every loss reported by the client.
///
/// [error] is the transport or storage error, or null when the loss has none.
/// [permanent] is false when a later flush sends the events, or when the loss comes from a passing saturation.
typedef AnalyticsErrorHandler = void Function(
  Object? error,
  String reason,
  bool permanent,
);

/// Client configuration. Only [ingestionUrl] is required.
final class AnalyticsOptions {
  const AnalyticsOptions({
    required this.ingestionUrl,
    this.token,
    this.seedInstallId,
    this.isDebugBuild = false,
    this.requiresPriorConsent,
    this.excludedCountries = const {},
    this.context,
    this.advanced = const AnalyticsAdvancedOptions(),
    this.app = const AnalyticsAppOptions(),
  });

  /// The collector's ingestion URL, `https://baseUrl/sourceName`.
  final Uri ingestionUrl;

  /// The build token of this binary, sent as `Authorization: Bearer`.
  final String? token;

  /// The identity of this installation when another SDK created it. Read at start, and only when this client has none.
  final FutureOr<InstallSeed?> Function()? seedInstallId;

  /// True measures nothing at all until the process restarts. Set it from the build configuration, `kDebugMode` for example.
  /// The person's own switch is `Analytics.setOptedOut`.
  final bool isDebugBuild;

  /// What `Analytics.isOptedOut` answers while the person has not answered. True sends nothing and stores nothing until the welcome
  /// popup calls `Analytics.setOptedOut(false)`.
  ///
  /// Null reads the device locale and answers from `localeRequiresPriorConsent`.
  final bool? requiresPriorConsent;

  /// ISO 3166-1 alpha-2 countries excluded from the collection. A copy of the collector's own list.
  final Set<String> excludedCountries;

  /// What is true of the installation for a whole batch, asked for again at every event. Every key must be on the source's
  /// `context` whitelist.
  final Map<String, Object?>? Function()? context;

  /// Uncommon options.
  final AnalyticsAdvancedOptions advanced;

  /// Uncommon apps-only options.
  final AnalyticsAppOptions app;

  /// The app's name on the collector: the last segment of [ingestionUrl].
  String get source => ingestionUrl.pathSegments
      .lastWhere((s) => s.isNotEmpty, orElse: () => '');

  /// The same options, with every advanced value in its range.
  AnalyticsOptions normalized() => AnalyticsOptions(
        ingestionUrl: ingestionUrl,
        token: token,
        seedInstallId: seedInstallId,
        isDebugBuild: isDebugBuild,
        requiresPriorConsent: requiresPriorConsent,
        excludedCountries: excludedCountries,
        context: context,
        advanced: advanced.normalized(),
        app: app,
      );
}

/// Uncommon options. The defaults are the same in every client.
final class AnalyticsAdvancedOptions {
  const AnalyticsAdvancedOptions({
    this.flushInterval = const Duration(seconds: 30),
    this.maxEventsPerWindow = 30,
    this.rateWindow = const Duration(minutes: 1),
    this.batchSize = maxEventsPerBatch,
    this.queueCapacity = 4000,
    this.maxAttempts = 3,
    this.requestTimeout = const Duration(seconds: 10),
    this.spoolCapacity = 1000,
    this.spoolDebounce = const Duration(milliseconds: 500),
    this.installIdLifetime = const Duration(days: 390),
    this.optOutLifetime = const Duration(days: 390),
    this.storage,
    this.logger,
    this.onError,
  });

  /// How long events are buffered before they go out.
  final Duration flushInterval;

  /// Max events accepted per [rateWindow]. Beyond it, everything is dropped until the window ends. Zero disables it.
  final int maxEventsPerWindow;

  /// The fixed window [maxEventsPerWindow] counts in.
  final Duration rateWindow;

  /// Max events per request, 100 at most.
  final int batchSize;

  /// Max events that can wait to be sent. Beyond it, `track` drops the event.
  final int queueCapacity;

  /// Max attempts to send a batch during one flush. Events still unsent are kept for the next flush, until they are 7 days old.
  final int maxAttempts;

  /// Timeout of one request.
  final Duration requestTimeout;

  /// Events kept in storage across a restart. Zero disables the spool.
  final int spoolCapacity;

  /// How long after an event the queue is written to storage. Same role as `spoolDebounceMs` in the JS client.
  final Duration spoolDebounce;

  /// 13 months minus a margin for clock drift. The id is renewed at that age, with no extension.
  final Duration installIdLifetime;

  /// How long a refusal is remembered. It is refreshed at every start.
  final Duration optOutLifetime;

  /// Where the installation id, the consent answer and the unsent events are kept. `shared_preferences` when null.
  final AnalyticsStorage? storage;

  /// Nothing is logged when null.
  final AnalyticsLogger? logger;

  /// Called on every loss, next to the log.
  final AnalyticsErrorHandler? onError;

  /// Replaces every value outside its range by the nearest bound or the default, and logs each one.
  AnalyticsAdvancedOptions normalized() {
    const defaults = AnalyticsAdvancedOptions();

    T check<T>(String name, T value, bool valid, T used) {
      if (valid) return value;
      logger?.warn('analytics: $name = $value is out of range, using $used');
      return used;
    }

    return AnalyticsAdvancedOptions(
      flushInterval: check(
        'flushInterval',
        flushInterval,
        flushInterval > Duration.zero &&
            flushInterval <= const Duration(days: 30),
        defaults.flushInterval,
      ),
      maxEventsPerWindow: maxEventsPerWindow,
      rateWindow: check(
        'rateWindow',
        rateWindow,
        rateWindow > Duration.zero,
        defaults.rateWindow,
      ),
      batchSize: check(
        'batchSize',
        batchSize,
        batchSize >= 1 && batchSize <= maxEventsPerBatch,
        batchSize.clamp(1, maxEventsPerBatch),
      ),
      queueCapacity: check(
        'queueCapacity',
        queueCapacity,
        queueCapacity >= 1,
        defaults.queueCapacity,
      ),
      maxAttempts: check('maxAttempts', maxAttempts, maxAttempts >= 1, 1),
      requestTimeout: check(
        'requestTimeout',
        requestTimeout,
        requestTimeout > Duration.zero,
        defaults.requestTimeout,
      ),
      spoolCapacity: check(
        'spoolCapacity',
        spoolCapacity,
        spoolCapacity >= 0,
        max(0, spoolCapacity),
      ),
      spoolDebounce: check(
        'spoolDebounce',
        spoolDebounce,
        !spoolDebounce.isNegative,
        defaults.spoolDebounce,
      ),
      installIdLifetime: installIdLifetime,
      optOutLifetime: optOutLifetime,
      storage: storage,
      logger: logger,
      onError: onError,
    );
  }
}

/// Uncommon apps-only options.
final class AnalyticsAppOptions {
  const AnalyticsAppOptions({this.flushesOnBackground = true});

  /// Whether the client writes the queue to storage and sends it when the app goes to the background.
  final bool flushesOnBackground;
}

/// An installation another SDK created: its id and dates, handed over so the switch does not reissue every id at once.
final class InstallSeed {
  const InstallSeed({
    required this.installId,
    required this.issuedAt,
    required this.firstSeen,
  });

  /// The existing id, in canonical UUID form. Anything else is ignored. Never an account id nor a device id.
  final String installId;

  /// When that id was created. The 13-month renewal counts from it.
  final DateTime issuedAt;

  /// When the installation was first measured. It survives every renewal.
  final DateTime firstSeen;
}

/// A snapshot of what the client did since it was started.
final class AnalyticsStats {
  const AnalyticsStats({
    this.accepted = 0,
    this.rejected = 0,
    this.dropped = 0,
    this.sent = 0,
    this.requests = 0,
  });

  /// Queued by `track`.
  final int accepted;

  /// Refused by `track`: opted out, excluded country, unusable event name.
  final int rejected;

  /// Lost: saturated rate window, full queue, event older than the collector accepts, refused request, or opposition.
  final int dropped;

  /// Events the collector answered 2xx for.
  final int sent;

  /// Requests issued, retries included.
  final int requests;

  @override
  String toString() => 'accepted: $accepted, rejected: $rejected, '
      'dropped: $dropped, sent: $sent, requests: $requests';
}

/// The age of an installation in buckets: `0`, `1-7`, `8-30`, `31-90` or `90+`.
///
/// Call it from your `context` with `Analytics.firstSeen`, under a key your source whitelists.
String installAgeBucket(DateTime firstSeen, {DateTime? now}) {
  final days = (now ?? DateTime.now()).difference(firstSeen).inDays;
  if (days < 1) return '0';
  if (days < 8) return '1-7';
  if (days < 31) return '8-30';
  if (days < 91) return '31-90';
  return '90+';
}
