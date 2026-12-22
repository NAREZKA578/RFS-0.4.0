// Runtime helpers for profiles managed outside the supervisor process.
//
// The interactive dashboard owns its server processes directly (supervisor.go).
// The one-shot command line works without a long-lived supervisor: it launches
// a server as an independent process, records its PID next to the profile, and
// talks to it through the server's own control port. The same helpers let
// `status`, `exec` and `health` inspect a server started by the dashboard.
package supervisor

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"time"
)

// PIDInfo is the runtime record of a server process started for a profile.
type PIDInfo struct {
	PID       int       `json:"pid"`
	LogFile   string    `json:"log_file,omitempty"`
	StartedAt time.Time `json:"started_at"`
}

// pidFile is the checked form of PIDFile: GO-01 requires the same name rule
// here as the profile store uses, otherwise `../x` reaches the file system
// through the runtime helpers even though Save/Load refused it.
func (s *Supervisor) pidFile(name string) (string, error) {
	if err := ValidateProfileName(name); err != nil {
		return "", err
	}
	return filepath.Join(s.profileDir, name+".pid"), nil
}

// logFile is the checked form of LogFile.
func (s *Supervisor) logFile(name string) (string, error) {
	if err := ValidateProfileName(name); err != nil {
		return "", err
	}
	return filepath.Join(s.profileDir, name+".log"), nil
}

// PIDFile returns the path of the runtime PID file for a profile, or "" for
// a name that fails the shared validation. Callers that need the reason use
// pidFile; this string form stays for callers that only remove a stale file.
func (s *Supervisor) PIDFile(name string) string {
	path, err := s.pidFile(name)
	if err != nil {
		return ""
	}
	return path
}

// LogFile returns the default output log path of a background profile, or ""
// for an invalid profile name.
func (s *Supervisor) LogFile(name string) string {
	path, err := s.logFile(name)
	if err != nil {
		return ""
	}
	return path
}

// writePID records a running process for a profile. The write is atomic and
// private: a PID record names a process and a log path and is not something
// another local user should be able to forge or read. On Windows the privacy
// comes from restrictPath's ACL, not from the 0600 mode bits.
func (s *Supervisor) writePID(name string, info PIDInfo) error {
	data, err := json.MarshalIndent(info, "", "  ")
	if err != nil {
		return err
	}
	path, err := s.pidFile(name)
	if err != nil {
		return err
	}
	tmp, err := os.CreateTemp(s.profileDir, ".pid-*.tmp")
	if err != nil {
		return err
	}
	tmpName := tmp.Name()
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpName)
		return err
	}
	if err := restrictPath(tmpName, false); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpName)
		return err
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpName)
		return err
	}
	if err := os.Rename(tmpName, path); err != nil {
		_ = os.Remove(tmpName)
		return err
	}
	return nil
}

// ReadPID returns the recorded process for a profile and verifies that it is
// still alive AND that it is the process the record was written for: a live
// PID alone can be an unrelated process that reused the number
// (Bug №775).
//
// ReadPID never deletes the record. The old check-then-remove deleted the
// path after deciding it was stale, but a parallel start could have replaced
// it with a fresh record in between - the detached server then lived on with
// its ownership record gone. Removal is done by RemoveStalePID, under the
// profile's start lock, where it is atomic with respect to starts.
//
// A process that exists but cannot be opened (access denied) is reported as
// running with its identity unverified: it is not dead just because we may
// not look at it.
func (s *Supervisor) ReadPID(name string) (PIDInfo, error) {
	path, err := s.pidFile(name)
	if err != nil {
		return PIDInfo{}, err
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return PIDInfo{}, err
	}
	var info PIDInfo
	if err := json.Unmarshal(data, &info); err != nil {
		return PIDInfo{}, fmt.Errorf("parsing PID file %q: %w", path, err)
	}
	if info.PID <= 0 {
		return PIDInfo{}, fmt.Errorf("PID file %q has no pid", path)
	}
	alive, denied := processLiveness(info.PID)
	if !alive {
		return PIDInfo{}, fmt.Errorf("process %d is not running", info.PID)
	}
	if denied {
		// Exists, but not ours to inspect: do not claim PID reuse.
		return info, nil
	}
	// Records written before the StartedAt field existed carry no timestamp;
	// for them only the alive check is possible.
	if !info.StartedAt.IsZero() && !processStartTimeMatches(info.PID, info.StartedAt) {
		return PIDInfo{}, fmt.Errorf("process %d is running but was not started by this record (PID reuse?)", info.PID)
	}
	return info, nil
}

