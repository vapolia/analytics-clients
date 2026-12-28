package desktop

import (
	"context"
	"encoding/json"
	"errors"
	"maps"
	"path/filepath"
	"runtime"
	"slices"
	"testing"
	"time"

	analytics "github.com/vapolia/analytics-clients/clients/go"
)

func TestBodyCarriesTheContractsFieldsAndNothingElse(t *testing.T) {
	col := &collector{}
	opts := options(t.TempDir(), col)
	opts.Token = "build-token"
	opts.Context = func() map[string]any { return map[string]any{"plan": "free"} }
	client := start(t, opts, "fr-FR")
	client.Track("game_end", map[string]any{"result": "win"})
	flush(t, client)

	var body struct {
		Events []map[string]json.RawMessage `json:"events"`
	}
	var top map[string]json.RawMessage
	if json.Unmarshal(col.bodies[0], &top) != nil || json.Unmarshal(col.bodies[0], &body) != nil {
		t.Fatalf("unreadable body %s", col.bodies[0])
	}
	if got, want := slices.Sorted(maps.Keys(top)), []string{"context", "country", "events", "installId"}; !slices.Equal(got, want) {
		t.Errorf("top-level keys = %v, want %v", got, want)
	}
	if got, want := slices.Sorted(maps.Keys(body.Events[0])), []string{"name", "props", "ts", "tz"}; !slices.Equal(got, want) {
		t.Errorf("event keys = %v, want %v", got, want)
	}
	if got := col.headers[0].Get("Authorization"); got != "Bearer build-token" {
		t.Errorf("Authorization = %q", got)
	}
	if got := col.headers[0].Values(analytics.ClientAddressHeader); len(got) != 0 {
		t.Errorf("%s = %v", analytics.ClientAddressHeader, got)
	}
}

func TestCountryComesFromTheRegionAndCanBeCorrected(t *testing.T) {
	col := &collector{}
	client := start(t, options(t.TempDir(), col), "en-FR")
	client.Track("a", nil)
	flush(t, client)
	client.SetCountry("es")
	client.Track("b", nil)
	flush(t, client)
	if b := col.batches(); b[0].Country != "FR" || b[1].Country != "ES" {
		t.Errorf("countries = %q, %q", b[0].Country, b[1].Country)
	}
}

func TestAnUnknownRegionAsksFirstAndIsNotSent(t *testing.T) {
	col := &collector{}
	client := start(t, options(t.TempDir(), col), "")
	if !client.RequiresPriorConsent() {
		t.Error("an unknown region does not ask first")
	}
	_ = client.SetOptedOut(false)
	client.Track("app_open", nil)
	flush(t, client)

	var top map[string]json.RawMessage
	_ = json.Unmarshal(col.bodies[0], &top)
	if _, ok := top["country"]; ok {
		t.Errorf("country is in the body: %s", col.bodies[0])
	}
}

func TestAnExcludedCountrySendsAndWritesNothing(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "app")
	col := &collector{}
	opts := options(dir, col)
	opts.ExcludedCountries = []string{"kr"}
	client := start(t, opts, "ko-KR")
	client.Track("app_open", nil)
	flush(t, client)
	if id := client.InstallId(); id != "" || len(col.events()) != 0 || len(files(t, dir)) != 0 || client.Stats().Rejected != 1 {
		t.Errorf("id = %q, sent = %v, files = %v, stats = %+v", id, col.events(), files(t, dir), client.Stats())
	}
}

