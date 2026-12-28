/// The default answer for `requiresPriorConsent`, from the regimes listed in OBLIGATIONS.md: the EEA outside France, Italy, Spain
/// and the Netherlands.
const Set<String> priorConsentCountries = {
  'AT', 'BE', 'BG', 'CY', 'CZ', 'DE', 'DK', 'EE', 'FI', 'GR', 'HR', 'HU', //
  'IE', 'IS', 'LI', 'LT', 'LU', 'LV', 'MT', 'NO', 'PL', 'PT', 'RO', 'SE', //
  'SI', 'SK',
};

/// Whether [locale], a BCP-47 tag such as `fr-FR`, asks before anything may be stored. True when the tag carries no region.
///
/// `fr-CA` answers true and `en-CA` false: Quebec asks first while the rest of Canada does not, and the language is the only signal
/// a locale carries about it. A francophone outside Quebec is asked needlessly, an anglophone inside it is not asked at all.
///
/// A starting point for your own counsel, not a legal opinion. This list changes only when the package is updated.
bool localeRequiresPriorConsent(String? locale) {
  final parts = (locale ?? '')
      .trim()
      .replaceAll('_', '-')
      .split('-')
      .where((part) => part.isNotEmpty)
      .toList();

  // The first 2-letter subtag after the language, which skips a script (zh-Hant-TW) and a UN M.49 code (es-419, no region).
  final region = parts
      .skip(1)
      .where((part) => RegExp(r'^[A-Za-z]{2}$').hasMatch(part))
      .firstOrNull
      ?.toUpperCase();

  if (region == null || priorConsentCountries.contains(region)) return true;
  return region == 'CA' && parts.first.toLowerCase() == 'fr';
}
