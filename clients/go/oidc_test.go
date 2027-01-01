package analytics

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"
)

// exchange is a fake exchange endpoint: it hands out token-1, token-2… for 24 hours, or plays the
// queued answers.
type exchange struct {
	mu       sync.Mutex
	now      time.Time
	requests []string // "Authorization|body"
	answers  []func(http.ResponseWriter)
	warnings []string
	file     string
}

func (e *exchange) Warn(format string, v ...any) {
	e.mu.Lock()
	defer e.mu.Unlock()
	e.warnings = append(e.warnings, fmt.Sprintf(format, v...))
}
func (e *exchange) Error(format string, v ...any) { e.Warn(format, v...) }

func (e *exchange) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	e.mu.Lock()
	defer e.mu.Unlock()
	e.requests = append(e.requests, r.Method+" "+r.URL.Path+"|"+r.Header.Get("Authorization")+"|"+string(body))
	if len(e.answers) > 0 {
		answer := e.answers[0]
		e.answers = e.answers[1:]
		answer(w)
		return
	}
	expiresAt := e.now.Add(24 * time.Hour).Format("2006-01-02T15:04:05+00:00")
	_, _ = fmt.Fprintf(w, `{"token":"token-%d","jti":"x","expiresAt":"%s"}`, len(e.requests), expiresAt)
}

func (e *exchange) clock() time.Time {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.now
}

func (e *exchange) advance(d time.Duration) {
	e.mu.Lock()
	defer e.mu.Unlock()
	e.now = e.now.Add(d)
}

func (e *exchange) count() int {
	e.mu.Lock()
	defer e.mu.Unlock()
	return len(e.requests)
}

func (e *exchange) answer(answers ...func(http.ResponseWriter)) {
	e.mu.Lock()
	defer e.mu.Unlock()
	e.answers = append(e.answers, answers...)
}

func status(code int) func(http.ResponseWriter) {
	return func(w http.ResponseWriter) { w.WriteHeader(code) }
}

func text(body string) func(http.ResponseWriter) {
	return func(w http.ResponseWriter) { _, _ = io.WriteString(w, body) }
}

func newExchange(t *testing.T, opts OidcOptions) (*OidcTokenProvider, *exchange) {
	t.Helper()
	e := &exchange{now: time.Date(2027, 1, 1, 0, 0, 0, 0, time.UTC), file: filepath.Join(t.TempDir(), "token")}
	writeFile(t, e.file, "pod-token\n")
	server := httptest.NewServer(e)
	t.Cleanup(server.Close)

	opts.TokenUrl = server.URL + "/tokens/testsource"
	opts.OidcTokenPath = e.file
	opts.Logger = e
	opts.Now = e.clock
	if opts.Type == "" {
		opts.Type, opts.Os, opts.Build = OidcTokenServer, "web", "2.4.1"
	}
	p, err := NewOidcTokenProvider(opts)
	if err != nil {
		t.Fatal(err)
	}
	return p, e
}

func writeFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
}

func wantToken(t *testing.T, p *OidcTokenProvider, want string) {
	t.Helper()
	token, err := p.Token(context.Background())
	if token != want || (err == nil) != (want != "") {
		t.Fatalf("Token = %q, %v, want %q", token, err, want)
	}
}

// eventually waits for a background exchange.
func eventually(t *testing.T, reached func() bool) {
	t.Helper()
	for deadline := time.Now().Add(5 * time.Second); !reached(); time.Sleep(time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatal("timeout")
		}
	}
}

func TestOidcSendsTheContractRequest(t *testing.T) {
	p, e := newExchange(t, OidcOptions{})
	if e.count() != 0 {
		t.Fatal("requested before the first use")
	}
	wantToken(t, p, "token-1")
	want := `POST /tokens/testsource|Bearer pod-token|{"build":"2.4.1","os":"web","type":"server"}`
	if e.requests[0] != want {
		t.Fatalf("got %s", e.requests[0])
	}

	p, e = newExchange(t, OidcOptions{Type: OidcTokenRead})
	wantToken(t, p, "token-1")
	if !strings.HasSuffix(e.requests[0], `|{"type":"read"}`) {
		t.Fatalf("got %s", e.requests[0])
	}
}

