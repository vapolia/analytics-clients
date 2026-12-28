package desktop

import (
	"os"
	"path/filepath"
	"regexp"
	"testing"
	"time"
)

func newIdentity(clk *clock, requiresPriorConsent bool) *identity {
	return &identity{
		storage: &memoryStorage{}, now: clk.Now,
		idLifetime: 100 * time.Second, refusalLifetime: 100 * time.Second,
		requiresPriorConsent: requiresPriorConsent,
	}
}

func current(t *testing.T, i *identity) string {
	t.Helper()
	id, err := i.installID()
	if err != nil {
		t.Fatal(err)
	}
	return id
}

func isOptedOut(t *testing.T, i *identity) bool {
	t.Helper()
	optedOut, err := i.optedOut()
	if err != nil {
		t.Fatal(err)
	}
	return optedOut
}

func TestTheIdIsMintedByTheFirstTrackNotTheStart(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "app")
	col := &collector{}
	client := start(t, options(dir, col), "fr-FR")

	if !client.IsFirstRun() {
		t.Error("IsFirstRun = false before the first event")
	}
	if _, ok := client.FirstSeen(); ok {
		t.Error("FirstSeen is set before the first event")
	}
	flush(t, client)
	if got := files(t, dir); len(got) != 0 {
		t.Fatalf("starting wrote %v", got)
	}

	client.Track("first_open", nil)
	flush(t, client)
	id := col.batches()[0].InstallID
	if !regexp.MustCompile(`^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$`).MatchString(id) {
		t.Errorf("install id = %q, want a random UUID", id)
	}
	if client.IsFirstRun() || client.InstallId() != id {
		t.Errorf("firstRun = %v, id = %q, want %q", client.IsFirstRun(), client.InstallId(), id)
	}
	if _, ok := client.FirstSeen(); !ok {
		t.Error("FirstSeen is not set by the first event")
	}
	closeNow(t, client)

	next := start(t, options(dir, &collector{}), "fr-FR")
	if next.IsFirstRun() || next.InstallId() != id {
		t.Errorf("after a restart: firstRun = %v, id = %q, want %q", next.IsFirstRun(), next.InstallId(), id)
	}
}

func TestTheIdIsReissuedOnceItsLifetimeIsSpent(t *testing.T) {
	clk := newClock()
	i := newIdentity(clk, false)
	start := clk.Now()
	first := current(t, i)

	clk.advance(99 * time.Second)
	if current(t, i) != first {
		t.Error("reissued inside its lifetime")
	}
	clk.advance(time.Second)
	second := current(t, i)
	if second == first {
		t.Error("not reissued past its lifetime")
	}
	if seen, _ := i.firstSeen(); !seen.Equal(start) {
		t.Errorf("first seen = %v, want %v: a renewal is not a new installation", seen, start)
	}
	if i.isFirstRun() {
		t.Error("a renewal counts as a first run")
	}
}

func TestTheDefaultLifetimeIs390Days(t *testing.T) {
	clk := newClock()
	opts := options(t.TempDir(), &collector{})
	opts.Advanced.Now = clk.Now
	client := start(t, opts, "fr-FR")

	first := client.InstallId()
	clk.advance(390*24*time.Hour - time.Second)
	if client.InstallId() != first {
		t.Error("renewed before 390 days")
	}
	clk.advance(time.Second)
	if client.InstallId() == first {
		t.Error("not renewed at 390 days")
	}
}

func TestAClockMovedBackwardsReissuesTheId(t *testing.T) {
	clk := newClock()
	i := newIdentity(clk, false)
	first := current(t, i)
	clk.advance(-48 * time.Hour)
	if current(t, i) == first {
		t.Error("an id issued in the future is kept")
	}
}

func TestConsentAnswerIsNilUntilAnsweredThenFollowsTheAnswer(t *testing.T) {
	clk := newClock()
	i := newIdentity(clk, true)
	check := func(want *bool) {
		t.Helper()
		got, err := i.answer()
		if err != nil || (got == nil) != (want == nil) || (got != nil && *got != *want) {
			t.Errorf("answer = %v, %v", got, err)
		}
	}

	check(nil)
	_ = i.setOptedOut(false)
	check(ptr(true))
	_ = i.setOptedOut(true)
	check(ptr(false))
	clk.advance(101 * time.Second)
	check(nil) // a lapsed refusal asks the question again
	if !isOptedOut(t, i) {
		t.Error("a lapsed refusal measures without asking, under a regime that asks first")
	}
}

