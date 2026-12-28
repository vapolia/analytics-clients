import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/client.dart';
import 'package:vapolia_analytics/src/transport.dart';
import 'package:vapolia_analytics/vapolia_analytics.dart';

import 'support.dart';

/// The consent gate, the excluded countries and what each event carries.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late Clock clock;
  late MemoryStorage storage;
  late FakeCollector collector;

  setUp(() {
    clock = Clock();
    storage = MemoryStorage();
    collector = FakeCollector();
  });

  AnalyticsClient client({
    bool? requiresPriorConsent = false,
    String? country = 'FR',
    String? locale,
    Set<String> excludedCountries = const {},
    AnalyticsAdvancedOptions advanced =
        const AnalyticsAdvancedOptions(maxEventsPerWindow: 0),
    Map<String, Object?>? Function()? context,
    InstallSeed? Function()? seed,
  }) =>
      createClient(
        storage: storage,
        collector: collector,
        clock: clock,
        requiresPriorConsent: requiresPriorConsent,
        country: country,
        locale: locale,
        excludedCountries: excludedCountries,
        advanced: advanced,
        context: context,
        seed: seed,
      );

  /// What a previous session left on the device.
  String spooled({String country = 'FR'}) =>
      '{"v":1,"items":[{"id":"$installId","d":"$country","c":"{}",'
      '"n":"from_disk","t":${epoch.millisecondsSinceEpoch},"z":null,"p":{}}]}';

  testFake('events tracked before storage answers are sent under the id',
      (async) {
    final analytics = client();
    final started = analytics.start();
    analytics.track('app_open', null);
    async.settle(started);
    async.settle(analytics.flush());

    expect(collector.names, ['app_open']);
    expect(collector.batches.single['installId'], storage.items[idKey]);
    async.settle(analytics.stop());
  });

  testFake('starting stores nothing before the first event', (async) {
    final analytics = client();
    async.settle(analytics.start());
    expect(storage.written, isEmpty);
    expect(analytics.identity.isFirstRun, isTrue);
    async.settle(analytics.stop());
  });

  testFake('an event carries its time, its offset and the context of then',
      (async) {
    var plan = 'free';
    final analytics = client(context: () => {'plan': plan, 'nested': <int>[]});
    async.settle(analytics.start());

    analytics.track('game_end', {'moves': 34});
    plan = 'premium';
    analytics.track('game_end', null);
    async.settle(analytics.flush());

    expect(collector.batches.map((b) => b['context']), [
      {'plan': 'free'},
      {'plan': 'premium'},
    ]);
    expect(collector.batches.first['events'], [
      {
        'name': 'game_end',
        'ts': '2026-09-09T10:00:00.000Z',
        'tz': 120,
        'props': {'moves': 34},
      },
    ]);
    async.settle(analytics.stop());
  });

  testFake('a throwing context does not reach track', (async) {
    final logger = RecordingLogger();
    final analytics = client(
      context: () => throw StateError('no user'),
      advanced: AnalyticsAdvancedOptions(logger: logger),
    );
    async.settle(analytics.start());
    analytics.track('app_open', null);
    async.settle(analytics.flush());

    expect(collector.batches.single.keys, isNot(contains('context')));
    expect(logger.errors, ['analytics: context threw']);
    async.settle(analytics.stop());
  });

  testFake('refuses an unusable name, without using the rate window', (async) {
    final analytics =
        client(advanced: const AnalyticsAdvancedOptions(maxEventsPerWindow: 1));
    async.settle(analytics.start());
    analytics
      ..track('   ', null)
      ..track('app_open', null);
    expect(analytics.stats.rejected, 1);
    expect(analytics.stats.accepted, 1);
    expect(analytics.stats.dropped, 0);
    async.settle(analytics.stop());
  });

  testFake('reports a refused token to onError', (async) {
    final losses = <(Object?, String, bool)>[];
    collector.answers.add(resultOf(401, null));
    final analytics = client(
      advanced: AnalyticsAdvancedOptions(
        onError: (error, reason, permanent) {
          losses.add((error, reason, permanent));
          throw StateError('a faulty callback');
        },
      ),
    );
    async.settle(analytics.start());
    analytics.track('app_open', null);
    async.settle(analytics.flush());
    expect(losses, [(null, 'dropping 1 events: refused with 401', true)]);

    analytics.track('app_open', null);
    async.settle(analytics.flush());
    expect(analytics.stats.sent, 1, reason: 'the sender survived');
    async.settle(analytics.stop());
  });

  group('while the question is unanswered', () {
    testFake('nothing is stored nor sent, whatever happens', (async) {
      final analytics = client(requiresPriorConsent: true);
      async.settle(analytics.start());

      analytics.track('first_open', null);
      expect(analytics.installId, isNull);
      expect(analytics.identity.consentAnswer, isNull);
      expect(analytics.isOptedOut, isTrue);
      analytics
        ..didChangeAppLifecycleState(AppLifecycleState.resumed)
        ..didChangeAppLifecycleState(AppLifecycleState.paused);
      async.settle(analytics.flush());
      async.elapse(const Duration(hours: 1));
      async.settle(analytics.stop());

      expect(storage.written, isEmpty);
      expect(collector.bodies, isEmpty);
    });

    testFake('the regime comes from the locale when the option is null',
        (async) {
      for (final (locale, asksFirst) in [('de-DE', true), ('fr-FR', false)]) {
        final analytics = client(requiresPriorConsent: null, locale: locale);
        async.settle(analytics.start());
        expect(analytics.identity.requiresPriorConsent, asksFirst);
        expect(analytics.isOptedOut, asksFirst);
        async.settle(analytics.stop());
      }
    });

    testFake('an earlier spool is removed, not sent', (async) {
      storage.items[spoolKey] = spooled();
      final analytics = client(requiresPriorConsent: true);
      async.settle(analytics.start());
      expect(storage.items, isEmpty);

      async.settle(analytics.setOptedOut(false));
      async.settle(analytics.stop());
      expect(collector.bodies, isEmpty);
    });

    testFake('an acceptance sends what was tracked, with its time', (async) {
      final analytics = client(requiresPriorConsent: true);
      async.settle(analytics.start());
      analytics.track('first_open', null);
      clock.advance(const Duration(minutes: 3));
      analytics.track('app_open', null);

      async.settle(analytics.setOptedOut(false));
      expect(analytics.identity.isFirstRun, isFalse);
      async.settle(analytics.flush());

      expect(collector.names, ['first_open', 'app_open']);
      expect(
        collector.bodies.single,
        allOf(contains('T10:00:00.000Z'), contains('T10:03:00.000Z')),
      );
      expect(storage.items['vapolia.analytics.optedOut'], 'false');
      async.settle(analytics.stop());
    });

    testFake('held events count when tracked, not when sent', (async) {
      final analytics = client(
        requiresPriorConsent: true,
        advanced: const AnalyticsAdvancedOptions(maxEventsPerWindow: 3),
      );
      async.settle(analytics.start());
      for (var minute = 0; minute < 3; minute++) {
        for (var i = 0; i < 4; i++) {
          analytics.track('app_open', null);
        }
        clock.advance(const Duration(seconds: 61));
      }
      async.settle(analytics.setOptedOut(false));
      expect(analytics.stats.accepted, 9);
      expect(analytics.stats.dropped, 3);
      async.settle(analytics.stop());
    });

    testFake('at most 100 events are held', (async) {
      final analytics = client(requiresPriorConsent: true);
      async.settle(analytics.start());
      for (var i = 0; i < 150; i++) {
        analytics.track('app_open', null);
      }
      async.settle(analytics.setOptedOut(false));
      expect(analytics.stats.accepted, 100);
      async.settle(analytics.stop());
    });

    testFake('a refusal drops them for good', (async) {
      final analytics = client(requiresPriorConsent: true);
      async.settle(analytics.start());
      analytics.track('app_open', null);

      async.settle(analytics.setOptedOut(true));
      async.settle(analytics.setOptedOut(false));
      async.settle(analytics.flush());
      expect(collector.bodies, isEmpty);

      analytics.track('game_end', null);
      async.settle(analytics.flush());
      expect(collector.names, ['game_end']);
      async.settle(analytics.stop());
    });
  });

  group('opted out', () {
    testFake('stops at once and forgets everything', (async) {
      collector.answers.add(const RetryLater('offline'));
      final analytics = client(
        advanced: const AnalyticsAdvancedOptions(
          maxAttempts: 1,
          maxEventsPerWindow: 0,
        ),
      );
      async.settle(analytics.start());
      analytics.track('app_open', null);
      async.settle(analytics.flush());
      expect(storage.items, contains(spoolKey));

      async.settle(analytics.setOptedOut(true));
      analytics.track('game_end', null);
      async.settle(analytics.flush());
      async.elapse(const Duration(hours: 1));

      expect(collector.bodies, hasLength(1));
      expect(analytics.stats.rejected, 1);
      expect(analytics.installId, isNull);
      // The answer and the first-run flag: no identifier.
      expect(storage.items.keys, {
        'vapolia.analytics.optedOut',
        'vapolia.analytics.optedOutAt',
        'vapolia.analytics.firstRunDone',
      });
      async.settle(analytics.stop());
    });

    testFake('stays so at the next launch, and sends no earlier spool',
        (async) {
      storage.items
        ..['vapolia.analytics.optedOut'] = 'true'
        ..[spoolKey] = spooled();
      final analytics = client();
      analytics.track('app_open', null);
      async.settle(analytics.start());
      async.settle(analytics.flush());

      expect(analytics.identity.consentAnswer, isFalse);
      expect(storage.items, isNot(contains(spoolKey)));
      expect(storage.items, isNot(contains(idKey)));
      expect(collector.bodies, isEmpty);
      async.settle(analytics.stop());
    });

    testFake('an answer given during the start is applied after it', (async) {
      final analytics = client();
      analytics.track('app_open', null);
      final answered = analytics.setOptedOut(true);
      async.settle(answered);
      async.settle(analytics.flush());

      expect(analytics.isOptedOut, isTrue);
      expect(collector.bodies, isEmpty);
      expect(storage.items, isNot(contains(idKey)));
      async.settle(analytics.stop());
    });

    testFake('a failed write of the answer is reported', (async) {
      final reasons = <String>[];
      final analytics = client(
        advanced: AnalyticsAdvancedOptions(
          onError: (_, reason, __) => reasons.add(reason),
        ),
      );
      async.settle(analytics.start());
      storage.isWritable = false;
      async.settle(analytics.setOptedOut(true));

      expect(analytics.isOptedOut, isTrue);
      expect(reasons, contains('cannot write vapolia.analytics.optedOut'));
      async.settle(analytics.stop());
    });
  });

  testFake('an unreadable storage measures nothing', (async) {
    storage
      ..items['vapolia.analytics.optedOut'] = 'true'
      ..isReadable = false;
    final analytics = client();
    analytics.track('app_open', null);
    async.settle(analytics.start());
    analytics.track('app_open', null);
    async.settle(analytics.flush());

    expect(analytics.isOptedOut, isTrue);
    expect(storage.written, isEmpty);
    expect(collector.bodies, isEmpty);
    async.settle(analytics.stop());
  });

  group('an excluded country', () {
    testFake('stores and sends nothing', (async) {
      final analytics = client(country: 'kr', excludedCountries: {'KR'});
      async.settle(analytics.start());
      analytics.track('app_open', null);
      expect(analytics.installId, isNull);
      async.settle(analytics.flush());
      async.elapse(const Duration(hours: 1));

      expect(analytics.stats.rejected, 1);
      expect(storage.written, isEmpty);
      expect(collector.bodies, isEmpty);
      async.settle(analytics.stop());
    });

    testFake('sends nothing spooled before it was excluded', (async) {
      storage.items[spoolKey] = spooled(country: 'KR');
      final analytics = client(excludedCountries: {'kr'});
      async.settle(analytics.start());
      async.settle(analytics.stop());
      expect(collector.bodies, isEmpty);
      expect(storage.items, isEmpty);
    });

    testFake('is not guessed: an unknown country is measured', (async) {
      final analytics = client(country: null, excludedCountries: {'KR'});
      async.settle(analytics.start());
      analytics.track('app_open', null);
      async.settle(analytics.flush());
      expect(collector.batches.single.keys, ['installId', 'events']);
      async.settle(analytics.stop());
    });
  });

  testFake('a zero capacity turns the spool off', (async) {
    collector.answers.add(const RetryLater('offline'));
    final analytics = client(
      advanced: const AnalyticsAdvancedOptions(spoolCapacity: 0),
    );
    async.settle(analytics.start());
    analytics.track('app_open', null);
    async.settle(analytics.stop());
    expect(storage.written, isNot(contains(spoolKey)));
  });

  testFake('a seed is adopted by the first event', (async) {
    final analytics = client(
      seed: () => InstallSeed(
        installId: otherInstallId,
        issuedAt: epoch,
        firstSeen: epoch,
      ),
    );
    async.settle(analytics.start());
    analytics.track('app_open', null);
    async.settle(analytics.flush());
    expect(collector.batches.single['installId'], otherInstallId);
    async.settle(analytics.stop());
  });

  testFake('a throwing seed does not stop the start', (async) {
    final analytics = client(seed: () => throw const FormatException());
    async.settle(analytics.start());
    analytics.track('app_open', null);
    async.settle(analytics.flush());
    expect(collector.bodies, hasLength(1));
    async.settle(analytics.stop());
  });
}
