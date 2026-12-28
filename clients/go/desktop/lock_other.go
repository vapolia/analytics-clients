//go:build !(darwin || linux || freebsd || netbsd || openbsd || dragonfly || windows)

package desktop

import (
	"errors"
	"os"
)

func lockFile(*os.File) error   { return errors.ErrUnsupported }
func unlockFile(*os.File) error { return nil }