func TestARefusalIsRefreshedOnEveryReadAndLapsesOnlyWhenUnused(t *testing.T) {
	clk := newClock()
	i := newIdentity(clk, false)
	_ = i.setOptedOut(true)

	for range 3 {
		clk.advance(90 * time.Second)
		if !isOptedOut(t, i) {
			t.Fatal("the refusal lapsed while in use")
		}
	}
	clk.advance(101 * time.Second)
	if isOptedOut(t, i) {
		t.Error("the refusal does not lapse")
	}
}

func TestASeedIsTakenOnceAndOnlyBeforeAnIdOfItsOwn(t *testing.T) {
	clk := newClock()
	firstSeen := clk.Now().Add(-1000 * time.Hour)
	asked := 0
	opts := options(t.TempDir(), &collector{})
	opts.Advanced.Now = clk.Now
	opts.SeedInstallId = func() *InstallSeed {
		asked++
		return &InstallSeed{InstallId: testID, IssuedAt: clk.Now().Add(-time.Hour), FirstSeen: firstSeen}
	}
	client := start(t, opts, "de-DE")

	if client.IsFirstRun(); asked != 0 {
		t.Error("the seed is asked for before the answer")
	}
	_ = client.SetOptedOut(false)
	if client.IsFirstRun() || client.InstallId() != testID {
		t.Errorf("firstRun = %v, id = %q", client.IsFirstRun(), client.InstallId())
	}
	if seen, _ := client.FirstSeen(); !seen.Equal(firstSeen) {
		t.Errorf("first seen = %v, want %v", seen, firstSeen)
	}
	if client.Seed(InstallSeed{InstallId: "44444444-0000-0000-0000-000044444444", IssuedAt: clk.Now(), FirstSeen: clk.Now()}) {
		t.Error("a seed replaced an existing id")
	}
	if asked != 1 {
		t.Errorf("asked %d times, want 1", asked)
	}
}

func TestASeedThatIsNotAUsableIdIsRefused(t *testing.T) {
	i := newIdentity(newClock(), false)
	for _, id := range []string{"not-a-uuid", "00000000-0000-0000-0000-000000000000"} {
		if i.take(InstallSeed{InstallId: id}) {
			t.Errorf("took %q", id)
		}
	}
}

func TestInstallAgeBuckets(t *testing.T) {
	first := time.Unix(1_700_000_000, 0)
	for days, want := range map[float64]string{
		0: "0", 0.9: "0", 1: "1-7", 7.9: "1-7", 8: "8-30", 30.9: "8-30", 31: "31-90", 90.9: "31-90", 91: "90+",
	} {
		if got := InstallAgeBucket(first, first.Add(time.Duration(days*24*float64(time.Hour)))); got != want {
			t.Errorf("%v days = %q, want %q", days, got, want)
		}
	}
}

func TestACorruptIdentityFileStartsOver(t *testing.T) {
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, identityFile), []byte(`{"vapolia.an`), 0o600); err != nil {
		t.Fatal(err)
	}
	client := start(t, options(dir, &collector{}), "fr-FR")
	if client.IsOptedOut() || client.InstallId() == "" {
		t.Error("a corrupt file is not replaced")
	}
}

func TestDefaultDir(t *testing.T) {
	root := t.TempDir()
	for _, name := range []string{"LOCALAPPDATA", "HOME", "XDG_DATA_HOME"} {
		t.Setenv(name, root)
	}
	dir, err := defaultDir("com.example.myapp")
	if err != nil {
		t.Fatal(err)
	}
	if rel, err := filepath.Rel(root, dir); err != nil || filepath.Base(rel) != "com.example.myapp" || rel[0] == '.' {
		t.Errorf("dir = %q, want a folder of %q", dir, root)
	}

	for _, id := range []string{"", ".", "..", "a/b", `a\b`, " a", "a.", "a:b", "a\x00"} {
		if dir, err := defaultDir(id); err == nil {
			t.Errorf("AppId %q accepted as %q", id, dir)
		}
	}
	if _, err := New(Options{IngestionUrl: "https://analytics.example.com/testsource"}); err == nil {
		t.Error("New accepts a missing AppId")
	}
}
