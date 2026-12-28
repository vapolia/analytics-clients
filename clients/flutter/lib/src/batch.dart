import 'dart:convert';

import 'package:flutter/foundation.dart' show mergeSort;

import 'clean.dart';

/// One event, already cleaned.
final class Event {
  const Event(this.name, this.ts, {this.props = const {}, this.tz});

  final String name;

  /// Milliseconds since the epoch.
  final int ts;
  final Map<String, Object> props;

  /// Minutes east of UTC when the event happened, or null when unknown.
  final int? tz;
}

/// What groups events into one request. [context] is canonical JSON text, so two equal contexts share a batch.
typedef BatchKey = ({String installId, String? country, String context});

typedef Pending = ({BatchKey key, Event event});

/// The canonical text of a batch context, sorted by key.
String encodeContext(Map<String, Object> cleaned) => jsonEncode(
    {for (final key in cleaned.keys.toList()..sort()) key: cleaned[key]});

/// The wire shape of `POST /{source}`: `installId`, `country`, `context`, `events` and nothing else.
String encodeBatch(BatchKey key, List<Event> events) {
  // A stable sort: two events of the same millisecond keep the order they were tracked in.
  final ordered = [...events];
  mergeSort(ordered, compare: (a, b) => a.ts.compareTo(b.ts));

  return jsonEncode({
    'installId': key.installId,
    if (key.country != null) 'country': key.country,
    if (key.context != '{}') 'context': jsonDecode(key.context),
    'events': [
      for (final event in ordered)
        {
          'name': event.name,
          'ts': Clean.timestamp(event.ts),
          if (event.tz != null) 'tz': event.tz,
          if (event.props.isNotEmpty) 'props': event.props,
        },
    ],
  });
}
