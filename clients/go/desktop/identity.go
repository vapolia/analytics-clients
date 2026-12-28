package desktop

import (
	"crypto/rand"
	"fmt"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"github.com/vapolia/analytics-clients/clients/go/internal/sender"
)

// The keys of the .NET client. optedOutAt is the date the refusal clock counts from.
const (
	keyID         = "vapolia.analytics.installId"
	keyIssuedAt   = "vapolia.analytics.installIdIssuedAt"
	keyFirstSeen  = "vapolia.analytics.firstSeen"
	keyOptedOut   = "vapolia.analytics.optedOut"
	keyOptedOutAt = "vapolia.analytics.optedOutAt"
	// Survives an opposition, unlike firstSeen: holds no identifier, only that first_open was due once.
	keyFirstRunDone = "vapolia.analytics.firstRunDone"
)

// defaultLifetime is 13 months, the legal ceiling, minus a margin for clock drift.
const defaultLifetime = 390 * 24 * time.Hour

// InstallSeed is an installation this client did not create: the identity of an app measured by
// something else before.
type InstallSeed struct {
	// InstallId is the existing id, in canonical UUID form. Anything else is ignored.
	InstallId string
	// IssuedAt is when that id was created: the renewal counts from it.
	IssuedAt time.Time
	// FirstSeen is when the installation was first measured. It survives every renewal.
	FirstSeen time.Time
}

// InstallAgeBucket is the age of an installation as "0", "1-7", "8-30", "31-90" or "90+" days, for an
// app that puts it in its context.
func InstallAgeBucket(firstSeen, now time.Time) string {
	switch days := now.Sub(firstSeen).Hours() / 24; {
	case days < 1:
		return "0"
	case days < 8:
		return "1-7"
	case days < 31:
		return "8-30"
	case days < 91:
		return "31-90"
	default:
		return "90+"
	}
}

// identity is the install id and the answer to the consent question.
type identity struct {
	storage              Storage
	now                  func() time.Time
	idLifetime           time.Duration
	refusalLifetime      time.Duration
	requiresPriorConsent bool

	seedMu sync.Mutex
	seed   func() *InstallSeed

	// refused holds for the process a refusal that could not be stored.
	refused atomic.Bool
}

// readAnswer returns the stored answer: true accepted, false refused, nil not answered. It refreshes
// or removes the date of a refusal in values, and reports whether it did.
func (i *identity) readAnswer(values map[string]string) (accepted *bool, changed bool) {
	stored, ok := values[keyOptedOut]
	if !ok {
		return nil, false
	}
	answer := stored != "true"
	if answer {
		return &answer, false
	}

	now := i.now()
	at, dated := readTime(values, keyOptedOutAt)
	age := now.Sub(at)
	if dated && age >= i.refusalLifetime {
		delete(values, keyOptedOut)
		delete(values, keyOptedOutAt)
		return nil, true
	}

	// Refreshed on every read, unlike the id: an opposition does not lapse while the app is in use.
	// Once per 390th of its lifetime, a day by default, spares a write per read.
	if !dated || age < 0 || age >= i.refusalLifetime/390 {
		writeTime(values, keyOptedOutAt, now)
		return &answer, true
	}
	return &answer, false
}

func (i *identity) optedOutBy(accepted *bool) bool {
	if i.refused.Load() {
		return true
	}
	if accepted == nil {
		return i.requiresPriorConsent
	}
	return !*accepted
}

// answer fails only when the storage cannot be read.
func (i *identity) answer() (*bool, error) {
	if i.refused.Load() {
		return new(bool), nil
	}

	var accepted *bool
	read := false
	err := i.storage.Update(func(values map[string]string) (changed bool) {
		read = true
		accepted, changed = i.readAnswer(values)
		return changed
	})
	if read {
		return accepted, nil
	}
	return nil, err
}

func (i *identity) optedOut() (bool, error) {
	accepted, err := i.answer()
	return err != nil || i.optedOutBy(accepted), err
}

