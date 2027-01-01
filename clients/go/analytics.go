// Package analytics is a Go client for the Vapolia audience-measurement collector
// (POST {endpoint}/{source}). It is written for server-side callers so it batches in the background and never blocks the caller.
// A desktop app uses the desktop subpackage, which holds the install id and the opt-out.
//
// Two rules this package cannot enforce and the caller must hold up: pass through the install id
// the device generated, never one derived from a user id or a session, and set Device.Country from
// the device's region setting, never from the client address.
package analytics

import (
	"context"
	"fmt"
	"net/http"
	"time"

	"github.com/vapolia/analytics-clients/clients/go/internal/sender"
)

// Logger is what the client reports transport failures to.
type Logger interface {
	Warn(format string, v ...any)
	Error(format string, v ...any)
}

// Options configures a Client. Only IngestionUrl is required.
//
// The shape mirrors the .NET client, which is this repository's reference: the few options a caller
// actually sets sit here, the rest in Advanced.
type Options struct {
	// IngestionUrl is the collector's ingestion URL — "https://baseUrl/sourceName". The last path
	// segment is the source: the app's name, and the Postgres schema it maps to.
	IngestionUrl string

	// Token is the credential sent as "Authorization: Bearer" — a server token for server-to-server
	// analytics, or a build token for device-to-server analytics. The collector tells the two apart
	// from the token itself, not from how it arrived, so one field covers both roles.
	Token string

	// TokenProvider gives the server token instead of Token, and renews it. While it gives none,
	// events are kept within QueueCapacity. Optional.
	TokenProvider TokenProvider

	// IsDebugBuild set to true measures nothing at all: New returns a client that accepts and drops
	// everything. Set it from the build configuration.
	IsDebugBuild bool

	// ExcludedCountries are ISO 3166-1 alpha-2 countries excluded from the collection. Should be a
	// copy of the exclusion list of the collector.
	ExcludedCountries []string

	// Context is what is true of the installation for a whole batch, asked for again on every event.
	// Every key must be on the source's context whitelist. Optional.
	Context func() map[string]any

	// Advanced holds the uncommon options.
	Advanced AdvancedOptions
}

// AdvancedOptions are the uncommon options. The defaults are the ones every client in this
// repository ships.
type AdvancedOptions struct {
	// FlushInterval is how long events are buffered before they go out. Default 30s.
	FlushInterval time.Duration

	// MaxEventsPerWindow caps events accepted per RateWindow. Zero — the default here — disables it:
	// one server process speaks for every visitor, so a per-process ceiling would throttle a whole
	// site. The mobile clients default to 30.
	MaxEventsPerWindow int

	// RateWindow is the window MaxEventsPerWindow counts in. Fixed, not sliding. Default 60s.
	RateWindow time.Duration

	// BatchSize is how many events of one group are sent in one request. Default and maximum 100,
	// the collector's own per-batch ceiling.
	BatchSize int

	// QueueCapacity is how many events may wait for the background sender. Beyond it Track drops
	// rather than blocks. Default 4000.
	QueueCapacity int

	// MaxAttempts is how many times one request is tried before its events are dropped. Default 3.
	MaxAttempts int

	// HTTPClient is what the sender posts with; its Timeout is this client's RequestTimeout.
	// Defaults to a client with a 10s timeout.
	HTTPClient *http.Client

	// Logger receives transport failures. Optional.
	Logger Logger

	// OnError is called on every loss, next to the log: (err, reason, permanent). Optional.
	OnError func(err error, reason string, permanent bool)

	// Now defaults to time.Now. Tests set it.
	Now func() time.Time
}

// Stats is a snapshot of what the client did since it was created.
type Stats struct {
	Accepted uint64 // queued by Track
	Rejected uint64 // refused by Track: bad install id, excluded country, unusable event name, server event without a token
	Dropped  uint64 // accepted then lost: full queue, or a request that failed every attempt
	Sent     uint64 // events the collector answered 2xx for
	Requests uint64 // requests issued, retries included
}

// Client queues events and sends them in the background. Safe for concurrent use.
type Client struct {
	opts     Options
	excluded map[string]bool
	enabled  bool
	sender   *sender.Sender
}

// ErrClosed is returned by Flush after Close.
var ErrClosed = sender.ErrClosed

// ClientAddressHeader carries the end client's IP address. The collector reads it under a server
// token only, so it is not sent without one.
const ClientAddressHeader = sender.ClientAddressHeader

// New starts a client and its background sender. Close it to flush what is pending.
func New(opts Options) (*Client, error) {
	adv := opts.Advanced
	s, err := sender.New(sender.Config{
		IngestionURL:       opts.IngestionUrl,
		Token:              opts.Token,
		TokenProvider:      opts.TokenProvider,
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
	})
	if err != nil {
		return nil, err
	}

	return &Client{
		opts:     opts,
		excluded: sender.CountrySet(opts.ExcludedCountries),
		enabled:  !opts.IsDebugBuild,
		sender:   s,
	}, nil
}

