# RFS Server Supervisor (надзиратель)

Standalone Go program (outside the Rust workspace) that manages RFS server
processes. Part of the server management interface per
`.DOC/На будущие планы/TODO.md` (the old `server-interface-plan.md` was merged there).

## What it does

- **Launch / stop / kill / restart** server profiles (each profile = server binary +
  config + arguments + control port).
- **Auto-restart** on unexpected exit (`--auto-restart`, `--restart-delay`, `--max-restarts`).
  Only the dashboard supervises processes; a detached `start` outlives the CLI and
  nothing watches it, so the CLI warns that these flags have no effect there.
- **Health-check** via control port `status` command; marks unhealthy instances.
- **Monitor** each process: PID, state, uptime, memory, CPU, restart count.
- **Read** server stdout/stderr and stream it on demand (`watch`).
- **Connect** to the server's control port (`127.0.0.1:<control_port>`) and
  forward commands (`status`, `perf`, `net`, `players`, `config`, `log`,
  `watch`, `say`, `kick`, `stop`, `reload`, `ban`, `unban`, `banlist`,
  `end_match`, `start_match`, `restart_match`).
- **Mass operations**: `stop-all`, `kill-all`, `restart-all`, `say-all`,
  `status-all`.
- **Store profiles** as JSON files in a profiles directory (survives
  supervisor restarts).
- **Configure profiles** at runtime: `config-set`, `profile-create`,
  `profile-delete`, `profile-show`.
- **Text UI** for console operators (`list`, `status`, `metrics`, `health`,
  `exec`).

## Project layout

```
ops/orchestrator/
├── go.mod              # Go module (dependencies: tview, tcell, x/sys)
├── cmd/main.go         # CLI entry point (all commands) and dashboard wiring
├── supervisor.go       # Process management, auto-restart, health monitoring,
│                       # instance lifecycle
├── client.go           # Control-port protocol client (token hello + JSON commands,
│                       # per-command helpers: Status, Perf, Net, Players, ...)
├── profile.go          # Profile store (JSON profiles on disk, DefaultProfile)
├── profile_runtime.go  # Detached profiles: PID files, start/stop/kill by
│                       # control port, log tailing
├── metrics.go          # OS-specific process memory/CPU reading (Linux stubs)
├── metrics_windows.go  # Process memory/CPU reading on Windows
├── proc_windows.go     # Detached process creation and PID liveness on Windows
├── ui.go               # Interactive tview dashboard
├── ui_text.go          # Plain-text output helpers for the CLI (tables, status,
│                       # metrics, health, boxes, usage)
├── Makefile            # Build and test targets
├── build.ps1           # Windows PowerShell build script
├── README.md           # This file
├── supervisor_test.go  # Tests: New, IsRunning, Status, StatusAll, ExecAll,
│                       # ClientHealthCheck
├── client_test.go      # Tests: hello, command, wrong token, unknown command
├── profile_test.go     # Tests: save/load/list/delete/exists/DefaultProfile
├── ui_test.go          # Tests: profile table, status, metrics, health, box
└── fixes_test.go       # Regression tests for the supervisor fix batch
                        # (Bugs №764-780)
```

## Building and running

Requires Go 1.22+. Dependencies (tview, tcell, golang.org/x/sys) are fetched
by go build from the module cache.

```bash
cd ops/orchestrator
go build -o rfs-orchestrator ./cmd
go test ./...

# Basic usage
./rfs-orchestrator --server /path/to/rfs-server start main
./rfs-orchestrator status main
./rfs-orchestrator exec main status
./rfs-orchestrator exec main say "server restarting soon"
./rfs-orchestrator stop main
```

## Full command reference

| Command | Description |
|---------|-------------|
| `start [name]` | Start a profile (default: "default") |
| `stop [name]` | Gracefully stop a profile |
| `stop-all` | Stop all running profiles |
| `kill [name]` | Kill a profile immediately |
| `kill-all` | Kill all running profiles immediately |
| `restart [name]` | Restart a profile |
| `restart-all` | Restart all running profiles (stopped ones stay stopped) |
| `list` | List all profiles |
| `status [name]` | Detailed status for a profile |
| `status-all` | Status for all running profiles |
| `health [name]` | Health-check via control port |
| `metrics [name]` | Memory/CPU/restart metrics |
| `watch [name]` | Stream server logs to stdout |
| `exec [<name>] <cmd> [args]` | Send a control command to a profile |
| `say-all <text>` | Announcement to all running servers |
| `profile-create <name> [bin]` | Create a new profile |
| `profile-delete <name>` | Delete a profile (must be stopped) |
| `profile-show <name>` | Show profile JSON |
| `config-set <name> <key> <value>` | Set a profile config key |

### `config-set` keys

| Key | Example | Description |
|-----|---------|-------------|
| `config` | `config-set main server_config.json` | Server config file path |
| `control_port` | `config-set main control_port 7778` | Control port number |
| `token_file` | `config-set main token_file control_token.json` | Token file name |
| `auto_restart` | `config-set main auto_restart true` | Auto-restart on exit |
| `max_restarts` | `config-set main max_restarts 5` | Max restart attempts |
| `restart_delay` | `config-set main restart_delay 10s` | Delay between restarts |
| `health_check_interval` | `config-set main health_check_interval 15s` | Health-check period |
| `work_dir` | `config-set main /opt/rfs` | Server working directory |
| `env KEY=VALUE` | `config-set main env RUST_LOG=info` | Environment variable |
| `tag NAME` | `config-set main tag prod` | Add a tag for grouping |

## Profile JSON

Profiles are stored as `<name>.json` in the `--profiles` directory:

```json
{
  "name": "main",
  "bin_path": "/opt/rfs/server",
  "config": "server_config.json",
  "args": ["--ships", "15"],
  "work_dir": "/opt/rfs",
  "control_port": 7778,
  "token_file": "control_token.json",
  "auto_restart": true,
  "max_restarts": 3,
  "restart_delay": "5s",
  "health_check_interval": "10s",
  "health_check_failures": 3,
  "env": { "RUST_LOG": "info" },
  "tags": ["prod"],
  "created_at": "2026-11-07T10:00:00Z",
  "updated_at": "2026-11-07T10:05:00Z"
}
```

## Control port commands available via `exec`

The supervisor forwards any control-port command to the server:

`status`, `perf`, `net`, `players`, `config`, `log`, `watch`, `audit`,
`say`, `kick`, `stop`, `reload`, `ban`, `unban`, `banlist`,
`end_match`, `start_match`, `restart_match`.

## Running tests

```bash
cd ops/orchestrator
go test -v ./...
```

## Building for Windows (PowerShell)

```powershell
.\build.ps1 build
.\build.ps1 test
.\build.ps1 run C:\path\to\rfs-server.exe
```

## Relation to the panel

The supervisor is the middle tier between an operator panel and the RFS server
processes:

```
Panel ──► Supervisor (Go) ──► RFS server: control port
```

The supervisor exposes every server command over the control port; a panel
connects to it the same way `ctl` does. No panel crate lives in this
repository: the operator UI that ships here is the tview dashboard in `ui.go`,
plus the CLI.

## Supervisor guide

See `ops/SUPERVISOR_GUIDE.md` for a language-agnostic guide to building your
own supervisor.
