// Package supervisor manages RFS server processes: launch, stop, kill,
// monitor (memory/CPU/uptime), read their output, and connect to their
// control port to forward commands and data to the panel.
//
// See `.DOC/На будущие планы/TODO.md` (the old server-interface-plan.md was
// merged there), section 8 (Надзиратель).
package supervisor

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// Profile is a saved server configuration the supervisor can launch.
type Profile struct {
	Name        string    `json:"name"`
	BinPath     string    `json:"bin_path"`
	Config      string    `json:"config,omitempty"`
	Args        []string  `json:"args,omitempty"`
	WorkDir     string    `json:"work_dir,omitempty"`
	ControlPort uint16    `json:"control_port,omitempty"`
	TokenFile   string    `json:"token_file,omitempty"`
	CreatedAt   time.Time `json:"created_at"`
	UpdatedAt   time.Time `json:"updated_at,omitempty"`

	// Auto-restart: if the server process exits unexpectedly, the supervisor
	// will restart it automatically. Disabled by default.
	AutoRestart  bool          `json:"auto_restart,omitempty"`
	MaxRestarts  int           `json:"max_restarts,omitempty"`  // 0 = unlimited
	RestartDelay time.Duration `json:"restart_delay,omitempty"` // delay between restart attempts

	// Health-check: periodically poll the control port `status` command.
	// If it fails for HealthCheckFailures times in a row, the instance is
	// considered unhealthy and (if AutoRestart) restarted.
	HealthCheckInterval time.Duration `json:"health_check_interval,omitempty"`
	HealthCheckFailures int           `json:"health_check_failures,omitempty"` // threshold, default 3

	// Environment variables passed to the server process.
	Env map[string]string `json:"env,omitempty"`

	// Tags for grouping/profiling (e.g. "dev", "prod", "eu-west").
	Tags []string `json:"tags,omitempty"`
}

// Instance is a running server process tracked by the supervisor.
//
// The Profile copy is written once at registration and never mutated
// afterwards, so it can be read without the instance lock.
type Instance struct {
	Profile   Profile
	Cmd       *exec.Cmd
	Proc      *os.Process
	PID       int
	StartTime time.Time
	State     InstanceState
	mu        sync.RWMutex

	// Output fan-out. The pumps are exec's stdout/stderr writers; watchers
	// (Watch) receive copies of every line they deliver, because two readers
	// on one pipe would race for bytes (Bug №768).
	watchers []*instanceWatcher
	outPump  *instancePump
	errPump  *instancePump

	// Lifecycle: waitDone closes when the single cmd.Wait() returned (its
	// error is then in waitErr); exit closes when the exit path finished.
	// Stop and Kill observe the exit through waitDone — os/exec forbids
	// concurrent Wait calls, so they must not Wait themselves (Bug №765).
	waitDone chan struct{}
	waitErr  error
	exit     chan struct{}

	// stopTimeout bounds each wait for process exit in Stop and Kill. Start
	// sets the production default; tests may shrink it.
	stopTimeout time.Duration

	// Restart tracking lives in Supervisor.restartTotals (session-only, not
	// persisted): the counter must survive instance changes, see Bug №770.
	healthFails   int
	healthLastOK  time.Time
	stopRequested bool // set when Stop()/Kill() is called intentionally

	// onUnhealthy is invoked when the health-check threshold is crossed.
	onUnhealthy func(fails int)
}

// InstanceState describes the lifecycle of a server instance.
type InstanceState string

const (
	StateStarting  InstanceState = "starting"
	StateRunning   InstanceState = "running"
	StateStopping  InstanceState = "stopping"
	StateStopped   InstanceState = "stopped"
	StateError     InstanceState = "error"
	StateUnhealthy InstanceState = "unhealthy"
)

// StatusInfo is a snapshot of a running instance for the panel.
type StatusInfo struct {
	Name         string        `json:"name"`
	State        string        `json:"state"`
	PID          int           `json:"pid"`
	Addr         string        `json:"addr"`
	ControlPort  uint16        `json:"control_port"`
	Uptime       time.Duration `json:"uptime"`
	MemMB        float64       `json:"mem_mb"`
	CPUPercent   float64       `json:"cpu_percent"`
	RestartCount int           `json:"restart_count"`
	HealthFails  int           `json:"health_fails"`
	HealthOK     bool          `json:"health_ok"`

	// Fields mirrored from the control port's `status` answer.
	MatchState  string  `json:"match_state,omitempty"`
	Tick        uint64  `json:"tick,omitempty"`
	TickRate    float64 `json:"tick_rate,omitempty"`
	Players     int     `json:"players,omitempty"`
	Ships       int     `json:"ships,omitempty"`
	Connections int     `json:"connections,omitempty"`
	Entities    int     `json:"entities,omitempty"`
}

// Supervisor manages server processes and their control-port clients.
type Supervisor struct {
	binPath    string
	profileDir string
	verbose    bool

	out    io.Writer
	errOut io.Writer

	mu        sync.RWMutex
	instances map[string]*Instance
	pending   map[string]*pendingRestart // auto-restarts waiting out their delay
	// stopIntents records an explicit Stop/Kill for a profile until an
	// explicit Start supersedes it. The instance-level stopRequested flag
	// cannot carry this: the monitor reads it once, and a stop that lands
	// between the instance's removal and the pending insert would be lost,
	// resurrecting the server. The exit path and the restart scheduler check
	// this under mu before claiming a pending restart.
	stopIntents map[string]bool
	// restartTotals counts every auto-restart a profile went through this
	// session. It survives instance changes (the limit must not reset with
	// each new process) and Status reports it as the restart count.
	restartTotals map[string]int

	// outMu serializes writes from the stdout/stderr pumps, the monitor and
	// the health/restart messages of every instance into the shared output.
	// SetOutput accepts an arbitrary io.Writer, which need not be
	// goroutine-safe.
	outMu sync.Mutex

	done      chan struct{} // closed by Close; stopped by the first Close call
	closeOnce sync.Once
}

// New creates a Supervisor. binPath is the default RFS server binary;
// profileDir holds profile definitions and runtime state.
func New(binPath, profileDir string, verbose bool) (*Supervisor, error) {
	if binPath != "" {
		if _, err := os.Stat(binPath); err != nil {
			return nil, fmt.Errorf("server binary not found: %w", err)
		}
	}
	return &Supervisor{
		binPath:       binPath,
		profileDir:    profileDir,
		verbose:       verbose,
		out:           os.Stdout,
		errOut:        os.Stderr,
		instances:     make(map[string]*Instance),
		pending:       make(map[string]*pendingRestart),
		stopIntents:   make(map[string]bool),
		restartTotals: make(map[string]int),
		done:          make(chan struct{}),
	}, nil
}

// SetOutput redirects the output of server processes started from now on.
// The interactive dashboard uses it to show server logs in its log pane.
// The writer may be called from several goroutines at once; the supervisor
// serializes those writes itself, so it need not be goroutine-safe.
func (s *Supervisor) SetOutput(out io.Writer) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if out == nil {
		out = io.Discard
	}
	s.out = out
	s.errOut = out
}