// removeStalePID deletes the profile's PID record when it cannot name a live,
// owned process any more. It takes the start lock first and does nothing when
// a start is in progress: that start owns the record.
func (s *Supervisor) RemoveStalePID(name string) {
	lock, err := s.acquireStartLock(name)
	if err != nil {
		return
	}
	defer lock.release()
	s.removeStalePIDLocked(name)
}

// removeStalePIDLocked is RemoveStalePID for a caller that already holds the
// profile's start lock. Under the lock no start can be writing the record, so
// check-then-remove is atomic here.
func (s *Supervisor) removeStalePIDLocked(name string) {
	path, err := s.pidFile(name)
	if err != nil {
		return
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return
	}
	var info PIDInfo
	if err := json.Unmarshal(data, &info); err != nil {
		// Unreadable under the lock: nothing is writing it, it is garbage.
		_ = os.Remove(path)
		return
	}
	if info.PID <= 0 {
		_ = os.Remove(path)
		return
	}
	alive, denied := processLiveness(info.PID)
	if !alive {
		_ = os.Remove(path)
		return
	}
	if !denied && !info.StartedAt.IsZero() && !processStartTimeMatches(info.PID, info.StartedAt) {
		_ = os.Remove(path)
	}
}

// startLock serializes starts of one profile across processes and across the
// managed/detached split: Start and StartDetached both take it, and both check
// the PID record under it. The PID check and the spawn/write sequence used to
// be independent check-then-act windows, so two parallel `start` invocations
// could both pass the check and launch two servers.
//
// The mutual exclusion is an OS advisory lock on the lock file (flock on
// Unix, LockFileEx on Windows), not a "the file exists" marker. The kernel
// owns the lock and drops it when the owning process exits, so a crashed
// start leaves nothing to steal and there is no stale-owner check at all.
// The old check-then-remove release was a TOCTOU of its own: it read the
// record, decided the lock was its own, and removed the path - which a
// competing process may have replaced in between (Bug №378).
type startLock struct {
	path string
	file *os.File
}

// startLockRecord is diagnostics only: it lets a refused contender name the
// pid that is starting the profile. Ownership is the OS lock, never this
// content.
type startLockRecord struct {
	PID int       `json:"pid"`
	At  time.Time `json:"at"`
}

// acquireStartLock takes the profile's start lock without waiting: a held
// lock means another start is in progress.
func (s *Supervisor) acquireStartLock(name string) (*startLock, error) {
	path := filepath.Join(s.profileDir, name+".start.lock")
	f, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return nil, fmt.Errorf("opening start lock %q: %w", path, err)
	}
	if err := lockFile(f); err != nil {
		_ = f.Close()
		if lockHeld(err) {
			if owner := readStartLockOwner(path); owner.PID > 0 {
				return nil, fmt.Errorf("profile %q is already being started (pid %d): %w", name, owner.PID, errStartLockBusy)
			}
			return nil, fmt.Errorf("profile %q is already being started: %w", name, errStartLockBusy)
		}
		return nil, fmt.Errorf("locking start lock %q: %w", path, err)
	}
	// The record is best effort: a failed write only costs the pid in the
	// refusal message, it must not fail a start that holds the lock.
	if record, err := json.Marshal(startLockRecord{PID: os.Getpid(), At: time.Now()}); err == nil {
		_ = f.Truncate(0)
		_, _ = f.Seek(0, io.SeekStart)
		_, _ = f.Write(record)
	}
	return &startLock{path: path, file: f}, nil
}

