package desktop

import (
	"syscall"
	"unsafe"
)

var (
	procGetUserDefaultGeoName    = kernel32.NewProc("GetUserDefaultGeoName")
	procGetUserDefaultLocaleName = kernel32.NewProc("GetUserDefaultLocaleName")
	procGetUserDefaultUILanguage = kernel32.NewProc("GetUserDefaultUILanguage")
	procLCIDToLocaleName         = kernel32.NewProc("LCIDToLocaleName")
)

// osLocale joins the display language and the "Country or region" setting. The region of the formats
// stands in for the setting before Windows 10 1709, or when it holds no country.
func osLocale() string {
	formats := readString(procGetUserDefaultLocaleName)
	_, region := splitLocale(formats)
	if geo := readString(procGetUserDefaultGeoName); isRegion(geo) {
		region = geo
	}

	language, _ := splitLocale(formats)
	if procGetUserDefaultUILanguage.Find() == nil {
		lang, _, _ := procGetUserDefaultUILanguage.Call()
		var buffer [85]uint16 // LOCALE_NAME_MAX_LENGTH
		if n, _, _ := procLCIDToLocaleName.Call(lang, uintptr(unsafe.Pointer(&buffer[0])), uintptr(len(buffer)), 0); n > 0 {
			if ui, _ := splitLocale(syscall.UTF16ToString(buffer[:])); ui != "" {
				language = ui
			}
		}
	}
	return joinLocale(language, region)
}

// readString calls a function that takes a buffer and its length, and returns 0 when it failed.
func readString(proc *syscall.LazyProc) string {
	if proc.Find() != nil {
		return ""
	}
	var buffer [85]uint16
	if n, _, _ := proc.Call(uintptr(unsafe.Pointer(&buffer[0])), uintptr(len(buffer))); n == 0 {
		return ""
	}
	return syscall.UTF16ToString(buffer[:])
}