// Close shuts down all managed instances gracefully and cancels every
// auto-restart that is still waiting out its delay. It does not hold the
// supervisor lock while stopping (Bug №766): each stop can take two stop
// timeouts, and Status, List and Start must stay usable during a long
// shutdown.
func (s *Supervisor) Close() error {
	s.closeOnce.Do(func() { close(s.done) })
	s.markStopIntentAll()
	s.cancelPendingRestarts()

	s.mu.RLock()
	instances := make(map[string]*Instance, len(s.instances))
	for name, inst := range s.instances {
		instances[name] = inst
	}
	s.mu.RUnlock()

	var firstErr error
	for name, inst := range instances {
		inst.mu.Lock()
		inst.stopRequested = true
		inst.mu.Unlock()
		if err := inst.Stop(); err != nil && firstErr == nil {
			firstErr = fmt.Errorf("stopping %s: %w", name, err)
		}
	}
	return firstErr
}

// startLivenessGrace is how long Start waits for an immediate process exit
// before declaring the launch successful. Tests may lengthen it to make the
// failure path deterministic; a variable, not a constant, for that reason.
var startLivenessGrace = 50 * time.Millisecond

// checkControlPortFree refuses a profile whose control port is already taken.
//
// The bind it attempts is released at once: this is a probe, not a
// reservation, so the server's own bind still decides. But a conflict is
// named here, with the port, instead of surfacing as an opaque immediate exit
// after the process was already announced as started.
func checkControlPortFree(port uint16) error {
	if port == 0 {
		return nil
	}
	ln, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", port))
	if err != nil {
		return fmt.Errorf("control port %d is already in use: %w", port, err)
	}
	_ = ln.Close()
	return nil
}

// staleBinaryWarning names the trap of launching a binary older than the
// sources it was built from: the running server then lacks behaviour the code
// already has, and the difference looks like a protocol bug. (The Ping probe,
// 2026-12-21, looked broken until the day-old server.exe was rebuilt.)
//
// Heuristic on purpose: the newest *.rs or Cargo.toml under workDir against
// the binary's mtime. No git, no build-system knowledge; a rebuild clears it.
func staleBinaryWarning(binPath, workDir string) string {
	if workDir == "" {
		return ""
	}
	bin, err := os.Stat(binPath)
	if err != nil {
		return ""
	}
	newest := time.Time{}
	newestPath := ""
	_ = filepath.WalkDir(workDir, func(path string, d os.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		if d.IsDir() {
			switch d.Name() {
			case "target", ".git", "node_modules", "UPl", "Model":
				return filepath.SkipDir
			}
			return nil
		}
		name := d.Name()
		if !strings.HasSuffix(name, ".rs") && name != "Cargo.toml" {
			return nil
		}
		info, err := d.Info()
		if err != nil {
			return nil
		}
		if info.ModTime().After(newest) {
			newest = info.ModTime()
			newestPath = path
		}
		return nil
	})
	if newest.IsZero() || !newest.After(bin.ModTime()) {
		return ""
	}
	return fmt.Sprintf(
		"server binary %s (built %s) is older than %s (%s); rebuild before trusting a failure it cannot explain",
		binPath,
		bin.ModTime().Format(time.RFC3339),
		newestPath,
		newest.Format(time.RFC3339),
	)
}

