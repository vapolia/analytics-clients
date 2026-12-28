package desktop

import (
	"net/http"
	"os"
	"reflect"
	"slices"
	"testing"
	"time"

	"github.com/vapolia/analytics-clients/clients/go/internal/sender"
)

func items(names ...string) []sender.Item {
	var items []sender.Item
	for i, name := range names {
		items = append(items, sender.Item{
			Key: sender.Key{InstallID: testID, Country: "FR", Context: `{"plan":"premium"}`},
			Event: sender.Event{
				Name:  name,
				Ts:    time.Now().UTC().Add(time.Duration(i) * time.Second).Round(0),
				Tz:    ptr(-570),
				Props: map[string]any{"result": "win", "moves": 34.0, "ok": true},
			},
		})
	}
	return items
}

func newSpool(t *testing.T, path string, capacity int) *fileSpool {
	s := &fileSpool{path: path, capacity: capacity}
	t.Cleanup(s.Close)
	return s
}

// saved writes events as a process that then ends.
func saved(t *testing.T, path string, capacity int, events []sender.Item) {
	t.Helper()
	s := &fileSpool{path: path, capacity: capacity}
	if err := s.Save(events); err != nil {
		t.Fatal(err)
	}
	s.Close()
}

func TestSpoolRoundTripsEventsContextAndOffsetIncluded(t *testing.T) {
	path := spoolIn(t.TempDir())
	want := items("app_open", "game_end")
	saved(t, path, 10, want)

	s := newSpool(t, path, 10)
	if got := s.Load(); !reflect.DeepEqual(got, want) {
		t.Errorf("loaded %+v, want %+v", got, want)
	}
	if exists(path) || len(s.Load()) != 0 {
		t.Error("reading does not consume the file")
	}
}

func TestSavingNothingClearsTheFile(t *testing.T) {
	path := spoolIn(t.TempDir())
	s := newSpool(t, path, 10)
	if err := s.Save(items("app_open")); err != nil {
		t.Fatal(err)
	}
	if err := s.Save(nil); err != nil || exists(path) {
		t.Errorf("err = %v, file left = %v", err, exists(path))
	}
}

func TestATruncatedFileYieldsNothingAndIsRemoved(t *testing.T) {
	path := spoolIn(t.TempDir())
	saved(t, path, 10, items("app_open", "game_end"))
	content, _ := os.ReadFile(path)
	if err := os.WriteFile(path, content[:len(content)/2], 0o600); err != nil {
		t.Fatal(err)
	}

	if got := newSpool(t, path, 10).Load(); len(got) != 0 || exists(path) {
		t.Errorf("loaded %v, file left = %v", got, exists(path))
	}
}

func TestCapacityKeepsTheOldestEvents(t *testing.T) {
	path := spoolIn(t.TempDir())
	saved(t, path, 2, items("first", "second", "third"))
	if got := spooled(path); !slices.Equal(got, []string{"first", "second"}) {
		t.Errorf("kept %v", got)
	}
}

func TestEventsReachTheDiskWithoutAFlush(t *testing.T) {
	dir := t.TempDir()
	client := start(t, options(dir, &collector{}), "fr-FR")
	client.Track("app_open", nil)
	waitFor(t, "the event to be spooled", func() bool { return len(spooled(spoolIn(dir))) == 1 })
}

func TestABatchLeavesTheDiskBeforeTheDevice(t *testing.T) {
	dir := t.TempDir()
	col := &collector{entered: make(chan struct{}, 10), gate: make(chan struct{})}
	client := start(t, options(dir, col), "fr-FR")

	client.Track("app_open", nil)
	waitFor(t, "the event to be spooled", func() bool { return exists(spoolIn(dir)) })
	client.OnBackground()
	<-col.entered
	if exists(spoolIn(dir)) {
		t.Error("a crash during the request would send the batch twice")
	}
	close(col.gate)
}

