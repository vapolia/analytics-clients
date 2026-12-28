package desktop

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"

	"github.com/vapolia/analytics-clients/clients/go/internal/sender"
)

const (
	spoolVersion = 1
	// spoolSlots is how many processes of one app may spool at once. The next ones hold their events
	// in memory only.
	spoolSlots = 8
)

// fileSpool keeps unsent events on disk, one file per running process.
//
// A process locks a slot at its first write and keeps it until it ends, so no two processes write
// the same file. A file whose slot is unlocked belongs to an ended process: the next one to start
// reads it under the lock and deletes it, so its events are sent once.
type fileSpool struct {
	path     string
	capacity int

	// Set once this process owns a slot.
	lock *fileLock
	own  string
}

type spoolContent struct {
	Version int         `json:"v"`
	Items   []spoolItem `json:"items"`
}

type spoolItem struct {
	InstallID string         `json:"id"`
	Device    spoolDevice    `json:"d"`
	Context   string         `json:"c,omitempty"`
	Name      string         `json:"n"`
	Ts        time.Time      `json:"t"`
	Props     map[string]any `json:"p,omitempty"`
	Tz        *int           `json:"z,omitempty"`
}

type spoolDevice struct {
	Country string `json:"Country,omitempty"`
}

func (s *fileSpool) slot(i int) string {
	if i == 0 {
		return s.path
	}
	return fmt.Sprintf("%s.%d", s.path, i)
}

func exists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

// ended calls fn on each file left by an ended process, under its lock.
func (s *fileSpool) ended(fn func(path string)) {
	for i := range spoolSlots {
		path := s.slot(i)
		if !exists(path) {
			continue
		}
		lock, err := tryLock(path + ".lock")
		if err != nil {
			continue
		}
		if exists(path) {
			fn(path)
		}
		lock.release()
	}
}

func (s *fileSpool) Load() []sender.Item {
	var items []sender.Item
	s.ended(func(path string) {
		if len(items) >= s.capacity {
			return
		}
		content, err := os.ReadFile(path)
		// Kept on disk, the events would be sent again by the next process.
		if remove(path) != nil || err != nil {
			return
		}
		items = append(items, decodeSpool(content)...)
	})
	return items[:min(len(items), s.capacity)]
}

func decodeSpool(content []byte) []sender.Item {
	var file spoolContent
	if json.Unmarshal(content, &file) != nil || file.Version != spoolVersion {
		return nil
	}

	items := make([]sender.Item, 0, len(file.Items))
	for _, item := range file.Items {
		id, ok := sender.InstallID(item.InstallID)
		name := sender.Text(item.Name, sender.MaxValueLength)
		if !ok || name == "" {
			continue
		}
		if item.Context == "" {
			item.Context = "{}"
		}
		items = append(items, sender.Item{
			Key: sender.Key{InstallID: id, Country: sender.Country(item.Device.Country), Context: item.Context},
			Event: sender.Event{
				Name:  name,
				Ts:    item.Ts,
				Tz:    sender.Tz(item.Tz),
				Props: sender.Scalars(item.Props, sender.MaxPropsPerEvent),
			},
		})
	}
	return items
}

// Save writes the oldest events, up to the capacity.
func (s *fileSpool) Save(items []sender.Item) error {
	if len(items) == 0 {
		if s.lock == nil {
			return nil
		}
		return remove(s.own)
	}

	file := spoolContent{Version: spoolVersion}
	for _, item := range items[:min(len(items), s.capacity)] {
		file.Items = append(file.Items, spoolItem{
			InstallID: item.Key.InstallID,
			Device:    spoolDevice{item.Key.Country},
			Context:   item.Key.Context,
			Name:      item.Event.Name,
			Ts:        item.Event.Ts,
			Props:     item.Event.Props,
			Tz:        item.Event.Tz,
		})
	}
	content, err := json.Marshal(file)
	if err != nil {
		return err
	}

	if err := s.claim(); err != nil {
		return err
	}
	if err := writeAtomic(s.own, content); err != nil {
		// The previous content holds events that may be leaving now.
		return errors.Join(err, remove(s.own))
	}
	return nil
}

func (s *fileSpool) claim() error {
	if s.lock != nil {
		return nil
	}
	if err := os.MkdirAll(filepath.Dir(s.path), 0o700); err != nil {
		return err
	}

	for i := range spoolSlots {
		path := s.slot(i)
		lock, err := tryLock(path + ".lock")
		if errors.Is(err, errLocked) {
			continue
		}
		if err != nil {
			return err
		}
		if exists(path) { // left by a process that ended since the start: for the next start
			lock.release()
			continue
		}
		s.lock, s.own = lock, path
		return nil
	}
	return errors.New("every spool file is in use")
}

func (s *fileSpool) Clear() {
	if s.lock != nil {
		_ = remove(s.own)
	}
	s.ended(func(path string) { _ = remove(path) })
}

func (s *fileSpool) Close() {
	if s.lock != nil {
		s.lock.release()
		s.lock = nil
	}
}