// Start launches a server profile using the given profile.
//
// If an auto-restart for this profile is still sleeping in its delay
// window, it is cancelled first: an explicit start is the newer intent
// (Bug №774).
func (s *Supervisor) Start(name string, p *Profile) error {
	if err := ValidateProfileName(name); err != nil {
		return err
	}
	s.cancelPendingRestart(name)

	// The start lock is the cross-process ownership gate, shared with
	// StartDetached. Without it a detached server and a managed one could
	// both claim the profile: the managed start overwrote the detached PID
	// record, and when the managed instance exited its monitor deleted the
	// file the detached server still needed.
	lock, err := s.acquireStartLockWait(name, 2*time.Second)
	if err != nil {
		return err
	}
	defer lock.release()

	s.mu.Lock()
	defer s.mu.Unlock()

	// Close has the last word: a taken auto-restart may reach Start after
	// the supervisor was closed. Refusing here (under the same lock Close
	// takes for its instance snapshot) guarantees no server is registered
	// after Close finished shutting things down.
	select {
	case <-s.done:
		return fmt.Errorf("supervisor is closed")
	default:
	}

	if _, exists := s.instances[name]; exists {
		return fmt.Errorf("profile %q is already running", name)
	}
	// The PID file is the shared ownership record: it covers a detached
	// server started by a previous CLI run (or another supervisor process).
	// Starting over it would create a second server for one profile.
	if info, err := s.ReadPID(name); err == nil {
		return fmt.Errorf("profile %q is already running (pid %d)", name, info.PID)
	}
	s.removeStalePIDLocked(name)

	binPath := p.BinPath
	if binPath == "" {
		binPath = s.binPath
	}
	if binPath == "" {
		return fmt.Errorf("no server binary specified for profile %q", name)
	}

	// A taken control port lets the server die on bind, and the operator
	// sees a generic immediate-exit error instead of the reason (the
	// acceptance profile, 2026-12-21: an orphan server held 7778).
	if err := checkControlPortFree(p.ControlPort); err != nil {
		return err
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
	if len(p.Env) > 0 {
		cmd.Env = mergeEnv(os.Environ(), p.Env)
	}

	// Output goes through line pumps that are exec's own writers: exec then
	// owns the pipes, so cmd.Wait does not close them before the output was
	// drained. With StdoutPipe, Wait-before-pumps could discard lines that
	// were still buffered in the pipe. WaitDelay still bounds the wait when a
	// grandchild inherits the pipe and keeps it open: a dead server must be
	// reaped anyway (Bug №765).
	//
	// Every writer below shares outMu: the pumps, the monitor and the
	// health/restart messages all write into the same (arbitrary) output.
	out := &lockedWriter{mu: &s.outMu, w: s.out}
	errOut := &lockedWriter{mu: &s.outMu, w: s.errOut}
	if warning := staleBinaryWarning(binPath, cmd.Dir); warning != "" {
		fmt.Fprintf(out, "[supervisor] WARNING: %s\n", warning)
	}
	inst := &Instance{
		Profile:     *p,
		Cmd:         cmd,
		State:       StateRunning,
		stopTimeout: 30 * time.Second,
		waitDone:    make(chan struct{}),
		exit:        make(chan struct{}),
	}
	inst.outPump = &instancePump{inst: inst, dst: out, prefix: "[stdout] "}
	inst.errPump = &instancePump{inst: inst, dst: errOut, prefix: "[stderr] "}
	cmd.Stdout = inst.outPump
	cmd.Stderr = inst.errPump
	cmd.WaitDelay = outputWaitDelay

	if err := cmd.Start(); err != nil {
		return fmt.Errorf("starting server process: %w", err)
	}
	// A start that actually launched is the newer intent than a Stop and
	// supersedes the recorded stop intent. It happens under s.mu before the
	// instance is registered: a concurrent Stop is ordered either before it
	// (the start wins) or after it (Stop blocks on s.mu, then sees the new
	// instance and stops it). A start that was refused (already running, no
	// binary, port busy) keeps the intent: it changed nothing, and dropping
	// the stop there could let the exit path resurrect a stopping server.
	delete(s.stopIntents, name)
	inst.Proc = cmd.Process
	inst.PID = cmd.Process.Pid
	inst.StartTime = time.Now()
	s.instances[name] = inst
	if err := s.writePID(name, PIDInfo{
		PID:       inst.PID,
		LogFile:   s.LogFile(name),
		StartedAt: inst.StartTime,
	}); err != nil {
		// The process is alive but untrackable: clean it up instead of
		// reporting a started server whose PID nobody recorded.
		delete(s.instances, name)
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
		return fmt.Errorf("writing PID file for %q: %w", name, err)
	}

	// The monitor goroutine owns cmd.Wait — exactly one goroutine may call
	// it, and Stop/Kill observe the result through waitDone instead. The
	// old exit path never called Wait: it only watched the pipes for EOF,
	// so a dead server whose pipe was still held (say, by a grandchild
	// that inherited the handle) stayed "running" forever (Bug №765).
	profile := *p
	// onUnhealthy is read under inst.mu by noteHealthFailure, so it is
	// written under the same lock. The unlocked write was a latent data race
	// on the field's documented guard: today every external reader reaches
	// the instance through Start's s.mu critical section, but the health
	// watcher, the monitor and any future caller must be able to rely on the
	// inst.mu discipline alone (Bug №378).
	inst.mu.Lock()
	inst.onUnhealthy = func(fails int) {
		s.restartUnhealthy(name, profile, inst, out, fails)
	}
	inst.mu.Unlock()
	go inst.monitor(s, name, profile, out)
	go inst.healthWatch(profile)

	if s.verbose {
		fmt.Fprintf(out, "[supervisor] started profile %q (pid %d)\n", name, inst.PID)
	}

	// cmd.Start only proves the process was created. If it died at once with
	// an error, report that instead of a success the caller never had. A
	// clean immediate exit is legitimate (short-lived helpers, tests) and
	// stays a success; the monitor owns the exit path either way.
	select {
	case <-inst.waitDone:
		if err := immediateExitError(inst, name); err != nil {
			return err
		}
	case <-time.After(startLivenessGrace):
		// The wait above can time out while the process is already gone:
		// cmd.Wait also waits for the output pipes, and a grandchild that
		// inherited them keeps them open (WaitDelay only bounds that). The
		// process liveness is the fact available now; the exit status may
		// follow later. Reporting "started" here would be the lie the old
		// exit path told for a whole session (Bug №765).
		if inst.Proc != nil && !processAlive(inst.PID) {
			select {
			case <-inst.waitDone:
			case <-time.After(startLivenessGrace):
				return fmt.Errorf(
					"server for profile %q exited immediately (pid %d is gone, exit status not yet available)",
					name, inst.PID,
				)
			}
			if err := immediateExitError(inst, name); err != nil {
				return err
			}
		}
	}
	return nil
}

// immediateExitError turns a process exit observed during Start into the error
// the caller should see, or nil for a legitimate clean exit.
func immediateExitError(inst *Instance, name string) error {
	inst.mu.RLock()
	waitErr := inst.waitErr
	inst.mu.RUnlock()
	if waitErr != nil {
		return fmt.Errorf("server for profile %q exited immediately: %w", name, waitErr)
	}
	return nil
}

// ErrNotRunning marks Stop/Kill calls for a profile that has neither a
// managed instance nor an auto-restart waiting to launch one. Callers with a
// detached-server fallback use errors.Is to tell that apart from a real
// failure.
var ErrNotRunning = errors.New("not running")

// requestStop records the operator's stop intent for a profile under s.mu.
// The intent outlives the instance on purpose: Stop may run exactly in the
// window where the monitor has already removed the instance but has not yet
// inserted the pending restart, and that restart must still see the stop.
// An explicit Start clears it (a newer intent).
func (s *Supervisor) requestStop(name string) {
	s.mu.Lock()
	s.stopIntents[name] = true
	s.mu.Unlock()
}

// markStopIntentAll records a stop intent for every profile that has a live
// instance or a sleeping restart. StopAll, KillAll and Close call it before
// cancelling, so a restart inserted concurrently is suppressed too.
func (s *Supervisor) markStopIntentAll() {
	s.mu.Lock()
	for name := range s.instances {
		s.stopIntents[name] = true
	}
	for name := range s.pending {
		s.stopIntents[name] = true
	}
	s.mu.Unlock()
}

// stopIntentSet reports whether an explicit stop is on record for a profile.
// Callers that need the answer together with other supervisor state read
// s.stopIntents directly under s.mu.
func (s *Supervisor) stopIntentSet(name string) bool {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.stopIntents[name]
}

// Stop gracefully stops a profile by sending the control `stop` command
// with delay 0, then waiting for the process to exit. If a scheduled
// auto-restart is sleeping for this profile, it is cancelled instead: the
// server is not running, and a stop must mean it does not come back
// (Bug №774).
func (s *Supervisor) Stop(name string) error {
	s.requestStop(name)
	s.mu.RLock()
	inst, ok := s.instances[name]
	pend := s.pending[name]
	s.mu.RUnlock()
	if ok {
		return inst.Stop()
	}
	if pend != nil {
		return s.handlePendingRestart(name, pend, func(i *Instance) error { return i.Stop() })
	}
	return fmt.Errorf("profile %q is %w", name, ErrNotRunning)
}

// StopAll gracefully stops all running instances and cancels pending
// auto-restarts.
func (s *Supervisor) StopAll() error {
	s.markStopIntentAll()
	s.cancelPendingRestarts()
	s.mu.RLock()
	instances := make([]*Instance, 0, len(s.instances))
	for _, inst := range s.instances {
		instances = append(instances, inst)
	}
	s.mu.RUnlock()

	var firstErr error
	for _, inst := range instances {
		inst.mu.Lock()
		inst.stopRequested = true
		inst.mu.Unlock()
		if err := inst.Stop(); err != nil && firstErr == nil {
			firstErr = err
		}
	}
	return firstErr
}

// Kill immediately kills a profile's process. A scheduled auto-restart is
// cancelled the same way Stop cancels it.
func (s *Supervisor) Kill(name string) error {
	s.requestStop(name)
	s.mu.RLock()
	inst, ok := s.instances[name]
	pend := s.pending[name]
	s.mu.RUnlock()
	if ok {
		return inst.Kill()
	}
	if pend != nil {
		return s.handlePendingRestart(name, pend, func(i *Instance) error { return i.Kill() })
	}
	return fmt.Errorf("profile %q is %w", name, ErrNotRunning)
}

// KillAll immediately kills all running instances and cancels pending
// auto-restarts.
func (s *Supervisor) KillAll() error {
	s.markStopIntentAll()
	s.cancelPendingRestarts()
	s.mu.RLock()
	instances := make([]*Instance, 0, len(s.instances))
	for _, inst := range s.instances {
		instances = append(instances, inst)
	}
	s.mu.RUnlock()

	var firstErr error
	for _, inst := range instances {
		inst.mu.Lock()
		inst.stopRequested = true
		inst.mu.Unlock()
		if err := inst.Kill(); err != nil && firstErr == nil {
			firstErr = err
		}
	}
	return firstErr
}

// IsRunning returns true if the profile is running.
func (s *Supervisor) IsRunning(name string) bool {
	s.mu.RLock()
	defer s.mu.RUnlock()
	inst, ok := s.instances[name]
	if !ok {
		return false
	}
	inst.mu.RLock()
	defer inst.mu.RUnlock()
	return inst.State == StateRunning || inst.State == StateStarting
}

// List returns all profile names currently managed.
func (s *Supervisor) List() []string {
	s.mu.RLock()
	defer s.mu.RUnlock()
	names := make([]string, 0, len(s.instances))
	for name := range s.instances {
		names = append(names, name)
	}
	return names
}

// Status returns detailed status for a profile.
func (s *Supervisor) Status(name string) (StatusInfo, error) {
	s.mu.RLock()
	inst, ok := s.instances[name]
	s.mu.RUnlock()
	if !ok {
		return StatusInfo{}, fmt.Errorf("profile %q is not running", name)
	}

	inst.mu.RLock()
	state := string(inst.State)
	pid := inst.PID
	startTime := inst.StartTime
	controlPort := inst.Profile.ControlPort
	tokenFile := inst.Profile.TokenFile
	healthInterval := inst.Profile.HealthCheckInterval
	healthFails := inst.healthFails
	healthLastOK := inst.healthLastOK
	inst.mu.RUnlock()

	// The restart counter is per profile, not per instance: it must survive
	// every instance change, so it is read from the supervisor map (№770).
	s.mu.RLock()
	restartCount := s.restartTotals[name]
	s.mu.RUnlock()

	info := StatusInfo{
		Name:         name,
		State:        state,
		PID:          pid,
		ControlPort:  controlPort,
		Uptime:       time.Since(startTime),
		RestartCount: restartCount,
		HealthFails:  healthFails,
		// Unknown is not healthy: before the first successful check the
		// answer is false, not a hopeful true.
		HealthOK: healthOK(healthLastOK, healthInterval),
	}

	// Memory and CPU via OS-specific reading.
	if mem, cpu := readProcessMetrics(pid); mem > 0 || cpu > 0 {
		info.MemMB = mem
		info.CPUPercent = cpu
	}

	// Query the control port for the live server status if we know the port.
	if controlPort > 0 {
		if data, err := inst.healthQuery(controlPort, tokenFile); err == nil {
			applyStatusData(&info, data)
		}
		// healthQuery just updated the counters; report the post-query
		// values, not the snapshot taken before the check.
		inst.mu.RLock()
		info.HealthFails = inst.healthFails
		info.HealthOK = healthOK(inst.healthLastOK, inst.Profile.HealthCheckInterval)
		inst.mu.RUnlock()
	}

	return info, nil
}

// healthOK reports whether the last successful health check is recent enough
// to call the server healthy. The freshness window follows the configured
// check interval (three missed checks), so a 200 ms interval does not keep
// claiming "healthy" for 30 seconds. A zero timestamp means "never checked"
// and is not healthy.
func healthOK(lastOK time.Time, interval time.Duration) bool {
	if lastOK.IsZero() {
		return false
	}
	if interval <= 0 {
		interval = 10 * time.Second
	}
	return time.Since(lastOK) < 3*interval
}

// applyStatusData copies the control port's status answer into info.
func applyStatusData(info *StatusInfo, data map[string]interface{}) {
	if s, ok := data["state"].(string); ok && s != "" {
		info.State = s
	}
	if s, ok := data["match_state"].(string); ok {
		info.MatchState = s
	}
	if s, ok := data["addr"].(string); ok && s != "" {
		info.Addr = s
	}
	if v, ok := data["tick"].(float64); ok {
		info.Tick = uint64(v)
	}
	if v, ok := data["tick_rate"].(float64); ok {
		info.TickRate = v
	}
	if v, ok := data["players"].(float64); ok {
		info.Players = int(v)
	}
	if v, ok := data["ships"].(float64); ok {
		info.Ships = int(v)
	}
	if v, ok := data["connections"].(float64); ok {
		info.Connections = int(v)
	}
	if v, ok := data["entities"].(float64); ok {
		info.Entities = int(v)
	}
}

// StatusAll returns status for all running instances. It snapshots the
// names first and releases the supervisor lock: Status performs slow
// control-port queries, and holding the lock across them blocked Start and
// Stop — and the recursive read lock deadlocked against any queued writer
// (Bug №780).
func (s *Supervisor) StatusAll() map[string]StatusInfo {
	s.mu.RLock()
	names := make([]string, 0, len(s.instances))
	for name := range s.instances {
		names = append(names, name)
	}
	s.mu.RUnlock()

	out := make(map[string]StatusInfo, len(names))
	for _, name := range names {
		if info, err := s.Status(name); err == nil {
			out[name] = info
		}
	}
	return out
}

// Exec runs a control command on a profile's control port and prints the
// response to stdout.
//
// Bug №789: this used to look only at `s.instances` — the profiles managed
// by this very process. A CLI invocation is a fresh one-shot process whose
// instance map is always empty, while `start` leaves a detached server
// behind, so a perfectly live server was unreachable: every `exec` answered
// `profile "…" is not running` while status/health/metrics saw it fine
// through the control-port fallback. The command now goes through
// ExecCommand, which falls back to the profile's control port when no
// managed instance exists — the same path the dashboard's control commands
// use. For a managed instance the behaviour is unchanged: that is
// `inst.Exec`'s own implementation (ExecCommand + one JSON line).
func (s *Supervisor) Exec(name, command string, cmdArgs []string) error {
	data, err := s.ExecCommand(name, command, cmdArgs)
	if err != nil {
		return err
	}
	out, err := json.Marshal(data)
	if err != nil {
		return err
	}
	fmt.Println(string(out))
	return nil
}

// ExecCommand runs a control command and returns the parsed response data.
// It uses a managed instance when the profile is running in this process and
// otherwise falls back to the profile's control port.
func (s *Supervisor) ExecCommand(name, command string, cmdArgs []string) (map[string]interface{}, error) {
	s.mu.RLock()
	inst, ok := s.instances[name]
	s.mu.RUnlock()
	if ok {
		return inst.ExecCommand(command, cmdArgs)
	}

	store, err := NewStore(s.profileDir)
	if err != nil {
		return nil, err
	}
	p, err := store.Load(name)
	if err != nil {
		return nil, fmt.Errorf("profile %q not found: %w", name, err)
	}
	return CommandOnProfile(&p, command, cmdArgs)
}

// ExecAll runs a control command on all running profiles. It returns the
// per-profile errors and prints nothing: printing would pour raw JSON onto
// the dashboard's fullscreen TUI (Bug №778).
//
// Bug №841: also target detached profiles reachable through control ports, so
// dashboard-wide commands (e.g. say-all) do not silently skip live servers that
// are not managed by this process instance.
func (s *Supervisor) ExecAll(command string, cmdArgs []string) map[string]error {
	s.mu.RLock()
	instances := make(map[string]*Instance, len(s.instances))
	for k, v := range s.instances {
		instances[k] = v
	}
	s.mu.RUnlock()

	results := make(map[string]error, len(instances))
	for name, inst := range instances {
		_, results[name] = inst.ExecCommand(command, cmdArgs)
	}

	store, err := NewStore(s.profileDir)
	if err != nil {
		return results
	}
	names, err := store.List()
	if err != nil {
		return results
	}
	for _, name := range names {
		if _, ok := instances[name]; ok {
			continue
		}
		// Only profiles that are actually running are targeted: a stored
		// but stopped profile is not a failure. A running detached profile
		// whose command fails must surface that error, though (the old code
		// silently dropped it by recording only successes).
		if _, err := s.ReadPID(name); err != nil {
			continue
		}
		_, results[name] = s.ExecCommand(name, command, cmdArgs)
	}
	return results
}

// Watch streams a profile's combined output to the given writer until
// the process exits or the context is cancelled.
func (s *Supervisor) Watch(name string, w io.Writer) error {
	s.mu.RLock()
	inst, ok := s.instances[name]
	s.mu.RUnlock()
	if !ok {
		return fmt.Errorf("profile %q is not running", name)
	}
	return inst.Watch(w)
}

// Restart restarts a profile: stop it if it is running, wait until the exit
// path has removed the instance, then start it again from the given profile.
// A stopped profile is simply started — "restart" of something that is not
// running is a start, not an error (Bug №773).
func (s *Supervisor) Restart(name string, p *Profile) error {
	s.mu.RLock()
	_, running := s.instances[name]
	s.mu.RUnlock()
	if !running {
		// A detached server is the other owner of the profile: stop it
		// through its control port before starting a managed instance,
		// otherwise the new start would leave its PID record orphaned.
		if _, err := s.ReadPID(name); err == nil {
			if err := s.StopDetached(p, 30*time.Second); err != nil {
				return err
			}
		} else {
			s.RemoveStalePID(name)
		}
		return s.Start(name, p)
	}
	if err := s.Stop(name); err != nil {
		return err
	}
	// Stop returns once cmd.Wait has returned; the exit path then removes
	// the instance after the pipes drain. Wait for that instead of guessing
	// a fixed delay, which raced the removal and could fail Start with
	// "already running" (Bug №773).
	deadline := time.Now().Add(15 * time.Second)
	for {
		s.mu.RLock()
		_, exists := s.instances[name]
		pend := s.pending[name]
		s.mu.RUnlock()
		if !exists && pend == nil {
			break
		}
		if time.Now().After(deadline) {
			return fmt.Errorf("profile %q did not stop within %s", name, 15*time.Second)
		}
		time.Sleep(50 * time.Millisecond)
	}
	return s.Start(name, p)
}

// instanceWatcher is one Watch consumer: a buffered line channel plus a
// done channel that is closed when the watcher stops reading (writer failure
// or a consumer that fell too far behind), so a stalled consumer cannot block
// the pumps forever.
type instanceWatcher struct {
	ch   chan string
	done chan struct{}
	once sync.Once
}

// stop closes done exactly once. Both Watch and deliver may call it.
func (w *instanceWatcher) stop() {
	w.once.Do(func() { close(w.done) })
}

// pendingRestart is an auto-restart waiting out its delay. It can be
// cancelled (Stop or Start during the window, Bug №774) and reports through
// done when it has given up its claim on the profile name.
type pendingRestart struct {
	cancel chan struct{}
	done   chan struct{}
	once   sync.Once
	// taken is set when the restart has left the delay window and is
	// launching. It is atomic because it is read both under the supervisor
	// lock and from Stop/Start helpers that must not hold it while waiting.
	taken atomic.Bool
}

// Cancel aborts the delayed wait. After the wait already fired it has no
// effect.
func (p *pendingRestart) Cancel() {
	p.once.Do(func() { close(p.cancel) })
}

// lockedWriter serializes writes from several goroutines to one underlying
// writer. SetOutput accepts any io.Writer, so the supervisor cannot assume
// the writer itself is goroutine-safe.
type lockedWriter struct {
	mu *sync.Mutex
	w  io.Writer
}

func (l *lockedWriter) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.w.Write(p)
}

