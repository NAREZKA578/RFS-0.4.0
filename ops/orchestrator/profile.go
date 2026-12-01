// Package supervisor manages server profiles stored next to the supervisor.
//
// A profile is a JSON file in the profiles directory describing how to
// launch a server instance: binary path, config, arguments, work dir, and
// the control port it binds to. Profiles survive supervisor restarts.
package supervisor

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"
)

// IsZeroTime reports whether t is the zero time.
func IsZeroTime(t time.Time) bool {
	return t.IsZero()
}

// Now returns the current time. Exported for convenience when creating
// profiles from external callers.
func Now() time.Time {
	return time.Now()
}

// Store loads and saves profiles in a directory.
type Store struct {
	dir string
}

// NewStore opens a profile store in dir, creating it if needed.
func NewStore(dir string) (*Store, error) {
	// SEC-03: profiles carry binary paths and control settings — private data.
	// A directory created for them is owner-only (0700), and an existing one
	// opened by the supervisor is tightened to the same rule.
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	if err := os.Chmod(dir, 0o700); err != nil {
		return nil, err
	}
	return &Store{dir: dir}, nil
}

// ValidateProfileName is the single name rule every path builder uses. It is
// exported so the runtime PID/log helpers cannot grow a second, weaker check.
func ValidateProfileName(name string) error {
	return validateProfileName(name)
}

func validateProfileName(name string) error {
	if name == "" || name == "." || name == ".." {
		return fmt.Errorf("invalid profile name %q", name)
	}
	if strings.ContainsAny(name, `/\`) || filepath.Base(name) != name {
		return fmt.Errorf("invalid profile name %q", name)
	}
	return nil
}

// path returns the file path for a profile name.
func (s *Store) path(name string) (string, error) {
	if err := validateProfileName(name); err != nil {
		return "", err
	}
	return filepath.Join(s.dir, name+".json"), nil
}

// Save writes a profile to disk.
func (s *Store) Save(p Profile) error {
	if p.CreatedAt.IsZero() {
		p.CreatedAt = Now()
	}
	p.UpdatedAt = Now()
	data, err := json.MarshalIndent(p, "", "  ")
	if err != nil {
		return err
	}

	target, err := s.path(p.Name)
	if err != nil {
		return err
	}
	tmp, err := os.CreateTemp(s.dir, "."+filepath.Base(target)+".*.tmp")
	if err != nil {
		return err
	}
	tmpName := tmp.Name()
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpName)
		return err
	}
	if err := tmp.Chmod(0o600); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpName)
		return err
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpName)
		return err
	}
	if err := os.Rename(tmpName, target); err != nil {
		_ = os.Remove(tmpName)
		return err
	}
	return nil
}

// Load reads a profile by name.
func (s *Store) Load(name string) (Profile, error) {
	var p Profile
	path, err := s.path(name)
	if err != nil {
		return p, err
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return p, err
	}
	if err := json.Unmarshal(data, &p); err != nil {
		return p, err
	}
	// A file named `alpha.json` that claims to be profile `../../beta` is a
	// traversal attempt waiting for the next Save. The file name is the key;
	// the inner name must agree, or the whole record is refused.
	if p.Name != "" && p.Name != name {
		return Profile{}, fmt.Errorf("profile file %q names profile %q", path, p.Name)
	}
	if err := ValidateProfileName(p.Name); err != nil {
		return Profile{}, err
	}
	return p, nil
}

// List returns all profile names in the store.
func (s *Store) List() ([]string, error) {
	entries, err := os.ReadDir(s.dir)
	if err != nil {
		return nil, err
	}
	var names []string
	for _, e := range entries {
		if e.IsDir() {
			continue
		}
		if ext := filepath.Ext(e.Name()); ext == ".json" {
			name := strings.TrimSuffix(e.Name(), ext)
			// Never let a stray `../evil.json` in the directory become a
			// selectable profile by listing it.
			if ValidateProfileName(name) == nil {
				names = append(names, name)
			}
		}
	}
	return names, nil
}

// Delete removes a profile by name.
func (s *Store) Delete(name string) error {
	path, err := s.path(name)
	if err != nil {
		return err
	}
	return os.Remove(path)
}

// Exists returns true if a profile with the given name exists.
func (s *Store) Exists(name string) bool {
	path, err := s.path(name)
	if err != nil {
		return false
	}
	_, err = os.Stat(path)
	return err == nil
}
