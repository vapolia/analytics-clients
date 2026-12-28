package desktop

import "strings"

// priorConsentCountries is the EEA outside France, Italy, Spain and the Netherlands.
var priorConsentCountries = map[string]bool{
	"AT": true, "BE": true, "BG": true, "CY": true, "CZ": true, "DE": true, "DK": true, "EE": true, "FI": true,
	"GR": true, "HR": true, "HU": true, "IE": true, "IS": true, "LI": true, "LT": true, "LU": true, "LV": true,
	"MT": true, "NO": true, "PL": true, "PT": true, "RO": true, "SE": true, "SI": true, "SK": true,
}

// LocaleRequiresPriorConsent reports whether a BCP-47 tag such as fr-FR, the device locale, asks
// before anything may be stored. True when the tag carries no region.
//
// fr-CA answers true and en-CA false: Quebec asks first while the rest of Canada does not, and the
// language is the only signal a locale carries about it. A francophone outside Quebec is asked
// needlessly, an anglophone inside it is not asked at all.
//
// A starting point for your own counsel, not a legal opinion. Authority positions move, and this
// list moves only when the module is updated.
func LocaleRequiresPriorConsent(locale string) bool {
	language, region := splitLocale(locale)
	return region == "" || priorConsentCountries[region] || (region == "CA" && strings.EqualFold(language, "fr"))
}

// splitLocale returns the primary language and the region of a BCP-47 tag, empty when absent. The
// region is the first 2-letter subtag after the language, which skips a script (zh-Hant-TW) and a
// UN M.49 code (es-419, no region).
func splitLocale(locale string) (language, region string) {
	parts := strings.FieldsFunc(strings.TrimSpace(locale), func(r rune) bool { return r == '-' || r == '_' })
	if len(parts) == 0 {
		return "", ""
	}
	if n := len(parts[0]); n == 2 || n == 3 {
		language = parts[0]
	}
	for _, part := range parts[1:] {
		if isRegion(part) {
			return language, strings.ToUpper(part)
		}
	}
	return language, ""
}

func isRegion(s string) bool {
	return len(s) == 2 && isLetter(s[0]) && isLetter(s[1])
}

func isLetter(c byte) bool {
	return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')
}

// joinLocale builds the tag from a language and a region read apart, "und" standing for a language
// that is unknown.
func joinLocale(language, region string) string {
	switch {
	case region == "":
		return language
	case language == "":
		return "und-" + region
	default:
		return language + "-" + region
	}
}
