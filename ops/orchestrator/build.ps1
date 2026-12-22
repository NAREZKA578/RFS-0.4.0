# Build script for the RFS server supervisor (Windows PowerShell).
# Requires Go 1.22+. Dependencies (tview, tcell, golang.org/x/sys) are
# fetched by go build from the module cache.

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Definition
Set-Location $scriptDir

# $ErrorActionPreference only covers cmdlet errors. A native command reports
# failure through $LASTEXITCODE and would otherwise look successful, so every
# go invocation is checked and a failure exits the script non-zero.
function Assert-LastExit {
    param([string]$What)
    if ($LASTEXITCODE -ne 0) {
        Write-Host "$What failed with exit code $LASTEXITCODE" -ForegroundColor Red
        exit $LASTEXITCODE
    }
}

function Build {
    Write-Host "Building rfs-orchestrator..." -ForegroundColor Cyan
    go build -o rfs-orchestrator.exe ./cmd
    Assert-LastExit "go build"
    Write-Host "Build complete: rfs-orchestrator.exe" -ForegroundColor Green
}

function Test {
    Write-Host "Running tests..." -ForegroundColor Cyan
    go test -v ./...
    Assert-LastExit "go test"
}

function Vet {
    Write-Host "Running go vet..." -ForegroundColor Cyan
    go vet ./...
    Assert-LastExit "go vet"
}

function Clean {
    Write-Host "Cleaning build artifacts..." -ForegroundColor Cyan
    if (Test-Path "rfs-orchestrator.exe") { Remove-Item "rfs-orchestrator.exe" -Force }
    Write-Host "Clean complete. (The profiles directory is operator data and is kept.)" -ForegroundColor Green
}

function Run {
    param(
        [Parameter(Mandatory=$true)]
        [string]$Server
    )
    Build
    Write-Host "Starting profile 'default' with server: $Server" -ForegroundColor Cyan
    .\rfs-orchestrator.exe --server $Server start default
}

switch ($args[0]) {
    "build"   { Build }
    "test"    { Test }
    "vet"     { Vet }
    "clean"   { Clean }
    "run"     { if ($args[1]) { Run -Server $args[1] } else { Write-Host "Usage: .\build.ps1 run <path-to-server>" -ForegroundColor Yellow } }
    default   {
        Write-Host "RFS Supervisor build script" -ForegroundColor Cyan
        Write-Host "Usage: .\build.ps1 <build|test|vet|clean|run [server-path]>" -ForegroundColor Yellow
    }
}
