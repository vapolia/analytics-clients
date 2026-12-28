// Limits mirrored from the collector's EventSanitizer, which applies them again on arrival.
const maxEventsPerBatch = 100;
const maxPropsPerEvent = 12;
const maxContextKeys = 12;
const maxValueLength = 64;

/// How far back the collector accepts a timestamp. Older events are dropped instead of sent.
const maxEventAge = Duration(days: 7);

abstract final class Clean {
  // C0 and C1. Postgres rejects U+0000 in `text` and `jsonb`.
  static final _controlCharacters = RegExp(r'[\x00-\x1f\x7f-\x9f]');
  static final _country = RegExp(r'^[A-Za-z]{2}$');
  static final _uuid = RegExp(
    r'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$',
  );
  static const _nilUuid = '00000000-0000-0000-0000-000000000000';

  /// Trims, caps the length, strips control characters, and turns blank into null.
  static String? text(String? value) {
    var text = value?.trim() ?? '';
    if (text.length > maxValueLength) {
      // Never half an emoji: a lone surrogate reaches the collector as U+FFFD.
      final last = text.codeUnitAt(maxValueLength - 1);
      final isHighSurrogate = last >= 0xd800 && last <= 0xdbff;
      text = text.substring(
        0,
        isHighSurrogate ? maxValueLength - 1 : maxValueLength,
      );
    }
    text = text.replaceAll(_controlCharacters, '').trim();
    return text.isEmpty ? null : text;
  }

  /// Exactly two ASCII letters, or null: truncating would turn "GERMANY" into "GE", which is Georgia.
  static String? country(String? value) {
    final trimmed = value?.trim() ?? '';
    return _country.hasMatch(trimmed) ? trimmed.toUpperCase() : null;
  }

  /// The canonical UUID form only, and never the nil UUID.
  static String? installId(String? value) {
    final id = value?.trim().toLowerCase() ?? '';
    return _uuid.hasMatch(id) && id != _nilUuid ? id : null;
  }

  /// Scalars only, capped in count and in length. Keys are cleaned like the values.
  ///
  /// An enum is kept by name and a [DateTime] as UTC text. [dropped] receives the key and the reason of each pair left out. A null
  /// or blank value is an omission, not a drop.
  static Map<String, Object> props(
    Map<String, Object?>? props, {
    int maxKeys = maxPropsPerEvent,
    void Function(String key, String reason)? dropped,
  }) {
    final kept = <String, Object>{};
    if (props == null) return kept;

    for (final MapEntry(key: rawKey, :value) in props.entries) {
      if (kept.length == maxKeys) {
        dropped?.call(rawKey, 'more than $maxKeys keys');
        break;
      }

      final key = text(rawKey);
      if (key == null) {
        dropped?.call(rawKey, 'empty key');
        continue;
      }

      switch (value) {
        case null:
          break;
        case bool():
        case int():
          kept[key] = value;
        // NaN and the infinities are not representable in jsonb.
        case double() when !value.isFinite:
          dropped?.call(key, 'not a finite number');
        // `moves` reads as 34, not 34.0.
        case double():
          final isWhole = value == value.floorToDouble() && value.abs() < 1e15;
          kept[key] = isWhole ? value.toInt() : value;
        case String():
          if (text(value) case final cleaned?) kept[key] = cleaned;
        case Enum():
          if (text(value.name) case final cleaned?) kept[key] = cleaned;
        case DateTime():
          kept[key] = timestamp(value.millisecondsSinceEpoch);
        default:
          dropped?.call(key, 'unsupported type ${value.runtimeType}');
      }
    }
    return kept;
  }

  /// ISO 8601, UTC, to the millisecond.
  static String timestamp(int millisecondsSinceEpoch) =>
      DateTime.fromMillisecondsSinceEpoch(millisecondsSinceEpoch, isUtc: true)
          .toIso8601String();
}
