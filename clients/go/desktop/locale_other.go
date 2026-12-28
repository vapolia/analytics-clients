//go:build !windows && !darwin

package desktop

import "os"

func osLocale() string { return posixLocale(os.Getenv) }
