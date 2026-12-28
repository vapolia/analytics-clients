package sender

import (
	"encoding/json"
	"maps"
	"math"
	"net/netip"
	"slices"
	"strings"
	"time"
	"unicode"
)

// Limits mirrored from the collector's EventSanitizer, which applies them again on arrival.
const (
	MaxEventsPerBatch = 100
	MaxPropsPerEvent  = 12
	MaxContextKeys    = 12
	MaxValueLength    = 64
)

// MaxEventAge is how far back the collector accepts a timestamp.
const MaxEventAge = 7 * 24 * time.Hour

// Scalars serves both an event's props and a batch context: scalars only, capped in count and
// in length. Keys are cleaned like the values.
func Scalars(props map[string]any, maxKeys int) map[string]any {
	if len(props) == 0 {
		return nil
	}

	kept := make(map[string]any, min(len(props), maxKeys))
	for _, key := range slices.Sorted(maps.Keys(props)) {
		if len(kept) == maxKeys {
			break
		}

		value := props[key]
		key := Text(key, MaxValueLength)
		if key == "" {
			continue
		}

		switch v := value.(type) {
		case string:
			if s := Text(v, MaxValueLength); s != "" {
				kept[key] = s
			}
		case bool:
			kept[key] = v
		case int:
			kept[key] = float64(v)
		case int32:
			kept[key] = float64(v)
		case int64:
			kept[key] = float64(v)
		case float32:
			addFinite(kept, key, float64(v))
		case float64:
			addFinite(kept, key, v)
		}
	}

	if len(kept) == 0 {
		return nil
	}
	return kept
}

func addFinite(kept map[string]any, key string, v float64) {
	// NaN and the infinities are not representable in jsonb.
	if !math.IsNaN(v) && !math.IsInf(v, 0) {
		kept[key] = v
	}
}

// Text trims, strips control characters, caps the length, and turns blank into empty.
func Text(value string, maxLength int) string {
	trimmed := strings.TrimSpace(value)
	if trimmed == "" {
		return ""
	}

	runes := []rune(trimmed)
	if len(runes) > maxLength {
		runes = runes[:maxLength]
	}

	cleaned := make([]rune, 0, len(runes))
	for _, r := range runes {
		if !unicode.IsControl(r) {
			cleaned = append(cleaned, r)
		}
	}

	return strings.TrimSpace(string(cleaned))
}

// Country accepts exactly two ASCII letters, or nothing: truncating would turn "GERMANY" into
// "GE", which is Georgia.
func Country(value string) string {
	trimmed := strings.TrimSpace(value)
	if len([]rune(trimmed)) != 2 {
		return ""
	}
	for _, r := range trimmed {
		if r > unicode.MaxASCII || !unicode.IsLetter(r) {
			return ""
		}
	}
	return strings.ToUpper(trimmed)
}

// CountrySet normalizes a list of excluded countries for lookups with a cleaned country.
func CountrySet(countries []string) map[string]bool {
	set := make(map[string]bool, len(countries))
	for _, country := range countries {
		set[strings.ToUpper(strings.TrimSpace(country))] = true
	}
	return set
}

// EncodeContext cleans a batch context and returns it as canonical JSON. encoding/json sorts map
// keys, so identical contexts produce identical text, which is what lets the batch key be a string.
func EncodeContext(context map[string]any) string {
	kept := Scalars(context, MaxContextKeys)
	if len(kept) == 0 {
		return "{}"
	}

	encoded, err := json.Marshal(kept)
	if err != nil {
		return "{}"
	}
	return string(encoded)
}

// Tz keeps an offset within the real range, UTC−12:00 to UTC+14:00, and drops anything else.
func Tz(tz *int) *int {
	if tz == nil || *tz < -12*60 || *tz > 14*60 {
		return nil
	}
	v := *tz
	return &v
}

// InstallID accepts the canonical UUID form only, and refuses the nil UUID.
func InstallID(value string) (string, bool) {
	id := strings.ToLower(strings.TrimSpace(value))
	if len(id) != 36 {
		return "", false
	}

	isNil := true
	for i, r := range id {
		switch i {
		case 8, 13, 18, 23:
			if r != '-' {
				return "", false
			}
		default:
			if !isHex(r) {
				return "", false
			}
			if r != '0' {
				isNil = false
			}
		}
	}

	if isNil {
		return "", false
	}
	return id, true
}

func isHex(r rune) bool {
	return (r >= '0' && r <= '9') || (r >= 'a' && r <= 'f')
}

// ClientAddress returns one IPv4 or IPv6 address, or "". An IPv4-mapped IPv6 address becomes its
// IPv4 form, and an IPv6 zone is removed.
func ClientAddress(value string) string {
	addr, err := netip.ParseAddr(strings.TrimSpace(value))
	if err != nil {
		return ""
	}
	return addr.Unmap().WithZone("").String()
}
