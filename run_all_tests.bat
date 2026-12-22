@echo off
setlocal EnableExtensions EnableDelayedExpansion

rem ==========================================================
rem Run ALL tests in the entire RFS-0.4.0 repository.
rem Full output, no filtering. Continues on failures.
rem ==========================================================

cd /d "%~dp0"

set "FAILED=0"
set "RUST_BACKTRACE=1"
rem Enable Vulkan validation for GPU/client tests (harmless if unavailable).
set "VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation"

echo ==========================================================
echo [RFS] ALL TESTS - START
echo [RFS] Repo: %CD%
echo [RFS] Date: %DATE% %TIME%
echo [RFS] RUST_BACKTRACE=%RUST_BACKTRACE%
echo [RFS] VK_INSTANCE_LAYERS=%VK_INSTANCE_LAYERS%
echo ==========================================================
echo.

rem ----------------------------------------------------------
rem 1) Root workspace (rfs-client, rhi, etc. as configured)
rem ----------------------------------------------------------
echo ==========================================================
echo [RFS] 1/5 cargo test --workspace --no-fail-fast  (root)
echo ==========================================================
cargo test --workspace --no-fail-fast
if errorlevel 1 (
  echo [RFS] FAILED: root workspace tests
  set "FAILED=1"
) else (
  echo [RFS] OK: root workspace tests
)
echo.

rem ----------------------------------------------------------
rem 2) Tool workspace (client_tests, harness, wireaudit, ...)
rem ----------------------------------------------------------
echo ==========================================================
echo [RFS] 2/5 cargo test --workspace --no-fail-fast  (Tool)
echo ==========================================================
cargo test --workspace --no-fail-fast --manifest-path Tool\Cargo.toml
if errorlevel 1 (
  echo [RFS] FAILED: Tool workspace tests
  set "FAILED=1"
) else (
  echo [RFS] OK: Tool workspace tests
)
echo.

rem ----------------------------------------------------------
rem 3) Server workspace (server_src)
rem ----------------------------------------------------------
echo ==========================================================
echo [RFS] 3/5 cargo test --workspace --no-fail-fast  (server_src)
echo ==========================================================
cargo test --workspace --no-fail-fast --manifest-path server_src\Cargo.toml
if errorlevel 1 (
  echo [RFS] FAILED: server_src workspace tests
  set "FAILED=1"
) else (
  echo [RFS] OK: server_src workspace tests
)
echo.

rem ----------------------------------------------------------
rem 4) Go supervisor (ops/orchestrator): vet, build, test
rem ----------------------------------------------------------
echo ==========================================================
echo [RFS] 4/5 go vet + go build + go test ./...  (ops/orchestrator)
echo ==========================================================
pushd ops\orchestrator
go vet ./...
if errorlevel 1 (
  echo [RFS] FAILED: go vet
  set "FAILED=1"
) else (
  echo [RFS] OK: go vet
)
go build ./...
if errorlevel 1 (
  echo [RFS] FAILED: go build
  set "FAILED=1"
) else (
  echo [RFS] OK: go build
)
go test ./... -count=1
if errorlevel 1 (
  echo [RFS] FAILED: go tests
  set "FAILED=1"
) else (
  echo [RFS] OK: go tests
)
popd
echo.

rem ----------------------------------------------------------
rem 5) Quality gate (QA-06): rustfmt and clippy -D warnings
rem ----------------------------------------------------------
echo ==========================================================
echo [RFS] 5/5 cargo fmt --check + cargo clippy -D warnings  (all workspaces)
echo ==========================================================
cargo fmt --all -- --check
if errorlevel 1 (
  echo [RFS] FAILED: root fmt
  set "FAILED=1"
) else (
  echo [RFS] OK: root fmt
)
cargo clippy --workspace --all-targets -- -D warnings
if errorlevel 1 (
  echo [RFS] FAILED: root clippy
  set "FAILED=1"
) else (
  echo [RFS] OK: root clippy
)
pushd Tool
cargo fmt --all -- --check
if errorlevel 1 (
  echo [RFS] FAILED: Tool fmt
  set "FAILED=1"
) else (
  echo [RFS] OK: Tool fmt
)
cargo clippy --workspace --all-targets -- -D warnings
if errorlevel 1 (
  echo [RFS] FAILED: Tool clippy
  set "FAILED=1"
) else (
  echo [RFS] OK: Tool clippy
)
popd
pushd server_src
cargo fmt --all -- --check
if errorlevel 1 (
  echo [RFS] FAILED: server_src fmt
  set "FAILED=1"
) else (
  echo [RFS] OK: server_src fmt
)
cargo clippy --workspace --all-targets -- -D warnings
if errorlevel 1 (
  echo [RFS] FAILED: server_src clippy
  set "FAILED=1"
) else (
  echo [RFS] OK: server_src clippy
)
popd
echo.

echo ==========================================================
if "%FAILED%"=="0" (
  echo [RFS] ALL TESTS PASSED
) else (
  echo [RFS] SOME TESTS FAILED - see full output above
)
echo.
rem No pause by default: the script must not block automation. Pass --pause
rem to keep the window open when it is started by double-click.
if /i "%~1"=="--pause" (
  echo Press any key to close this window...
  pause >nul
)
if "%FAILED%"=="0" exit /b 0
exit /b 1
