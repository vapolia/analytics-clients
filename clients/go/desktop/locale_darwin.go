package desktop

import (
	"context"
	"os"
	"os/exec"
	"time"
)

// osLocale reads the Language & Region setting through the system's defaults tool: the API needs cgo.
// The environment is the fallback, and an app started from the Finder has none.
func osLocale() string {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()

	out, err := exec.CommandContext(ctx, "/usr/bin/defaults", "read", "-g", "AppleLocale").Output()
	if err == nil {
		if locale := appleLocale(string(out)); locale != "" {
			return locale
		}
	}
	return posixLocale(os.Getenv)
}
