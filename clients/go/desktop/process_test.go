package desktop

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"slices"
	"strings"
	"testing"
)

const childEnv = "VAPOLIA_ANALYTICS_TEST_CHILD"

// TestMain also runs the child processes: the test binary started again with childEnv set.
func TestMain(m *testing.M) {
	if dir := os.Getenv(childEnv); dir != "" {
		child(dir)
		return
	}
	os.Exit(m.Run())
}

// child tracks offline, prints its id once its events are kept, then waits to be killed.
func child(dir string) {
	client, err := newClient(options(dir, &collector{err: errOffline}), func() string { return "fr-FR" })
	if err != nil {
		panic(err)
	}
	for i := range 3 {
		client.Track(fmt.Sprintf("p%d_%d", os.Getpid(), i), nil)
	}
	if err := client.Flush(context.Background()); err != nil {
		panic(err)
	}
	fmt.Println(client.InstallId())
	_, _ = io.Copy(io.Discard, os.Stdin)
}

func TestTwoProcessesShareTheIdAndSendEachEventOnce(t *testing.T) {
	dir := t.TempDir()
	const count = 4

	type process struct {
		cmd *exec.Cmd
		out *bufio.Reader
	}
	var processes []process
	for range count {
		cmd := exec.Command(os.Args[0])
		cmd.Env = append(os.Environ(), childEnv+"="+dir)
		cmd.Stderr = os.Stderr
		if _, err := cmd.StdinPipe(); err != nil {
			t.Fatal(err)
		}
		out, err := cmd.StdoutPipe()
		if err != nil {
			t.Fatal(err)
		}
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = cmd.Process.Kill() })
		processes = append(processes, process{cmd, bufio.NewReader(out)})
	}

	ids := map[string]bool{}
	var want []string
	for _, p := range processes {
		line, err := p.out.ReadString('\n')
		if err != nil {
			t.Fatalf("child: %v", err)
		}
		ids[strings.TrimSpace(line)] = true
		for i := range 3 {
			want = append(want, fmt.Sprintf("p%d_%d", p.cmd.Process.Pid, i))
		}
	}
	if len(ids) != 1 || ids[""] {
		t.Errorf("install ids = %v, want one", ids)
	}

	// While they run, another process leaves their files alone.
	during := &collector{}
	client := start(t, options(dir, during), "fr-FR")
	flush(t, client)
	closeNow(t, client)
	if got := during.events(); len(got) != 0 {
		t.Errorf("sent the events of running processes: %v", got)
	}

	// Killed, not closed: this is the crash.
	for _, p := range processes {
		_ = p.cmd.Process.Kill()
		_ = p.cmd.Wait()
	}

	// Two starts at once share what is left without sending an event twice.
	after := &collector{}
	one, two := start(t, options(dir, after), "fr-FR"), start(t, options(dir, after), "fr-FR")
	flush(t, one)
	flush(t, two)
	got := after.events()
	slices.Sort(got)
	slices.Sort(want)
	if !slices.Equal(got, want) {
		t.Errorf("sent %v\nwant %v", got, want)
	}
}

func TestMoreProcessesThanSpoolFilesKeepTheirEventsInMemory(t *testing.T) {
	path := spoolIn(t.TempDir())
	for i := range spoolSlots {
		if err := newSpool(t, path, 10).Save(items("app_open")); err != nil {
			t.Fatalf("process %d: %v", i, err)
		}
	}
	if err := newSpool(t, path, 10).Save(items("app_open")); err == nil {
		t.Error("a ninth process shares a file")
	}
}
