// Package desktop is the client of the Vapolia audience-measurement collector for a desktop app on
// Windows, macOS or Linux.
//
// It owns what the server client of the parent package asks its caller for: a random install id
// renewed after 390 days, the answer to the consent question, the country from the region setting,
// and the events that could not be sent, kept on disk. Ship it with a build token at most, never with
// a server token, which anyone can extract from a binary.
//
// It emits no event of its own: the app names first_open and app_open.
package desktop

import (
	"context"
	"fmt"
	"net/http"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"

	analytics "github.com/vapolia/analytics-clients/clients/go"
	"github.com/vapolia/analytics-clients/clients/go/internal/sender"
)

// Options configures a Client. IngestionUrl and AppId are required.
type Options struct {
	// IngestionUrl is the collector's ingestion URL, "https://baseUrl/sourceName".
	IngestionUrl string

	// AppId names the app's folder in the per-user application data directory, for example
	// "com.example.myapp". Changing it starts a new installation and forgets a refusal.
	AppId string

	// Token is the build token, sent as "Authorization: Bearer". Optional unless the source requires it.
	Token string

	// SeedInstallId hands over the id an app used before this client. It is asked once, when there is
	// no id and the person is not opted out, and returns nil when there is nothing to adopt. It must not
	// call the client. Optional.
	SeedInstallId func() *InstallSeed

	// IsDebugBuild set to true measures nothing at all: New returns a client that drops everything and
	// touches no file. Set it from the build configuration.
	IsDebugBuild bool

	// RequiresPriorConsent is what IsOptedOut answers while the person has not answered. True holds the
	// events in memory, sends nothing and writes nothing until SetOptedOut(false).
	//
	// Nil answers from LocaleRequiresPriorConsent with the locale of the system.
	RequiresPriorConsent *bool

	// ExcludedCountries are ISO 3166-1 alpha-2 countries excluded from the collection. Should be a
	// copy of the exclusion list of the collector.
	ExcludedCountries []string

	// Context is what is true of the installation for a whole batch, asked for again on every event.
	// Every key must be on the source's context whitelist. Optional.
	Context func() map[string]any

	// Advanced holds the uncommon options.
	Advanced AdvancedOptions
}

// AdvancedOptions are the uncommon options.
type AdvancedOptions struct {
	// FlushInterval is how long events are buffered before they go out. Default 30s.
	FlushInterval time.Duration

	// MaxEventsPerWindow caps events accepted per RateWindow. Beyond it, everything is dropped until the
	// window ends. Default 30, negative disables it.
	MaxEventsPerWindow int

	// RateWindow is the window MaxEventsPerWindow counts in. Fixed, not sliding. Default 60s.
	RateWindow time.Duration

	// BatchSize is how many events are sent in one request. Default and maximum 100.
	BatchSize int

	// QueueCapacity is how many events may wait in memory, unsent ones included. Beyond it Track drops.
	// Default 4000.
	QueueCapacity int

	// MaxAttempts is how many times one request is tried during one flush. Events still unsent are kept
	// for the next flush, until they are 7 days old. Default 3.
	MaxAttempts int

	// HTTPClient is what the sender posts with; its Timeout is this client's RequestTimeout.
	// Defaults to a client with a 10s timeout.
	HTTPClient *http.Client

	// DataDirectory replaces the app's folder in the per-user application data directory. AppId is then unused.
	DataDirectory string

	// Storage replaces the file holding the install id and the answer to the consent question.
	Storage Storage

	// SpoolPath replaces the path of the file holding the unsent events.
	SpoolPath string

	// SpoolCapacity is how many events are kept on disk. Default 1000, negative disables the spool.
	SpoolCapacity int

	// InstallIdLifetime is the age at which the install id is renewed. Default 390 days.
	InstallIdLifetime time.Duration

	// OptOutLifetime is how long a refusal is remembered after the last use of the app. Default 390 days.
	OptOutLifetime time.Duration

	// Logger receives transport failures. Optional.
	Logger analytics.Logger

	// OnError is called on every loss, next to the log: (err, reason, permanent). permanent is false for
	// events kept for the next flush. Called from any goroutine. Optional.
	OnError func(err error, reason string, permanent bool)

	// Now defaults to time.Now. Its location gives the time zone of the events. Tests set it.
	Now func() time.Time
}

