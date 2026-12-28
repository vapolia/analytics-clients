import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/batch.dart';

import 'support.dart';

Map<String, Object?> encode(
  List<Event> events, {
  String? country = 'FR',
  String context = '{}',
}) =>
    jsonDecode(encodeBatch(
      (installId: installId, country: country, context: context),
      events,
    )) as Map<String, Object?>;

List<Map<String, Object?>> eventsOf(Map<String, Object?> body) =>
    (body['events']! as List<Object?>).cast();

void main() {
  test('encodes the shape the collector expects', () {
    final body = encode(
      [
        const Event('app_open', 1757500000000),
        const Event(
          'game_end',
          1757500001000,
          props: {'result': 'win', 'moves': 34},
          tz: 120,
        ),
      ],
      context: '{"plan":"free"}',
    );

    expect(body, {
      'installId': installId,
      'country': 'FR',
      'context': {'plan': 'free'},
      'events': [
        {'name': 'app_open', 'ts': '2025-09-10T10:26:40.000Z'},
        {
          'name': 'game_end',
          'ts': '2025-09-10T10:26:41.000Z',
          'tz': 120,
          'props': {'result': 'win', 'moves': 34},
        },
      ],
    });
  });

  // The contract's closed list. The platform, the build and the locale come from the Authorization token, never from the body.
  test('the top level is exactly installId, country, context, events', () {
    final body = encode(
      [
        const Event('app_open', 0, props: {'a': 1}, tz: 0),
      ],
      context: '{"plan":"free"}',
    );

    expect(body.keys, ['installId', 'country', 'context', 'events']);
    expect(eventsOf(body).single.keys, ['name', 'ts', 'tz', 'props']);
  });

  test('leaves out what it does not know', () {
    final body = encode([const Event('app_open', 0)], country: null);

    expect(body.keys, ['installId', 'events']);
    expect(eventsOf(body).single.keys, ['name', 'ts']);
  });

  test('timestamps are iso 8601 in utc', () {
    final body = encode([const Event('app_open', 0)]);
    expect(eventsOf(body).single['ts'], '1970-01-01T00:00:00.000Z');
  });

  test('tz is per event, east of utc', () {
    final body = encode([
      const Event('app_open', 0, tz: 120),
      const Event('game_end', 1, tz: -570),
    ]);
    expect(eventsOf(body).map((e) => e['tz']), [120, -570]);
  });

  test('orders events by timestamp, and keeps the order within one', () {
    final body = encode([
      const Event('third', 200),
      for (var i = 0; i < 50; i++) Event('first$i', 100),
    ]);
    expect(
      eventsOf(body).map((e) => e['name']),
      [for (var i = 0; i < 50; i++) 'first$i', 'third'],
    );
  });

  test('equal contexts give the same text, whatever the key order', () {
    expect(
      encodeContext({'plan': 'free', 'seen': true}),
      encodeContext({'seen': true, 'plan': 'free'}),
    );
    expect(
      encodeContext({'plan': 'free'}),
      isNot(encodeContext({'plan': 'premium'})),
    );
  });
}
