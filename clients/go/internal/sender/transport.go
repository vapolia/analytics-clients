package sender

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"
	"time"
)

// Batch is the wire shape of POST /{source}: installId, country, context, events and nothing
// else. The platform and the build come from the Authorization token alone, never the body.
type Batch struct {
	// InstallID is absent for a server event, which belongs to no installation.
	InstallID string `json:"installId,omitempty"`

	Country string `json:"country,omitempty"`

	// Context is already cleaned and canonical JSON. Raw so the batch key can stay a string.
	Context json.RawMessage `json:"context,omitempty"`

	Events []Event `json:"events"`
}

// Event is one event of a Batch.
type Event struct {
	Name  string         `json:"name"`
	Ts    time.Time      `json:"ts"`
	Tz    *int           `json:"tz,omitempty"` // minutes east of UTC, apart from Ts which stays UTC
	Props map[string]any `json:"props,omitempty"`
}

// maxRetryDelay caps how long the sender sleeps before a retry. It runs on the goroutine that
// drains the queue, so a long sleep is paid in dropped events.
const maxRetryDelay = 5 * time.Second

// send posts one group and accounts for what happened. It returns the events to try again later,
// always none without KeepUnsent or a TokenProvider.
func (s *Sender) send(key Key, events []Event) []Event {
	events = s.fresh(events)
	if len(events) == 0 {
		return nil
	}

	body, err := json.Marshal(Batch{
		InstallID: key.InstallID,
		Country:   key.Country,
		Context:   rawContext(key.Context),
		Events:    events,
	})
	if err != nil {
		s.drop(len(events))
		s.errorf(err, "encoding a batch of %d events", len(events))
		return nil
	}

	for attempt := 1; ; attempt++ {
		if s.purged(key) {
			s.drop(len(events))
			return nil
		}

		wait, err := s.post(body, key.ClientAddress)
		if err == nil {
			s.markSent(len(events))
			return nil
		}

		var noToken noTokenError
		if errors.As(err, &noToken) {
			s.warnf(err, "keeping %d events", len(events))
			return events
		}

		var perm permanentError
		permanent := errors.As(err, &perm)
		if s.cfg.KeepUnsent && !permanent && (attempt >= s.cfg.MaxAttempts || s.stopping()) {
			// Kept, not dropped: a failed send on a device usually means no network.
			s.warnf(err, "keeping %d events after %d attempt(s)", len(events), attempt)
			return events
		}
		if permanent || attempt >= s.cfg.MaxAttempts {
			s.drop(len(events))
			s.errorf(err, "dropping %d events after %d attempt(s)", len(events), attempt)
			return nil
		}

		s.warnf(err, "retrying %d events (attempt %d)", len(events), attempt)
		if !s.sleep(backoff(attempt, wait)) {
			if s.cfg.KeepUnsent {
				return events
			}
			// Closing: give the batch one last chance rather than sleeping through the shutdown.
			if _, err := s.post(body, key.ClientAddress); err == nil {
				s.markSent(len(events))
				return nil
			}
			s.drop(len(events))
			return nil
		}
	}
}

// ClientAddressHeader carries the end client's IP address. The collector reads it under a server
// token only, so it is not sent without one.
const ClientAddressHeader = "X-Analytics-Client-Address"

// tokenTimeout bounds the wait for a TokenProvider, which runs on the goroutine that drains the queue.
const tokenTimeout = 30 * time.Second

// post issues one request, or two when the collector refuses the provider's first token. The returned
// duration is the server's Retry-After, when it sent one.
func (s *Sender) post(body []byte, clientAddress string) (time.Duration, error) {
	provider := s.cfg.TokenProvider
	if provider == nil {
		return s.postWith(s.cfg.Token, body, clientAddress)
	}

	ctx, cancel := context.WithTimeout(s.requestCtx, tokenTimeout)
	defer cancel()
	for attempt := 1; ; attempt++ {
		// Without its token a server's request would count as an anonymous client's.
		token, err := provider.Token(ctx)
		if err == nil && token == "" {
			err = errors.New("no token available")
		}
		if err != nil {
			return 0, noTokenError{err}
		}

		wait, err := s.postWith(token, body, clientAddress)
		if !errors.Is(err, errUnauthorized) {
			return wait, err
		}
		provider.Invalidate(token)
		if attempt == 2 {
			return 0, noTokenError{err}
		}
	}
}

