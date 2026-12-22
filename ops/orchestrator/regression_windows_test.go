//go:build windows

package supervisor

import "testing"

// TestKillDetachedWaitsForExit: TerminateProcess is asynchronous, so without
// waiting on the process handle KillDetached could return while the process
// was still alive and its PID record would survive the kill.
func TestKillDetachedWaitsForExit(t *testing.T) {
	sup, err := New("", t.TempDir(), false)
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	p := helperProfile(t, "victim", "hang")
	info, err := sup.StartDetached("victim", &p, "")
	if err != nil {
		t.Fatalf("StartDetached: %v", err)
	}
	if info.PID <= 0 {
		t.Fatalf("StartDetached returned pid %d", info.PID)
	}

	if err := sup.KillDetached("victim"); err != nil {
		t.Fatalf("KillDetached: %v", err)
	}
	if processAlive(info.PID) {
		t.Fatalf("process %d is still alive right after KillDetached returned", info.PID)
	}
	if _, err := sup.ReadPID("victim"); err == nil {
		t.Error("PID record should be gone after KillDetached")
	}
}
