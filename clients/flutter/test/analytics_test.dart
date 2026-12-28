import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:shared_preferences_platform_interface/in_memory_shared_preferences_async.dart';
import 'package:shared_preferences_platform_interface/shared_preferences_async_platform_interface.dart';
import 'package:vapolia_analytics/src/storage.dart';
import 'package:vapolia_analytics/vapolia_analytics.dart';

import 'support.dart';

/// The static entry point and the lifecycle.
void main() {
  final binding = TestWidgetsFlutterBinding.ensureInitialized();

  late MemoryStorage storage;
  late FakeCollector collector;
  late Clock clock;

  setUp(() {
    storage = MemoryStorage();
    collector = FakeCollector();
    clock = Clock();
    binding.resetInternalState();
    Analytics.debugCreateClient = (options) => createClient(
          storage: storage,
          collector: collector,
          clock: clock,
          requiresPriorConsent: options.requiresPriorConsent ?? false,
          excludedCountries: options.excludedCountries,
          advanced: options.advanced,
          app: options.app,
        );
  });

  tearDown(Analytics.debugReset);

  void moveTo(AppLifecycleState state) =>
      binding.handleAppLifecycleStateChanged(state);

  test('does nothing before start', () async {
    Analytics.track('app_open');
    await Analytics.flush();
    await Analytics.setOptedOut(false);

    expect(Analytics.isOptedOut, isTrue);
    expect(Analytics.consentAnswer, isNull);
    expect(Analytics.isFirstRun, isFalse);
    expect(Analytics.installId, isNull);
    expect(Analytics.stats.accepted, 0);
    expect(storage.written, isEmpty);
  });

  test('a debug build measures nothing and shows no popup', () async {
    await Analytics.start(
      AnalyticsOptions(ingestionUrl: Uri(), isDebugBuild: true),
    );
    Analytics.track('app_open');

    expect(Analytics.isOptedOut, isTrue);
    expect(Analytics.consentAnswer, isFalse);
    expect(Analytics.requiresPriorConsent, isFalse);
    expect(storage.written, isEmpty);
    expect(collector.bodies, isEmpty);
  });

  test('refuses an unusable ingestion URL', () async {
    for (final unusable in [
      '',
      '/testsource',
      'https://example.com/',
      'ftp://a/b'
    ]) {
      await expectLater(
        Analytics.start(AnalyticsOptions(ingestionUrl: Uri.parse(unusable))),
        throwsArgumentError,
        reason: unusable,
      );
    }
  });

  test('a second start keeps the first configuration', () async {
    await Analytics.start(
      AnalyticsOptions(ingestionUrl: url, requiresPriorConsent: true),
    );
    await Analytics.start(AnalyticsOptions(ingestionUrl: url));
    expect(Analytics.requiresPriorConsent, isTrue);
  });

  test('measures from the first open to the opposition', () async {
    await Analytics.start(AnalyticsOptions(ingestionUrl: url));
    expect(Analytics.isFirstRun, isTrue);
    Analytics.track('first_open');
    expect(Analytics.isFirstRun, isFalse);
    expect(Analytics.firstSeen, clock());
    await Analytics.flush();
    expect(collector.batches.single['installId'], Analytics.installId);

    await Analytics.setOptedOut(true);
    expect(Analytics.consentAnswer, isFalse);
    expect(Analytics.installId, isNull);
    expect(Analytics.firstSeen, isNull);
  });

  test('a corrected country is the one sent', () async {
    Analytics.country = 'be';
    await Analytics.start(AnalyticsOptions(ingestionUrl: url));
    Analytics.track('app_open');
    Analytics.country = 'KR';
    Analytics.track('app_open');
    await Analytics.flush();
    expect(collector.batches.map((b) => b['country']), ['BE', 'KR']);
  });

  test('stop keeps the unsent events, and a start resumes', () async {
    await Analytics.start(AnalyticsOptions(ingestionUrl: url));
    Analytics.track('app_open');
    await Analytics.stop();
    expect(collector.names, ['app_open']);
    Analytics.track('ignored');

    await Analytics.start(AnalyticsOptions(ingestionUrl: url));
    expect(Analytics.isFirstRun, isFalse);
    await Analytics.flush();
    expect(collector.names, ['app_open']);
  });

  group('the lifecycle', () {
    test('the client emits no event of its own', () async {
      await Analytics.start(AnalyticsOptions(ingestionUrl: url));
      moveTo(AppLifecycleState.resumed);
      moveTo(AppLifecycleState.paused);
      await Analytics.flush();
      expect(collector.bodies, isEmpty);
      expect(storage.written, isEmpty);
    });

    test('the launch goes to a handler set after it, once', () async {
      var opens = 0;
      moveTo(AppLifecycleState.resumed);
      await Analytics.start(AnalyticsOptions(ingestionUrl: url));
      Analytics.onForeground = () => opens++;
      expect(opens, 1);
      Analytics.onForeground = () => opens++;
      expect(opens, 1);
    });

    test('a launch in the background is not an open', () async {
      var opens = 0;
      moveTo(AppLifecycleState.paused);
      Analytics.onForeground = () => opens++;
      await Analytics.start(AnalyticsOptions(ingestionUrl: url));
      expect(opens, 0);
      moveTo(AppLifecycleState.resumed);
      expect(opens, 1);
    });

    test('an interruption is not an open', () async {
      var opens = 0, closes = 0;
      Analytics.onForeground = () => opens++;
      Analytics.onBackground = () => closes++;
      await Analytics.start(AnalyticsOptions(ingestionUrl: url));
      moveTo(AppLifecycleState.resumed);
      moveTo(AppLifecycleState.inactive);
      moveTo(AppLifecycleState.resumed);
      expect((opens, closes), (1, 0));

      moveTo(AppLifecycleState.paused);
      moveTo(AppLifecycleState.resumed);
      expect((opens, closes), (2, 1));
    });

    test('going to the background sends the queue', () async {
      await Analytics.start(AnalyticsOptions(ingestionUrl: url));
      Analytics.onBackground = () => Analytics.track('app_close');
      moveTo(AppLifecycleState.resumed);
      moveTo(AppLifecycleState.paused);
      await pumpEventQueue();
      expect(storage.written, contains(spoolKey));
      expect(collector.names, ['app_close']);
    });

    test('unless flushesOnBackground is off', () async {
      await Analytics.start(AnalyticsOptions(
        ingestionUrl: url,
        app: const AnalyticsAppOptions(flushesOnBackground: false),
      ));
      Analytics.track('app_open');
      moveTo(AppLifecycleState.paused);
      await pumpEventQueue();
      expect(collector.bodies, isEmpty);
    });
  });

  test('out of range options are replaced', () {
    final logger = RecordingLogger();
    final options = AnalyticsAdvancedOptions(
      flushInterval: Duration.zero,
      rateWindow: const Duration(seconds: -1),
      requestTimeout: Duration.zero,
      batchSize: 500,
      queueCapacity: 0,
      maxAttempts: 0,
      spoolCapacity: -1,
      logger: logger,
    ).normalized();

    expect(options.flushInterval, const Duration(seconds: 30));
    expect(options.rateWindow, const Duration(minutes: 1));
    expect(options.requestTimeout, const Duration(seconds: 10));
    expect(options.batchSize, 100);
    expect(options.queueCapacity, 4000);
    expect(options.maxAttempts, 1);
    expect(options.spoolCapacity, 0);
    expect(logger.warnings, hasLength(7));
  });

  test('the defaults are those of every client', () {
    const options = AnalyticsAdvancedOptions();
    expect(options.flushInterval, const Duration(seconds: 30));
    expect(options.maxEventsPerWindow, 30);
    expect(options.rateWindow, const Duration(seconds: 60));
    expect(options.batchSize, 100);
    expect(options.queueCapacity, 4000);
    expect(options.maxAttempts, 3);
    expect(options.requestTimeout, const Duration(seconds: 10));
    expect(options.spoolCapacity, 1000);
    expect(options.installIdLifetime, const Duration(days: 390));
    expect(options.optOutLifetime, const Duration(days: 390));
    expect(const AnalyticsAppOptions().flushesOnBackground, isTrue);
  });

  test('install age buckets', () {
    for (final (days, bucket) in [
      (0, '0'), (1, '1-7'), (7, '1-7'), (8, '8-30'), //
      (31, '31-90'), (90, '31-90'), (91, '90+'),
    ]) {
      expect(
        installAgeBucket(epoch, now: epoch.add(Duration(days: days))),
        bucket,
      );
    }
  });

  test('the default storage is shared_preferences, without a prefix', () async {
    SharedPreferencesAsyncPlatform.instance =
        InMemorySharedPreferencesAsync.empty();
    final preferences = SharedPreferencesStorage();
    await preferences.setItem(idKey, installId);
    expect(await preferences.getItem(idKey), installId);
    expect(await SharedPreferencesAsync().getString(idKey), installId);
    await preferences.removeItem(idKey);
    expect(await preferences.getItem(idKey), isNull);
  });
}
