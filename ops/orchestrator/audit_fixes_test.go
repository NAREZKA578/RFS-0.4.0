// Regression tests for the audit fix batch.
//
// `go test -race` needs cgo and there is no C compiler on the build machines,
// so data-race findings are pinned down through deterministic overlap and
// white-box state checks (see also fixes_test.go).
package supervisor

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"strings"
	"sync"
	"testing"
	"time"
)

// TestStartAfterCloseRefused pins the done-channel contract: a taken
// auto-restart can reach Start after Close, and Start must refuse instead of
// registering a server that nobody supervises any more.
func TestStartAfterCloseRefused(t *testing.T) {
	sup, err := New("", t.TempDir(), false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	if err := sup.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}

	p := helperProfile(t, "late", "hang")
	err = sup.Start("late", &p)
	if err == nil {
		t.Fatal("Start after Close should be refused")
	}
	if !strings.Contains(err.Error(), "closed") {
		t.Errorf("error should mention the closed supervisor, got: %v", err)
	}
	sup.mu.RLock()
	_, registered := sup.instances["late"]
	sup.mu.RUnlock()
	if registered {
		t.Error("no instance may be registered after Close")
	}
}

// TestExecAllReportsDetachedErrors: a running detached profile whose command
// fails must appear in the result map with its error. A stopped profile is not
// a failure and stays out of the map.
func TestExecAllReportsDetachedErrors(t *testing.T) {
	dir := t.TempDir()
	sup, err := New("", dir, false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { sup.Close() })
	store, err := NewStore(dir)
	if err != nil {
		t.Fatalf("NewStore: %v", err)
	}
	tokenPath := writeTokenFile(t, dir, "tok-execall")

	running := DefaultProfile("detached", "unused")
	running.ControlPort = closedControlPort(t)
	running.TokenFile = tokenPath
	if err := store.Save(running); err != nil {
		t.Fatalf("Save running: %v", err)
	}
	if err := sup.writePID("detached", PIDInfo{PID: os.Getpid(), StartedAt: time.Time{}}); err != nil {
		t.Fatalf("writePID: %v", err)
	}
	if err := store.Save(DefaultProfile("stopped", "unused")); err != nil {
		t.Fatalf("Save stopped: %v", err)
	}

	results := sup.ExecAll("say", []string{"hello"})
	if err, ok := results["detached"]; !ok || err == nil {
		t.Errorf("running detached profile: got (%v, ok=%v), want a non-nil error", err, ok)
	}
	if _, ok := results["stopped"]; ok {
		t.Error("stopped profile must not be reported as a failure")
	}
}

// TestStartDetachedConcurrentSingleServer: two parallel starts of one profile
// must produce exactly one server. Without the start lock both passed the PID
// check and spawned a process.
func TestStartDetachedConcurrentSingleServer(t *testing.T) {
	dir := t.TempDir()
	sup, err := New("", dir, false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	p := helperProfile(t, "race", "hang")

	type result struct {
		info PIDInfo
		err  error
	}
	results := make(chan result, 2)
	var wg sync.WaitGroup
	for i := 0; i < 2; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			info, err := sup.StartDetached("race", &p, "")
			results <- result{info: info, err: err}
		}()
	}
	wg.Wait()
	close(results)

	started := 0
	pid := 0
	for r := range results {
		if r.err == nil {
			started++
			pid = r.info.PID
		}
	}
	if started != 1 {
		t.Fatalf("%d concurrent starts succeeded, want exactly 1", started)
	}
	if pid <= 0 {
		t.Fatalf("winning start returned pid %d", pid)
	}
	rec, err := sup.ReadPID("race")
	if err != nil {
		t.Fatalf("ReadPID: %v", err)
	}
	if rec.PID != pid {
		t.Errorf("PID record = %d, want the single started pid %d", rec.PID, pid)
	}
	if err := sup.KillDetached("race"); err != nil {
		t.Fatalf("cleanup KillDetached: %v", err)
	}
	waitFor(t, 5*time.Second, "detached child to die", func() bool {
		_, err := sup.ReadPID("race")
		return err != nil
	})
}