// outputWaitDelay bounds how long cmd.Wait keeps waiting for the output pipe
// after the process exited. It only matters when something else inherited the
// pipe and keeps it open (a grandchild): the normal case drains completely
// well before it, and 2 s stays far below the reap deadlines callers use.
const outputWaitDelay = 2 * time.Second

// instancePump turns one process stream into complete lines and fans them
// out. It is handed to exec.Cmd as Stdout/Stderr: exec's copier owns the pipe,
// so cmd.Wait waits for the output before closing it (the documented contract
// for non-*os.File writers), and WaitDelay bounds that wait for a pipe held by
// an inherited handle (Bug №765).
type instancePump struct {
	inst    *Instance
	dst     io.Writer
	prefix  string
	partial []byte
}

// Write buffers the chunk and delivers every complete line. It never fails:
// a writer error would make exec report the server's exit as an I/O error.
func (p *instancePump) Write(b []byte) (int, error) {
	p.partial = append(p.partial, b...)
	for {
		i := bytes.IndexByte(p.partial, '\n')
		if i < 0 {
			break
		}
		line := string(p.partial[:i+1])
		p.partial = p.partial[i+1:]
		p.inst.deliver(p.dst, p.prefix+line)
	}
	return len(b), nil
}

// flush delivers a trailing line that ended without a newline. It runs after
// cmd.Wait returned, so no more writes can arrive.
func (p *instancePump) flush() {
	if len(p.partial) == 0 {
		return
	}
	line := string(p.partial) + "\n"
	p.partial = nil
	p.inst.deliver(p.dst, p.prefix+line)
}

