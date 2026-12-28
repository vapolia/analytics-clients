import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/clean.dart';
import 'package:vapolia_analytics/src/identity.dart';
import 'package:vapolia_analytics/src/storage.dart';
import 'package:vapolia_analytics/vapolia_analytics.dart';

import 'support.dart';

void main() {
  late MemoryStorage storage;
  late Clock clock;
  late SerialStorage serial;

  setUp(() {
    storage = MemoryStorage();
    clock = Clock();
    serial = SerialStorage(storage, (error, _) => throw error);
  });

  /// One launch of the app, once the previous one has written everything.
  Future<Identity> launch({bool requiresPriorConsent = false}) async {
    await serial.idle;
    final identity = Identity(
      serial,
      requiresPriorConsent: requiresPriorConsent,
      now: clock.call,
    );
    await identity.load();
    return identity;
  }

  test('a random uuid is one the collector accepts', () {
    final id = randomUuid();
    expect(Clean.installId(id), id);
    expect(id[14], '4');
    expect(randomUuid(), isNot(id));
  });

  test('creates the id when it is first read, and keeps it', () async {
    final first = await launch();
    expect(storage.written, isEmpty);

    final id = first.current();
    expect(Clean.installId(id), id);
    expect(first.current(), id);
    expect((await launch()).current(), id);
  });

  test('renews the id at its ceiling, even while the app runs', () async {
    final identity = await launch();
    final id = identity.current();
    final firstSeen = identity.firstSeen;

    clock.advance(const Duration(days: 389));
    expect(identity.current(), id);
    clock.advance(const Duration(days: 1));
    final renewed = identity.current();
    expect(renewed, isNot(id));
    expect((await launch()).current(), renewed);
    expect(identity.firstSeen, firstSeen);
    expect(identity.isFirstRun, isFalse);
  });

  test('reissues rather than extends when the clock moved backwards', () async {
    final id = (await launch()).current();
    clock.advance(const Duration(days: -10));
    expect((await launch()).current(), isNot(id));
  });

  test('the first run ends with the first id', () async {
    final first = await launch();
    expect(first.isFirstRun, isTrue);
    first.current();
    expect(first.isFirstRun, isFalse);
    expect((await launch()).isFirstRun, isFalse);
  });

  test('a refusal forgets the id, and an acceptance issues another', () async {
    final identity = await launch();
    final id = identity.current();

    identity.answer(optedOut: true);
    expect(identity.current(), isNull);
    expect(identity.firstSeen, isNull);
    expect((await launch()).isOptedOut, isTrue);
    expect(storage.items.values, isNot(contains(id)));

    identity.answer(optedOut: false);
    expect(identity.current(), isNot(id));
    // The installation was already measured once.
    expect(identity.isFirstRun, isFalse);
  });

  test('stores nothing while the question is unanswered', () async {
    final identity = await launch(requiresPriorConsent: true);

    expect(identity.isOptedOut, isTrue);
    expect(identity.consentAnswer, isNull);
    expect(identity.current(), isNull);
    expect(storage.written, isEmpty);
  });

  test('a stored answer outranks the regime', () async {
    (await launch(requiresPriorConsent: true)).answer(optedOut: false);
    final accepted = await launch(requiresPriorConsent: true);
    expect(accepted.isOptedOut, isFalse);
    expect(accepted.consentAnswer, isTrue);

    accepted.answer(optedOut: true);
    expect((await launch()).consentAnswer, isFalse);
  });

  test('a refusal is refreshed at each start', () async {
    (await launch()).answer(optedOut: true);
    for (var i = 0; i < 3; i++) {
      clock.advance(const Duration(days: 300));
      expect((await launch()).isOptedOut, isTrue);
    }
  });

  test('a lapsed refusal asks the question again', () async {
    (await launch(requiresPriorConsent: true)).answer(optedOut: true);
    clock.advance(const Duration(days: 390));

    final identity = await launch(requiresPriorConsent: true);
    expect(identity.consentAnswer, isNull);
    // Unanswered under a regime that asks first: still nothing collected.
    expect(identity.isOptedOut, isTrue);
    expect(identity.current(), isNull);
  });

  group('a seed', () {
    final seed = InstallSeed(
      installId: otherInstallId.toUpperCase(),
      issuedAt: epoch.subtract(const Duration(days: 100)),
      firstSeen: epoch.subtract(const Duration(days: 900)),
    );

    test('is adopted with its dates, and is not a first run', () async {
      final identity = await launch();
      expect(identity.acceptsSeed, isTrue);
      identity.seed = seed;

      expect(identity.isFirstRun, isFalse);
      expect(identity.current(), otherInstallId);
      expect(
        identity.firstSeen!.isAtSameMomentAs(seed.firstSeen),
        isTrue,
      );
      final next = await launch();
      expect(next.acceptsSeed, isFalse);
      clock.advance(const Duration(days: 290));
      expect(next.current(), isNot(otherInstallId));
    });

    test('is not stored before the answer, nor after a refusal', () async {
      final identity = await launch(requiresPriorConsent: true);
      identity.seed = seed;
      expect(identity.current(), isNull);
      expect(storage.written, isEmpty);

      identity.answer(optedOut: true);
      identity.answer(optedOut: false);
      expect(identity.current(), isNot(otherInstallId));
    });

    test('that is not a uuid is ignored', () async {
      final identity = await launch();
      identity.seed = InstallSeed(
        installId: 'user-42',
        issuedAt: epoch,
        firstSeen: epoch,
      );
      expect(identity.isFirstRun, isTrue);
      expect(Clean.installId(identity.current()), isNotNull);
    });
  });
}
