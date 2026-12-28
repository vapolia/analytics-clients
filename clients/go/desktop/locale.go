package desktop

import "strings"

// posixLocale reads the locale environment variables: the region from the formats (LC_MONETARY, what
// a desktop's region setting writes), the language from the messages, LANG standing for both.
func posixLocale(getenv func(string) string) string {
	first := func(names ...string) string {
		for _, name := range names {
			if value := getenv(name); value != "" {
				// fr_BE.UTF-8@euro
				value, _, _ = strings.Cut(value, ".")
				value, _, _ = strings.Cut(value, "@")
				return value
			}
		}
		return ""
	}

	// "C" and "POSIX" are too short and too long for a language.
	language, _ := splitLocale(first("LC_ALL", "LC_MESSAGES", "LANG"))
	_, region := splitLocale(first("LC_ALL", "LC_MONETARY", "LANG"))
	return joinLocale(language, region)
}

// appleLocale turns an AppleLocale such as fr_BE, zh-Hant_TW or en_US@rg=bezzzz into a tag. The rg
// key is a region chosen apart from the language's.
func appleLocale(value string) string {
	base, keywords, _ := strings.Cut(strings.TrimSpace(value), "@")
	language, region := splitLocale(base)
	for _, keyword := range strings.Split(keywords, ";") {
		if rg, ok := strings.CutPrefix(keyword, "rg="); ok && len(rg) >= 2 && isRegion(rg[:2]) {
			region = strings.ToUpper(rg[:2])
		}
	}
	return joinLocale(language, region)
}
