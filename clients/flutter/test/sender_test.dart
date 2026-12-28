import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/batch.dart';
import 'package:vapolia_analytics/src/clean.dart';
import 'package:vapolia_analytics/src/sender.dart';
import 'package:vapolia_analytics/src/spool.dart';
import 'package:vapolia_analytics/src/storage.dart';
import 'package:vapolia_analytics/src/transport.dart';
import 'package:vapolia_analytics/vapolia_analytics.dart';

import 'support.dart';

void main() {
  late Clock clock;
  late MemoryStorage storage;
  late List<(String, bool)> losses;

  setUp(() {
    clock = Clock();
    storage = MemoryStorage();
    losses = [];
  });

  Sender sender(
    FakeCollector collector, {
    int batchSize = 100,
    int maxAttempts = 3,
    int queueCapacity = 4000,
    int maxEventsPerWindow = 0,
  }) =>
      Sender(
        AnalyticsAdvancedOptions(
          batchSize: batchSize,
          maxAttempts: maxAttempts,
          queueCapacity: queueCapacity,
          maxEventsPerWindow: maxEventsPerWindow,
        ),
        transport: collector,
        spool: Spool(
          SerialStorage(storage, (error, _) => throw error),
          'testsource',
          100,
        ),
        report: (_, reason, {required permanent}) =>
            losses.add((reason, permanent)),
        now: clock.call,
      );

  Pending item(
    String name, {
    String id = installId,
    String? country = 'FR',
    String context = '{}',
  }) =>
      (
        key: (installId: id, country: country, context: context),
        event: Event(name, clock().millisecondsSinceEpoch),
      );

  testFake('sends one batch for one installation and context', (async) {
    final collector = FakeCollector();
    final queue = sender(collector)
      ..track(item('app_open'))
      ..track(item('game_end'));
    async.settle(queue.flush());

    expect(collector.bodies, hasLength(1));
    expect(collector.batches.single['installId'], installId);
    expect(collector.names, ['app_open', 'game_end']);
    expect(queue.stats.sent, 2);
    expect(storage.items, isEmpty);
  });

  testFake('groups by install id, country and context', (async) {
    final collector = FakeCollector();
    final queue = sender(collector)
      ..track(item('app_open'))
      ..track(item('game_start'))
      ..track(item('app_open', country: 'BE'))
      ..track(item('app_open', id: otherInstallId))
      ..track(item('app_open', context: '{"plan":"free"}'));
    async.settle(queue.flush());

    expect(collector.bodies, hasLength(4));
  });

  testFake('sends as soon as a batch is full', (async) {
    final collector = FakeCollector();
    final queue = sender(collector, batchSize: 3);

    queue
      ..track(item('app_open'))
      ..track(item('app_open'));
    async.flushMicrotasks();
    expect(collector.bodies, isEmpty);

    queue.track(item('app_open'));
    async.flushMicrotasks();
    expect(collector.names, hasLength(3));
  });

  testFake('never puts more than the batch size in a request', (async) {
    final collector = FakeCollector();
    final queue = sender(collector);
    for (var i = 0; i < 250; i++) {
      queue.track(item('e$i'));
    }
    async.settle(queue.flush());

    expect(
      collector.batches.map((b) => (b['events']! as List<Object?>).length),
      [100, 100, 50],
    );
    expect(collector.names, [for (var i = 0; i < 250; i++) 'e$i']);
  });

  testFake('flushes at every interval', (async) {
    final collector = FakeCollector();
    final queue = sender(collector)..start([]);
    queue.track(item('app_open'));

    async.elapse(const Duration(seconds: 29));
    expect(collector.bodies, isEmpty);
    async.elapse(const Duration(seconds: 1));
    expect(collector.bodies, hasLength(1));
    async.elapse(const Duration(minutes: 5));
    expect(collector.bodies, hasLength(1), reason: 'nothing left to send');
    async.settle(queue.stop());
    expect(collector.isClosed, isTrue);
  });

  testFake('a flush covers what was tracked during the previous one', (async) {
    final gate = Completer<void>();
    final collector = FakeCollector()..gate = () => gate.future;
    final queue = sender(collector)..track(item('first'));
    unawaited(queue.flush());
    async.flushMicrotasks();

    queue.track(item('second'));
    final flushed = queue.flush();
    gate.complete();
    async.settle(flushed);
    expect(collector.names, ['first', 'second']);
  });

  testFake('retries, then keeps the events for the next flush', (async) {
    final collector =
        FakeCollector(const [RetryLater('500'), RetryLater('500')]);
    final queue = sender(collector, maxAttempts: 2)..track(item('app_open'));

    unawaited(queue.flush());
    async.elapse(const Duration(milliseconds: 249));
    expect(queue.stats.requests, 1);
    async.elapse(const Duration(milliseconds: 1));
    expect(queue.stats.requests, 2);
    expect(queue.stats.sent, 0);
    expect(queue.stats.dropped, 0);
    expect(losses, [('keeping 1 events: 500', false)]);

    async.settle(queue.flush());
    expect(queue.stats.sent, 1);
  });

  testFake('honours Retry-After, up to 5 seconds', (async) {
    final collector = FakeCollector(const [
      RetryLater('429', after: Duration(seconds: 2)),
      RetryLater('429', after: Duration(minutes: 10)),
    ]);
    final queue = sender(collector)..track(item('app_open'));

    unawaited(queue.flush());
    async.elapse(const Duration(milliseconds: 1999));
    expect(queue.stats.requests, 1);
    async.elapse(const Duration(milliseconds: 1));
    expect(queue.stats.requests, 2);
    async.elapse(const Duration(seconds: 5));
    expect(queue.stats.sent, 1);
  });

  testFake('drops what a retry cannot fix', (async) {
    final collector = FakeCollector([resultOf(401, null)]);
    final queue = sender(collector)..track(item('app_open'));
    async.settle(queue.flush());

    expect(collector.bodies, hasLength(1));
    expect(queue.stats.dropped, 1);
    expect(losses, [('dropping 1 events: refused with 401', true)]);
    async.settle(queue.flush());
    expect(collector.bodies, hasLength(1));
  });

  testFake('drops events older than the collector accepts', (async) {
    final collector = FakeCollector();
    final queue = sender(collector)..track(item('old'));
    clock.advance(maxEventAge);
    queue.track(item('fresh'));
    async.settle(queue.flush());

    expect(collector.names, ['fresh']);
    expect(queue.stats.dropped, 1);
  });

  testFake('a full queue drops instead of blocking', (async) {
    final queue = sender(FakeCollector(), queueCapacity: 1);
    for (var i = 0; i < 200; i++) {
      queue.track(item('app_open'));
    }
    expect(queue.stats.accepted, 1);
    expect(queue.stats.dropped, 199);
  });

  group('the rate window', () {
    void trackIfAdmitted(Sender queue) {
      if (queue.admits()) queue.track(item('app_open'));
    }

    testFake('drops past the ceiling until it ends', (async) {
      final queue = sender(FakeCollector(), maxEventsPerWindow: 3);
      for (var i = 0; i < 5; i++) {
        trackIfAdmitted(queue);
      }
      expect(queue.stats.accepted, 3);
      expect(queue.stats.dropped, 2);
      expect(losses, hasLength(1), reason: 'once per window');

      clock.advance(const Duration(seconds: 59));
      trackIfAdmitted(queue);
      expect(queue.stats.accepted, 3);

      clock.advance(const Duration(seconds: 1));
      trackIfAdmitted(queue);
      expect(queue.stats.accepted, 4);
    });

    testFake('is not refilled by a flush', (async) {
      final queue = sender(FakeCollector(), maxEventsPerWindow: 2);
      trackIfAdmitted(queue);
      trackIfAdmitted(queue);
      async.settle(queue.flush());

      trackIfAdmitted(queue);
      expect(queue.stats.accepted, 2);
      expect(queue.stats.dropped, 1);
    });

    testFake('is disabled by zero', (async) {
      final queue = sender(FakeCollector());
      for (var i = 0; i < 200; i++) {
        trackIfAdmitted(queue);
      }
      expect(queue.stats.accepted, 200);
      expect(queue.stats.dropped, 0);
    });
  });

  group('the spool', () {
    testFake('is written shortly after an event, in a steady stream too',
        (async) {
      final queue = sender(FakeCollector());
      for (var i = 0; i < 3; i++) {
        queue.track(item('app_open'));
        async.elapse(const Duration(milliseconds: 200));
      }
      expect(storage.items, contains(spoolKey));
    });

    testFake('still holds the events of a request in flight', (async) {
      final collector = FakeCollector()..gate = () => Completer<void>().future;
      final queue = sender(collector)..track(item('app_open'));
      unawaited(queue.flush());
      async.flushMicrotasks();
      async.settle(queue.persist());

      expect(storage.items[spoolKey], contains('app_open'));
    });

    testFake('gives the unsent events to the next launch', (async) {
      final offline = FakeCollector(const [RetryLater('offline')]);
      final first = sender(offline)..track(item('game_end'));
      async.settle(first.stop());
      expect(offline.bodies, hasLength(1), reason: 'no retry while stopping');
      expect(storage.items, contains(spoolKey));

      final collector = FakeCollector();
      final spool = Spool(
        SerialStorage(storage, (error, _) => throw error),
        'testsource',
        100,
      );
      final restarted = sender(collector)..start(async.settle(spool.load()));
      async.settle(restarted.stop());
      expect(collector.names, ['game_end']);
      expect(storage.items, isEmpty);
    });
  });

  group('clearing', () {
    testFake('forgets queued, retained and spooled events', (async) {
      final collector = FakeCollector(const [RetryLater('offline')]);
      final queue = sender(collector, maxAttempts: 1)..track(item('app_open'));
      async.settle(queue.flush());
      queue.track(item('game_end'));
      expect(storage.items, isNotEmpty);

      async.settle(queue.clear());
      async.settle(queue.flush());
      async.elapse(const Duration(minutes: 1));

      expect(collector.bodies, hasLength(1));
      expect(storage.items, isEmpty);
      expect(queue.stats.dropped, 2);
    });

    testFake('does not bring back the events of a request in flight', (async) {
      final gate = Completer<void>();
      final collector = FakeCollector(const [RetryLater('offline')])
        ..gate = () => gate.future;
      final queue = sender(collector)
        ..track(item('app_open'))
        ..track(item('app_open', country: 'BE'));
      final flushed = queue.flush();
      async.flushMicrotasks();

      async.settle(queue.clear());
      queue.track(item('later'));
      gate.complete();
      async.settle(flushed);
      async.settle(queue.flush());

      // Neither a retry of the first batch, nor the second one.
      expect(collector.names, ['app_open', 'later']);
      expect(queue.stats.dropped, 2);
      expect(queue.stats.sent, 1);
      expect(storage.items, isEmpty);
    });

    testFake('ends a retry in progress', (async) {
      final collector = FakeCollector(const [RetryLater('offline')]);
      final queue = sender(collector)..track(item('app_open'));
      final flushed = queue.flush();
      async.flushMicrotasks();

      async.settle(queue.clear());
      async.settle(flushed);
      async.elapse(const Duration(minutes: 1));
      expect(collector.bodies, hasLength(1));
    });

    testFake('counts as sent what the collector accepted meanwhile', (async) {
      final gate = Completer<void>();
      final collector = FakeCollector()..gate = () => gate.future;
      final queue = sender(collector)..track(item('app_open'));
      final flushed = queue.flush();
      async.flushMicrotasks();

      async.settle(queue.clear());
      gate.complete();
      async.settle(flushed);
      expect(queue.stats.sent, 1);
      expect(queue.stats.dropped, 0);
    });
  });
}
