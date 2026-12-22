package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	supervisor "rfs-orchestrator"
)

func TestPrepareProfileFillsDerivedDefaults(t *testing.T) {
	dir := t.TempDir()
	bin := filepath.Join(dir, "server.exe")
	if err := os.WriteFile(bin, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}

	p := supervisor.Profile{Name: "p", BinPath: bin}
	if err := prepareProfile(&p); err != nil {
		t.Fatalf("prepareProfile: %v", err)
	}
	if !filepath.IsAbs(p.BinPath) {
		t.Errorf("bin path not absolute: %q", p.BinPath)
	}
	if p.WorkDir != filepath.Dir(p.BinPath) {
		t.Errorf("work dir = %q, want the binary's directory", p.WorkDir)
	}
	if p.ControlPort != 7778 {
		t.Errorf("control port = %d, want the default 7778", p.ControlPort)
	}
	if p.TokenFile != supervisor.ResolveTokenPath(p.WorkDir, "control_token.json") {
		t.Errorf("token file = %q, want it resolved under the work dir", p.TokenFile)
	}

	// Explicit choices are kept.
	kept := supervisor.Profile{
		Name:        "kept",
		BinPath:     bin,
		WorkDir:     dir,
		ControlPort: 7999,
		TokenFile:   "own-token.json",
	}
	if err := prepareProfile(&kept); err != nil {
		t.Fatalf("prepareProfile kept: %v", err)
	}
	if kept.WorkDir != dir || kept.ControlPort != 7999 {
		t.Errorf("explicit values were overwritten: %+v", kept)
	}
	if kept.TokenFile != supervisor.ResolveTokenPath(dir, "own-token.json") {
		t.Errorf("token file = %q", kept.TokenFile)
	}
}

func TestPrepareProfileRefusesUnusableBinaries(t *testing.T) {
	err := prepareProfile(&supervisor.Profile{Name: "empty"})
	if err == nil {
		t.Fatal("an empty binary path must be refused")
	}
	if !strings.Contains(err.Error(), "empty") {
		t.Errorf("the error should name the profile: %v", err)
	}
	if err := prepareProfile(&supervisor.Profile{
		Name:    "gone",
		BinPath: filepath.Join(t.TempDir(), "nope.exe"),
	}); err == nil {
		t.Fatal("a missing binary must be refused")
	}
	if err := prepareProfile(&supervisor.Profile{Name: "dir", BinPath: t.TempDir()}); err == nil {
		t.Fatal("a directory must be refused")
	}
}

func TestDetectServerBinary(t *testing.T) {
	root := t.TempDir()
	release := filepath.Join(root, "server_src", "target", "release")
	if err := os.MkdirAll(release, 0o700); err != nil {
		t.Fatal(err)
	}
	old, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chdir(root); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chdir(old) })

	if got := detectServerBinary(); got != "" {
		t.Fatalf("no binary on disk, got %q", got)
	}
	bin := filepath.Join(release, "server.exe")
	if err := os.WriteFile(bin, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	got := detectServerBinary()
	if got == "" || !strings.HasSuffix(got, filepath.Join("release", "server.exe")) {
		t.Fatalf("detectServerBinary = %q, want the release server", got)
	}
	if !filepath.IsAbs(got) {
		t.Errorf("the detected path should be absolute: %q", got)
	}
}

func TestMustJSON(t *testing.T) {
	out := mustJSON(map[string]int{"a": 1})
	var back map[string]int
	if err := json.Unmarshal(out, &back); err != nil || back["a"] != 1 {
		t.Fatalf("mustJSON produced unreadable output: %s (%v)", out, err)
	}
	if got := string(mustJSON(make(chan int))); got != "{}" {
		t.Errorf("an unmarshalable value = %q, want {}", got)
	}
}

func TestVersionReportNamesTheBinary(t *testing.T) {
	if got := versionReport(); !strings.HasPrefix(got, "rfs-orchestrator ") {
		t.Errorf("version report = %q", got)
	}
}
