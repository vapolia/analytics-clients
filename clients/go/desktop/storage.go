package desktop

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
)

// Storage holds the install id, its dates and the answer to the consent question.
type Storage interface {
	// Update hands the stored values to fn and stores them back when fn returns true. No other
	// process may write between the two. fn may run more than once. Nothing may be written when fn
	// returns false.
	Update(fn func(values map[string]string) bool) error
}

const (
	identityFile = "vapolia-analytics-identity.json"
	spoolFile    = "vapolia-analytics-spool.json"
)

// fileStorage is one JSON file, with the keys and the format of the .NET client's.
type fileStorage struct {
	path string
	mu   sync.Mutex
}

func (s *fileStorage) Update(fn func(values map[string]string) bool) error {
	s.mu.Lock()
	defer s.mu.Unlock()

	// Without a file, a caller that changes nothing leaves no trace on disk, the lock file included.
	if _, err := os.Stat(s.path); errors.Is(err, fs.ErrNotExist) && !fn(map[string]string{}) {
		return nil
	}

	if err := os.MkdirAll(filepath.Dir(s.path), 0o700); err != nil {
		return err
	}
	lock, err := waitLock(s.path + ".lock")
	if err != nil {
		return err
	}
	defer lock.release()

	values, err := s.read()
	if err != nil {
		return err
	}
	before := maps.Clone(values)
	if !fn(values) || maps.Equal(before, values) {
		return nil
	}

	content, err := json.Marshal(values)
	if err != nil {
		return err
	}
	return writeAtomic(s.path, content)
}

func (s *fileStorage) read() (map[string]string, error) {
	content, err := os.ReadFile(s.path)
	if err != nil && !errors.Is(err, fs.ErrNotExist) {
		return nil, err
	}

	// An unreadable content starts over: the question is asked again.
	var values map[string]string
	if json.Unmarshal(content, &values) != nil || values == nil {
		return map[string]string{}, nil
	}
	return values, nil
}

// defaultDir is the per-user application data directory of the app.
func defaultDir(appID string) (string, error) {
	if appID == "" {
		return "", errors.New("analytics: AppId is required")
	}
	if appID != strings.TrimSpace(appID) || strings.Trim(appID, ".") == "" || strings.HasSuffix(appID, ".") ||
		strings.ContainsFunc(appID, func(r rune) bool { return r < ' ' || strings.ContainsRune(`/\:*?"<>|`, r) }) {
		return "", fmt.Errorf("analytics: AppId %q is not usable as a folder name", appID)
	}

	root, err := userDataDir()
	if err != nil {
		return "", fmt.Errorf("analytics: no user data directory, set Advanced.DataDirectory: %w", err)
	}
	return filepath.Join(root, appID), nil
}

func userDataDir() (string, error) {
	switch runtime.GOOS {
	case "windows":
		return os.UserCacheDir() // %LOCALAPPDATA%
	case "darwin":
		return os.UserConfigDir() // ~/Library/Application Support
	}

	// The XDG specification ignores a relative path.
	if dir := os.Getenv("XDG_DATA_HOME"); filepath.IsAbs(dir) {
		return dir, nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".local", "share"), nil
}

// writeAtomic replaces a file whole: a reader or a crash sees the old content or the new one.
func writeAtomic(path string, content []byte) error {
	temp := path + ".tmp"
	f, err := os.OpenFile(temp, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	_, err = f.Write(content)
	if err == nil {
		err = f.Sync()
	}
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	if err == nil {
		err = retryOnWindows(func() error { return os.Rename(temp, path) })
	}
	if err != nil {
		_ = os.Remove(temp)
	}
	return err
}

// remove deletes a file. A missing file is a success.
func remove(path string) error {
	err := retryOnWindows(func() error { return os.Remove(path) })
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	return err
}

// retryOnWindows covers an antivirus or an indexer that opened the file for a few milliseconds.
func retryOnWindows(fn func() error) error {
	err := fn()
	for i := 0; i < 10 && err != nil && runtime.GOOS == "windows" && !errors.Is(err, fs.ErrNotExist); i++ {
		time.Sleep(5 * time.Millisecond)
		err = fn()
	}
	return err
}

// errLocked is returned when another process, or another client of this one, holds the lock.
var errLocked = errors.New("locked by another process")

// fileLock is an exclusive lock between processes. The system releases it when the process ends,
// however it ends. The lock file itself stays: deleting it would let two processes lock two files.
type fileLock struct{ file *os.File }

func tryLock(path string) (*fileLock, error) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	if err := lockFile(f); err != nil {
		_ = f.Close()
		return nil, err
	}
	return &fileLock{f}, nil
}

// waitLock waits up to a second: the lock is held for the time of a read and a write.
func waitLock(path string) (*fileLock, error) {
	deadline := time.Now().Add(time.Second)
	for {
		lock, err := tryLock(path)
		if !errors.Is(err, errLocked) || time.Now().After(deadline) {
			return lock, err
		}
		time.Sleep(time.Millisecond)
	}
}

func (l *fileLock) release() {
	_ = unlockFile(l.file)
	_ = l.file.Close()
}
