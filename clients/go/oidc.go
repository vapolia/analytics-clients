package analytics

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strings"
	"sync"
	"time"
)

// TokenProvider gives the token of each request. OidcTokenProvider implements it. An implementation
// must be safe for concurrent use.
type TokenProvider interface {
	// Token returns the token to send now, or an error when none is available.
	Token(ctx context.Context) (string, error)
	// Invalidate is called with a token the server answered 401 to.
	Invalidate(token string)
}

// OidcTokenType is the token an OidcTokenProvider asks for.
type OidcTokenType string

const (
	// OidcTokenServer posts events to the collector from a server.
	OidcTokenServer OidcTokenType = "server"
	// OidcTokenRead reads the source's views on the read server.
	OidcTokenRead OidcTokenType = "read"
)

// OidcOptions configures an OidcTokenProvider.
type OidcOptions struct {
	// TokenUrl is the exchange endpoint, "https://baseUrl/tokens/sourceName". Https, except on the
	// local machine.
	TokenUrl string

	// OidcTokenPath is the file holding the OIDC token the platform gives this process, such as a
	// Kubernetes projected serviceAccountToken whose audience is the collector's host. It is read
	// again at each exchange, since the platform renews it.
	OidcTokenPath string

	// Type is the token to ask for. The source needs an issuance.oidc rule of this type for this
	// workload.
	Type OidcTokenType

	// Os and Build are stored as the platform and the build of every event. Required for
	// OidcTokenServer, unused otherwise.
	Os    string
	Build string

	// FallbackToken is a fixed token, returned while the exchange gives none. Optional.
	FallbackToken string

	// HTTPClient sends the exchange requests, without following redirects. Defaults to a client with
	// a 10s timeout.
	HTTPClient *http.Client

	// Logger receives the failed exchanges, never a token. Optional.
	Logger Logger

	// Now defaults to time.Now. Tests set it.
	Now func() time.Time
}

const (
	oidcMinInterval     = time.Minute
	oidcExchangeTimeout = 10 * time.Second
	// A token about to expire would be refused on arrival.
	oidcExpiryMargin = 30 * time.Second
)

var errNoToken = errors.New("analytics: no token available")

// OidcTokenProvider exchanges the process's OIDC token for a read or server token, keeps it in
// memory, and renews it at half its life or after a 401.
//
// Create one per source and type, and share it: it is safe for concurrent use. Nothing is requested
// before the first Token. One exchange runs at a time, and two exchanges start at least a minute apart.
// A renewal at half-life runs in the background while the current token is returned.
type OidcTokenProvider struct {
	opts        OidcOptions
	http        *http.Client
	requestBody string

	mu           sync.Mutex
	current      string
	renewAt      time.Time
	usableUntil  time.Time
	nextExchange time.Time
	exchange     chan struct{} // closed when the exchange in progress ends, nil when there is none
	lastErr      error
}

// NewOidcTokenProvider validates the options. It requests nothing.
func NewOidcTokenProvider(opts OidcOptions) (*OidcTokenProvider, error) {
	if !isSecureURL(opts.TokenUrl) {
		return nil, errors.New("analytics: TokenUrl must be an absolute https URL")
	}
	if opts.OidcTokenPath == "" {
		return nil, errors.New("analytics: OidcTokenPath is required")
	}

	request := map[string]string{"type": string(opts.Type)}
	switch opts.Type {
	case OidcTokenRead:
	case OidcTokenServer:
		if opts.Os == "" || opts.Build == "" {
			return nil, errors.New("analytics: Os and Build are required for a server token")
		}
		request["os"], request["build"] = opts.Os, opts.Build
	default:
		return nil, errors.New("analytics: Type must be OidcTokenServer or OidcTokenRead")
	}
	body, err := json.Marshal(request)
	if err != nil {
		return nil, err
	}

	client := http.Client{}
	if opts.HTTPClient != nil {
		client = *opts.HTTPClient
	}
	// A redirect would hand the OIDC token to another URL.
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	if opts.Now == nil {
		opts.Now = time.Now
	}

	return &OidcTokenProvider{opts: opts, http: &client, requestBody: string(body)}, nil
}

