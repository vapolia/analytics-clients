// Package sender is the queue, the batching and the transport shared by the server client and the
// desktop client.
package sender

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// Logger is what the sender reports transport failures to.
type Logger interface {
	Warn(format string, v ...any)
	Error(format string, v ...any)
}

// Config configures a Sender. Values out of range are replaced by the defaults.
type Config struct {
	IngestionURL string
	Token        string

	// TokenProvider replaces Token. The events of a request it gives no accepted token for are kept
	// for the next flush. Optional.
	TokenProvider TokenProvider

	FlushInterval      time.Duration
	MaxEventsPerWindow int
	RateWindow         time.Duration
	BatchSize          int
	QueueCapacity      int
	MaxAttempts        int
	HTTPClient         *http.Client
	Logger             Logger
	OnError            func(err error, reason string, permanent bool)
	Now                func() time.Time

	// KeepUnsent keeps the events of a failed request for the next flush instead of dropping them.
	// The fields below apply only with it.
	KeepUnsent bool

	// Spool persists what is held. Optional.
	Spool Spool

	// MaySend is asked before the spool is read and before each group leaves. False forgets
	// everything held, an error keeps it for the next flush. Optional.
	MaySend func() (bool, error)
}

// TokenProvider is analytics.TokenProvider, which documents it.
type TokenProvider interface {
	Token(ctx context.Context) (string, error)
	Invalidate(token string)
}

// Spool persists the events a device holds. The sender calls it from one goroutine.
type Spool interface {
	// Load removes from the disk what ended processes left there, and returns it.
	Load() []Item
	// Save replaces what this process has on disk.
	Save(items []Item) error
	// Clear deletes what this process and the ended ones have on disk.
	Clear()
	Close()
}

// Stats has the fields of analytics.Stats, which documents them.
type Stats struct {
	Accepted uint64
	Rejected uint64
	Dropped  uint64
	Sent     uint64
	Requests uint64
}

// Key is what one request has in common: the events of two keys never share one.
type Key struct {
	InstallID string
	Country   string
	// Context is the canonical JSON of the batch context. A string, so the key stays comparable and
	// two identical contexts group into one batch.
	Context string
	// ClientAddress is the end client's IP address, sent as X-Analytics-Client-Address.
	ClientAddress string

	// generation is the number of purges at the time of the event. A later purge forgets it.
	generation uint64
}

// Item is one queued event.
type Item struct {
	Key   Key
	Event Event
}

// ErrClosed is returned by Flush after Close.
var ErrClosed = errors.New("analytics: client closed")

// Sender queues events and sends them from one goroutine. Safe for concurrent use.
type Sender struct {
	cfg      Config
	endpoint string
	source   string

	queue    chan Item
	flushReq chan chan struct{}
	wake     chan struct{}
	stop     chan struct{}
	stopOnce sync.Once
	done     chan struct{}

	requestCtx     context.Context
	cancelRequests context.CancelFunc

	rateMu      sync.Mutex
	windowStart time.Time
	windowCount int

	generation atomic.Uint64
	held       atomic.Int64

	accepted, rejected, dropped, sent, requests atomic.Uint64

	// Owned by the sending goroutine.
	buffers     map[Key][]Event
	offline     bool
	spoolFailed bool
}

// New validates the configuration and starts the sending goroutine.
func New(cfg Config) (*Sender, error) {
	url := strings.TrimRight(strings.TrimSpace(cfg.IngestionURL), "/")
	if url == "" {
		return nil, errors.New("analytics: IngestionUrl is required")
	}
	// The app's name is the URL's last segment, exactly as in the .NET client.
	source := url[strings.LastIndex(url, "/")+1:]
	if source == "" || !strings.Contains(url, "://") {
		return nil, errors.New("analytics: IngestionUrl must be https://baseUrl/sourceName")
	}

	if cfg.HTTPClient == nil {
		cfg.HTTPClient = &http.Client{Timeout: 10 * time.Second}
	}
	if cfg.QueueCapacity <= 0 {
		cfg.QueueCapacity = 4000
	}
	if cfg.BatchSize <= 0 || cfg.BatchSize > MaxEventsPerBatch {
		cfg.BatchSize = MaxEventsPerBatch
	}
	if cfg.FlushInterval <= 0 {
		cfg.FlushInterval = 30 * time.Second
	}
	if cfg.RateWindow <= 0 {
		cfg.RateWindow = 60 * time.Second
	}
	if cfg.MaxAttempts <= 0 {
		cfg.MaxAttempts = 3
	}
	if cfg.Now == nil {
		cfg.Now = time.Now
	}

	s := &Sender{
		cfg:      cfg,
		endpoint: url,
		source:   source,
		queue:    make(chan Item, cfg.QueueCapacity),
		flushReq: make(chan chan struct{}),
		wake:     make(chan struct{}, 1),
		stop:     make(chan struct{}),
		done:     make(chan struct{}),
		buffers:  make(map[Key][]Event),
	}
	s.requestCtx, s.cancelRequests = context.WithCancel(context.Background())

	go s.run()
	return s, nil
}

