//go:build windows

package supervisor

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/windows"
)

// currentUserSID returns the SID of the user running the tests.
func currentUserSID(t *testing.T) string {
	t.Helper()
	token := windows.GetCurrentProcessToken()
	user, err := token.GetTokenUser()
	if err != nil {
		t.Fatalf("GetTokenUser: %v", err)
	}
	return user.User.Sid.String()
}

// TestRestrictPathSetsOwnerOnlyACL proves the Windows privacy claim: after
// restrictPath the DACL has exactly one entry, for the current user, and a
// directory passes it on to newly created children.
func TestRestrictPathSetsOwnerOnlyACL(t *testing.T) {
	sid := currentUserSID(t)

	dir := filepath.Join(t.TempDir(), "private")
	if err := os.Mkdir(dir, 0o755); err != nil {
		t.Fatalf("Mkdir: %v", err)
	}
	if err := restrictPath(dir, true); err != nil {
		t.Fatalf("restrictPath(dir): %v", err)
	}

	file := filepath.Join(dir, "profile.json")
	if err := os.WriteFile(file, []byte("{}"), 0o644); err != nil {
		t.Fatalf("WriteFile: %v", err)
	}
	if err := restrictPath(file, false); err != nil {
		t.Fatalf("restrictPath(file): %v", err)
	}
	// Created after the directory was secured: it must inherit the ACL.
	child := filepath.Join(dir, "child.json")
	if err := os.WriteFile(child, []byte("{}"), 0o644); err != nil {
		t.Fatalf("WriteFile child: %v", err)
	}

	for _, path := range []string{dir, file, child} {
		sd, err := windows.GetNamedSecurityInfo(path, windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION)
		if err != nil {
			t.Fatalf("GetNamedSecurityInfo(%s): %v", path, err)
		}
		dacl, _, err := sd.DACL()
		if err != nil {
			t.Fatalf("DACL(%s): %v", path, err)
		}
		if dacl.AceCount == 0 {
			t.Errorf("%s: DACL is empty", path)
		}
		// SDDL renders the DACL as ACEs in parentheses. Every ACE must name
		// the current user and nobody else: SetEntriesInAcl legitimately
		// emits an effective ACE plus an inherit-only one for directories.
		sddl := sd.String()
		parts := strings.Split(sddl, "(")
		aces := 0
		for _, part := range parts[1:] {
			end := strings.Index(part, ")")
			if end < 0 {
				continue
			}
			ace := part[:end]
			aces++
			if !strings.Contains(ace, sid) {
				t.Errorf("%s: ACE %q does not name the current user %s; SDDL: %s", path, ace, sid, sddl)
			}
			if strings.Count(ace, "S-1-") != 1 {
				t.Errorf("%s: ACE %q names more than one trustee; SDDL: %s", path, ace, sddl)
			}
		}
		if aces != int(dacl.AceCount) {
			t.Errorf("%s: parsed %d ACEs from SDDL but the DACL has %d; SDDL: %s", path, aces, dacl.AceCount, sddl)
		}
	}
}

// TestKillProcessRefusesReusedPID: the identity check and the termination share
// one process handle, so a PID record with a wrong start time is rejected
// without touching the live process.
func TestKillProcessRefusesReusedPID(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatalf("os.Executable: %v", err)
	}
	cmd := exec.Command(exe, helperChildArgs()...)
	cmd.Env = append(os.Environ(), "RFS_SUPERVISOR_CHILD=hang")
	if err := cmd.Start(); err != nil {
		t.Fatalf("starting helper child: %v", err)
	}
	defer func() {
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
	}()

	err = killProcess(cmd.Process.Pid, time.Now().Add(-10*time.Minute))
	if err == nil {
		t.Fatal("killProcess accepted a start time that does not match the process")
	}
	if !strings.Contains(err.Error(), "PID reuse") {
		t.Errorf("error should mention PID reuse, got: %v", err)
	}
	if !processAlive(cmd.Process.Pid) {
		t.Fatal("the live process was killed despite the identity mismatch")
	}
}
