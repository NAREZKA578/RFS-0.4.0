package main

import (
	"bytes"
	"encoding/json"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	supervisor "rfs-orchestrator"
)

// newCmdRig builds an isolated profile directory with a store and supervisor.
func newCmdRig(t *testing.T) (*supervisor.Supervisor, *supervisor.Store, string) {
	t.Helper()
	dir := t.TempDir()
	store, err := supervisor.NewStore(dir)
	if err != nil {
		t.Fatalf("NewStore: %v", err)
	}
	sup, err := supervisor.New("", dir, false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { _ = sup.Close() })
	return sup, store, dir
}

func writeControlToken(t *testing.T, dir string) string {
	t.Helper()
	path := filepath.Join(dir, "control_token.json")
	if err := os.WriteFile(path, []byte(`{"token":"tok"}`), 0o600); err != nil {
		t.Fatalf("writing token file: %v", err)
	}
	return path
}

// closedPort returns a 127.0.0.1 port that refuses connections.
func closedPort(t *testing.T) uint16 {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	port := ln.Addr().(*net.TCPAddr).Port
	ln.Close()
	return uint16(port)
}

// writeLivePID records this test process as the profile's server, the way a
// detached start would (no StartedAt: the alive-only legacy check applies).
func writeLivePID(t *testing.T, sup *supervisor.Supervisor, name string) {
	t.Helper()
	data, err := json.Marshal(supervisor.PIDInfo{PID: os.Getpid()})
	if err != nil {
		t.Fatalf("marshal PID info: %v", err)
	}
	if err := os.WriteFile(sup.PIDFile(name), data, 0o600); err != nil {
		t.Fatalf("writing PID file: %v", err)
	}
}

func TestParseControlPortStrict(t *testing.T) {
	good := map[string]uint16{"7778": 7778, "1": 1, "65535": 65535}
	for value, want := range good {
		got, err := parseControlPort(value)
		if err != nil {
			t.Errorf("parseControlPort(%q): %v", value, err)
		} else if got != want {
			t.Errorf("parseControlPort(%q) = %d, want %d", value, got, want)
		}
	}
	for _, value := range []string{"7778мусор", "7778 ", " 7778", "0", "65536", "-1", "", "0x10", "77.8"} {
		if _, err := parseControlPort(value); err == nil {
			t.Errorf("parseControlPort(%q) accepted an invalid port", value)
		}
	}
}

func TestParseMaxRestartsStrict(t *testing.T) {
	for value, want := range map[string]int{"0": 0, "5": 5} {
		got, err := parseMaxRestarts(value)
		if err != nil {
			t.Errorf("parseMaxRestarts(%q): %v", value, err)
		} else if got != want {
			t.Errorf("parseMaxRestarts(%q) = %d, want %d", value, got, want)
		}
	}
	for _, value := range []string{"5x", "-1", "", "1.5", " "} {
		if _, err := parseMaxRestarts(value); err == nil {
			t.Errorf("parseMaxRestarts(%q) accepted an invalid value", value)
		}
	}
}

func TestStopAllSkipsStoppedProfiles(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	if err := store.Save(supervisor.DefaultProfile("idle", "unused")); err != nil {
		t.Fatalf("Save: %v", err)
	}
	if err := stopAllProfiles(sup, store); err != nil {
		t.Errorf("stop-all with only stopped profiles: %v", err)
	}
}

func TestStopAllPropagatesErrors(t *testing.T) {
	sup, store, dir := newCmdRig(t)
	p := supervisor.DefaultProfile("busy", "unused")
	p.ControlPort = closedPort(t)
	p.TokenFile = writeControlToken(t, dir)
	if err := store.Save(p); err != nil {
		t.Fatalf("Save: %v", err)
	}
	writeLivePID(t, sup, "busy")

	err := stopAllProfiles(sup, store)
	if err == nil {
		t.Fatal("stop-all should report a failed stop")
	}
	if !strings.Contains(err.Error(), "busy") {
		t.Errorf("error should name the profile, got: %v", err)
	}
}

// TestCmdHelperProcess is the sleeping child that kill-all is allowed to kill.
func TestCmdHelperProcess(t *testing.T) {
	if os.Getenv("GO_WANT_CMD_HELPER") != "1" {
		return
	}
	time.Sleep(60 * time.Second)
}

func TestKillAllKillsRunningDetached(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	if err := store.Save(supervisor.DefaultProfile("victim", "unused")); err != nil {
		t.Fatalf("Save: %v", err)
	}
	cmd := exec.Command(os.Args[0], "-test.run=TestCmdHelperProcess$")
	cmd.Env = append(os.Environ(), "GO_WANT_CMD_HELPER=1")
	if err := cmd.Start(); err != nil {
		t.Fatalf("starting helper: %v", err)
	}
	defer func() { _ = cmd.Process.Kill() }()

	data, err := json.Marshal(supervisor.PIDInfo{PID: cmd.Process.Pid, StartedAt: time.Now()})
	if err != nil {
		t.Fatalf("marshal PID info: %v", err)
	}
	if err := os.WriteFile(sup.PIDFile("victim"), data, 0o600); err != nil {
		t.Fatalf("writing PID file: %v", err)
	}

	if err := killAllProfiles(sup, store); err != nil {
		t.Fatalf("kill-all: %v", err)
	}
	waitCh := make(chan error, 1)
	go func() { waitCh <- cmd.Wait() }()
	select {
	case <-waitCh:
	case <-time.After(5 * time.Second):
		t.Fatal("helper process survived kill-all")
	}
	if _, err := sup.ReadPID("victim"); err == nil {
		t.Error("PID record should be gone after kill-all")
	}
}