// TestStartDetachedTwiceKeepsOneServer is the sequential form: the second
// start reports "already running" and the recorded PID does not change.
func TestStartDetachedTwiceKeepsOneServer(t *testing.T) {
	dir := t.TempDir()
	sup, err := New("", dir, false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	p := helperProfile(t, "single", "hang")
	first, err := sup.StartDetached("single", &p, "")
	if err != nil {
		t.Fatalf("first StartDetached: %v", err)
	}
	defer func() { _ = sup.KillDetached("single") }()

	if _, err := sup.StartDetached("single", &p, ""); err == nil {
		t.Fatal("second StartDetached should be refused")
	}
	rec, err := sup.ReadPID("single")
	if err != nil {
		t.Fatalf("ReadPID after refused start: %v", err)
	}
	if rec.PID != first.PID {
		t.Errorf("PID changed from %d to %d after a refused start", first.PID, rec.PID)
	}
}

// TestStopTwiceIsSafe: the second stop reports "not running" and returns; it
// must not hang on an instance that already exited.
func TestStopTwiceIsSafe(t *testing.T) {
	sup, err := New("", t.TempDir(), false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { sup.Close() })
	p := helperProfile(t, "twice", "hang")
	if err := sup.Start("twice", &p); err != nil {
		t.Fatalf("Start: %v", err)
	}
	shrinkStopTimeout(t, sup, "twice", 500*time.Millisecond)
	if err := sup.Stop("twice"); err != nil {
		t.Fatalf("first Stop: %v", err)
	}
	waitFor(t, 5*time.Second, "exit path to remove the instance", func() bool {
		sup.mu.RLock()
		defer sup.mu.RUnlock()
		return len(sup.instances) == 0
	})
	if err := sup.Stop("twice"); err == nil {
		t.Error("second Stop should report that the profile is not running")
	}
}

// TestHelloEncodesTokenAsJSON: a token containing a quote, a backslash and a
// newline used to break the hello line built with fmt.Sprintf. The mock parses
// the hello as JSON, so only a correctly encoded token is accepted.
func TestHelloEncodesTokenAsJSON(t *testing.T) {
	token := "quo\"te\\back\nline"
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer ln.Close()
	go func() {
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			go func(conn net.Conn) {
				defer conn.Close()
				br := bufio.NewReader(conn)
				line, err := br.ReadString('\n')
				if err != nil {
					return
				}
				var req struct {
					Hello struct {
						Token string `json:"token"`
						Proto uint32 `json:"proto"`
					} `json:"hello"`
				}
				if err := json.Unmarshal([]byte(line), &req); err != nil || req.Hello.Token != token {
					conn.Write([]byte(`{"hello":"refused"}` + "\n"))
					return
				}
				conn.Write([]byte(`{"hello":"ok"}` + "\n"))
				for {
					if _, err := br.ReadString('\n'); err != nil {
						return
					}
					conn.Write([]byte(`{"id":1,"ok":true,"data":{"state":"running"}}` + "\n"))
				}
			}(conn)
		}
	}()

	addr := ln.Addr().String()
	c, err := Dial(addr, token, 1)
	if err != nil {
		t.Fatalf("Dial with a token that needs JSON escaping: %v", err)
	}
	defer c.Close()
	if _, err := c.Status(1); err != nil {
		t.Fatalf("Status: %v", err)
	}
	if !HealthCheck(addr, token, 1, 2*time.Second) {
		t.Error("HealthCheck should also encode the token as JSON")
	}
}