// Now is the configured clock.
func (s *Sender) Now() time.Time { return s.cfg.Now() }

// Enqueue queues one event without blocking. It reports false, and counts the loss, when the queue
// is full: the collector is unreachable, or slower than the caller emits.
func (s *Sender) Enqueue(item Item) bool {
	if (s.cfg.KeepUnsent || s.cfg.TokenProvider != nil) && s.held.Load() >= int64(s.cfg.QueueCapacity) {
		s.dropped.Add(1)
		return false
	}

	item.Key.generation = s.generation.Load()
	s.held.Add(1)
	select {
	case s.queue <- item:
		s.accepted.Add(1)
		return true
	default:
		s.drop(1)
		return false
	}
}

// WithinRate is the client's own ceiling, counted in a fixed window: once it is full everything is
// dropped until the window ends, rather than queued for a collector that would refuse the whole
// address. Zero disables it. first is true for the first refusal of a window.
func (s *Sender) WithinRate() (ok, first bool) {
	if s.cfg.MaxEventsPerWindow <= 0 {
		return true, false
	}

	s.rateMu.Lock()
	defer s.rateMu.Unlock()

	now := s.Now()
	if now.Sub(s.windowStart) >= s.cfg.RateWindow {
		s.windowStart = now
		s.windowCount = 0
	}
	if s.windowCount >= s.cfg.MaxEventsPerWindow {
		first = s.windowCount == s.cfg.MaxEventsPerWindow
		s.windowCount = s.cfg.MaxEventsPerWindow + 1
		return false, first
	}

	s.windowCount++
	return true, false
}

// Reject counts an event refused before the queue, and Lose one dropped before it.
func (s *Sender) Reject() { s.rejected.Add(1) }
func (s *Sender) Lose()   { s.dropped.Add(1) }

// Purge forgets every event queued, held or spooled so far. A request already on the network still
// completes, and its events are not kept if it fails.
func (s *Sender) Purge() {
	s.generation.Add(1)
	s.Wake()
}

// Wake asks for a flush without waiting for it.
func (s *Sender) Wake() {
	select {
	case s.wake <- struct{}{}:
	default: // one is already due
	}
}