// maxHeldUnanswered is how many events wait in memory for the answer to the consent question.
const maxHeldUnanswered = sender.MaxEventsPerBatch

// Client measures one installation. Safe for concurrent use. A nil Client drops everything.
type Client struct {
	opts     Options
	excluded map[string]bool
	identity *identity
	sender   *sender.Sender
	spool    sender.Spool
	locale   func() string

	countryMu sync.Mutex
	country   *string

	// mu orders an answer against the events tracked around it.
	mu     sync.Mutex
	closed bool
	// held is what was tracked while the consent question is unanswered, in memory only.
	held []heldEvent

	debugMeasured atomic.Bool
}

type heldEvent struct {
	context string
	event   sender.Event
}

// New starts a client and its background sender. It writes no install id: the first Track does.
// Close it to flush what is pending.
func New(opts Options) (*Client, error) {
	return newClient(opts, osLocale)
}

func newClient(opts Options, locale func() string) (*Client, error) {
	if opts.IsDebugBuild {
		return &Client{}, nil
	}

	adv := &opts.Advanced
	if adv.MaxEventsPerWindow == 0 {
		adv.MaxEventsPerWindow = 30
	}
	if adv.SpoolCapacity == 0 {
		adv.SpoolCapacity = 1000
	}
	if adv.InstallIdLifetime <= 0 {
		adv.InstallIdLifetime = defaultLifetime
	}
	if adv.OptOutLifetime <= 0 {
		adv.OptOutLifetime = defaultLifetime
	}
	if adv.Now == nil {
		adv.Now = time.Now
	}

	spools := adv.SpoolCapacity > 0
	if adv.Storage == nil || (spools && adv.SpoolPath == "") {
		dir := adv.DataDirectory
		if dir == "" {
			var err error
			if dir, err = defaultDir(opts.AppId); err != nil {
				return nil, err
			}
		}
		if adv.Storage == nil {
			adv.Storage = &fileStorage{path: filepath.Join(dir, identityFile)}
		}
		if adv.SpoolPath == "" {
			adv.SpoolPath = filepath.Join(dir, spoolFile)
		}
	}

	c := &Client{
		opts:     opts,
		excluded: sender.CountrySet(opts.ExcludedCountries),
		locale:   sync.OnceValue(locale),
	}

	var requiresPriorConsent bool
	if opts.RequiresPriorConsent != nil {
		requiresPriorConsent = *opts.RequiresPriorConsent
	} else {
		requiresPriorConsent = LocaleRequiresPriorConsent(c.locale())
	}
	c.identity = &identity{
		storage:              adv.Storage,
		now:                  adv.Now,
		idLifetime:           adv.InstallIdLifetime,
		refusalLifetime:      adv.OptOutLifetime,
		requiresPriorConsent: requiresPriorConsent,
		seed:                 opts.SeedInstallId,
	}
	if spools {
		c.spool = &fileSpool{path: adv.SpoolPath, capacity: adv.SpoolCapacity}
	}

	s, err := sender.New(sender.Config{
		IngestionURL:       opts.IngestionUrl,
		Token:              opts.Token,
		FlushInterval:      adv.FlushInterval,
		MaxEventsPerWindow: adv.MaxEventsPerWindow,
		RateWindow:         adv.RateWindow,
		BatchSize:          adv.BatchSize,
		QueueCapacity:      adv.QueueCapacity,
		MaxAttempts:        adv.MaxAttempts,
		HTTPClient:         adv.HTTPClient,
		Logger:             adv.Logger,
		OnError:            adv.OnError,
		Now:                adv.Now,
		KeepUnsent:         true,
		Spool:              c.spool,
		// Read from the storage each time: another process of the app may have taken the answer.
		MaySend: func() (bool, error) {
			optedOut, err := c.identity.optedOut()
			return !optedOut, err
		},
	})
	if err != nil {
		return nil, err
	}
	c.sender = s
	return c, nil
}