// deliver writes one output line to the instance's main output and to every
// registered watcher.
func (inst *Instance) deliver(dst io.Writer, line string) {
	fmt.Fprint(dst, line)
	inst.mu.RLock()
	watchers := make([]*instanceWatcher, len(inst.watchers))
	copy(watchers, inst.watchers)
	inst.mu.RUnlock()
	for _, w := range watchers {
		select {
		case w.ch <- line:
		case <-w.done:
		default:
			// The consumer stopped reading (its buffer is full and it is
			// not draining). Drop this watcher instead of blocking the
			// pump: a stuck Watch writer must never stall the server's
			// output pipeline.
			w.stop()
		}
	}
}

// Stop gracefully stops the instance via the control port, then waits for
// the process to exit. If the server ignores the stop command, the kill
// fallback the Stop comment always promised actually happens now
// (Bug №777); a hung server is stopped, not waited on for 30 seconds.
// A process that died because Stop killed it reports "exit status 1" from
// cmd.Wait — that is the expected outcome of the kill, not a stop failure.
func (inst *Instance) Stop() error {
	inst.mu.Lock()
	inst.State = StateStopping
	inst.stopRequested = true
	limit := inst.stopTimeout
	inst.mu.Unlock()

	// Try graceful stop via control port.
	_ = inst.execControl("stop", []string{"0"})
	err := inst.waitExit(limit)
	if errors.Is(err, errWaitTimeout) {
		inst.mu.RLock()
		proc := inst.Proc
		inst.mu.RUnlock()
		if proc != nil {
			_ = proc.Kill()
			if err := inst.waitExit(limit); errors.Is(err, errWaitTimeout) {
				inst.mu.RLock()
				pid := inst.PID
				inst.mu.RUnlock()
				return fmt.Errorf("timed out waiting for process %d to exit", pid)
			}
			return nil
		}
		inst.mu.RLock()
		pid := inst.PID
		inst.mu.RUnlock()
		return fmt.Errorf("timed out waiting for process %d to exit", pid)
	}
	if err != nil {
		return fmt.Errorf("process wait: %w", err)
	}
	return nil
}