func TestWhatCouldNotBeSentIsSentOnTheNextStart(t *testing.T) {
	dir := t.TempDir()
	offline := &collector{err: errOffline}
	opts := options(dir, offline)
	opts.Context = func() map[string]any { return map[string]any{"plan": "premium"} }
	client := start(t, opts, "fr-FR")
	client.Track("app_open", nil)
	client.Track("game_end", map[string]any{"moves": 34})
	flush(t, client)
	if stats := client.Stats(); stats.Dropped != 0 || stats.Sent != 0 {
		t.Errorf("stats = %+v, want the events kept", stats)
	}
	closeNow(t, client)

	col := &collector{}
	next := start(t, options(dir, col), "fr-FR")
	flush(t, next)
	batches := col.batches()
	if len(batches) != 1 || !slices.Equal(col.events(), []string{"app_open", "game_end"}) {
		t.Fatalf("batches = %+v", batches)
	}
	want := offline.batches()[0]
	if !reflect.DeepEqual(batches[0], want) {
		t.Errorf("sent %+v, want %+v", batches[0], want)
	}
	closeNow(t, next)

	again := &collector{}
	flush(t, start(t, options(dir, again), "fr-FR"))
	if got := again.events(); len(got) != 0 {
		t.Errorf("sent again: %v", got)
	}
}

func TestKeptEventsLeaveOnceTheNetworkIsBack(t *testing.T) {
	col := &collector{status: http.StatusServiceUnavailable}
	opts := options(t.TempDir(), col)
	opts.Advanced.BatchSize = 2
	opts.Advanced.MaxEventsPerWindow = -1
	client := start(t, opts, "fr-FR")
	for _, name := range []string{"a", "b", "c", "d", "e"} {
		client.Track(name, nil)
	}
	flush(t, client)
	failed := len(col.batches())

	col.answer(0, nil)
	client.OnForeground()
	waitFor(t, "the events to be sent", func() bool { return client.Stats().Sent == 5 })
	if got := col.events()[len(col.events())-5:]; !slices.Equal(got, []string{"a", "b", "c", "d", "e"}) {
		t.Errorf("sent %v", got)
	}
	if got := len(col.batches()) - failed; got != 3 {
		t.Errorf("%d requests, want 3 batches of at most 2", got)
	}
}

func TestARefusedBatchIsDropped(t *testing.T) {
	dir := t.TempDir()
	col := &collector{status: http.StatusUnauthorized}
	client := start(t, options(dir, col), "fr-FR")
	client.Track("app_open", nil)
	flush(t, client)
	if client.Stats().Dropped != 1 || exists(spoolIn(dir)) {
		t.Errorf("stats = %+v, spool left = %v", client.Stats(), exists(spoolIn(dir)))
	}
}

func TestStaleEventsAreDropped(t *testing.T) {
	clk := newClock()
	col := &collector{err: errOffline}
	opts := options(t.TempDir(), col)
	opts.Advanced.Now = clk.Now
	client := start(t, opts, "fr-FR")
	client.Track("app_open", nil)
	flush(t, client)

	clk.advance(sender.MaxEventAge)
	flush(t, client)
	if stats := client.Stats(); stats.Dropped != 1 || stats.Requests != 1 {
		t.Errorf("stats = %+v", stats)
	}
}

func TestTheQueueCapacityCountsKeptEvents(t *testing.T) {
	opts := options(t.TempDir(), &collector{err: errOffline})
	opts.Advanced.QueueCapacity = 2
	client := start(t, opts, "fr-FR")
	for range 3 {
		client.Track("app_open", nil)
		flush(t, client)
	}
	if stats := client.Stats(); stats.Accepted != 2 || stats.Dropped != 1 {
		t.Errorf("stats = %+v", stats)
	}
}

func TestANegativeCapacityDisablesTheSpool(t *testing.T) {
	dir := t.TempDir()
	opts := options(dir, &collector{err: errOffline})
	opts.Advanced.SpoolCapacity = -1
	client := start(t, opts, "fr-FR")
	client.Track("app_open", nil)
	flush(t, client)
	if exists(spoolIn(dir)) {
		t.Error("spooled")
	}
}
