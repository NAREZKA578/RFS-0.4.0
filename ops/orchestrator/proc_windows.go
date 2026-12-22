//go:build windows

package supervisor

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"syscall"
	"time"

	"golang.org/x/sys/windows"
)

// Windows process creation flags used for background servers.
const (
	detachedProcess       = 0x00000008 // DETACHED_PROCESS
	createNewProcessGroup = 0x00000200 // CREATE_NEW_PROCESS_GROUP
)

// detachProcess starts the child without a console attached to the supervisor
// so it survives the supervisor exiting.
func detachProcess(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{
		CreationFlags: detachedProcess | createNewProcessGroup,
	}
}

// processAlive reports whether pid names a running process. A process we may
// not open is not dead: access denied is reported as alive so its PID record
// is not deleted while the server still runs.
func processAlive(pid int) bool {
	alive, _ := processLiveness(pid)
	return alive
}

// processLiveness reports whether pid names a running process, and whether
// the answer had to assume "yes" because the process exists but its handle is
// not accessible (access denied / protected process). The second value
// matters to ReadPID: an unverifiable process keeps its PID record.
func processLiveness(pid int) (alive, denied bool) {
	if pid <= 0 {
		return false, false
	}
	h, err := windows.OpenProcess(windows.SYNCHRONIZE|windows.PROCESS_QUERY_LIMITED_INFORMATION, false, uint32(pid))
	if err != nil {
		if errors.Is(err, windows.ERROR_ACCESS_DENIED) {
			return true, true
		}
		return false, false
	}
	defer windows.CloseHandle(h)
	event, err := windows.WaitForSingleObject(h, 0)
	if err != nil {
		return false, false
	}
	return event == uint32(windows.WAIT_TIMEOUT), false
}

// processStartTimeMatches reports whether the process behind pid was created
// close to startedAt. PID reuse hands an old record a live but unrelated
// process; the creation time is what tells them apart (Bug №775).
// startedAt is recorded just after the process was created, so the creation
// time is at or slightly before it; the comparison allows a small skew.
func processStartTimeMatches(pid int, startedAt time.Time) bool {
	if pid <= 0 || startedAt.IsZero() {
		return false
	}
	h, err := windows.OpenProcess(windows.PROCESS_QUERY_LIMITED_INFORMATION, false, uint32(pid))
	if err != nil {
		return false
	}
	defer windows.CloseHandle(h)
	ok, err := handleStartTimeMatches(h, startedAt)
	return err == nil && ok
}

// handleStartTimeMatches compares a process handle's creation time with the
// recorded start time. Working on the handle (not the PID) keeps the check
// valid for killProcess: the handle cannot be redirected by PID reuse.
func handleStartTimeMatches(h windows.Handle, startedAt time.Time) (bool, error) {
	var creation, exit, kernel, user windows.Filetime
	if err := windows.GetProcessTimes(h, &creation, &exit, &kernel, &user); err != nil {
		return false, err
	}
	if startedAt.IsZero() {
		// Legacy records without a timestamp keep the alive-only check.
		return true, nil
	}
	created := time.Unix(0, creation.Nanoseconds())
	diff := created.Sub(startedAt)
	return diff >= -2*time.Second && diff <= 2*time.Second, nil
}

// killProcess terminates the process, but only if the handle it terminates
// still belongs to the process the PID record describes. The identity check
// and the termination share one handle, closing the check-then-act window of
// FindProcess + Kill.
//
// A process that already exited is not an error: the caller checked liveness
// and wants the process gone, and "gone" is exactly what it gets. That race
// (death between the check and this call) used to surface as a scary
// OpenProcess/TerminateProcess error on an otherwise successful kill
// (Bug №378).
func killProcess(pid int, startedAt time.Time) error {
	if pid <= 0 {
		return fmt.Errorf("invalid pid %d", pid)
	}
	h, err := windows.OpenProcess(
		windows.PROCESS_TERMINATE|windows.PROCESS_QUERY_LIMITED_INFORMATION|windows.SYNCHRONIZE,
		false, uint32(pid))
	if err != nil {
		// ERROR_INVALID_PARAMETER is what OpenProcess answers for a PID that
		// no longer names any process.
		if errors.Is(err, windows.ERROR_INVALID_PARAMETER) {
			return nil
		}
		// A PID reused by a process we may not open is still an error: we
		// cannot prove the recorded process is the one behind it.
		return err
	}
	defer windows.CloseHandle(h)
	ok, err := handleStartTimeMatches(h, startedAt)
	if err != nil {
		return err
	}
	if !ok {
		return fmt.Errorf("process %d is not the recorded process (PID reuse?)", pid)
	}
	// The process may have exited after the caller's alive check and before
	// this handle was opened. Terminating a corpse is a no-op we report as
	// success instead of an error.
	if event, werr := windows.WaitForSingleObject(h, 0); werr == nil && event == uint32(windows.WAIT_OBJECT_0) {
		return nil
	}
	if err := windows.TerminateProcess(h, 1); err != nil {
		// Exit between the wait above and the terminate: the handle still
		// shows the signaled state, so this is "already gone", not a denial.
		if errors.Is(err, windows.ERROR_ACCESS_DENIED) {
			if event, werr := windows.WaitForSingleObject(h, 0); werr == nil && event == uint32(windows.WAIT_OBJECT_0) {
				return nil
			}
		}
		return err
	}
	// TerminateProcess only requests the termination; it returns before the
	// process has actually exited. Waiting on the handle makes "killed" mean
	// the process is gone, so a caller that returns to the PID record (or
	// deletes it) cannot observe a still-running process.
	event, err := windows.WaitForSingleObject(h, windows.INFINITE)
	if err != nil {
		return fmt.Errorf("waiting for process %d to exit: %w", pid, err)
	}
	if event != uint32(windows.WAIT_OBJECT_0) {
		return fmt.Errorf("waiting for process %d to exit: unexpected wait result %d", pid, event)
	}
	return nil
}

// lockFile takes an exclusive advisory lock on f without blocking. The lock
// is owned by the OS, tied to this handle: if the process dies, Windows
// closes the handle and the lock is gone - no stale-owner guessing.
func lockFile(f *os.File) error {
	return windows.LockFileEx(windows.Handle(f.Fd()),
		windows.LOCKFILE_EXCLUSIVE_LOCK|windows.LOCKFILE_FAIL_IMMEDIATELY,
		0, 1, 0, new(windows.Overlapped))
}

// unlockFile releases the lock taken by lockFile.
func unlockFile(f *os.File) error {
	return windows.UnlockFileEx(windows.Handle(f.Fd()), 0, 1, 0, new(windows.Overlapped))
}

// lockHeld reports whether err means "another handle owns the lock" rather
// than a real failure.
func lockHeld(err error) bool {
	return errors.Is(err, windows.ERROR_LOCK_VIOLATION)
}
