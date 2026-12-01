package supervisor

import (
	"os"
	"path/filepath"
	"testing"
)

// GO-01: the same name rule must hold for profiles, PID files and logs.
func TestValidateProfileNameRejectsTraversalEverywhere(t *testing.T) {
	for _, name := range []string{"", ".", "..", "../escape", `..\escape`, "a/b", `a\b`} {
		if err := ValidateProfileName(name); err == nil {
			t.Errorf("ValidateProfileName(%q) accepted a traversal name", name)
		}
	}
	if err := ValidateProfileName("alpha-1"); err != nil {
		t.Errorf("ValidateProfileName rejected a plain name: %v", err)
	}

	sup := &Supervisor{profileDir: t.TempDir()}
	if got := sup.PIDFile("../escape"); got != "" {
		t.Errorf("PIDFile accepted a traversal name: %q", got)
	}
	if got := sup.LogFile("../escape"); got != "" {
		t.Errorf("LogFile accepted a traversal name: %q", got)
	}
	if _, err := sup.pidFile("../escape"); err == nil {
		t.Error("checked pidFile accepted a traversal name")
	}
	if _, err := sup.logFile(".."); err == nil {
		t.Error("checked logFile accepted a traversal name")
	}
}

// GO-01: the file name is the key. A record claiming a different inner name
// must not be silently adopted by the next Save or Kill.
func TestStoreLoadRefusesAnInnerNameMismatch(t *testing.T) {
	dir := t.TempDir()
	store, err := NewStore(dir)
	if err != nil {
		t.Fatalf("NewStore: %v", err)
	}
	path := filepath.Join(dir, "alpha.json")
	if err := os.WriteFile(path, []byte(`{"name":"../beta","bin_path":"/bin/x"}`), 0o600); err != nil {
		t.Fatalf("write fixture: %v", err)
	}
	if _, err := store.Load("alpha"); err == nil {
		t.Error("Load accepted a profile whose inner name traverses")
	}
	if err := os.WriteFile(path, []byte(`{"name":"beta","bin_path":"/bin/x"}`), 0o600); err != nil {
		t.Fatalf("write fixture: %v", err)
	}
	if _, err := store.Load("alpha"); err == nil {
		t.Error("Load accepted a profile whose inner name disagrees with its file")
	}
}