func (s *Sender) postWith(token string, body []byte, clientAddress string) (time.Duration, error) {
	s.requests.Add(1)

	ctx := s.requestCtx
	if timeout := s.cfg.HTTPClient.Timeout; timeout > 0 {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, timeout)
		defer cancel()
	}

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.endpoint, bytes.NewReader(body))
	if err != nil {
		return 0, permanentError{err}
	}
	req.Header.Set("Content-Type", "application/json")
	// Only ever a rate-limit ceiling; the collector accepts the batch either way.
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
		if clientAddress != "" {
			req.Header.Set(ClientAddressHeader, clientAddress)
		}
	}

	resp, err := s.cfg.HTTPClient.Do(req)
	if err != nil {
		return 0, err
	}
	defer func() {
		_ = resp.Body.Close()
	}()
	// The collector answers 204 with no body; read it out anyway so the connection is reused.
	_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4096))

	switch {
	case resp.StatusCode >= 200 && resp.StatusCode < 300:
		return 0, nil

	case resp.StatusCode == http.StatusTooManyRequests:
		return retryAfter(resp), fmt.Errorf("rate limited (429)")

	// 404 means this source is not configured there, 400 that the payload is not what it accepts.
	case resp.StatusCode == http.StatusNotFound:
		return 0, permanentError{fmt.Errorf("unknown source %q (404)", s.source)}
	case resp.StatusCode == http.StatusUnauthorized:
		return 0, permanentError{errUnauthorized}
	case resp.StatusCode >= 400 && resp.StatusCode < 500:
		return 0, permanentError{fmt.Errorf("refused with %d", resp.StatusCode)}

	default:
		return 0, fmt.Errorf("collector answered %d", resp.StatusCode)
	}
}

// fresh drops what the collector would refuse on arrival.
func (s *Sender) fresh(events []Event) []Event {
	cutoff := s.Now().UTC().Add(-MaxEventAge)
	kept := events[:0]
	for _, e := range events {
		if e.Ts.After(cutoff) {
			kept = append(kept, e)
		} else {
			s.drop(1)
		}
	}
	return kept
}

// sleep waits, and reports false if the client was closed meanwhile.
func (s *Sender) sleep(d time.Duration) bool {
	timer := time.NewTimer(d)
	defer timer.Stop()

	select {
	case <-timer.C:
		return true
	case <-s.stop:
		return false
	}
}

func backoff(attempt int, retryAfter time.Duration) time.Duration {
	d := retryAfter
	if d <= 0 {
		d = time.Duration(1<<uint(attempt-1)) * 250 * time.Millisecond
	}
	return min(d, maxRetryDelay)
}

func retryAfter(resp *http.Response) time.Duration {
	seconds, err := strconv.Atoi(strings.TrimSpace(resp.Header.Get("Retry-After")))
	if err != nil || seconds < 0 {
		return 0
	}
	return time.Duration(seconds) * time.Second
}

var errUnauthorized = errors.New("refused with 401")

// noTokenError marks a request the TokenProvider has no accepted token for.
type noTokenError struct{ err error }

func (e noTokenError) Error() string { return e.err.Error() }
func (e noTokenError) Unwrap() error { return e.err }

// permanentError marks a failure that a retry cannot fix.
type permanentError struct{ err error }

func (e permanentError) Error() string { return e.err.Error() }
func (e permanentError) Unwrap() error { return e.err }

// rawContext turns the canonical text the batch key carries into the JSON the payload embeds. An
// empty context is absent from the wire, which is what the collector reads as "none".
func rawContext(context string) json.RawMessage {
	if len(context) <= 2 {
		return nil
	}
	return json.RawMessage(context)
}
