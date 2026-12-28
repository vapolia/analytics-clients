package desktop

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/vapolia/analytics-clients/clients/go/internal/sender"
)

const testID = "11111111-0000-0000-0000-000011111111"

// collector answers the client's requests in place of the network.
type collector struct {
	mu      sync.Mutex
	bodies  [][]byte
	headers []http.Header
	status  int   // 204 when zero
	err     error // a network failure when set

	entered chan struct{} // when set, receives one value per request
	gate    chan struct{} // when set, holds each request until it is closed or cancelled
}

func (c *collector) RoundTrip(r *http.Request) (*http.Response, error) {
	body, _ := io.ReadAll(r.Body)

	c.mu.Lock()
	c.bodies = append(c.bodies, body)
	c.headers = append(c.headers, r.Header.Clone())
	status, err, entered, gate := c.status, c.err, c.entered, c.gate
	c.mu.Unlock()

	if entered != nil {
		entered <- struct{}{}
	}
	if gate != nil {
		select {
		case <-gate:
		case <-r.Context().Done():
			return nil, r.Context().Err()
		}
	}
	if err != nil {
		return nil, err
	}
	if status == 0 {
		status = http.StatusNoContent
	}
	return &http.Response{StatusCode: status, Header: http.Header{}, Body: http.NoBody, Request: r}, nil
}

func (c *collector) answer(status int, err error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.status, c.err = status, err
}

func (c *collector) batches() []sender.Batch {
	c.mu.Lock()
	defer c.mu.Unlock()
	batches := make([]sender.Batch, len(c.bodies))
	for i, body := range c.bodies {
		_ = json.Unmarshal(body, &batches[i])
	}
	return batches
}

// events are the names received, in order.
func (c *collector) events() []string {
	var names []string
	for _, b := range c.batches() {
		for _, e := range b.Events {
			names = append(names, e.Name)
		}
	}
	return names
}

var errOffline = errors.New("offline")

// clock is moved by the test.
type clock struct {
	mu  sync.Mutex
	now time.Time
}

func newClock() *clock { return &clock{now: time.Date(2026, 9, 9, 10, 0, 0, 0, time.UTC)} }

func (c *clock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *clock) advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.now = c.now.Add(d)
}

// in changes the zone of the clock without moving it.
func (c *clock) in(seconds int) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.now = c.now.In(time.FixedZone("", seconds))
}

type memoryStorage struct {
	mu     sync.Mutex
	values map[string]string
	err    error
}

func (s *memoryStorage) Update(fn func(map[string]string) bool) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.err != nil {
		return s.err
	}
	if s.values == nil {
		s.values = map[string]string{}
	}
	fn(s.values)
	return nil
}

func (s *memoryStorage) fail(err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.err = err
}

func ptr[T any](v T) *T { return &v }

// options for a client on a temporary directory, in a country exempt from consent.
func options(dir string, col *collector) Options {
	return Options{
		IngestionUrl: "https://analytics.example.com/testsource",
		Advanced: AdvancedOptions{
			DataDirectory: dir,
			FlushInterval: time.Hour, // tests flush explicitly
			MaxAttempts:   1,         // no backoff to wait for
			HTTPClient:    &http.Client{Transport: col},
		},
	}
}

func start(t *testing.T, opts Options, locale string) *Client {
	t.Helper()
	client, err := newClient(opts, func() string { return locale })
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { closeNow(t, client) })
	return client
}

func closeNow(t *testing.T, client *Client) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := client.Close(ctx); err != nil {
		t.Errorf("Close: %v", err)
	}
}

func flush(t *testing.T, client *Client) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := client.Flush(ctx); err != nil {
		t.Fatalf("Flush: %v", err)
	}
}

func waitFor(t *testing.T, what string, done func() bool) {
	t.Helper()
	for deadline := time.Now().Add(10 * time.Second); !done(); time.Sleep(time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
	}
}

// files lists what the client left in a directory, which may not exist.
func files(t *testing.T, dir string) []string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		t.Fatal(err)
	}
	var names []string
	for _, e := range entries {
		names = append(names, e.Name())
	}
	return names
}

// spooled returns the event names of one spool file.
func spooled(path string) []string {
	content, err := os.ReadFile(path)
	if err != nil {
		return nil
	}
	var names []string
	for _, item := range decodeSpool(content) {
		names = append(names, item.Event.Name)
	}
	return names
}

func spoolIn(dir string) string { return filepath.Join(dir, spoolFile) }