// off is true for a debug build and for a nil client.
func (c *Client) off() bool { return c == nil || c.sender == nil }

// Track queues one event. It waits for no network and returns no error; use Stats to see what was
// refused or lost. name and the keys of props must be on the source's whitelist.
//
// While the consent question is unanswered, the event waits in memory, up to 100 of them. An
// acceptance sends them with their original time.
func (c *Client) Track(name string, props map[string]any) {
	if c.off() {
		return
	}

	var context map[string]any
	if c.opts.Context != nil {
		context = c.opts.Context()
	}
	now := c.sender.Now()
	_, offset := now.Zone()
	tz := offset / 60

	loss := c.track(heldEvent{
		context: sender.EncodeContext(context),
		event: sender.Event{
			Name:  sender.Text(name, sender.MaxValueLength),
			Ts:    now.UTC(),
			Tz:    sender.Tz(&tz),
			Props: sender.Scalars(props, sender.MaxPropsPerEvent),
		},
	})
	// Outside the lock: OnError may call the client.
	if loss != nil {
		c.sender.Report(loss.err, loss.reason, loss.permanent)
	}
}

type loss struct {
	err       error
	reason    string
	permanent bool
}

func (c *Client) track(e heldEvent) *loss {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed {
		return nil
	}

	if e.event.Name == "" {
		c.sender.Reject()
		return &loss{reason: "refusing an event with an unusable name", permanent: true}
	}
	if c.excluded[sender.Country(c.Country())] {
		c.sender.Reject()
		return &loss{reason: fmt.Sprintf("refusing %q: excluded country", e.event.Name), permanent: true}
	}

	accepted, err := c.identity.answer()
	if err != nil {
		c.sender.Reject()
		return &loss{err: err, reason: fmt.Sprintf("refusing %q: the storage is unreadable", e.event.Name), permanent: true}
	}
	waiting := accepted == nil && c.identity.requiresPriorConsent
	if accepted != nil && !*accepted {
		// The refusal may come from another process: forget what this one holds.
		c.held = nil
		c.sender.Purge()
		c.sender.Reject()
		return nil
	}

	if ok, first := c.sender.WithinRate(); !ok {
		c.sender.Lose()
		if !first {
			return nil
		}
		return &loss{reason: "dropping events until the rate window ends"}
	}

	if waiting {
		if len(c.held) >= maxHeldUnanswered {
			c.sender.Lose()
			return nil
		}
		c.held = append(c.held, e)
		return nil
	}

	held := append(c.held, e)
	c.held = nil
	if err := c.enqueue(held); err != nil {
		return &loss{err: err, reason: fmt.Sprintf("refusing %q: no install id", e.event.Name), permanent: true}
	}
	return nil
}

// enqueue hands events to the sender under the current install id, minting it if there is none.
func (c *Client) enqueue(events []heldEvent) error {
	id, err := c.identity.installID()
	country := sender.Country(c.Country())
	for _, e := range events {
		if id == "" || c.excluded[country] {
			c.sender.Reject()
			continue
		}
		c.sender.Enqueue(sender.Item{
			Key:   sender.Key{InstallID: id, Country: country, Context: e.context},
			Event: e.event,
		})
	}
	return err
}

// IsOptedOut reports whether the person opposed the measurement. Before any answer it reports
// RequiresPriorConsent.
func (c *Client) IsOptedOut() bool {
	if c.off() {
		return c == nil || !c.debugMeasured.Load()
	}
	optedOut, _ := c.identity.optedOut()
	return optedOut
}

// SetOptedOut records the person's answer: true refuses, false accepts. It applies at once.
//
// A refusal forgets the install id and every unsent event, so accepting later starts another
// installation. An error means the answer could not be stored: a refusal then holds until the process
// ends, and an acceptance is not applied.
func (c *Client) SetOptedOut(value bool) error {
	if c.off() {
		if c != nil {
			c.debugMeasured.Store(!value)
		}
		return nil
	}

	c.mu.Lock()
	defer c.mu.Unlock()

	err := c.identity.setOptedOut(value)
	if value {
		c.held = nil
		if c.closed && c.spool != nil {
			ended, cancel := context.WithCancel(context.Background())
			cancel()
			_ = c.sender.Close(ended)
			c.spool.Clear()
		} else {
			c.sender.Purge()
		}
		return err
	}

	if err == nil && len(c.held) > 0 && !c.closed {
		held := c.held
		c.held = nil
		err = c.enqueue(held)
	}
	return err
}

