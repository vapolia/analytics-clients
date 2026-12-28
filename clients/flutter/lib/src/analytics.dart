import 'dart:async';

import 'package:flutter/widgets.dart';

import 'client.dart';
import 'consent.dart';
import 'device.dart';
import 'options.dart';
import 'platform.dart';
import 'storage.dart';

/// The entry point: one call at startup, one call per event.
///
/// ```dart
/// await Analytics.start(AnalyticsOptions(
///   ingestionUrl: Uri.parse('https://analytics.example.com/<sourceName>'),
/// ));
/// Analytics.track('game_end', {'result': 'win', 'moves': 34});
/// ```
///
/// It holds the installation id, the consent answer and the sender, and emits no event of its own. Use [isFirstRun] and
/// [onForeground] to place your own `first_open` and `app_open`.
abstract final class Analytics {
  static AnalyticsClient? _client;
  static bool _isDebugBuild = false;
  static bool _hasWarned = false;

  static String? _country;
  static bool _isCountrySet = false;

  static void Function()? _onForeground;
  static bool _isForegroundPending = false;

  /// Replaces the client built by [start].
  @visibleForTesting
  static AnalyticsClient? Function(AnalyticsOptions options)? debugCreateClient;

  /// Starts the client. Call it once, as early as possible: a second call keeps the first configuration.
  ///
  /// It completes once storage has been read. Events tracked meanwhile are held, and [consentAnswer], [isOptedOut] and [isFirstRun]
  /// are meaningful from then on only. Throws an [ArgumentError] when the ingestion URL is not `https://baseUrl/sourceName`.
  static Future<void> start(AnalyticsOptions options) async {
    if (options.isDebugBuild) {
      _isDebugBuild = _client == null;
      return;
    }
    if (_client case final running?) return running.start();

    final url = options.ingestionUrl;
    if (!(url.isScheme('https') || url.isScheme('http')) ||
        url.host.isEmpty ||
        options.source.isEmpty) {
      throw ArgumentError.value(
        url,
        'ingestionUrl',
        'must be https://baseUrl/sourceName',
      );
    }

    _isDebugBuild = false;
    // The storage plugin and the lifecycle need the binding.
    WidgetsFlutterBinding.ensureInitialized();
    final client = (debugCreateClient ?? _createClient)(options.normalized());
    if (client == null) {
      debugPrint('[analytics] the web is not supported: nothing is measured');
      return;
    }

    if (_isCountrySet) client.country = _country;
    client.onForeground = _raiseForeground;
    client.onBackground = _raiseBackground;
    _client = client;
    await client.start();
  }

  static AnalyticsClient? _createClient(AnalyticsOptions options) {
    final segments = options.ingestionUrl.pathSegments;
    final transport = createTransport(
      // Without the trailing slash, which the collector does not route.
      options.ingestionUrl
          .replace(pathSegments: segments.where((s) => s.isNotEmpty)),
      timeout: options.advanced.requestTimeout,
      token: options.token,
    );
    if (transport == null) return null;

    return AnalyticsClient(
      options,
      storage: options.advanced.storage ?? SharedPreferencesStorage(),
      transport: transport,
      country: DeviceProbe.currentRegion(),
      locale: DeviceProbe.currentLocale(),
    );
  }

  /// Queues one event. Never blocks, never throws, never reports an error: [stats] counts the losses.
  ///
  /// [name] and every key of [props] must be on the source's whitelist. A value is a string of at most 64 characters, a finite number
  /// or a boolean. An enum is stored by name and a [DateTime] as UTC text.
  static void track(String name, [Map<String, Object?>? props]) {
    final client = _client;
    if (client != null) {
      client.track(name, props);
    } else if (!_isDebugBuild && !_hasWarned) {
      _hasWarned = true;
      debugPrint(
        '[analytics] not started: "$name" and the next ones are ignored',
      );
    }
  }

  /// Sends what is queued. Awaiting it is optional.
  static Future<void> flush() async => _client?.flush();

  /// One last flush, then the client stops. What it cannot send stays in storage for the next start.
  static Future<void> stop() async {
    final client = _client;
    _client = null;
    await client?.stop();
  }

  /// The right of opposition. True stops the collection, drops what was not sent and forgets the installation id. False is the
  /// acceptance: it applies at once and sends what was tracked while the question was unanswered.
  ///
  /// Call it after [start]. It completes once the answer is stored.
  static Future<void> setOptedOut(bool value) async {
    final client = _client;
    if (client == null) {
      if (!_isDebugBuild) {
        debugPrint('[analytics] not started: the answer is not recorded');
      }
      return;
    }
    await client.setOptedOut(value);
  }

  /// Whether nothing is measured. Before any answer it follows [requiresPriorConsent]. True while the client is not started.
  static bool get isOptedOut => _client?.isOptedOut ?? true;

  /// The person's answer to the consent question: true accepted, false refused, null not answered yet. Show the welcome popup while
  /// it is null. In a debug build it is false, so no popup shows.
  static bool? get consentAnswer =>
      _isDebugBuild ? false : _client?.identity.consentAnswer;

  /// Whether the regime requires consent before anything is stored, whatever the person answered: the option of the same name, or the
  /// regime of the device locale. It decides whether the welcome popup asks the question.
  static bool get requiresPriorConsent =>
      _client?.identity.requiresPriorConsent ??
      (!_isDebugBuild &&
          localeRequiresPriorConsent(DeviceProbe.currentLocale()));

  /// The current installation id, for a support screen. Reading it creates the id when there is none yet. Null when opted out, in an
  /// excluded country or not started.
  static String? get installId => _client?.installId;

  /// Whether this installation has never been measured, which decides your own `first_open`. It turns false with the first event that
  /// is measured, so read it before tracking anything else.
  static bool get isFirstRun {
    final client = _client;
    return client != null && client.isReady && client.identity.isFirstRun;
  }

  /// When this installation was first measured, kept across id renewals. Null before the first event and when opted out.
  static DateTime? get firstSeen => _client?.identity.firstSeen;

  /// What was accepted, refused, lost and sent since the client started.
  static AnalyticsStats get stats => _client?.stats ?? const AnalyticsStats();

  /// ISO 3166-1 alpha-2 country, from the device's region setting. Set it to correct the detection, never from a geolocation.
  static String? get country =>
      _client?.country ??
      (_isCountrySet ? _country : DeviceProbe.currentRegion());

  static set country(String? value) {
    _country = value;
    _isCountrySet = true;
    _client?.country = value;
  }

  /// Called when the app comes to the foreground, the launch included. A launch raised before the handler is set is handed to it at
  /// once. A process started in the background raises it only when the app is opened.
  static void Function()? get onForeground => _onForeground;

  static set onForeground(void Function()? handler) {
    _onForeground = handler;
    if (handler == null || !_isForegroundPending) return;
    _isForegroundPending = false;
    handler();
  }

  /// Called when the app leaves the foreground, before the queue is written and sent.
  static void Function()? onBackground;

  static void _raiseForeground() {
    final handler = _onForeground;
    _isForegroundPending = handler == null;
    handler?.call();
  }

  static void _raiseBackground() {
    _isForegroundPending = false;
    onBackground?.call();
  }

  /// Puts every static back to its initial value.
  @visibleForTesting
  static Future<void> debugReset() async {
    await stop();
    _isDebugBuild = _hasWarned = _isCountrySet = _isForegroundPending = false;
    _country = null;
    _onForeground = onBackground = null;
    debugCreateClient = null;
  }
}