// Token returns the current token, or the fallback token when the exchange gives none. Without
// either, it returns the error of the last exchange.
func (p *OidcTokenProvider) Token(ctx context.Context) (string, error) {
	p.mu.Lock()
	now := p.opts.Now()
	if token := p.usable(now); token != "" {
		if !now.Before(p.renewAt) {
			p.startExchange(now)
		}
		p.mu.Unlock()
		return token, nil
	}
	running := p.startExchange(now)
	p.mu.Unlock()

	if running != nil {
		select {
		case <-running:
		case <-ctx.Done():
			return "", ctx.Err()
		}
	}

	p.mu.Lock()
	defer p.mu.Unlock()
	if token := p.usable(p.opts.Now()); token != "" {
		return token, nil
	}
	if p.opts.FallbackToken != "" {
		return p.opts.FallbackToken, nil
	}
	if p.lastErr != nil {
		return "", p.lastErr
	}
	return "", errNoToken
}

// Invalidate forgets a token the server refused, so that the next Token asks for another one.
func (p *OidcTokenProvider) Invalidate(token string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.current == token {
		p.current = ""
	}
}

func (p *OidcTokenProvider) usable(now time.Time) string {
	if now.Before(p.usableUntil) {
		return p.current
	}
	return ""
}

// startExchange runs under the lock. It returns the exchange to wait for, or nil when the last one
// started less than a minute ago.
func (p *OidcTokenProvider) startExchange(now time.Time) <-chan struct{} {
	if p.exchange != nil {
		return p.exchange
	}
	if now.Before(p.nextExchange) {
		return nil
	}

	p.nextExchange = now.Add(oidcMinInterval)
	done := make(chan struct{})
	p.exchange = done
	// Not tied to the caller's context: other callers wait for the same exchange.
	go func() {
		token, expiresAt, err := p.request()
		if err != nil {
			err = fmt.Errorf("analytics: no %s token from %s: %w", p.opts.Type, p.opts.TokenUrl, err)
			if p.opts.Logger != nil {
				p.opts.Logger.Warn("%v", err)
			}
		}

		p.mu.Lock()
		defer p.mu.Unlock()
		p.exchange = nil
		p.lastErr = err
		if err == nil {
			received := p.opts.Now()
			p.current = token
			p.usableUntil = expiresAt.Add(-oidcExpiryMargin)
			p.renewAt = received.Add(expiresAt.Sub(received) / 2)
		}
		close(done)
	}()
	return done
}

func (p *OidcTokenProvider) request() (string, time.Time, error) {
	file, err := os.ReadFile(p.opts.OidcTokenPath)
	if err != nil {
		return "", time.Time{}, err
	}
	oidcToken := strings.TrimSpace(string(file))
	if oidcToken == "" {
		return "", time.Time{}, fmt.Errorf("%s is empty", p.opts.OidcTokenPath)
	}

	ctx, cancel := context.WithTimeout(context.Background(), oidcExchangeTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, p.opts.TokenUrl, strings.NewReader(p.requestBody))
	if err != nil {
		return "", time.Time{}, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+oidcToken)

	resp, err := p.http.Do(req)
	if err != nil {
		return "", time.Time{}, err
	}
	defer func() {
		_ = resp.Body.Close()
	}()
	body, err := io.ReadAll(io.LimitReader(resp.Body, 64*1024))
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", time.Time{}, fmt.Errorf("the exchange was refused with %d", resp.StatusCode)
	}
	if err != nil {
		return "", time.Time{}, err
	}

	var answer struct {
		Token     string    `json:"token"`
		ExpiresAt time.Time `json:"expiresAt"`
	}
	// The body holds the token: a parse error could quote it.
	if json.Unmarshal(body, &answer) != nil || answer.Token == "" || answer.ExpiresAt.IsZero() {
		return "", time.Time{}, errors.New("the exchange answered without a token")
	}
	return answer.Token, answer.ExpiresAt, nil
}

func isSecureURL(value string) bool {
	parsed, err := url.Parse(value)
	if err != nil || parsed.Hostname() == "" {
		return false
	}
	host := parsed.Hostname()
	isLocal := host == "localhost" || net.ParseIP(host).IsLoopback()
	return parsed.Scheme == "https" || parsed.Scheme == "http" && isLocal
}
