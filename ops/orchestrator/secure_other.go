//go:build !windows

package supervisor

import "os"

// restrictPath makes path private to its owner with the usual Unix mode bits
// (0700 for directories, 0600 for files).
func restrictPath(path string, dir bool) error {
	mode := os.FileMode(0o600)
	if dir {
		mode = 0o700
	}
	return os.Chmod(path, mode)
}