// TestTailLogFollowStopsWhenProcessGone: follow mode used to loop on EOF
// forever. With no live process (no instance, no PID record) it must deliver
// the file and return.
func TestTailLogFollowStopsWhenProcessGone(t *testing.T) {
	dir := t.TempDir()
	sup, err := New("", dir, false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { sup.Close() })
	if err := os.WriteFile(sup.LogFile("gone"), []byte("last words\n"), 0o600); err != nil {
		t.Fatalf("write log: %v", err)
	}

	done := make(chan error, 1)
	var buf bytes.Buffer
	go func() { done <- sup.TailLog("gone", &buf, true) }()
	select {
	case err := <-done:
		if err != nil {
			t.Fatalf("TailLog: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("follow mode did not stop after the process was gone")
	}
	if !strings.Contains(buf.String(), "last words") {
		t.Errorf("tail output = %q, want the log content", buf.String())
	}
}

// TestDeliverDropsStalledWatcher: a Watch consumer that stopped draining used
// to block the pump forever on a full channel. deliver now drops it.
func TestDeliverDropsStalledWatcher(t *testing.T) {
	inst := &Instance{}
	w := &instanceWatcher{ch: make(chan string, 1), done: make(chan struct{})}
	w.ch <- "buffered" // full: no reader will take the next line
	inst.watchers = []*instanceWatcher{w}

	done := make(chan struct{})
	go func() {
		inst.deliver(io.Discard, "next\n")
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("deliver blocked on a stalled watcher")
	}
	select {
	case <-w.done:
	default:
		t.Error("stalled watcher should have been stopped")
	}
}

// TestWatchReportsDroppedConsumer: when deliver stops a stalled watcher, the
// Watch loop must return an error instead of waiting on a channel nobody
// feeds any more.
func TestWatchReportsDroppedConsumer(t *testing.T) {
	inst := &Instance{}
	errCh := make(chan error, 1)
	go func() { errCh <- inst.Watch(io.Discard) }()

	waitFor(t, 2*time.Second, "watcher registration", func() bool {
		inst.mu.RLock()
		defer inst.mu.RUnlock()
		return len(inst.watchers) == 1
	})
	inst.mu.RLock()
	w := inst.watchers[0]
	inst.mu.RUnlock()
	w.stop()

	select {
	case err := <-errCh:
		if !errors.Is(err, errWatcherStalled) {
			t.Errorf("Watch error = %v, want errWatcherStalled", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Watch did not return after its consumer was dropped")
	}
}

// TestStatusHealthUnknownIsNotOK: never having run a health check is not the
// same as being healthy.
func TestStatusHealthUnknownIsNotOK(t *testing.T) {
	sup, err := New("", t.TempDir(), false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { sup.Close() })
	registerMockInstance(sup, "never-checked", Profile{Name: "never-checked"}, StateRunning)

	info, err := sup.Status("never-checked")
	if err != nil {
		t.Fatalf("Status: %v", err)
	}
	if info.HealthOK {
		t.Error("HealthOK = true before the first health check")
	}
}

// TestRefreshAsyncDoesNotBlock: F5 runs the refresh callback off the event
// loop; the callback here blocks until the test releases it.
func TestRefreshAsyncDoesNotBlock(t *testing.T) {
	ui := NewUI()
	started := make(chan struct{})
	release := make(chan struct{})
	ui.onRefresh = func() {
		close(started)
		<-release
	}

	begin := time.Now()
	ui.refreshAsync()
	if elapsed := time.Since(begin); elapsed > time.Second {
		t.Fatalf("refreshAsync blocked the caller for %s", elapsed)
	}
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("refresh callback did not run")
	}
	close(release)
}

// overlapProbe records whether two Write calls were ever inside it at once.
type overlapProbe struct {
	mu       sync.Mutex
	active   int
	overlaps int
	writes   int
}

func (p *overlapProbe) Write(b []byte) (int, error) {
	p.mu.Lock()
	p.active++
	if p.active > 1 {
		p.overlaps++
	}
	p.mu.Unlock()

	time.Sleep(time.Millisecond)

	p.mu.Lock()
	p.active--
	p.writes++
	p.mu.Unlock()
	return len(b), nil
}

// TestLockedWriterSerializes: SetOutput takes any io.Writer, so the supervisor
// must serialize the two pumps, the monitor and restart messages itself.
func TestLockedWriterSerializes(t *testing.T) {
	probe := &overlapProbe{}
	w := &lockedWriter{mu: &sync.Mutex{}, w: probe}
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 25; j++ {
				if _, err := w.Write([]byte("x")); err != nil {
					t.Errorf("Write: %v", err)
					return
				}
			}
		}()
	}
	wg.Wait()
	if probe.overlaps != 0 {
		t.Errorf("%d concurrent writes reached the underlying writer", probe.overlaps)
	}
	if probe.writes != 200 {
		t.Errorf("underlying writer saw %d writes, want 200", probe.writes)
	}
}

// TestWatchRefusesExitedInstance: after the monitor cleared the watcher list,
// a late Watch used to wait forever on a channel nobody closes.
func TestWatchRefusesExitedInstance(t *testing.T) {
	waitDone := make(chan struct{})
	close(waitDone)
	inst := &Instance{waitDone: waitDone, exit: make(chan struct{})}

	done := make(chan error, 1)
	go func() { done <- inst.Watch(io.Discard) }()
	select {
	case err := <-done:
		if err == nil {
			t.Error("Watch on an exited instance should return an error")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Watch hung on an instance that already exited")
	}
}

// TestStatusHealthExpiresWithConfiguredInterval: the freshness window follows
// HealthCheckInterval instead of a hard-coded 30 seconds.
func TestStatusHealthExpiresWithConfiguredInterval(t *testing.T) {
	sup, err := New("", t.TempDir(), false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { sup.Close() })
	inst := registerMockInstance(sup, "quick", Profile{
		Name:                "quick",
		HealthCheckInterval: 100 * time.Millisecond,
	}, StateRunning)

	inst.mu.Lock()
	inst.healthLastOK = time.Now().Add(-500 * time.Millisecond)
	inst.mu.Unlock()
	info, err := sup.Status("quick")
	if err != nil {
		t.Fatalf("Status: %v", err)
	}
	if info.HealthOK {
		t.Error("HealthOK should be false 500ms after the last check with a 100ms interval")
	}

	inst.mu.Lock()
	inst.healthLastOK = time.Now()
	inst.mu.Unlock()
	info, err = sup.Status("quick")
	if err != nil {
		t.Fatalf("Status: %v", err)
	}
	if !info.HealthOK {
		t.Error("HealthOK should be true right after a successful check")
	}
}

// TestStartReportsImmediateFailure: a server that dies at once with an error
// must not be reported as started successfully.
func TestStartReportsImmediateFailure(t *testing.T) {
	old := startLivenessGrace
	startLivenessGrace = 2 * time.Second
	t.Cleanup(func() { startLivenessGrace = old })

	sup, err := New("", t.TempDir(), false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { sup.Close() })

	p := helperProfile(t, "crash", "exit1")
	err = sup.Start("crash", &p)
	if err == nil {
		t.Fatal("Start should report an immediately failing server")
	}
	if !strings.Contains(err.Error(), "exited immediately") {
		t.Errorf("error should say the server exited immediately, got: %v", err)
	}
}

// TestStartCleansUpWhenPIDWriteFails: if the PID file cannot be written, the
// already spawned process is killed and no instance is left registered.
func TestStartCleansUpWhenPIDWriteFails(t *testing.T) {
	dir := t.TempDir()
	sup, err := New("", dir, false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	// The start lock lives at "<name>.start.lock" and is fine; the PID path
	// "<name>.pid" is occupied by a directory, so writePID's rename fails.
	if err := os.Mkdir(sup.PIDFile("nowhere"), 0o700); err != nil {
		t.Fatalf("occupying the PID path: %v", err)
	}

	p := helperProfile(t, "nowhere", "hang")
	p.WorkDir = t.TempDir() // the server itself can start
	err = sup.Start("nowhere", &p)
	if err == nil {
		t.Fatal("Start should fail when the PID file cannot be written")
	}
	if !strings.Contains(err.Error(), "PID file") {
		t.Errorf("error should mention the PID file, got: %v", err)
	}
	sup.mu.RLock()
	_, registered := sup.instances["nowhere"]
	sup.mu.RUnlock()
	if registered {
		t.Error("a failed PID write must not leave the instance registered")
	}
}
