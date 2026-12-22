package supervisor

import (
	"bytes"
	"os"
	"strings"
	"testing"
)

// TestProfileStatusIgnoresControlPortWithoutPID: a stopped profile has no PID
// record, so another profile's server answering on the same port (with the
// same token file) must not be adopted as this profile's state.
func TestProfileStatusIgnoresControlPortWithoutPID(t *testing.T) {
	dir := t.TempDir()
	mock := newScriptMock(t, "tok-shared", 0)
	defer mock.close()

	sup, err := New("", dir, false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	t.Cleanup(func() { sup.Close() })

	p := DefaultProfile("stopped", "unused")
	p.ControlPort = mock.port()
	p.TokenFile = writeTokenFile(t, dir, "tok-shared")

	info := sup.ProfileStatus(&p)
	if info.State != "stopped" {
		t.Errorf("state = %q, want stopped without a PID record", info.State)
	}
	if info.HealthOK {
		t.Error("HealthOK = true; a foreign control port is not this profile's health")
	}
	if info.PID != 0 {
		t.Errorf("PID = %d, want 0", info.PID)
	}
	if info.Tick != 0 || info.Players != 0 {
		t.Errorf("foreign status data was adopted: tick=%d players=%d", info.Tick, info.Players)
	}

	// With an owned PID record the same control port is still queried: the
	// fix gates the query on ownership, it does not disable it.
	if err := sup.writePID("stopped", PIDInfo{PID: os.Getpid()}); err != nil {
		t.Fatalf("writePID: %v", err)
	}
	info = sup.ProfileStatus(&p)
	if !info.HealthOK {
		t.Error("HealthOK = false for a running profile whose control port answers")
	}
	if info.State != "running" {
		t.Errorf("state = %q, want the live answer running", info.State)
	}
	if info.Tick != 7 {
		t.Errorf("tick = %d, want the live answer 7", info.Tick)
	}
}

// TestUsageRestartAllDescribesRunningProfiles: the restart-all help text must
// match the command, which leaves stopped profiles stopped.
func TestUsageRestartAllDescribesRunningProfiles(t *testing.T) {
	var buf bytes.Buffer
	PrintUsage(&buf)
	out := buf.String()
	if !strings.Contains(out, "restart every running profile") {
		t.Errorf("usage should say restart-all restarts running profiles, got:\n%s", out)
	}
	if strings.Contains(out, "restart every known profile") {
		t.Error("usage still claims restart-all restarts every known profile")
	}
}
