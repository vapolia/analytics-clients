import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/vapolia_analytics.dart';

void main() {
  void expectRegime(bool asksFirst, List<String?> locales) {
    for (final locale in locales) {
      expect(localeRequiresPriorConsent(locale), asksFirst, reason: '$locale');
    }
  }

  test('asks first across the EEA outside the four exempt countries', () {
    expectRegime(true, ['de-DE', 'nb-NO', 'fr-BE']);
    expect(priorConsentCountries, hasLength(26));
  });

  test('does not ask in an exempt country, nor under a notice regime', () {
    expectRegime(false, ['fr-FR', 'it-IT', 'es-ES', 'nl-NL', 'en-GB', 'en-US']);
  });

  test('reads Quebec off the language', () {
    expectRegime(true, ['fr-CA', 'FR_ca']);
    expectRegime(false, ['en-CA']);
  });

  test('asks first when the tag carries no region', () {
    expectRegime(true, [null, '', '  ', 'fr', 'es-419', 'und']);
  });

  test('reads the region past a script, and takes an underscore tag', () {
    expectRegime(false, ['zh-Hant-TW']);
    expectRegime(true, ['de_AT']);
  });
}
