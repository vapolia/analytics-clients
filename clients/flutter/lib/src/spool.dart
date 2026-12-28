import 'dart:convert';

import 'package:flutter/foundation.dart' show mergeSort;

import 'batch.dart';
import 'clean.dart';
import 'storage.dart';

/// Keeps the unsent events across the death of the process.
///
/// Events are read back once: [load] removes them. A lost event is a missing count, a duplicated one a wrong count.
final class Spool {
  Spool(this._storage, String source, this._capacity)
      : key = 'vapolia.analytics.spool.$source';

  static const _version = 1;

  final SerialStorage _storage;
  final int _capacity;
  final String key;
  bool _mayExist = true;

  Future<void> save(List<Pending> items) {
    if (items.isEmpty) return _mayExist ? clear() : Future.value();

    // Beyond the cap the oldest are kept.
    final kept = [...items];
    mergeSort(kept, compare: (a, b) => a.event.ts.compareTo(b.event.ts));

    _mayExist = true;
    return _storage.write(
      key,
      jsonEncode({
        'v': _version,
        'items': [
          for (final (key: batch, :event) in kept.take(_capacity))
            {
              'id': batch.installId,
              'd': batch.country,
              'c': batch.context,
              'n': event.name,
              't': event.ts,
              'z': event.tz,
              'p': event.props,
            },
        ],
      }),
    );
  }

  Future<List<Pending>> load() async {
    final content = await _storage.read(key);
    if (content == null) {
      _mayExist = false;
      return [];
    }
    await clear();

    try {
      final file = jsonDecode(content) as Map<String, Object?>;
      if (file['v'] != _version) return [];
      return [
        for (final item in (file['items']! as List<Object?>).take(_capacity))
          if (_decode(item) case final pending?) pending,
      ];
    } catch (_) {
      // A truncated payload is not worth a recovery path.
      return [];
    }
  }

  Future<void> clear() {
    _mayExist = false;
    return _storage.remove(key);
  }

  static Pending? _decode(Object? item) {
    if (item
        case {
          'id': final String id,
          'd': final String? country,
          'c': final String context,
          'n': final String name,
          't': final int ts,
          'z': final int? tz,
          'p': final Map<String, Object?> props,
        }) {
      final installId = Clean.installId(id);
      if (installId == null) return null;
      return (
        key: (
          installId: installId,
          country: country,
          context: encodeContext(
            Clean.props(jsonDecode(context) as Map<String, Object?>),
          ),
        ),
        event: Event(name, ts, props: Clean.props(props), tz: tz),
      );
    }
    return null;
  }
}