// ConsentAnswer is the person's answer to the consent question: true accepted, false refused, nil
// not answered yet. A refusal older than OptOutLifetime reads as not answered.
func (c *Client) ConsentAnswer() *bool {
	if c.off() {
		return new(bool)
	}
	accepted, _ := c.identity.answer()
	return accepted
}

// RequiresPriorConsent reports whether the regime of this installation asks before anything is
// stored, whatever the person answered. It decides whether the welcome popup asks the question.
func (c *Client) RequiresPriorConsent() bool {
	return !c.off() && c.identity.requiresPriorConsent
}

// InstallId returns the current install id, for an app that passes it to its own server. It creates
// the id when there is none, and returns "" when opted out or when the id cannot be stored.
func (c *Client) InstallId() string {
	if c.off() || c.excluded[sender.Country(c.Country())] {
		return ""
	}
	id, _ := c.identity.installID()
	return id
}

// IsFirstRun reports whether this installation has never been measured. It turns false once an id is
// issued, and neither a renewal nor a refusal followed by an acceptance turns it back to true.
func (c *Client) IsFirstRun() bool {
	return !c.off() && c.identity.isFirstRun()
}

// FirstSeen is when this installation was first measured, kept across renewals. False before the
// first event, and when opted out.
func (c *Client) FirstSeen() (time.Time, bool) {
	if c.off() {
		return time.Now(), true
	}
	return c.identity.firstSeen()
}

// Seed adopts an installation this client did not create. It is ignored, and returns false, when an
// id is stored or the person is opted out.
func (c *Client) Seed(seed InstallSeed) bool {
	return c.off() || c.identity.take(seed)
}

// Country is the region setting of the system, read once, or the value given to SetCountry. Empty
// when unknown.
func (c *Client) Country() string {
	if c.off() {
		return ""
	}
	c.countryMu.Lock()
	defer c.countryMu.Unlock()
	if c.country == nil {
		_, region := splitLocale(c.locale())
		c.country = &region
	}
	return *c.country
}

// SetCountry corrects the detected country, ISO 3166-1 alpha-2, never from the IP address. It does
// not change RequiresPriorConsent.
func (c *Client) SetCountry(country string) {
	if c.off() {
		return
	}
	c.countryMu.Lock()
	defer c.countryMu.Unlock()
	c.country = &country
}

// OnBackground sends what is queued without waiting. Call it when the window is hidden, minimized or
// loses the focus.
func (c *Client) OnBackground() {
	if !c.off() {
		c.sender.Wake()
	}
}

// OnForeground sends without waiting what a sleep or an offline period left. Call it when the window
// comes back, next to the app's own app_open.
func (c *Client) OnForeground() {
	if !c.off() {
		c.sender.Wake()
	}
}

// Flush sends everything queued so far and waits for it. Nil does not mean received: see Stats. It
// returns ctx's error when ctx expires, or analytics.ErrClosed after Close.
func (c *Client) Flush(ctx context.Context) error {
	if c.off() {
		return nil
	}
	return c.sender.Flush(ctx)
}

// Close sends what is queued, leaves the rest on disk for the next start, and stops the client. When
// ctx expires first, the request in progress is cancelled and its events are written to disk. Calling
// it twice is safe.
func (c *Client) Close(ctx context.Context) error {
	if c.off() {
		return nil
	}
	c.mu.Lock()
	c.closed = true
	c.mu.Unlock()
	return c.sender.Close(ctx)
}

// Stats returns a snapshot of the counters.
func (c *Client) Stats() analytics.Stats {
	if c.off() {
		return analytics.Stats{}
	}
	return analytics.Stats(c.sender.Stats())
}
