package analytics

import "github.com/vapolia/analytics-clients/clients/go/internal/sender"

// Limits mirrored from the collector's EventSanitizer, which applies them again on arrival.
const (
	MaxEventsPerBatch = sender.MaxEventsPerBatch
	MaxPropsPerEvent  = sender.MaxPropsPerEvent
	MaxContextKeys    = sender.MaxContextKeys
	MaxValueLength    = sender.MaxValueLength
)

// MaxEventAge is how far back the collector accepts a timestamp.
const MaxEventAge = sender.MaxEventAge

// Device is what the body still says about the device: its region, and nothing else.
//
// The platform, the build, the OS version, the device class and the store come from the
// Authorization token, which names the build that was issued it — so no client sends them. Country
// stays because it is the axis of the source's ExcludedCountries filter. Same shape as the .NET
// client's Device record.
type Device struct {
	// Country is ISO 3166-1 alpha-2, from the device's region setting — never from the client
	// address, and never a geolocation of the IP.
	Country string
}