func TestRestartAllSkipsStoppedProfiles(t *testing.T) {
	sup, store, dir := newCmdRig(t)
	p := supervisor.DefaultProfile("idle", filepath.Join(dir, "missing-server.exe"))
	if err := store.Save(p); err != nil {
		t.Fatalf("Save: %v", err)
	}
	// A start attempt would fail (the binary does not exist); skipping the
	// stopped profile is what makes this succeed.
	if err := restartAllProfiles(sup, store, options{}); err != nil {
		t.Errorf("restart-all should leave stopped profiles alone: %v", err)
	}
	if _, err := sup.ReadPID("idle"); err == nil {
		t.Error("restart-all must not start a stopped profile")
	}
}

func TestRestartAllPropagatesStopErrors(t *testing.T) {
	sup, store, dir := newCmdRig(t)
	p := supervisor.DefaultProfile("busy", "unused")
	p.ControlPort = closedPort(t)
	p.TokenFile = writeControlToken(t, dir)
	if err := store.Save(p); err != nil {
		t.Fatalf("Save: %v", err)
	}
	writeLivePID(t, sup, "busy")

	err := restartAllProfiles(sup, store, options{})
	if err == nil {
		t.Fatal("restart-all should report a failed stop")
	}
	if !strings.Contains(err.Error(), "stopping busy") {
		t.Errorf("error should name the stop that failed, got: %v", err)
	}
}

func TestSayAllPropagatesErrors(t *testing.T) {
	sup, store, dir := newCmdRig(t)
	p := supervisor.DefaultProfile("busy", "unused")
	p.ControlPort = closedPort(t)
	p.TokenFile = writeControlToken(t, dir)
	if err := store.Save(p); err != nil {
		t.Fatalf("Save: %v", err)
	}
	writeLivePID(t, sup, "busy")

	err := sayAllProfiles(sup, store, "hello")
	if err == nil {
		t.Fatal("say-all should report the failed announcement")
	}
	if !strings.Contains(err.Error(), "busy") {
		t.Errorf("error should name the profile, got: %v", err)
	}
}

func TestSayAllWithNoRunningProfiles(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	if err := store.Save(supervisor.DefaultProfile("idle", "unused")); err != nil {
		t.Fatalf("Save: %v", err)
	}
	if err := sayAllProfiles(sup, store, "hello"); err != nil {
		t.Errorf("say-all with nothing running should not fail: %v", err)
	}
}

// TestCollectDashboardShowsDetachedServer: a server started detached by a
// previous CLI run is not in s.instances, but it is running. The dashboard
// row must come from the PID record (the same source as the CLI), not show
// the profile as stopped.
func TestCollectDashboardShowsDetachedServer(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	p := supervisor.DefaultProfile("detached", "unused")
	p.ControlPort = closedPort(t)
	if err := store.Save(p); err != nil {
		t.Fatalf("Save: %v", err)
	}
	writeLivePID(t, sup, "detached")

	rows, statuses, err := collectDashboard(sup, store)
	if err != nil {
		t.Fatalf("collectDashboard: %v", err)
	}
	if len(rows) != 1 {
		t.Fatalf("rows = %d, want 1", len(rows))
	}
	if rows[0].State == "stopped" {
		t.Error("a detached server must not be shown as stopped")
	}
	if rows[0].PID != os.Getpid() {
		t.Errorf("row PID = %d, want the detached record %d", rows[0].PID, os.Getpid())
	}
	if statuses["detached"] == nil {
		t.Error("the detached profile should have a status snapshot for the details pane")
	}
}

// TestStartProfileRefusesDetachedServer: F3 must not spawn a second server over
// one that is already running detached - the start lock + PID record check in
// Supervisor.Start is the authoritative gate.
func TestStartProfileRefusesDetachedServer(t *testing.T) {
	sup, store, _ := newCmdRig(t)
	p := supervisor.DefaultProfile("busy", os.Args[0])
	if err := store.Save(p); err != nil {
		t.Fatalf("Save: %v", err)
	}
	writeLivePID(t, sup, "busy")

	err := startProfile(sup, store, "busy", options{})
	if err == nil {
		t.Fatal("start must refuse while a detached server owns the profile")
	}
	if !strings.Contains(err.Error(), "already running") {
		t.Errorf("error should say the profile is already running, got: %v", err)
	}
}

// TestDetachedStartWarnsAboutRestartFlags: a detached process is not watched,
// so auto-restart settings cannot take effect there - the CLI must say so
// instead of silently accepting flags it cannot honour.
func TestDetachedStartWarnsAboutRestartFlags(t *testing.T) {
	var on, off bytes.Buffer
	warnDetachedRestartFlags(&on, &supervisor.Profile{Name: "ghost", AutoRestart: true})
	warnDetachedRestartFlags(&off, &supervisor.Profile{Name: "quiet"})

	if !strings.Contains(on.String(), "not supervised") ||
		!strings.Contains(on.String(), "--auto-restart") {
		t.Errorf("the warning should name the unsupported flags, got: %q", on.String())
	}
	if off.String() != "" {
		t.Errorf("no warning expected without auto-restart, got: %q", off.String())
	}
}
