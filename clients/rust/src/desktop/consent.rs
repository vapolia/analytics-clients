/// The countries that require consent before anything is stored: the EEA outside France, Italy, Spain and the Netherlands.
pub const PRIOR_CONSENT_COUNTRIES: [&str; 26] = [
    "AT", "BE", "BG", "CY", "CZ", "DE", "DK", "EE", "FI", "GR", "HR", "HU", "IE", "IS", "LI", "LT", "LU", "LV", "MT", "NO", "PL", "PT",
    "RO", "SE", "SI", "SK",
];

/// Whether a locale, a BCP-47 tag such as `fr-FR`, requires consent before anything is stored. True when the tag has no region.
///
/// `fr-CA` answers true and `en-CA` false: Quebec asks first while the rest of Canada does not, and the language is the only signal a
/// locale has about it.
///
/// A starting point for your own counsel, not a legal opinion. The list is only as current as the version of the crate.
pub fn locale_requires_prior_consent(locale: Option<&str>) -> bool {
    let (language, region) = split(locale.unwrap_or_default());
    match region.as_deref() {
        None => true,
        Some("CA") => language.is_some_and(|language| language == "fr"),
        Some(region) => PRIOR_CONSENT_COUNTRIES.contains(&region),
    }
}

/// The language and the region of a BCP-47 tag or of a POSIX locale. The region is the first two-letter subtag after the language, which
/// skips a script (`zh-Hant-TW`) and a UN M.49 code (`es-419`).
pub(super) fn split(locale: &str) -> (Option<String>, Option<String>) {
    // POSIX adds a charset and a modifier: fr_BE.UTF-8@euro.
    let tag = locale.trim().split(['.', '@']).next().unwrap_or_default();
    let mut parts = tag.split(['-', '_']).filter(|part| !part.is_empty());

    let language = parts.next().filter(|part| matches!(part.len(), 2 | 3)).map(str::to_ascii_lowercase);
    let region = parts.find(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic())).map(str::to_ascii_uppercase);
    (language, region)
}
