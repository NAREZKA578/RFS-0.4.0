//go:build unix

package supervisor

import (
	"os"
	"path/filepath"
	"testing"
)

// SEC-03 / GO-01: profile store, profile files and PID records are private.
func TestSecretFilesAreOwnerOnly(t *testing.T) {
	dir := t.TempDir()
	store, err := NewStore(dir)
	if err != nil {
		t.Fatalf("NewStore: %v", err)
	}
	assertMode := func(path string, want os.FileMode, what string) {
		t.Helper()
		info, err := os.Stat(path)
		if err != nil {
			t.Fatalf("stat %s: %v", what, err)
		}
		if got := info.Mode().Perm(); got != want {
			t.Errorf("%s mode = %04o, want %04o", what, got, want)
		}
	}
	assertMode(dir, 0o700, "profile directory")

	if err := store.Save(Profile{Name: "private", BinPath: "/bin/x"}); err != nil {
		t.Fatalf("Save: %v", err)
	}
	assertMode(filepath.Join(dir, "private.json"), 0o600, "profile file")

	sup := &Supervisor{profileDir: dir}
	if err := sup.writePID("private", PIDInfo{PID: 4242}); err != nil {
		t.Fatalf("writePID: %v", err)
	}
	assertMode(sup.PIDFile("private"), 0o600, "PID file")
}
