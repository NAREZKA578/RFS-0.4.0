//go:build !windows

package supervisor

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"syscall"
	"time"
)

// detachProcess puts the child in its own session so it survives the
// supervisor exiting.
func detachProcess(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
}

// processAlive reports whether pid names a running process. EPERM means the
// process exists but belongs to another user: that is alive, not dead.
func processAlive(pid int) bool {
	alive, _ := processLiveness(pid)
	return alive
}

// processLiveness reports whether pid names a running process, and whether
// the answer had to assume "yes" because the process exists but may not be
// signalled by us (EPERM). The second value matters to ReadPID: an
// unverifiable process keeps its PID record.
func processLiveness(pid int) (alive, denied bool) {
	if pid <= 0 {
		return false, false
	}
	p, err := os.FindProcess(pid)
	if err != nil {
		return false, false
	}
	err = p.Signal(syscall.Signal(0))
	switch {
	case err == nil:
		return true, false
	case errors.Is(err, syscall.EPERM):
		return true, true
	default:
		return false, false
	}
}

// processStartTimeMatches reports whether the process behind pid was created
// close to startedAt. There is no portable way to read the creation time
// here, so the PID-reuse check degrades to the alive check only
// (Bug №775 is closed properly on Windows; elsewhere it stays best-effort).
func processStartTimeMatches(pid int, startedAt time.Time) bool {
	_ = pid
	_ = startedAt
	return true
}

// killProcess re-verifies the recorded identity as close to the signal as
// possible and then kills the PID. Without a handle-like primitive (pidfd),
// a tiny window remains on Unix; the re-check keeps it as narrow as the
// platform allows.
//
// A process that already exited is not an error: the caller checked liveness
// and wants the process gone (Bug №378).
func killProcess(pid int, startedAt time.Time) error {
	if pid <= 0 {
		return fmt.Errorf("invalid pid %d", pid)
	}
	if !processStartTimeMatches(pid, startedAt) {
		return fmt.Errorf("process %d is not the recorded process (PID reuse?)", pid)
	}
	p, err := os.FindProcess(pid)
	if err != nil {
		return err
	}
	if err := p.Kill(); err != nil {
		if errors.Is(err, os.ErrProcessDone) || errors.Is(err, syscall.ESRCH) {
			return nil
		}
		return err
	}
	return nil
}

// lockFile takes an exclusive advisory lock on f without blocking. flock is
// owned by the kernel and tied to the open file description: the lock dies
// with the process, so there is no stale owner to detect.
func lockFile(f *os.File) error {
	return syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
}

// unlockFile releases the lock taken by lockFile.
func unlockFile(f *os.File) error {
	return syscall.Flock(int(f.Fd()), syscall.LOCK_UN)
}

// lockHeld reports whether err means "another owner holds the lock" rather
// than a real failure.
func lockHeld(err error) bool {
	return errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EAGAIN)
}
