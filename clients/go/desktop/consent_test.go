package desktop

import (
	"errors"
	"path/filepath"
	"slices"
	"testing"
	"time"
)

func TestUnansweredWritesAndSendsNothing(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "app")
	col := &collector{}
	client := start(t, options(dir, col), "de-DE")

	if !client.IsOptedOut() || !client.RequiresPriorConsent() || client.ConsentAnswer() != nil || !client.IsFirstRun() {
		t.Errorf("optedOut = %v, requires = %v, answer = %v, firstRun = %v", client.IsOptedOut(), client.RequiresPriorConsent(), client.ConsentAnswer(), client.IsFirstRun())
	}
	client.Track("app_open", nil)
	if id := client.InstallId(); id != "" {
		t.Errorf("install id = %q before the answer", id)
	}
	client.OnBackground()
	flush(t, client)
	closeNow(t, client)

	if got := files(t, dir); len(got) != 0 {
		t.Errorf("files written before the answer: %v", got)
	}
	if got := col.events(); len(got) != 0 {
		t.Errorf("sent before the answer: %v", got)
	}
}

func TestAnAcceptanceSendsWhatWasTrackedMeanwhile(t *testing.T) {
	clk := newClock()
	col := &collector{}
	opts := options(t.TempDir(), col)
	opts.Advanced.Now = clk.Now
	client := start(t, opts, "de-DE")

	first := clk.Now()
	client.Track("first_open", nil)
	clk.advance(time.Minute)
	client.Track("app_open", nil)
	clk.advance(time.Hour)
	if err := client.SetOptedOut(false); err != nil {
		t.Fatal(err)
	}
	flush(t, client)

	if got, want := col.events(), []string{"first_open", "app_open"}; !slices.Equal(got, want) {
		t.Fatalf("events = %v, want %v", got, want)
	}
	if ts := col.batches()[0].Events[0].Ts; !ts.Equal(first) {
		t.Errorf("ts = %v, want the original %v", ts, first)
	}
	if client.IsOptedOut() || !*client.ConsentAnswer() || client.IsFirstRun() {
		t.Error("the acceptance is not applied")
	}
}

func TestAnAcceptanceSurvivesTheNextStart(t *testing.T) {
	dir := t.TempDir()
	client := start(t, options(dir, &collector{}), "de-DE")
	if err := client.SetOptedOut(false); err != nil {
		t.Fatal(err)
	}
	id := client.InstallId()
	closeNow(t, client)

	next := start(t, options(dir, &collector{}), "de-DE")
	if next.IsOptedOut() || id == "" || next.InstallId() != id {
		t.Errorf("optedOut = %v, id = %q, want %q", next.IsOptedOut(), next.InstallId(), id)
	}
}

func TestARefusalDropsWhatWasTrackedMeanwhile(t *testing.T) {
	col := &collector{}
	client := start(t, options(t.TempDir(), col), "de-DE")

	client.Track("app_open", nil)
	_ = client.SetOptedOut(true)
	client.Track("game_end", nil)
	_ = client.SetOptedOut(false)
	flush(t, client)

	if got := col.events(); len(got) != 0 {
		t.Errorf("sent %v", got)
	}
}

func TestHoldsAtMostOneHundredEvents(t *testing.T) {
	col := &collector{}
	opts := options(t.TempDir(), col)
	opts.Advanced.MaxEventsPerWindow = -1
	client := start(t, opts, "de-DE")

	for range 130 {
		client.Track("app_open", nil)
	}
	_ = client.SetOptedOut(false)
	flush(t, client)

	if got := len(col.events()); got != 100 {
		t.Errorf("sent %d events, want 100", got)
	}
}

func TestRequiresPriorConsentOverridesTheLocale(t *testing.T) {
	opts := options(t.TempDir(), &collector{})
	opts.RequiresPriorConsent = ptr(false)
	if start(t, opts, "de-DE").IsOptedOut() {
		t.Error("false does not override de-DE")
	}
	opts = options(t.TempDir(), &collector{})
	opts.RequiresPriorConsent = ptr(true)
	if !start(t, opts, "fr-FR").IsOptedOut() {
		t.Error("true does not override fr-FR")
	}
}

func TestLocaleRequiresPriorConsent(t *testing.T) {
	cases := map[string]bool{
		"fr-FR": false, "it-IT": false, "es-ES": false, "nl-NL": false, "en-GB": false, "en-US": false, "de-CH": false,
		"de-DE": true, "fr-BE": true, "nb_NO": true, "und-SE": true, "en-IS": true, "de-LI": true,
		"fr-CA": true, "en-CA": false, "zh-Hant-TW": false,
		"": true, "fr": true, "es-419": true,
	}
	for locale, want := range cases {
		if got := LocaleRequiresPriorConsent(locale); got != want {
			t.Errorf("LocaleRequiresPriorConsent(%q) = %v, want %v", locale, got, want)
		}
	}
	// The count of OBLIGATIONS.md: the EEA's 30 countries without France, Italy, Spain and the Netherlands.
	if len(priorConsentCountries) != 26 {
		t.Errorf("%d countries, want 26", len(priorConsentCountries))
	}
}