func TestADebugBuildMeasuresNothing(t *testing.T) {
	client, err := New(Options{IsDebugBuild: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range []*Client{client, nil} {
		c.Track("app_open", nil)
		c.OnForeground()
		c.OnBackground()
		if err := errors.Join(c.Flush(context.Background()), c.Close(context.Background())); err != nil {
			t.Error(err)
		}
		if !c.IsOptedOut() || c.IsFirstRun() || c.InstallId() != "" || c.RequiresPriorConsent() || *c.ConsentAnswer() || c.Stats() != (analytics.Stats{}) {
			t.Error("a debug build measures")
		}
	}
	_ = client.SetOptedOut(false)
	if client.IsOptedOut() {
		t.Error("the switch does not move")
	}
}

func TestDropsEverythingPastTheCeilingUntilTheWindowEnds(t *testing.T) {
	clk := newClock()
	reports := 0
	opts := options(t.TempDir(), &collector{})
	opts.Advanced.Now = clk.Now
	opts.Advanced.OnError = func(error, string, bool) { reports++ }
	client := start(t, opts, "fr-FR")

	for range 35 {
		client.Track("app_open", nil)
	}
	if s := client.Stats(); s.Accepted != 30 || s.Dropped != 5 || reports != 1 {
		t.Errorf("stats = %+v, reports = %d, want 30 accepted, 5 dropped, 1 report", s, reports)
	}
	flush(t, client) // does not refill the window
	clk.advance(59 * time.Second)
	client.Track("app_open", nil)
	if s := client.Stats(); s.Accepted != 30 {
		t.Errorf("accepted %d inside the window", s.Accepted)
	}
	clk.advance(time.Second)
	client.Track("app_open", nil)
	if s := client.Stats(); s.Accepted != 31 {
		t.Errorf("accepted %d after the window", s.Accepted)
	}
}

func TestANegativeCeilingIsDisabled(t *testing.T) {
	opts := options(t.TempDir(), &collector{})
	opts.Advanced.MaxEventsPerWindow = -1
	client := start(t, opts, "fr-FR")
	for range 200 {
		client.Track("app_open", nil)
	}
	if s := client.Stats(); s.Accepted != 200 || s.Dropped != 0 {
		t.Errorf("stats = %+v", s)
	}
}

func TestEachEventCarriesTheOffsetOfTheDevice(t *testing.T) {
	clk := newClock()
	clk.in(-(9*3600 + 30*60))
	col := &collector{}
	opts := options(t.TempDir(), col)
	opts.Advanced.Now = clk.Now
	client := start(t, opts, "fr-FR")
	client.Track("a", nil)
	clk.in(2 * 3600) // a daylight saving change between two events
	client.Track("b", nil)
	flush(t, client)

	events := col.batches()[0].Events
	if *events[0].Tz != -570 || *events[1].Tz != 120 {
		t.Errorf("tz = %d, %d, want -570, 120", *events[0].Tz, *events[1].Tz)
	}
	if _, offset := events[0].Ts.Zone(); offset != 0 || !events[0].Ts.Equal(clk.Now()) {
		t.Errorf("ts = %v, want UTC", events[0].Ts)
	}
}

func TestCloseSendsWhatIsQueued(t *testing.T) {
	col := &collector{}
	client := start(t, options(t.TempDir(), col), "fr-FR")
	client.Track("app_open", nil)
	closeNow(t, client)
	client.Track("game_end", nil)

	if got := col.events(); !slices.Equal(got, []string{"app_open"}) {
		t.Errorf("sent %v", got)
	}
	if err := client.Flush(context.Background()); !errors.Is(err, analytics.ErrClosed) {
		t.Errorf("Flush after Close = %v", err)
	}
	if s := client.Stats(); s.Accepted != 1 {
		t.Errorf("stats = %+v, want Track after Close to do nothing", s)
	}
}

func TestCloseSpoolsTheRequestItInterrupts(t *testing.T) {
	dir := t.TempDir()
	col := &collector{entered: make(chan struct{}, 10), gate: make(chan struct{})}
	client := start(t, options(dir, col), "fr-FR")
	client.Track("app_open", nil)
	client.OnBackground()
	<-col.entered

	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := client.Close(ctx); !errors.Is(err, context.Canceled) {
		t.Errorf("Close = %v", err)
	}
	if got := spooled(spoolIn(dir)); !slices.Equal(got, []string{"app_open"}) {
		t.Errorf("spooled = %v", got)
	}
}

func TestOnErrorMayCallTheClient(t *testing.T) {
	opts := options(t.TempDir(), &collector{})
	var client *Client
	opts.Advanced.OnError = func(error, string, bool) { _ = client.SetOptedOut(true) }
	client = start(t, opts, "fr-FR")
	client.Track("  ", nil)
	if !client.IsOptedOut() {
		t.Error("the callback did not run")
	}
}

func TestPosixLocale(t *testing.T) {
	cases := []struct {
		env  map[string]string
		want string
	}{
		{map[string]string{"LANG": "fr_FR.UTF-8"}, "fr-FR"},
		{map[string]string{"LANG": "en_US.UTF-8", "LC_MONETARY": "fr_BE.UTF-8@euro"}, "en-BE"},
		{map[string]string{"LANG": "en_US.UTF-8", "LC_MESSAGES": "fr_FR.UTF-8", "LC_MONETARY": "en_CA.UTF-8"}, "fr-CA"},
		{map[string]string{"LANG": "en_US.UTF-8", "LC_ALL": "de_DE.UTF-8"}, "de-DE"},
		{map[string]string{"LANG": "C.UTF-8"}, ""},
		{map[string]string{"LANG": "POSIX"}, ""},
		{nil, ""},
	}
	for _, c := range cases {
		if got := posixLocale(func(name string) string { return c.env[name] }); got != c.want {
			t.Errorf("%v = %q, want %q", c.env, got, c.want)
		}
	}
}

func TestAppleLocale(t *testing.T) {
	for value, want := range map[string]string{
		"fr_BE\n": "fr-BE", "zh-Hant_TW": "zh-TW", "en_US@rg=bezzzz": "en-BE", "en_US@currency=EUR;rg=frzzzz": "en-FR",
		"en_US@currency=EUR": "en-US", "es_419": "es", "": "",
	} {
		if got := appleLocale(value); got != want {
			t.Errorf("%q = %q, want %q", value, got, want)
		}
	}
}

func TestOsLocaleIsReadable(t *testing.T) {
	locale := osLocale()
	t.Logf("locale of this machine: %q", locale)
	if _, region := splitLocale(locale); region == "" && runtime.GOOS == "windows" {
		t.Error("no region, which Windows always has")
	}
}
