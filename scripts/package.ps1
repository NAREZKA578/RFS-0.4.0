# SEC-01 / QA-02: build a distribution archive that provably excludes operator
# secrets and machine-local state.
#
# `.gitignore` keeps these files out of git, but an archive step copies the
# working tree, not the index — so a plain `Compress-Archive .` would ship the
# live `control_token.json`, action journals, ban lists, local server configs
# and any operator key/pem the folder happens to hold. This script filters by
# name and then re-opens the finished zip and fails if a forbidden entry slipped
# through. Shipping is therefore fail-closed: a packaging bug cannot silently
# publish a token.
#
# Usage (from the repository root, PowerShell 5.1+):
#   powershell -ExecutionPolicy Bypass -File scripts/package.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/package.ps1 -Output dist\rfs.zip
#
# The archive contains source and the committed assets; it does not build
# binaries (use build_all.bat for that) and never includes `target/`.

[CmdletBinding()]
param(
    [string]$Output,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path (Join-Path $repo 'Cargo.toml'))) {
    throw "packaging must run from inside the RFS repository (no Cargo.toml at $repo)"
}
Set-Location $repo

# Directory names excluded at any depth. `target*` covers the three workspaces
# and any crate-level build dir; the rest are machine-local or enormous.
$excludedDirs = @(
    '.git',
    'target',
    'dist',
    'Model',
    'UPl',
    'profiles',
    '.vscode',
    '.idea',
    'node_modules'
)

# Exact file names excluded at any depth: operator secrets and local state.
$excludedFiles = @(
    'control_token.json',
    'control_actions.jsonl',
    'control_bans.json',
    'server_config.local.json'
)

# Extensions excluded at any depth: keys, certificates, runtime records and
# built binaries (the archive ships source, never executables).
$excludedExtensions = @(
    '.key', '.pem', '.p12', '.pfx', '.pid', '.exe'
)

# Suffixes that mark editor/OS/build leftovers.
$excludedSuffixes = @(
    '.tmp', '.rs.bk', '.swp', '.log'
)

$archiveName = if ($Output) {
    if ([System.IO.Path]::IsPathRooted($Output)) { $Output } else { Join-Path $repo $Output }
} else {
    Join-Path $repo ('dist\rfs-0.4.0-{0}.zip' -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
}

if ((Test-Path $archiveName) -and -not $Force) {
    throw "refusing to overwrite $archiveName (pass -Force to replace it)"
}

$distDir = Split-Path -Parent $archiveName
if ($distDir -and -not (Test-Path $distDir)) {
    New-Item -ItemType Directory -Path $distDir | Out-Null
}

function Test-ExcludedPath {
    param([string]$RelativePath)

    $parts = $RelativePath -split '[\\/]'
    foreach ($part in $parts) {
        if ($part -eq '') { continue }
        foreach ($dir in $excludedDirs) {
            if ($part -ieq $dir) { return $true }
        }
        if ($part -like 'target-*' -or $part -like 'target_*') { return $true }
    }

    $leaf = $parts[-1]
    foreach ($name in $excludedFiles) {
        if ($leaf -ieq $name) { return $true }
    }
    $extension = [System.IO.Path]::GetExtension($leaf)
    foreach ($ext in $excludedExtensions) {
        if ($extension -ieq $ext) { return $true }
    }
    foreach ($suffix in $excludedSuffixes) {
        if ($leaf.EndsWith($suffix, [System.StringComparison]::OrdinalIgnoreCase)) { return $true }
    }
    return $false
}

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$included = New-Object System.Collections.Generic.List[string]
$skipped = 0

function Test-ExcludedDirName {
    param([string]$Name)
    foreach ($dir in $excludedDirs) {
        if ($Name -ieq $dir) { return $true }
    }
    return ($Name -like 'target-*' -or $Name -like 'target_*')
}

# Walk the tree breadth/depth first, pruning excluded directories BEFORE
# descending: `target/`, `UPl/` and `Model/` hold gigabytes and enumerating
# them just to reject every file would make packaging unusable.
$pending = New-Object System.Collections.Stack
$pending.Push((Get-Item -LiteralPath $repo))
$files = New-Object System.Collections.Generic.List[System.IO.FileInfo]
while ($pending.Count -gt 0) {
    $dir = $pending.Pop()
    foreach ($child in (Get-ChildItem -LiteralPath $dir.FullName -Force -ErrorAction SilentlyContinue)) {
        if ($child.PSIsContainer) {
            if (-not (Test-ExcludedDirName -Name $child.Name)) { $pending.Push($child) }
        } else {
            $files.Add($child)
        }
    }
}

$zip = [System.IO.Compression.ZipFile]::Open(
    $archiveName,
    [System.IO.Compression.ZipArchiveMode]::Create
)
try {
    foreach ($file in $files) {
        $relative = $file.FullName.Substring($repo.Length).TrimStart([char[]]@('\', '/'))
        if (Test-ExcludedPath -RelativePath $relative) {
            $skipped++
            continue
        }
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $zip,
            $file.FullName,
            ($relative -replace '\\', '/'),
            [System.IO.Compression.CompressionLevel]::Optimal
        ) | Out-Null
        $included.Add(($relative -replace '\\', '/'))
    }
}
finally {
    $zip.Dispose()
}

# Fail-closed verification: re-open what was written and run the SAME filter
# over every entry. Checking only names and extensions here would bless an
# archive that still carried `target/`, a `*.tmp` or a `*.rs.bk` if the walk
# filter regressed; one predicate for both sides keeps the verifier honest.
$forbidden = New-Object System.Collections.Generic.List[string]
$verify = [System.IO.Compression.ZipFile]::OpenRead($archiveName)
try {
    foreach ($entry in $verify.Entries) {
        if (Test-ExcludedPath -RelativePath $entry.FullName) {
            $forbidden.Add($entry.FullName)
        }
    }
}
finally {
    $verify.Dispose()
}

if ($forbidden.Count -gt 0) {
    Remove-Item -LiteralPath $archiveName -Force
    throw ("the archive contained forbidden entries and was deleted: " + ($forbidden -join ', '))
}

$size = (Get-Item -LiteralPath $archiveName).Length
Write-Host ("packaged {0} files -> {1} ({2:N1} MiB; {3} excluded)" -f `
    $included.Count, $archiveName, ($size / 1MB), $skipped)
Write-Host "verified: no excluded directory, control token, journal, ban list, local config, key, pem, pid, exe, temp, backup or log entry"