func TestOptingOutForgetsTheIdAndEveryUnsentEvent(t *testing.T) {
	dir := t.TempDir()
	col := &collector{err: errOffline}
	client := start(t, options(dir, col), "fr-FR")

	client.Track("app_open", nil)
	flush(t, client)
	id := client.InstallId()
	if got := spooled(spoolIn(dir)); len(got) != 1 {
		t.Fatalf("spooled = %v, want one event", got)
	}

	if err := client.SetOptedOut(true); err != nil {
		t.Fatal(err)
	}
	waitFor(t, "the spool to be deleted", func() bool { return !exists(spoolIn(dir)) })
	client.Track("game_end", nil)

	col.answer(0, nil)
	_ = client.SetOptedOut(false)
	flush(t, client)
	if got := col.events(); !slices.Equal(got, []string{"app_open"}) { // the failed attempt
		t.Errorf("requests carried %v after the refusal", got)
	}
	if next := client.InstallId(); next == id || next == "" {
		t.Errorf("id = %q, want another than %q", next, id)
	}
	if client.IsFirstRun() {
		t.Error("an opposition followed by an acceptance counts as a new installation")
	}
}

func TestOptingOutDuringARequestKeepsNothing(t *testing.T) {
	dir := t.TempDir()
	col := &collector{err: errOffline, entered: make(chan struct{}, 10), gate: make(chan struct{})}
	client := start(t, options(dir, col), "fr-FR")

	client.Track("app_open", nil)
	client.OnBackground()
	<-col.entered
	_ = client.SetOptedOut(true)
	close(col.gate)
	flush(t, client)

	if exists(spoolIn(dir)) {
		t.Error("the events in flight came back to the spool")
	}
	if got := len(col.batches()); got != 1 {
		t.Errorf("%d requests, want 1", got)
	}
}

func TestStartingOptedOutClearsTheSpool(t *testing.T) {
	for name, locale := range map[string]string{"refused": "fr-FR", "unanswered": "de-DE"} {
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			spool := &fileSpool{path: spoolIn(dir), capacity: 10}
			if err := spool.Save(items("app_open")); err != nil {
				t.Fatal(err)
			}
			spool.Close()
			if name == "refused" {
				i := &identity{storage: &fileStorage{path: filepath.Join(dir, identityFile)}, now: time.Now, refusalLifetime: defaultLifetime}
				if err := i.setOptedOut(true); err != nil {
					t.Fatal(err)
				}
			}

			col := &collector{}
			client := start(t, options(dir, col), locale)
			flush(t, client)

			if exists(spoolIn(dir)) || len(col.events()) != 0 {
				t.Errorf("spool left = %v, sent = %v", exists(spoolIn(dir)), col.events())
			}
		})
	}
}

func TestARefusalAfterCloseClearsTheSpool(t *testing.T) {
	dir := t.TempDir()
	client := start(t, options(dir, &collector{err: errOffline}), "fr-FR")
	client.Track("app_open", nil)
	closeNow(t, client)
	if !exists(spoolIn(dir)) {
		t.Fatal("nothing spooled")
	}

	_ = client.SetOptedOut(true)
	if exists(spoolIn(dir)) {
		t.Error("the spool outlives the refusal")
	}
}

func TestARefusalThatCannotBeStoredHoldsForTheProcess(t *testing.T) {
	storage := &memoryStorage{}
	col := &collector{}
	opts := options(t.TempDir(), col)
	opts.Advanced.Storage = storage
	client := start(t, opts, "fr-FR")

	storage.fail(errors.New("disk full"))
	if err := client.SetOptedOut(true); err == nil {
		t.Error("no error for a refusal that is not stored")
	}
	storage.fail(nil)
	client.Track("app_open", nil)
	flush(t, client)

	if !client.IsOptedOut() || len(col.events()) != 0 {
		t.Errorf("optedOut = %v, sent = %v", client.IsOptedOut(), col.events())
	}
}

func TestAnUnreadableStorageMeasuresNothing(t *testing.T) {
	col := &collector{}
	opts := options(t.TempDir(), col)
	opts.Advanced.Storage = &memoryStorage{err: errors.New("denied")}
	client := start(t, opts, "fr-FR")

	client.Track("app_open", nil)
	flush(t, client)

	if !client.IsOptedOut() || len(col.events()) != 0 || client.Stats().Rejected != 1 {
		t.Errorf("optedOut = %v, sent = %v, stats = %+v", client.IsOptedOut(), col.events(), client.Stats())
	}
}

// Two clients on one directory stand for two processes of the app.
func TestARefusalInAnotherProcessApplies(t *testing.T) {
	dir := t.TempDir()
	col := &collector{err: errOffline}
	one, two := start(t, options(dir, col), "fr-FR"), start(t, options(dir, &collector{}), "fr-FR")

	one.Track("app_open", nil)
	flush(t, one)
	col.answer(0, nil)
	_ = two.SetOptedOut(true)
	flush(t, one)

	if got := len(col.batches()); got != 1 { // the failed attempt
		t.Errorf("%d requests, want 1", got)
	}
	if one.Stats().Sent != 0 || exists(spoolIn(dir)) {
		t.Errorf("stats = %+v, spool left = %v", one.Stats(), exists(spoolIn(dir)))
	}
}