// errStartLockBusy marks that the start lock is held by another owner (this
// process's own monitor cleanup included), as opposed to a real failure.
var errStartLockBusy = errors.New("start lock is held by another owner")

// acquireStartLockWait retries the non-blocking lock for a short while when it
// is busy. The holder may be this very process finishing a monitor cleanup;
// failing a legitimate restart with "already being started" over a few
// milliseconds would be wrong. A genuinely concurrent start still ends in the
// PID-record check once the lock is free.
func (s *Supervisor) acquireStartLockWait(name string, timeout time.Duration) (*startLock, error) {
	deadline := time.Now().Add(timeout)
	for {
		lock, err := s.acquireStartLock(name)
		if err == nil || !errors.Is(err, errStartLockBusy) || time.Now().After(deadline) {
			return lock, err
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// readStartLockOwner reads the diagnostic record; a missing or half-written
// file simply has no known owner.
func readStartLockOwner(path string) startLockRecord {
	var rec startLockRecord
	if data, err := os.ReadFile(path); err == nil {
		_ = json.Unmarshal(data, &rec)
	}
	return rec
}

// release drops the OS lock. The file is deliberately left in place: another
// process may already have opened the same file and be retrying the lock, and
// unlinking it would let a third process create a new file and lock that one
// concurrently - the same split-brain the OS lock exists to prevent.
func (l *startLock) release() {
	if l == nil || l.file == nil {
		return
	}
	// Clear the record while we still own the lock, so a contender reading it
	// in the gap before its own write cannot see a stale pid.
	_ = l.file.Truncate(0)
	_ = unlockFile(l.file)
	_ = l.file.Close()
	l.file = nil
}

// StartDetached launches a profile as an independent process whose stdout and
// stderr go to logFile. The process is not registered with the supervisor and
// keeps running after this program exits. It is stopped through its control
// port (`StopDetached`) or killed by PID (`KillDetached`).
func (s *Supervisor) StartDetached(name string, p *Profile, logFile string) (PIDInfo, error) {
	if err := ValidateProfileName(name); err != nil {
		return PIDInfo{}, err
	}
	lock, err := s.acquireStartLockWait(name, 2*time.Second)
	if err != nil {
		return PIDInfo{}, err
	}
	defer lock.release()

	// Re-check under the lock: the first check before the lock was only an
	// optimisation, this one is the authoritative one.
	if info, err := s.ReadPID(name); err == nil {
		return PIDInfo{}, fmt.Errorf("profile %q is already running (pid %d)", name, info.PID)
	}
	// Whatever record is left is stale; the lock makes its removal atomic
	// with respect to any competing start.
	s.removeStalePIDLocked(name)

	binPath := p.BinPath
	if binPath == "" {
		binPath = s.binPath
	}
	if binPath == "" {
		return PIDInfo{}, fmt.Errorf("no server binary specified for profile %q", name)
	}

	// Same guard as Start: name the port conflict before spawning.
	if err := checkControlPortFree(p.ControlPort); err != nil {
		return PIDInfo{}, err
	}

	args := append([]string{}, p.Args...)
	if p.Config != "" {
		args = append([]string{"--config", p.Config}, args...)
	}

	cmd := exec.Command(binPath, args...)
	if p.WorkDir != "" {
		cmd.Dir = p.WorkDir
	} else {
		cmd.Dir = s.profileDir
	}
	if warning := staleBinaryWarning(binPath, cmd.Dir); warning != "" {
		fmt.Fprintf(os.Stderr, "[supervisor] WARNING: %s\n", warning)
	}
	if len(p.Env) > 0 {
		cmd.Env = mergeEnv(os.Environ(), p.Env)
	}

	if logFile == "" {
		defaultLog, err := s.logFile(name)
		if err != nil {
			return PIDInfo{}, err
		}
		logFile = defaultLog
	}
	if err := os.MkdirAll(filepath.Dir(logFile), 0o700); err != nil {
		return PIDInfo{}, fmt.Errorf("creating log directory: %w", err)
	}
	// SEC-03: a server log can carry control-protocol diagnostics; keep it
	// owner-readable only.
	f, err := os.OpenFile(logFile, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
	if err != nil {
		return PIDInfo{}, fmt.Errorf("opening log file %q: %w", logFile, err)
	}
	cmd.Stdout = f
	cmd.Stderr = f
	detachProcess(cmd)

	if err := cmd.Start(); err != nil {
		f.Close()
		return PIDInfo{}, fmt.Errorf("starting %s: %w", binPath, err)
	}
	f.Close()

	info := PIDInfo{
		PID:       cmd.Process.Pid,
		LogFile:   logFile,
		StartedAt: time.Now(),
	}
	if err := s.writePID(name, info); err != nil {
		// Kill AND reap: leaving the child unreaped leaks the process
		// object and its handle (Bug: writePID error path).
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
		return PIDInfo{}, fmt.Errorf("writing PID file: %w", err)
	}
	_ = cmd.Process.Release()
	return info, nil
}

// KillDetached kills a process recorded for a profile. The platform helper
// re-verifies the process identity on the same handle it terminates (Windows),
// so a recycled PID cannot redirect the kill at an unrelated process.
func (s *Supervisor) KillDetached(name string) error {
	info, err := s.ReadPID(name)
	if err != nil {
		return fmt.Errorf("profile %q is not running: %w", name, err)
	}
	if err := killProcess(info.PID, info.StartedAt); err != nil {
		return fmt.Errorf("killing process %d: %w", info.PID, err)
	}
	s.RemoveStalePID(name)
	return nil
}

// StopDetached asks a running profile to stop through its control port and
// waits (up to timeout) for the process to exit. If the process is still
// running when the timeout expires, that is reported as an error and the
// PID file is left in place: the old behaviour removed the file and
// returned nil, which reported a still-running server as stopped and made
// it unreachable for KillDetached (Bug №771).
func (s *Supervisor) StopDetached(p *Profile, timeout time.Duration) error {
	if _, err := CommandOnProfile(p, "stop", []string{"0"}); err != nil {
		return err
	}
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if _, err := s.ReadPID(p.Name); err != nil {
			// The process is gone; clean its record under the start lock.
			s.RemoveStalePID(p.Name)
			return nil
		}
		time.Sleep(200 * time.Millisecond)
	}
	pid := 0
	if info, err := s.ReadPID(p.Name); err == nil {
		pid = info.PID
	}
	return fmt.Errorf("profile %q did not stop within %s (pid %d still running); it was NOT stopped", p.Name, timeout, pid)
}

// QueryControlStatus asks a running server for its `status` answer.
func QueryControlStatus(p *Profile) (StatusInfo, error) {
	info := StatusInfo{Name: p.Name, ControlPort: p.ControlPort}
	if p.ControlPort == 0 {
		return info, fmt.Errorf("profile %q has no control port", p.Name)
	}
	token, err := readToken(ResolveTokenPath(p.WorkDir, p.TokenFile))
	if err != nil {
		return info, err
	}
	c, err := Dial(fmt.Sprintf("127.0.0.1:%d", p.ControlPort), token, 1)
	if err != nil {
		return info, err
	}
	defer c.Close()

	data, err := c.Command(1, "status", nil)
	if err != nil {
		return info, err
	}
	applyStatusData(&info, data)
	info.HealthOK = true
	return info, nil
}

// ProfileStatus builds a status snapshot for a profile without requiring an
// in-process instance: PID and metrics come from the runtime record, live
// state from the control port.
//
// The control port is only asked when the PID record proves this profile owns
// a process. A stopped profile's port may be served by a different profile
// that shares its port and token file; adopting that server's state would
// report the stopped profile as alive.
func (s *Supervisor) ProfileStatus(p *Profile) StatusInfo {
	info := StatusInfo{
		Name:        p.Name,
		State:       "stopped",
		ControlPort: p.ControlPort,
	}

	pidInfo, pidErr := s.ReadPID(p.Name)
	if pidErr != nil {
		return info
	}
	info.PID = pidInfo.PID
	info.State = "starting"
	if !pidInfo.StartedAt.IsZero() {
		info.Uptime = time.Since(pidInfo.StartedAt).Round(time.Second)
	}
	if mem, cpu := readProcessMetrics(pidInfo.PID); mem > 0 || cpu > 0 {
		info.MemMB = mem
		info.CPUPercent = cpu
	}

	if live, err := QueryControlStatus(p); err == nil {
		live.PID = info.PID
		live.Uptime = info.Uptime
		live.MemMB = info.MemMB
		live.CPUPercent = info.CPUPercent
		live.ControlPort = p.ControlPort
		live.Name = p.Name
		live.HealthOK = true
		return live
	}

	return info
}

// CommandOnProfile runs one control command against a profile's server
// without needing a managed instance. It performs the token hello itself.
func CommandOnProfile(p *Profile, command string, cmdArgs []string) (map[string]interface{}, error) {
	if p.ControlPort == 0 {
		return nil, fmt.Errorf("profile %q has no control port", p.Name)
	}
	token, err := readToken(ResolveTokenPath(p.WorkDir, p.TokenFile))
	if err != nil {
		return nil, fmt.Errorf("reading control token: %w", err)
	}
	args, err := CommandArgs(command, cmdArgs)
	if err != nil {
		return nil, err
	}
	c, err := Dial(fmt.Sprintf("127.0.0.1:%d", p.ControlPort), token, 1)
	if err != nil {
		return nil, err
	}
	defer c.Close()
	return c.Command(1, command, args)
}

// TailLog writes the tail of a background profile's log to w. With follow it
// keeps streaming new output until the process exits, the supervisor closes,
// or the writer fails.
func (s *Supervisor) TailLog(name string, w io.Writer, follow bool) error {
	path, err := s.logFile(name)
	if err != nil {
		return err
	}
	f, err := os.Open(path)
	if err != nil {
		return fmt.Errorf("opening log %q: %w", path, err)
	}
	defer f.Close()

	if st, err := f.Stat(); err == nil && st.Size() > 64*1024 {
		if _, err := f.Seek(-64*1024, io.SeekEnd); err != nil {
			return err
		}
	}

	buf := make([]byte, 32*1024)
	for {
		n, readErr := f.Read(buf)
		if n > 0 {
			if _, err := w.Write(buf[:n]); err != nil {
				return err
			}
		}
		if readErr == io.EOF {
			if !follow {
				return nil
			}
			if !s.profileRunning(name) {
				// One last read: output written between our read and the
				// process's exit must still be delivered before we stop.
				if n, _ := f.Read(buf); n > 0 {
					if _, err := w.Write(buf[:n]); err != nil {
						return err
					}
					continue
				}
				return nil
			}
			select {
			case <-s.done:
				return nil
			case <-time.After(300 * time.Millisecond):
			}
			continue
		}
		if readErr != nil {
			return readErr
		}
	}
}

// profileRunning reports whether a profile has a live server, managed by this
// process or recorded as a detached PID. Any registered instance counts
// (including unhealthy or stopping): it still owns the log file until the
// exit path removes it.
func (s *Supervisor) profileRunning(name string) bool {
	s.mu.RLock()
	_, managed := s.instances[name]
	s.mu.RUnlock()
	if managed {
		return true
	}
	_, err := s.ReadPID(name)
	return err == nil
}
