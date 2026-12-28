import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/clean.dart';

enum Difficulty { easy }

void main() {
  test('text trims, caps and strips control characters', () {
    expect(Clean.text('  hello  '), 'hello');
    expect(Clean.text('a\u0000b\u009f'), 'ab');
    expect(Clean.text('x' * 100), hasLength(maxValueLength));
    expect(Clean.text('   '), isNull);
    expect(Clean.text('\u0000'), isNull);
    expect(Clean.text(null), isNull);
  });

  test('text never splits a surrogate pair', () {
    final head = 'x' * (maxValueLength - 1);
    expect(Clean.text('$head😀'), head);
  });

  test('country is two ascii letters or nothing', () {
    expect(Clean.country('fr'), 'FR');
    expect(Clean.country(' FR '), 'FR');
    for (final unusable in ['GERMANY', 'F', 'F1', '419', 'FR\n1', null]) {
      expect(Clean.country(unusable), isNull, reason: '$unusable');
    }
  });

  test('install id is a canonical non-nil uuid', () {
    expect(
      Clean.installId('AABBCCDD-0000-0000-0000-00000000000F'),
      'aabbccdd-0000-0000-0000-00000000000f',
    );
    for (final unusable in [
      '00000000-0000-0000-0000-000000000000',
      'not-a-uuid',
      '11111111000000000000000011111111',
      null,
    ]) {
      expect(Clean.installId(unusable), isNull, reason: '$unusable');
    }
  });

  test('props keep capped scalars only, and report what is left out', () {
    final dropped = <String>[];
    final kept = Clean.props(
      {
        'mode': 'x' * (maxValueLength + 10),
        'ok': true,
        'moves': 34,
        'whole': 34.0,
        'ratio': 0.5,
        'difficulty': Difficulty.easy,
        'at': DateTime.utc(2026, 11, 16, 9, 30),
        'nested': {'a': 1},
        'list': [1, 2],
        'nan': double.nan,
        'infinite': double.infinity,
        'blank': '   ',
        'nothing': null,
      },
      dropped: (key, reason) => dropped.add('$key: $reason'),
    );

    expect(kept, {
      'mode': 'x' * maxValueLength,
      'ok': true,
      'moves': 34,
      'whole': 34,
      'ratio': 0.5,
      'difficulty': 'easy',
      'at': '2026-11-16T09:30:00.000Z',
    });
    expect(kept['whole'], isA<int>());
    expect(dropped, [
      startsWith('nested: unsupported type'),
      startsWith('list: unsupported type'),
      'nan: not a finite number',
      'infinite: not a finite number',
    ]);
  });

  test('props are capped at 12 keys, reported once', () {
    final reasons = <String>[];
    final kept = Clean.props(
      {for (var i = 0; i <= 20; i++) 'p$i': i},
      dropped: (_, reason) => reasons.add(reason),
    );

    expect(kept.keys, [for (var i = 0; i < 12; i++) 'p$i']);
    expect(reasons, ['more than 12 keys']);
  });

  test('prop keys are cleaned like values', () {
    final kept = Clean.props({
      'k' * (maxValueLength + 10): 1,
      ' mo\u0000de ': 'x',
      '   ': 2,
    });

    expect(kept, {'k' * maxValueLength: 1, 'mode': 'x'});
  });
}