// Flush sends everything queued so far and waits for it. It returns when the sender is done, when
// ctx expires, or ErrClosed if the sender is already closed.
func (s *Sender) Flush(ctx context.Context) error {
	ack := make(chan struct{})
	select {
	case s.flushReq <- ack:
	case <-s.done:
		return ErrClosed
	case <-ctx.Done():
		return ctx.Err()
	}

	select {
	case <-ack:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// Close stops the sender after one last flush. It returns ctx's error if that flush outlives ctx.
// With KeepUnsent the request in progress is then cancelled, so what is unsent reaches the spool
// before Close returns.
func (s *Sender) Close(ctx context.Context) error {
	s.stopOnce.Do(func() { close(s.stop) })

	select {
	case <-s.done:
		return nil
	case <-ctx.Done():
		if s.cfg.KeepUnsent {
			s.cancelRequests()
			<-s.done
		}
		return ctx.Err()
	}
}

// Stats returns a snapshot of the counters.
func (s *Sender) Stats() Stats {
	return Stats{
		Accepted: s.accepted.Load(),
		Rejected: s.rejected.Load(),
		Dropped:  s.dropped.Load(),
		Sent:     s.sent.Load(),
		Requests: s.requests.Load(),
	}
}

// run owns every buffer, so nothing here needs a lock. Sending happens on this goroutine too: the
// queue is the buffer, and a single sender keeps one installation's requests in order.
func (s *Sender) run() {
	defer close(s.done)
	defer s.cancelRequests()

	if s.cfg.Spool != nil {
		defer s.cfg.Spool.Close()
		s.restore()
	}

	ticker := time.NewTicker(s.cfg.FlushInterval)
	defer ticker.Stop()

	for {
		select {
		case item := <-s.queue:
			s.buffer(item)
			if s.cfg.Spool != nil {
				s.drain() // one write for a burst
				s.persist()
			}

		case ack := <-s.flushReq:
			s.drain()
			s.flushAll()
			close(ack)

		case <-ticker.C:
			s.flushAll()

		case <-s.wake:
			s.drain()
			s.flushAll()

		case <-s.stop:
			s.drain()
			s.flushAll()
			if !s.cfg.KeepUnsent {
				s.dropBuffers()
			}
			return
		}
	}
}

// restore takes over what ended processes left on disk, or deletes it when it may not be sent.
func (s *Sender) restore() {
	generation := s.generation.Load() // before the check: a purge meanwhile forgets what is loaded
	if s.cfg.MaySend != nil {
		allowed, err := s.cfg.MaySend()
		if err != nil {
			return
		}
		if !allowed {
			s.cfg.Spool.Clear()
			return
		}
	}

	for _, item := range s.cfg.Spool.Load() {
		item.Key.generation = generation
		s.held.Add(1)
		s.buffers[item.Key] = append(s.buffers[item.Key], item.Event)
	}
	s.persist()
}

// drain moves everything already accepted into the buffers, so a Flush or a Close covers it.
func (s *Sender) drain() {
	for {
		select {
		case item := <-s.queue:
			s.buffer(item)
		default:
			return
		}
	}
}

func (s *Sender) buffer(item Item) {
	s.buffers[item.Key] = append(s.buffers[item.Key], item.Event)
	// After a failure the next flush retries, not every event past a full batch.
	if len(s.buffers[item.Key]) >= s.cfg.BatchSize && !s.offline {
		s.sendGroup(item.Key)
	}
}

// dropBuffers counts as lost what a closing server still holds for want of a token.
func (s *Sender) dropBuffers() {
	count := 0
	for _, events := range s.buffers {
		count += len(events)
	}
	clear(s.buffers)
	if count > 0 {
		s.drop(count)
		s.Report(nil, fmt.Sprintf("dropping %d events: closed without a token", count), true)
	}
}

func (s *Sender) flushAll() {
	s.offline = false
	keys := make([]Key, 0, len(s.buffers))
	for key := range s.buffers {
		keys = append(keys, key)
	}
	for _, key := range keys {
		// Every group goes to the same collector: after a failure the others wait for the next flush.
		if !s.sendGroup(key) {
			break
		}
	}
	s.persist()
}

// sendGroup sends the events of one key. It reports false when some are kept for the next flush.
func (s *Sender) sendGroup(key Key) bool {
	if s.cfg.MaySend != nil && !s.purged(key) {
		allowed, err := s.cfg.MaySend()
		if err != nil {
			s.offline = true
			s.warnf(err, "keeping %d events", len(s.buffers[key]))
			return false
		}
		if !allowed {
			s.generation.Add(1)
		}
	}
	if s.purged(key) {
		s.drop(len(s.buffers[key]))
		delete(s.buffers, key)
		return true
	}

	slices.SortStableFunc(s.buffers[key], func(a, b Event) int { return a.Ts.Compare(b.Ts) })
	for len(s.buffers[key]) > 0 {
		events := s.buffers[key]
		size := min(len(events), s.cfg.BatchSize)
		chunk := slices.Clone(events[:size])
		if size < len(events) {
			s.buffers[key] = events[size:]
		} else {
			delete(s.buffers, key)
		}

		// A chunk leaves the disk before it leaves the device: a crash during the request loses it
		// rather than counting it twice.
		s.persist()

		kept := s.send(key, chunk)
		if len(kept) == 0 {
			continue
		}
		s.buffers[key] = slices.Concat(kept, s.buffers[key])
		s.offline = true
		s.persist()
		return false
	}
	return true
}

// persist writes what is held to the spool, oldest first.
func (s *Sender) persist() {
	if s.cfg.Spool == nil {
		return
	}

	var items []Item
	for key, events := range s.buffers {
		if s.purged(key) {
			continue
		}
		for _, event := range events {
			items = append(items, Item{Key: key, Event: event})
		}
	}
	slices.SortStableFunc(items, func(a, b Item) int { return a.Event.Ts.Compare(b.Event.Ts) })

	err := s.cfg.Spool.Save(items)
	if err != nil && !s.spoolFailed && s.cfg.Logger != nil {
		s.cfg.Logger.Warn("analytics: cannot spool %d events: %v", len(items), err)
	}
	s.spoolFailed = err != nil
}

func (s *Sender) purged(key Key) bool { return key.generation != s.generation.Load() }

func (s *Sender) stopping() bool {
	select {
	case <-s.stop:
		return true
	default:
		return false
	}
}

func (s *Sender) drop(count int) {
	s.dropped.Add(uint64(count))
	s.held.Add(-int64(count))
}

func (s *Sender) markSent(count int) {
	s.sent.Add(uint64(count))
	s.held.Add(-int64(count))
}

func (s *Sender) warnf(err error, format string, v ...any) {
	reason := fmt.Sprintf(format, v...)
	if s.cfg.Logger != nil {
		s.cfg.Logger.Warn("analytics: %s: %v", reason, err)
	}
	if s.cfg.OnError != nil {
		s.cfg.OnError(err, reason, false)
	}
}

func (s *Sender) errorf(err error, format string, v ...any) {
	reason := fmt.Sprintf(format, v...)
	if s.cfg.Logger != nil {
		s.cfg.Logger.Error("analytics: %s: %v", reason, err)
	}
	if s.cfg.OnError != nil {
		s.cfg.OnError(err, reason, true)
	}
}

// Report is the loss path that has no error of its own: a refusal, a full queue, a saturated
// window. It reaches the log and, when the caller asked for one, OnError.
func (s *Sender) Report(err error, reason string, permanent bool) {
	if s.cfg.Logger != nil {
		if permanent {
			s.cfg.Logger.Error("analytics: %s", reason)
		} else {
			s.cfg.Logger.Warn("analytics: %s", reason)
		}
	}
	if s.cfg.OnError != nil {
		s.cfg.OnError(err, reason, permanent)
	}
}
