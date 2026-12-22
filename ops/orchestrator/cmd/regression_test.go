package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	supervisor "rfs-orchestrator"
)

// lockedBuffer collects supervisor output that is written from its own
// goroutines (the monitor and the restart scheduler).
type lockedBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *lockedBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *lockedBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

// TestCmdExitHelper is not a test of the supervisor: it is the child process
// that exits at once so an auto-restart gets scheduled.
func TestCmdExitHelper(t *testing.T) {
	if os.Getenv("GO_WANT_CMD_EXIT_HELPER") != "1" {
		return
	}
	os.Exit(0)
}

// pendingRestartProfile starts a profile whose child exits immediately and
// waits until its auto-restart is sleeping in the delay window.
func pendingRestartProfile(t *testing.T, sup *supervisor.Supervisor, store *supervisor.Store, name string) *lockedBuffer {
	t.Helper()
	out := &lockedBuffer{}
	sup.SetOutput(out)

	p := supervisor.DefaultProfile(name, os.Args[0])
	p.Args = []string{"-test.run=TestCmdExitHelper$"}
	p.Env = map[string]string{"GO_WANT_CMD_EXIT_HELPER": "1"}
	p.ControlPort = 0
	p.TokenFile = ""
	p.AutoRestart = true
	p.MaxRestarts = 5
	p.RestartDelay = 2 * time.Second
	if err := store.Save(p); err != nil {
		t.Fatalf("Save: %v", err)
	}
	if err := sup.Start(name, &p); err != nil {
		t.Fatalf("Start: %v", err)
	}

	deadline := time.Now().Add(10 * time.Second)
	for time.Now().Before(deadline) {
		if strings.Contains(out.String(), "restarting") {
			if _, err := sup.ReadPID(name); err != nil {
				return out
			}
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("auto-restart did not become pending; output:\n%s", out.String())
	return nil
}

// TestStopProfileCancelsPendingRestart: stop used to check IsRunning/ReadPID
// first, so a profile waiting out an auto-restart looked stopped and came back
// after the delay.
func TestStopProfileCancelsPendingRestart(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	out := pendingRestartProfile(t, sup, store, "ghost")

	if err := stopProfile(sup, store, "ghost"); err != nil {
		t.Fatalf("stopProfile during the restart window: %v", err)
	}
	time.Sleep(2500 * time.Millisecond)
	if strings.Contains(out.String(), "attempt 2") {
		t.Errorf("the restart ran despite the stop; output:\n%s", out.String())
	}
	if sup.IsRunning("ghost") {
		t.Error("the profile came back despite the stop")
	}
}

// TestKillProfileCancelsPendingRestart is the kill variant of the same
// window: kill must cancel the scheduled restart, not report "not running".
func TestKillProfileCancelsPendingRestart(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	out := pendingRestartProfile(t, sup, store, "ghost")

	if err := killProfile(sup, "ghost"); err != nil {
		t.Fatalf("killProfile during the restart window: %v", err)
	}
	time.Sleep(2500 * time.Millisecond)
	if strings.Contains(out.String(), "attempt 2") {
		t.Errorf("the restart ran despite the kill; output:\n%s", out.String())
	}
}

// TestDeleteProfileCancelsPendingRestart: deleting the file must not leave a
// scheduled start behind that resurrects the profile.
func TestDeleteProfileCancelsPendingRestart(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	out := pendingRestartProfile(t, sup, store, "ghost")

	if err := deleteProfile(sup, store, "ghost"); err != nil {
		t.Fatalf("deleteProfile during the restart window: %v", err)
	}
	if store.Exists("ghost") {
		t.Error("the profile file should be deleted")
	}
	time.Sleep(2500 * time.Millisecond)
	if strings.Contains(out.String(), "attempt 2") {
		t.Errorf("the restart ran after the delete; output:\n%s", out.String())
	}
}

// TestListWarnsAboutABrokenProfile: an unreadable profile used to vanish from
// `list` without a word.
func TestListWarnsAboutABrokenProfile(t *testing.T) {
	sup, store, dir := newCmdRig(t)
	if err := store.Save(supervisor.DefaultProfile("good", "unused")); err != nil {
		t.Fatalf("Save: %v", err)
	}
	if err := os.WriteFile(filepath.Join(dir, "broken.json"), []byte(`{"name":"other"}`), 0o600); err != nil {
		t.Fatalf("writing broken profile: %v", err)
	}

	var out, warn bytes.Buffer
	if err := listProfiles(sup, store, &out, &warn); err != nil {
		t.Fatalf("listProfiles: %v", err)
	}
	if !strings.Contains(warn.String(), "broken") {
		t.Errorf("warning should name the broken profile, got: %q", warn.String())
	}
	if !strings.Contains(warn.String(), "names profile") {
		t.Errorf("warning should include the load error, got: %q", warn.String())
	}
	if !strings.Contains(out.String(), "good") {
		t.Errorf("the readable profile should still be listed, got: %q", out.String())
	}
}

// TestStatusAllWarnsAboutABrokenProfile: status-all skipped unreadable files
// silently too.
func TestStatusAllWarnsAboutABrokenProfile(t *testing.T) {
	sup, store, dir := newCmdRig(t)
	if err := store.Save(supervisor.DefaultProfile("idle", "unused")); err != nil {
		t.Fatalf("Save: %v", err)
	}
	if err := os.WriteFile(filepath.Join(dir, "broken.json"), []byte(`{"name":"other"}`), 0o600); err != nil {
		t.Fatalf("writing broken profile: %v", err)
	}

	var out, warn bytes.Buffer
	if err := statusAllProfiles(sup, store, &out, &warn); err != nil {
		t.Fatalf("statusAllProfiles: %v", err)
	}
	if !strings.Contains(warn.String(), "broken") {
		t.Errorf("warning should name the broken profile, got: %q", warn.String())
	}
	if !strings.Contains(out.String(), "no running profiles") {
		t.Errorf("a stopped profile should not be listed, got: %q", out.String())
	}
}

// TestLoadProfileForStartKeepsABrokenProfile: any Load error used to mean
// "no profile yet", and the defaults overwrote the existing file.
func TestLoadProfileForStartKeepsABrokenProfile(t *testing.T) {
	_, store, dir := newCmdRig(t)
	path := filepath.Join(dir, "broken.json")
	original := []byte(`{"name":"other"}`)
	if err := os.WriteFile(path, original, 0o600); err != nil {
		t.Fatalf("writing broken profile: %v", err)
	}

	if _, err := loadProfileForStart(store, "broken", options{serverBin: os.Args[0]}); err == nil {
		t.Fatal("a corrupt profile must not be treated as a missing one")
	}
	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("reading back the profile: %v", err)
	}
	if !bytes.Equal(got, original) {
		t.Errorf("the broken profile was overwritten: %q", got)
	}
}

// TestLoadProfileForStartCreatesOnlyMissing: a missing profile is still
// created from the flags; without a binary the old "not found" error stays.
func TestLoadProfileForStartCreatesOnlyMissing(t *testing.T) {
	_, store, _ := newCmdRig(t)

	p, err := loadProfileForStart(store, "fresh", options{serverBin: "server.exe"})
	if err != nil {
		t.Fatalf("loadProfileForStart: %v", err)
	}
	if p.Name != "fresh" || p.BinPath != "server.exe" {
		t.Errorf("created profile = (%q, %q), want (fresh, server.exe)", p.Name, p.BinPath)
	}

	if _, err := loadProfileForStart(store, "other", options{}); err == nil {
		t.Error("a missing profile without --server should still be an error")
	}
}