func TestOidcRunsOneExchangeForParallelCallers(t *testing.T) {
	p, e := newExchange(t, OidcOptions{})
	var wg sync.WaitGroup
	for range 20 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if token, _ := p.Token(context.Background()); token != "token-1" {
				t.Errorf("got %q", token)
			}
		}()
	}
	wg.Wait()
	if e.count() != 1 {
		t.Fatalf("%d exchanges", e.count())
	}
}

func TestOidcRenewsAtHalfLifeInTheBackground(t *testing.T) {
	p, e := newExchange(t, OidcOptions{})
	wantToken(t, p, "token-1")
	e.advance(12*time.Hour - time.Second)
	wantToken(t, p, "token-1")
	if e.count() != 1 {
		t.Fatal("renewed too early")
	}

	writeFile(t, e.file, "pod-token-2")
	e.advance(time.Second)
	wantToken(t, p, "token-1")
	eventually(t, func() bool { token, _ := p.Token(context.Background()); return token == "token-2" })
	if !strings.Contains(e.requests[1], "|Bearer pod-token-2|") {
		t.Fatalf("the file was not read again: %s", e.requests[1])
	}
}

func TestOidcKeepsTheTokenWhenItsRenewalFails(t *testing.T) {
	p, e := newExchange(t, OidcOptions{})
	wantToken(t, p, "token-1")
	e.answer(status(503), status(503))
	e.advance(12 * time.Hour)
	wantToken(t, p, "token-1")
	eventually(t, func() bool { p.mu.Lock(); defer p.mu.Unlock(); return p.lastErr != nil })
	wantToken(t, p, "token-1")
	e.advance(12*time.Hour - 30*time.Second)
	wantToken(t, p, "")
}

func TestOidcWaitsAMinuteBetweenExchanges(t *testing.T) {
	p, e := newExchange(t, OidcOptions{FallbackToken: "fixed"})
	e.answer(status(403))
	wantToken(t, p, "fixed")
	e.advance(time.Minute - 1)
	wantToken(t, p, "fixed")
	if e.count() != 1 {
		t.Fatalf("%d exchanges", e.count())
	}
	e.advance(1)
	wantToken(t, p, "token-2")
}

func TestOidcInvalidateForgetsThatTokenOnly(t *testing.T) {
	p, e := newExchange(t, OidcOptions{})
	wantToken(t, p, "token-1")
	p.Invalidate("another")
	wantToken(t, p, "token-1")
	e.advance(time.Minute)
	p.Invalidate("token-1")
	wantToken(t, p, "token-2")
}

func TestOidcFailuresGiveNoTokenAndLogNoSecret(t *testing.T) {
	redirect := func(w http.ResponseWriter) {
		w.Header().Set("Location", "/elsewhere")
		w.WriteHeader(http.StatusTemporaryRedirect)
	}
	for name, answer := range map[string]func(http.ResponseWriter){
		"refused": status(403), "redirect": redirect, "not JSON": text("secret-body"), "no token": text(`{"jti":"x"}`),
		"no expiry": text(`{"token":"secret-body"}`), "empty file": nil,
	} {
		t.Run(name, func(t *testing.T) {
			p, e := newExchange(t, OidcOptions{})
			if answer != nil {
				e.answer(answer)
			} else {
				writeFile(t, e.file, " \n")
			}
			wantToken(t, p, "")
			if e.count() > 1 || len(e.warnings) != 1 || strings.Contains(e.warnings[0], "pod-token") || strings.Contains(e.warnings[0], "secret-body") {
				t.Fatalf("%d requests, warnings %q", e.count(), e.warnings)
			}
		})
	}
}

