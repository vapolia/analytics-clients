import 'dart:convert';

import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/client.dart';
import 'package:vapolia_analytics/src/transport.dart';
import 'package:vapolia_analytics/vapolia_analytics.dart';

const installId = '11111111-0000-0000-0000-000011111111';
const otherInstallId = '22222222-0000-0000-0000-000022222222';
const spoolKey = 'vapolia.analytics.spool.testsource';
const idKey = 'vapolia.analytics.installId';

final url = Uri.parse('https://analytics.example.com/testsource');
final epoch = DateTime.utc(2026, 9, 9, 10);

/// A clock the test moves.
class Clock {
  DateTime value = epoch;
  DateTime call() => value;
  void advance(Duration by) => value = value.add(by);
}

class MemoryStorage implements AnalyticsStorage {
  MemoryStorage([Map<String, String>? items]) : items = {...?items};

  final Map<String, String> items;

  /// Every write ever made, removed since or not.
  final written = <String>[];
  bool isReadable = true;
  bool isWritable = true;

  @override
  Future<String?> getItem(String key) async =>
      isReadable ? items[key] : throw StateError('unreadable');

  @override
  Future<void> setItem(String key, String value) async {
    if (!isWritable) throw StateError('full');
    written.add(key);
    items[key] = value;
  }

  @override
  Future<void> removeItem(String key) async => items.remove(key);
}

/// The collector, reduced to what a client can observe: the bodies it received, and its answers.
class FakeCollector implements Transport {
  FakeCollector([List<SendResult> answers = const []]) : answers = [...answers];

  /// Consumed in order, then every batch is accepted.
  final List<SendResult> answers;
  final bodies = <String>[];

  /// Awaited before each answer.
  Future<void> Function()? gate;
  bool isClosed = false;

  @override
  Future<SendResult> post(String body) async {
    bodies.add(body);
    await gate?.call();
    return answers.isEmpty ? const Sent() : answers.removeAt(0);
  }

  @override
  void close() => isClosed = true;

  List<Map<String, Object?>> get batches =>
      [for (final body in bodies) jsonDecode(body) as Map<String, Object?>];

  /// The names received, in order, all batches together.
  List<Object?> get names => [
        for (final batch in batches)
          for (final event in batch['events']! as List<Object?>)
            (event! as Map<String, Object?>)['name'],
      ];
}

class RecordingLogger implements AnalyticsLogger {
  final warnings = <String>[];
  final errors = <String>[];

  @override
  void warn(String message, [Object? error]) => warnings.add(message);

  @override
  void error(String message, [Object? error]) => errors.add(message);
}

/// A client on fakes. The rate window is off unless a test is about it.
AnalyticsClient createClient({
  required MemoryStorage storage,
  required FakeCollector collector,
  required Clock clock,
  bool? requiresPriorConsent = false,
  String? country = 'FR',
  String? locale,
  Set<String> excludedCountries = const {},
  AnalyticsAdvancedOptions advanced =
      const AnalyticsAdvancedOptions(maxEventsPerWindow: 0),
  AnalyticsAppOptions app = const AnalyticsAppOptions(),
  Map<String, Object?>? Function()? context,
  InstallSeed? Function()? seed,
}) =>
    AnalyticsClient(
      AnalyticsOptions(
        ingestionUrl: url,
        requiresPriorConsent: requiresPriorConsent,
        excludedCountries: excludedCountries,
        context: context,
        seedInstallId: seed,
        advanced: advanced,
        app: app,
      ),
      storage: storage,
      transport: collector,
      now: clock.call,
      country: country,
      locale: locale,
      timeZoneOffset: (_) => 120,
    );

/// Runs [body] with fake timers: no test waits for real time.
void testFake(String description, void Function(FakeAsync async) body) =>
    test(description, () => fakeAsync(body));

extension Settle on FakeAsync {
  /// Runs a future to its end. Timers do not elapse meanwhile.
  T settle<T>(Future<T> future) {
    late T result;
    var isDone = false;
    future.then((value) {
      result = value;
      isDone = true;
    });
    flushMicrotasks();
    expect(isDone, isTrue, reason: 'the future waits for a timer');
    return result;
  }
}