// Kill immediately terminates the process. Killing an already-dead process
// is not an error — waitExit decides whether the instance is gone — and an
// instance registered without a real process stops cleanly instead of
// panicking on a nil Proc (Bug №777). The "exit status" of the killed
// process is the expected outcome of the kill, not an error.
func (inst *Instance) Kill() error {
	inst.mu.Lock()
	inst.State = StateStopping
	inst.stopRequested = true
	limit := inst.stopTimeout
	proc := inst.Proc
	pid := inst.PID
	inst.mu.Unlock()
	if proc == nil {
		inst.mu.Lock()
		inst.State = StateStopped
		inst.mu.Unlock()
		return nil
	}
	_ = proc.Kill()
	if err := inst.waitExit(limit); errors.Is(err, errWaitTimeout) {
		return fmt.Errorf("timed out waiting for process %d to exit", pid)
	}
	return nil
}

// errWaitTimeout marks that the process did not exit within the wait limit.
var errWaitTimeout = errors.New("timed out waiting for the process to exit")

// waitExit waits until the single cmd.Wait goroutine reports the exit. It
// never calls cmd.Wait itself: os/exec forbids concurrent Wait calls
// (Bug №765), so Stop and Kill observe the exit through waitDone.
func (inst *Instance) waitExit(timeout time.Duration) error {
	if inst.Cmd == nil {
		// Registered without a real process (tests, mock instances).
		inst.mu.Lock()
		inst.State = StateStopped
		inst.mu.Unlock()
		return nil
	}
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	select {
	case <-inst.waitDone:
		inst.mu.RLock()
		err := inst.waitErr
		inst.mu.RUnlock()
		return err
	case <-timer.C:
		return errWaitTimeout
	}
}

// ExecCommand sends one control command and returns the parsed response.
func (inst *Instance) ExecCommand(command string, cmdArgs []string) (map[string]interface{}, error) {
	inst.mu.RLock()
	p := inst.Profile
	inst.mu.RUnlock()
	return CommandOnProfile(&p, command, cmdArgs)
}

// Exec sends a single control command and prints the response.
func (inst *Instance) Exec(command string, cmdArgs []string) error {
	data, err := inst.ExecCommand(command, cmdArgs)
	if err != nil {
		return err
	}
	out, _ := json.Marshal(data)
	fmt.Println(string(out))
	return nil
}

// Watch streams a copy of the instance's combined output to w until the
// process exits. The pumps stay the only readers of the pipes — two readers
// on one pipe would race for bytes (Bug №768) — so Watch subscribes to the
// same lines they deliver. A consumer that stops draining is dropped by the
// pumps; this loop notices through done and reports the loss instead of
// hanging forever in a write.
func (inst *Instance) Watch(w io.Writer) error {
	wch := &instanceWatcher{ch: make(chan string, 256), done: make(chan struct{})}
	inst.mu.Lock()
	// The monitor clears the watcher list and closes the channels when the
	// instance exits. Registering after that would wait on a channel nobody
	// closes any more, so a finished instance is refused.
	exited := inst.State == StateStopped
	select {
	case <-inst.waitDone:
		exited = true
	default:
	}
	if exited {
		inst.mu.Unlock()
		return fmt.Errorf("instance has already exited")
	}
	inst.watchers = append(inst.watchers, wch)
	inst.mu.Unlock()
	defer func() {
		wch.stop()
		inst.mu.Lock()
		for i, x := range inst.watchers {
			if x == wch {
				inst.watchers = append(inst.watchers[:i], inst.watchers[i+1:]...)
				break
			}
		}
		inst.mu.Unlock()
	}()
	for {
		select {
		case line, ok := <-wch.ch:
			if !ok {
				return nil
			}
			if _, err := io.WriteString(w, line); err != nil {
				return err
			}
		case <-wch.done:
			return errWatcherStalled
		}
	}
}

// errWatcherStalled reports that a Watch consumer fell behind and the pumps
// dropped it rather than blocking the server's output.
var errWatcherStalled = errors.New("watch consumer is too slow; output was dropped")

// monitor owns cmd.Wait — exactly one goroutine may call it — and then runs
// the exit path: final state, supervisor bookkeeping, and the auto-restart
// decision. cmd.Wait returns only after exec's output copiers finished (or
// WaitDelay closed a pipe held by an inherited handle), so the pumps have
// drained by then; their trailing partial lines are flushed before the
// watchers are cut off. The old exit path skipped cmd.Wait entirely and only
// watched the pipes for EOF, so a dead server whose pipe was still held by an
// inherited handle was never reaped (Bug №765).
func (inst *Instance) monitor(s *Supervisor, name string, profile Profile, out io.Writer) {
	waitErr := inst.Cmd.Wait()
	inst.outPump.flush()
	inst.errPump.flush()

	inst.mu.Lock()
	inst.waitErr = waitErr
	inst.mu.Unlock()
	close(inst.waitDone)

	inst.mu.Lock()
	watchers := inst.watchers
	inst.watchers = nil
	stopRequested := inst.stopRequested
	inst.State = StateStopped
	exitInfo := ""
	if inst.Cmd.ProcessState != nil {
		exitInfo = fmt.Sprintf(", exit %d", inst.Cmd.ProcessState.ExitCode())
	}
	inst.mu.Unlock()
	for _, w := range watchers {
		close(w.ch)
	}

	fmt.Fprintf(out, "[supervisor] profile %q exited%s\n", name, exitInfo)

	s.mu.Lock()
	delete(s.instances, name)
	s.mu.Unlock()
	// Not os.Remove: a restart may already have replaced the record with a
	// fresh one, and deleting that would orphan the new server. Under the
	// start lock the removal only happens if the record is still stale.
	s.RemoveStalePID(name)
	close(inst.exit)

	if !stopRequested && profile.AutoRestart {
		s.scheduleRestart(name, profile, inst, out)
	}
}

// scheduleRestart waits out the restart delay and starts the profile again.
// The wait is cancellable, so a Stop or Start during the delay window wins
// (Bug №774) instead of the server coming back anyway. The restart counter
// is kept in Supervisor.restartTotals and is cumulative per profile: a
// per-instance counter would reset with every restart, turning MaxRestarts
// into a per-process limit — that is, no limit at all (Bug №770).
func (s *Supervisor) scheduleRestart(name string, profile Profile, inst *Instance, out io.Writer) {
	select {
	case <-s.done:
		return
	default:
	}
	s.mu.RLock()
	attempts := s.restartTotals[name]
	s.mu.RUnlock()
	if profile.MaxRestarts > 0 && attempts >= profile.MaxRestarts {
		fmt.Fprintf(out, "[supervisor] %q reached the restart limit (%d)\n", name, profile.MaxRestarts)
		return
	}
	delay := profile.RestartDelay
	if delay <= 0 {
		delay = 5 * time.Second
	}

	pend := &pendingRestart{cancel: make(chan struct{}), done: make(chan struct{})}
	s.mu.Lock()
	// The stop intent is checked under the same lock that inserts the
	// pending entry: Stop either set it before this check (restart is
	// suppressed) or reads the pending entry afterwards and cancels it.
	if s.stopIntents[name] {
		s.mu.Unlock()
		fmt.Fprintf(out, "[supervisor] pending restart of %q cancelled by stop\n", name)
		return
	}
	s.pending[name] = pend
	s.mu.Unlock()
	defer func() {
		s.mu.Lock()
		if s.pending[name] == pend {
			delete(s.pending, name)
		}
		s.mu.Unlock()
		close(pend.done)
	}()

	fmt.Fprintf(out, "[supervisor] restarting %q in %s (attempt %d)\n", name, delay, attempts+1)
	select {
	case <-time.After(delay):
	case <-pend.cancel:
		fmt.Fprintf(out, "[supervisor] pending restart of %q cancelled\n", name)
		return
	}

	s.mu.Lock()
	if _, exists := s.instances[name]; exists {
		s.mu.Unlock()
		return
	}
	if s.pending[name] != pend {
		s.mu.Unlock()
		return
	}
	// A stop that arrived while this restart was sleeping: the timer select
	// may have won over the cancel, and the intent must not be lost to that
	// race either.
	if s.stopIntents[name] {
		s.mu.Unlock()
		fmt.Fprintf(out, "[supervisor] pending restart of %q cancelled by stop\n", name)
		return
	}
	select {
	case <-s.done:
		// Closed while this restart was sleeping/taking: Start would
		// refuse anyway; bail out without counting an attempt.
		s.mu.Unlock()
		return
	default:
	}
	// Last chance for a Stop/Start that cancelled this restart while it was
	// sleeping: the select above may already have chosen the timer, and the
	// cancel must not be lost to that race (Bug: cancel window).
	select {
	case <-pend.cancel:
		s.mu.Unlock()
		fmt.Fprintf(out, "[supervisor] pending restart of %q cancelled\n", name)
		return
	default:
	}
	pend.taken.Store(true)
	s.restartTotals[name]++
	s.mu.Unlock()

	if err := s.Start(name, &profile); err != nil {
		fmt.Fprintf(out, "[supervisor] restart of %q failed: %v\n", name, err)
	}
}

