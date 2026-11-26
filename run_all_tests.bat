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
echo [RFS] 1/3 cargo test --workspace --no-fail-fast  (root)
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
echo [RFS] 2/3 cargo test --workspace --no-fail-fast  (Tool)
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
echo [RFS] 3/3 cargo test --workspace --no-fail-fast  (server_src)
echo ==========================================================
cargo test --workspace --no-fail-fast --manifest-path server_src\Cargo.toml
if errorlevel 1 (
  echo [RFS] FAILED: server_src workspace tests
  set "FAILED=1"
) else (
  echo [RFS] OK: server_src workspace tests
)
echo.

echo ==========================================================
if "%FAILED%"=="0" (
  echo [RFS] ALL TESTS PASSED
) else (
  echo [RFS] SOME TESTS FAILED - see full output above
)
echo.
echo Press any key to close this window...
pause >nul
if "%FAILED%"=="0" exit /b 0
exit /b 1