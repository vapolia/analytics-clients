import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/batch.dart';
import 'package:vapolia_analytics/src/spool.dart';
import 'package:vapolia_analytics/src/storage.dart';

import 'support.dart';

Pending pending(String name, {int ts = 1757500000000}) => (
      key: (
        installId: installId,
        country: 'FR',
        context: '{"plan":"premium"}',
      ),
      event: Event(
        name,
        ts,
        props: const {'result': 'win', 'moves': 34, 'ok': true},
        tz: -570,
      ),
    );

void main() {
  late MemoryStorage storage;
  Spool spool({int capacity = 10}) => Spool(
        SerialStorage(storage, (error, _) => throw error),
        'testsource',
        capacity,
      );

  setUp(() => storage = MemoryStorage());

  test('round trips events, with their batch and their offset', () async {
    await spool().save([pending('app_open'), pending('game_end')]);

    final loaded = await spool().load();
    expect(loaded.map((p) => p.event.name), ['app_open', 'game_end']);
    expect(loaded.first.key, pending('app_open').key);
    expect(loaded.first.event.ts, 1757500000000);
    expect(loaded.first.event.tz, -570);
    expect(loaded.first.event.props, pending('app_open').event.props);
  });

  test('is read once', () async {
    await spool().save([pending('app_open')]);

    expect(await spool().load(), hasLength(1));
    expect(storage.items, isEmpty);
    expect(await spool().load(), isEmpty);
  });

  test('clears the key when there is nothing to save', () async {
    final disk = spool();
    await disk.save([pending('app_open')]);
    await disk.save([]);
    expect(storage.items, isEmpty);
  });

  test('an unreadable payload yields nothing and is removed', () async {
    await spool().save([pending('app_open')]);
    final payload = storage.items[spoolKey]!;

    for (final unusable in [
      payload.substring(0, 20),
      payload.replaceFirst('"v":1', '"v":0'),
      '[]',
      '{"v":1,"items":[42,{"id":"x"}]}',
    ]) {
      storage.items[spoolKey] = unusable;
      expect(await spool().load(), isEmpty, reason: unusable);
      expect(storage.items, isEmpty);
    }
  });

  test('keeps the oldest events beyond its capacity', () async {
    await spool(capacity: 2).save([
      pending('third', ts: 3),
      pending('first', ts: 1),
      pending('second', ts: 2),
    ]);
    expect(
      (await spool().load()).map((p) => p.event.name),
      ['first', 'second'],
    );
  });
}