// cancelPendingRestart is used by Start: an explicit start supersedes a
// sleeping auto-restart. Taken restarts are left alone — their owner is
// inside Start right now, and waiting on them would deadlock.
func (s *Supervisor) cancelPendingRestart(name string) {
	s.mu.RLock()
	pend := s.pending[name]
	s.mu.RUnlock()
	if pend == nil || pend.taken.Load() {
		return
	}
	pend.Cancel()
	select {
	case <-pend.done:
	case <-time.After(2 * time.Second):
	}
}

// cancelPendingRestarts cancels every sleeping auto-restart (Close,
// StopAll, KillAll).
func (s *Supervisor) cancelPendingRestarts() {
	s.mu.RLock()
	pendings := make([]*pendingRestart, 0, len(s.pending))
	for _, pend := range s.pending {
		pendings = append(pendings, pend)
	}
	s.mu.RUnlock()
	for _, pend := range pendings {
		if pend.taken.Load() {
			continue
		}
		pend.Cancel()
		select {
		case <-pend.done:
		case <-time.After(2 * time.Second):
		}
	}
}

// handlePendingRestart resolves a Stop/Kill aimed at a profile whose
// instance is gone but whose auto-restart is still pending: cancel it — or,
// if a new instance is already launching, stop that one (Bug №774).
func (s *Supervisor) handlePendingRestart(name string, pend *pendingRestart, stop func(*Instance) error) error {
	if pend.taken.Load() {
		return s.stopRestarted(name, stop)
	}
	pend.Cancel()
	select {
	case <-pend.done:
	case <-time.After(2 * time.Second):
	}
	// Cancel does not stop a restart that already claimed the profile
	// between the check above and Cancel: it is launching an instance now,
	// and a stop must still win over it.
	if pend.taken.Load() {
		return s.stopRestarted(name, stop)
	}
	return nil
}

// stopRestarted waits briefly for the instance of a taken restart and stops
// it. The wait is bounded: the restart may fail to start (then there is
// nothing to stop) or take longer than the caller is willing to wait.
func (s *Supervisor) stopRestarted(name string, stop func(*Instance) error) error {
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		s.mu.RLock()
		inst, ok := s.instances[name]
		s.mu.RUnlock()
		if ok {
			return stop(inst)
		}
		time.Sleep(50 * time.Millisecond)
	}
	return fmt.Errorf("restart of %q is already in progress; the new instance was not stopped", name)
}

// healthWatch periodically queries the control port of a running instance
// through the same counters the on-demand Status queries use. The old code
// stored HealthCheckInterval and never checked anything with it: nothing
// ever marked an instance unhealthy (Bug №776).
func (inst *Instance) healthWatch(profile Profile) {
	if profile.ControlPort == 0 {
		return
	}
	interval := profile.HealthCheckInterval
	if interval <= 0 {
		interval = 10 * time.Second
	}
	ticker := time.NewTicker(interval)
	defer ticker.Stop()
	for {
		select {
		case <-inst.exit:
			return
		case <-ticker.C:
			_, _ = inst.healthQuery(profile.ControlPort, profile.TokenFile)
		}
	}
}

// healthQuery asks the control port for `status` and updates the health
// counters. A token that cannot be read is a configuration problem, not
// evidence about the server's health, so it does not count as a failure
// (Bug №772); only failures to reach the control port or to get an answer
// do.
func (inst *Instance) healthQuery(controlPort uint16, tokenFile string) (map[string]interface{}, error) {
	token, err := readToken(tokenFile)
	if err != nil {
		return nil, err
	}
	c, err := dialControl(controlPort)
	if err != nil {
		inst.noteHealthFailure()
		return nil, err
	}
	defer c.Close()
	data, err := queryStatus(c, token)
	if err != nil {
		inst.noteHealthFailure()
		return nil, err
	}
	inst.noteHealthSuccess()
	return data, nil
}

// noteHealthFailure counts one failed health check and, when the threshold
// is reached, marks the instance unhealthy and calls onUnhealthy.
func (inst *Instance) noteHealthFailure() {
	inst.mu.Lock()
	inst.healthFails++
	fails := inst.healthFails
	threshold := inst.Profile.HealthCheckFailures
	if threshold <= 0 {
		threshold = 3
	}
	crossed := fails == threshold
	if crossed && (inst.State == StateRunning || inst.State == StateStarting) {
		inst.State = StateUnhealthy
	}
	fn := inst.onUnhealthy
	inst.mu.Unlock()
	if crossed && fn != nil {
		fn(fails)
	}
}

// noteHealthSuccess resets the failure counter, remembers the time, and
// recovers an unhealthy instance back to running.
func (inst *Instance) noteHealthSuccess() {
	inst.mu.Lock()
	inst.healthFails = 0
	inst.healthLastOK = time.Now()
	if inst.State == StateUnhealthy {
		inst.State = StateRunning
	}
	inst.mu.Unlock()
}

// restartUnhealthy is invoked when the health threshold is crossed: with
// AutoRestart the hung server is stopped and started again. The unhealthy
// restart counts against the same cumulative limit as crash restarts —
// without this, a server that answers the port but never becomes healthy
// would be restarted forever (Bug №776).
func (s *Supervisor) restartUnhealthy(name string, profile Profile, inst *Instance, out io.Writer, fails int) {
	inst.mu.RLock()
	stopRequested := inst.stopRequested
	state := inst.State
	inst.mu.RUnlock()
	if !profile.AutoRestart || stopRequested || state != StateUnhealthy {
		return
	}
	s.mu.Lock()
	// A stop recorded after the instance-level flag was read wins: the
	// unhealthy restart must not resurrect a profile the operator stopped.
	if s.stopIntents[name] {
		s.mu.Unlock()
		return
	}
	total := s.restartTotals[name]
	if profile.MaxRestarts > 0 && total >= profile.MaxRestarts {
		s.mu.Unlock()
		fmt.Fprintf(out, "[supervisor] %q unhealthy but reached the restart limit (%d)\n", name, profile.MaxRestarts)
		return
	}
	s.restartTotals[name] = total + 1
	s.mu.Unlock()
	fmt.Fprintf(out, "[supervisor] %q unhealthy after %d failed health checks; restarting\n", name, fails)
	if err := s.Restart(name, &profile); err != nil {
		fmt.Fprintf(out, "[supervisor] restart of unhealthy %q failed: %v\n", name, err)
	}
}