func (i *identity) setOptedOut(value bool) error {
	err := i.storage.Update(func(values map[string]string) bool {
		values[keyOptedOut] = strconv.FormatBool(value)
		delete(values, keyOptedOutAt)
		if value {
			writeTime(values, keyOptedOutAt, i.now())
			// Opting back in later does not resume the same installation.
			delete(values, keyID)
			delete(values, keyIssuedAt)
			delete(values, keyFirstSeen)
		}
		return true
	})
	if value {
		i.refused.Store(err != nil)
	} else if err == nil {
		i.refused.Store(false)
	}
	return err
}

// installID returns the current id, reissued when the old one reached its ceiling, and "" when
// opted out.
func (i *identity) installID() (string, error) {
	i.adoptSeed()

	var id string
	err := i.storage.Update(func(values map[string]string) bool {
		id = ""
		accepted, changed := i.readAnswer(values)
		if i.optedOutBy(accepted) {
			return changed
		}

		now := i.now()
		stored, valid := sender.InstallID(values[keyID])
		issuedAt, dated := readTime(values, keyIssuedAt)
		// A clock moved backwards would otherwise freeze the id: reissue rather than extend.
		if valid && dated && now.Sub(issuedAt) < i.idLifetime && issuedAt.Sub(now) <= 24*time.Hour {
			id = stored
			return changed
		}

		id = newUUID()
		values[keyID] = id
		writeTime(values, keyIssuedAt, now)
		// Kept across renewals: an installation that has run for thirteen months is not a new one.
		if _, seen := readTime(values, keyFirstSeen); !seen {
			writeTime(values, keyFirstSeen, now)
		}
		values[keyFirstRunDone] = "true"
		return true
	})
	if err != nil {
		return "", err
	}
	return id, nil
}

func (i *identity) isFirstRun() bool {
	i.adoptSeed()

	first := false
	_ = i.storage.Update(func(values map[string]string) bool {
		_, seen := readTime(values, keyFirstSeen)
		first = values[keyFirstRunDone] == "" && !seen
		return false
	})
	return first
}

func (i *identity) firstSeen() (at time.Time, ok bool) {
	i.adoptSeed()

	_ = i.storage.Update(func(values map[string]string) bool {
		accepted, changed := i.readAnswer(values)
		if i.optedOutBy(accepted) {
			at, ok = time.Time{}, false
		} else {
			at, ok = readTime(values, keyFirstSeen)
		}
		return changed
	})
	return at, ok
}

func (i *identity) take(seed InstallSeed) bool {
	id, valid := sender.InstallID(seed.InstallId)
	if !valid {
		return false
	}

	taken := false
	err := i.storage.Update(func(values map[string]string) bool {
		taken = false
		accepted, changed := i.readAnswer(values)
		if _, has := sender.InstallID(values[keyID]); has || i.optedOutBy(accepted) {
			return changed
		}

		values[keyID] = id
		writeTime(values, keyIssuedAt, seed.IssuedAt)
		writeTime(values, keyFirstSeen, seed.FirstSeen)
		values[keyFirstRunDone] = "true"
		taken = true
		return true
	})
	return taken && err == nil
}

// adoptSeed asks for the seed once, when there is no id and the person is not opted out.
func (i *identity) adoptSeed() {
	i.seedMu.Lock()
	defer i.seedMu.Unlock()
	if i.seed == nil {
		return
	}

	wanted := false
	_ = i.storage.Update(func(values map[string]string) bool {
		accepted, changed := i.readAnswer(values)
		_, has := sender.InstallID(values[keyID])
		wanted = !has && !i.optedOutBy(accepted)
		return changed
	})
	if !wanted {
		return
	}

	seed := i.seed()
	i.seed = nil
	if seed != nil {
		i.take(*seed)
	}
}

// Dates are stored in milliseconds since 1970, as text.
func readTime(values map[string]string, key string) (time.Time, bool) {
	ms, err := strconv.ParseInt(values[key], 10, 64)
	if err != nil {
		return time.Time{}, false
	}
	return time.UnixMilli(ms), true
}

func writeTime(values map[string]string, key string, at time.Time) {
	values[key] = strconv.FormatInt(at.UnixMilli(), 10)
}

// newUUID draws a random UUID (version 4).
func newUUID() string {
	var b [16]byte
	_, _ = rand.Read(b[:]) // never fails since Go 1.24
	b[6] = b[6]&0x0f | 0x40
	b[8] = b[8]&0x3f | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[:4], b[4:6], b[6:8], b[8:10], b[10:])
}