// Track queues one event. It never blocks and returns no error; use Stats to see what was refused
// or lost. installID must be the UUID the device generated, and name must be on the source's
// whitelist, which this package cannot know.
func (c *Client) Track(installID string, device Device, name string, props map[string]any) {
	c.TrackContext(installID, device, nil, name, props)
}

// TrackContext is Track with the batch context the app reported: what is true of the installation
// rather than of one event. Every key must be on the source's context whitelist.
func (c *Client) TrackContext(installID string, device Device, context map[string]any, name string, props map[string]any) {
	c.track(installID, false, device, context, nil, "", name, props)
}

// track is the one path every Track goes through. tz is the UTC offset of the caller's own user, when
// the caller knows it, and clientAddress the IP address of that user, when the caller has it.
// isServerEvent lets the event leave with no install id.
func (c *Client) track(installID string, isServerEvent bool, device Device, context map[string]any, tz *int, clientAddress string, name string, props map[string]any) {
	if !c.enabled {
		return
	}

	if ok, _ := c.sender.WithinRate(); !ok {
		c.sender.Lose()
		c.sender.Report(nil, fmt.Sprintf("dropping %q: the rate window is saturated", name), false)
		return
	}

	if isServerEvent && c.opts.Token == "" && c.opts.TokenProvider == nil {
		c.sender.Reject()
		c.sender.Report(nil, fmt.Sprintf("refusing %q: a server event needs a token", name), true)
		return
	}

	id, ok := sender.InstallID(installID)
	if !ok && !isServerEvent {
		c.sender.Reject()
		c.sender.Report(nil, fmt.Sprintf("refusing %q: unusable install id", name), true)
		return
	}

	eventName := sender.Text(name, MaxValueLength)
	if eventName == "" {
		c.sender.Reject()
		c.sender.Report(nil, "refusing an event with an unusable name", true)
		return
	}

	country := sender.Country(device.Country)
	if c.excluded[country] {
		c.sender.Reject()
		c.sender.Report(nil, fmt.Sprintf("refusing %q: excluded country", name), true)
		return
	}

	// The caller's own context wins; Options.Context is the fallback for a caller that has one
	// answer for the whole process.
	if context == nil && c.opts.Context != nil {
		context = c.opts.Context()
	}

	queued := c.sender.Enqueue(sender.Item{
		Key: sender.Key{
			InstallID:     id,
			Country:       country,
			Context:       sender.EncodeContext(context),
			ClientAddress: sender.ClientAddress(clientAddress),
		},
		Event: sender.Event{
			Name:  eventName,
			Ts:    c.sender.Now().UTC(),
			Props: sender.Scalars(props, MaxPropsPerEvent),
			Tz:    sender.Tz(tz),
		},
	})
	if !queued {
		c.sender.Report(nil, fmt.Sprintf("dropping %q: the queue is full", name), false)
	}
}

// Session binds an installation, its device and its batch context so call sites only carry the event.
type Session struct {
	client    *Client
	installID string
	device    Device
	context   map[string]any
	tz        *int
	address   string
	isServer  bool
}

// For returns a Session for one installation. The device context is captured as of this call.
func (c *Client) For(installID string, device Device) Session {
	return Session{client: c, installID: installID, device: device}
}

// ServerSession returns a Session for what happens on the server's own side. Its events carry no
// install id and belong to no installation.
//
// The collector accepts them under a server token only, so they are refused when neither
// Options.Token nor Options.TokenProvider is set.
func (c *Client) ServerSession() Session {
	return Session{client: c, isServer: true}
}

// WithContext returns the same session carrying a batch context.
func (s Session) WithContext(context map[string]any) Session {
	s.context = context
	return s
}

// WithTimeZone returns the same session carrying the user's UTC offset, in minutes east of UTC, as
// the caller's app or page reported it. Outside the real range of offsets it is dropped.
func (s Session) WithTimeZone(minutes int) Session {
	s.tz = &minutes
	return s
}

// WithClientAddress returns the same session carrying the end client's IPv4 or IPv6 address, for
// example from runtime.RUNTIME_CTX_CLIENT_IP in a Nakama RPC. It is sent as
// X-Analytics-Client-Address when the client has a Token. An invalid address is not sent.
func (s Session) WithClientAddress(address string) Session {
	s.address = address
	return s
}

// Track queues one event for the session's installation.
func (s Session) Track(name string, props map[string]any) {
	if s.client == nil {
		return
	}
	s.client.track(s.installID, s.isServer, s.device, s.context, s.tz, s.address, name, props)
}

// Flush sends everything queued so far and waits for it. It returns when the sender is done, when
// ctx expires, or ErrClosed if the client is already closed.
func (c *Client) Flush(ctx context.Context) error { return c.sender.Flush(ctx) }

// Close stops the sender after one last flush. It returns ctx's error if that flush outlives ctx;
// the sender stops either way. Calling it twice is safe.
func (c *Client) Close(ctx context.Context) error { return c.sender.Close(ctx) }

// Stats returns a snapshot of the counters.
func (c *Client) Stats() Stats { return Stats(c.sender.Stats()) }