func TestOidcRefusesUnusableOptions(t *testing.T) {
	valid := OidcOptions{TokenUrl: "https://a.example.com/tokens/x", OidcTokenPath: "/t", Type: OidcTokenRead}
	for name, change := range map[string]func(*OidcOptions){
		"http":     func(o *OidcOptions) { o.TokenUrl = "http://a.example.com/tokens/x" },
		"no host":  func(o *OidcOptions) { o.TokenUrl = "https:///tokens/x" },
		"no path":  func(o *OidcOptions) { o.OidcTokenPath = "" },
		"no type":  func(o *OidcOptions) { o.Type = "" },
		"no build": func(o *OidcOptions) { o.Type, o.Os = OidcTokenServer, "web" },
	} {
		opts := valid
		change(&opts)
		if _, err := NewOidcTokenProvider(opts); err == nil {
			t.Errorf("%s: accepted", name)
		}
	}
	if _, err := NewOidcTokenProvider(valid); err != nil {
		t.Error(err)
	}
}

// tokens is a provider that returns its tokens in order, then none.
type tokens struct {
	mu          sync.Mutex
	values      []string
	invalidated []string
}

func (p *tokens) Token(context.Context) (string, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if len(p.values) == 0 {
		return "", errors.New("none")
	}
	token := p.values[0]
	p.values = p.values[1:]
	return token, nil
}

func (p *tokens) Invalidate(token string) { p.invalidated = append(p.invalidated, token) }

func (p *tokens) add(values ...string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.values = append(p.values, values...)
}

func TestProviderTokenIsSentAndRetriedOnceAfterA401(t *testing.T) {
	provider := &tokens{values: []string{"a", "b"}}
	client, col := newTestClient(t, Options{TokenProvider: provider})
	col.statuses = []int{401}
	client.ServerSession().WithClientAddress("203.0.113.7").Track("season_closed", nil)
	flush(t, client)

	var sent []string
	for _, h := range col.headers {
		sent = append(sent, h.Get("Authorization")+" "+h.Get(ClientAddressHeader))
	}
	if !slices.Equal(sent, []string{"Bearer a 203.0.113.7", "Bearer b 203.0.113.7"}) || !slices.Equal(provider.invalidated, []string{"a"}) {
		t.Fatalf("sent %q, invalidated %q", sent, provider.invalidated)
	}
	if s := client.Stats(); s.Sent != 1 || s.Dropped != 0 || s.Requests != 2 {
		t.Fatalf("%+v", s)
	}
}

func TestEventsAreKeptAfterASecond401(t *testing.T) {
	client, col := newTestClient(t, Options{TokenProvider: &tokens{values: []string{"a", "b", "c"}}})
	col.statuses = []int{401, 401}
	client.Track(installID, Device{}, "x", nil)
	flush(t, client)
	if s := client.Stats(); s.Sent != 0 || s.Dropped != 0 || s.Requests != 2 {
		t.Fatalf("%+v", s)
	}
	client.Track(installID, Device{}, "y", nil)
	flush(t, client)
	if s := client.Stats(); s.Sent != 2 || len(col.recorded()[2].Events) != 2 {
		t.Fatalf("%+v", s)
	}
}

func TestEventsWithoutATokenAreKeptWithinTheCapacity(t *testing.T) {
	provider := &tokens{}
	client, col := newTestClient(t, Options{TokenProvider: provider, Advanced: AdvancedOptions{BatchSize: 2, QueueCapacity: 5}})
	for range 3 {
		client.Track(installID, Device{}, "x", nil)
	}
	flush(t, client)
	for range 4 {
		client.Track(installID, Device{}, "x", nil)
	}
	flush(t, client)
	if s := client.Stats(); s.Accepted != 5 || s.Dropped != 2 || s.Requests != 0 {
		t.Fatalf("%+v", s)
	}

	provider.add("a", "a", "a")
	flush(t, client)
	if s := client.Stats(); s.Sent != 5 || s.Requests != 3 {
		t.Fatalf("%+v", s)
	}
	for _, batch := range col.recorded() {
		if len(batch.Events) > 2 {
			t.Fatalf("a batch of %d", len(batch.Events))
		}
	}
}

func TestCloseWithoutATokenCountsTheLoss(t *testing.T) {
	client, _ := newTestClient(t, Options{TokenProvider: &tokens{}})
	client.Track(installID, Device{}, "x", nil)
	flush(t, client)
	if err := client.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
	if s := client.Stats(); s.Dropped != 1 || s.Sent != 0 {
		t.Fatalf("%+v", s)
	}
}