// execControl sends a command to the control port (internal helper).
func (inst *Instance) execControl(command string, args []string) error {
	_, err := inst.ExecCommand(command, args)
	return err
}

// dialControl connects to a control port.
func dialControl(port uint16) (net.Conn, error) {
	return net.DialTimeout("tcp", fmt.Sprintf("127.0.0.1:%d", port), 2*time.Second)
}

// queryStatus performs the token hello and sends `status`.
func queryStatus(c net.Conn, token string) (map[string]interface{}, error) {
	client := &Client{conn: c, reader: bufio.NewReader(c), token: token, proto: 1, timeout: controlReadTimeout}
	if err := client.hello(); err != nil {
		return nil, err
	}
	return client.Command(1, "status", nil)
}

// ReadToken reads the control token from a token file. It is the exported
// form of the helper used by status polling and command forwarding.
func ReadToken(tokenFile string) (string, error) {
	return readToken(tokenFile)
}

// readToken reads the control token from the token file next to the config.
// Returns an error if the file does not exist or cannot be parsed.
func readToken(tokenFile string) (string, error) {
	if tokenFile == "" {
		return "", fmt.Errorf("no token file configured")
	}
	data, err := os.ReadFile(tokenFile)
	if err != nil {
		return "", fmt.Errorf("reading token file %q: %w", tokenFile, err)
	}
	var tf struct {
		Token string `json:"token"`
	}
	if err := json.Unmarshal(data, &tf); err != nil {
		return "", fmt.Errorf("parsing token file %q: %w", tokenFile, err)
	}
	if tf.Token == "" {
		return "", fmt.Errorf("token file %q is empty", tokenFile)
	}
	return tf.Token, nil
}

// CommandArgs turns positional command-line arguments into the named JSON
// object the control port expects. The server names its fields explicitly
// (`text` for say, `player` for kick, `target` for ban, ...), so positional
// forwarding (`arg0`, `arg1`) would be refused as bad arguments.
func CommandArgs(command string, rest []string) (map[string]interface{}, error) {
	switch command {
	case "say":
		if len(rest) == 0 {
			return nil, fmt.Errorf("say needs text")
		}
		return map[string]interface{}{"text": strings.Join(rest, " ")}, nil

	case "kick":
		if len(rest) == 0 {
			return nil, fmt.Errorf("kick needs a player connection id")
		}
		id, err := strconv.ParseUint(rest[0], 10, 32)
		if err != nil {
			return nil, fmt.Errorf("kick: player must be a connection id, got %q", rest[0])
		}
		args := map[string]interface{}{"player": id}
		if len(rest) > 1 {
			args["reason"] = strings.Join(rest[1:], " ")
		}
		return args, nil

	case "ban":
		if len(rest) == 0 {
			return nil, fmt.Errorf("ban needs a target (name or address)")
		}
		args := map[string]interface{}{"target": rest[0]}
		if len(rest) > 1 {
			args["reason"] = strings.Join(rest[1:], " ")
		}
		return args, nil

	case "unban":
		if len(rest) == 0 {
			return nil, fmt.Errorf("unban needs a target")
		}
		return map[string]interface{}{"target": rest[0]}, nil

	case "stop":
		args := map[string]interface{}{}
		if len(rest) > 0 {
			delay, err := strconv.ParseUint(rest[0], 10, 32)
			if err != nil {
				return nil, fmt.Errorf("stop: delay must be a number of seconds, got %q", rest[0])
			}
			args["delay_s"] = delay
		}
		return args, nil

	case "log", "audit", "banlist":
		args := map[string]interface{}{}
		if len(rest) > 0 && rest[0] != "" {
			tail, err := strconv.ParseUint(rest[0], 10, 32)
			if err != nil || tail == 0 {
				return nil, fmt.Errorf("%s: tail must be a positive number, got %q", command, rest[0])
			}
			args["tail"] = tail
		}
		if command == "log" && len(rest) > 1 && rest[1] != "" {
			args["level"] = rest[1]
		}
		return args, nil

	case "watch":
		args := map[string]interface{}{}
		if len(rest) > 0 {
			args["topics"] = rest
		}
		return args, nil

	default:
		// status, perf, net, players, config, reload, end_match,
		// start_match, restart_match take no arguments; unknown commands
		// are left to the server to refuse with its own message.
		return nil, nil
	}
}

// ResolveTokenPath resolves the token file path relative to the profile's
// work directory if it is not absolute.
func ResolveTokenPath(workDir, tokenFile string) string {
	if filepath.IsAbs(tokenFile) {
		return tokenFile
	}
	if workDir != "" {
		return filepath.Join(workDir, tokenFile)
	}
	return tokenFile
}

// mergeEnv applies overrides on top of base: an existing KEY is replaced in
// place, a new one is appended. Appending duplicates instead (the old
// append(os.Environ(), ...) form) let the inherited value win on Unix, where
// getenv returns the first occurrence of a name.
func mergeEnv(base []string, overrides map[string]string) []string {
	env := make([]string, len(base), len(base)+len(overrides))
	copy(env, base)
	key := func(name string) string {
		if runtime.GOOS == "windows" {
			// Windows environment names are case-insensitive.
			return strings.ToUpper(name)
		}
		return name
	}
	index := make(map[string]int, len(base))
	for i, kv := range env {
		if eq := strings.IndexByte(kv, '='); eq >= 0 {
			index[key(kv[:eq])] = i
		}
	}
	for name, value := range overrides {
		entry := name + "=" + value
		if i, ok := index[key(name)]; ok {
			env[i] = entry
			continue
		}
		index[key(name)] = len(env)
		env = append(env, entry)
	}
	return env
}

// DefaultProfile returns a profile with sensible defaults for the given
// name and binary path.
func DefaultProfile(name, binPath string) Profile {
	return Profile{
		Name:                name,
		BinPath:             binPath,
		ControlPort:         7778,
		TokenFile:           "control_token.json",
		AutoRestart:         false,
		MaxRestarts:         3,
		RestartDelay:        5 * time.Second,
		HealthCheckInterval: 10 * time.Second,
		HealthCheckFailures: 3,
		Env:                 make(map[string]string),
		CreatedAt:           Now(),
		UpdatedAt:           Now(),
	}
}

// readProcessMetrics reads memory (MB) and CPU percent for a PID.
// Returns zeros on platforms where it's not implemented.
func readProcessMetrics(pid int) (float64, float64) {
	switch runtime.GOOS {
	case "linux":
		return readLinuxProcMetrics(pid)
	case "windows":
		return readWindowsProcessMetrics(pid)
	case "darwin":
		return readDarwinProcessMetrics(pid)
	default:
		return 0, 0
	}
}
