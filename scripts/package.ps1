# NGTM distribution packager (3.3).
#
# Builds the release binary, packages the portable zip, computes hashes, and
# refreshes the Scoop manifest. Optionally compiles the Inno Setup installer
# when iscc is on PATH.
#
# Usage (from the repo root):
#   powershell -ExecutionPolicy Bypass -File scripts\package.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\package.ps1 -SkipBuild
#
# Outputs land in dist\ :
#   NGTM-<version>-portable.zip   the portable app (exe + docs + licenses)
#   SHA256SUMS.txt                zip hash (Scoop autoupdate consumes it)
#   NGTM-<version>-setup.exe      installer, only when iscc is available

[CmdletBinding()]
param(
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

# --- version (workspace Cargo.toml) ---------------------------------------
$cargo = Get-Content Cargo.toml -Raw
if ($cargo -match '(?m)^version\s*=\s*"([^"]+)"') {
    $version = $Matches[1]
} else {
    throw "could not read workspace version from Cargo.toml"
}
Write-Host "NGTM distribution packager - version $version"

# --- build ------------------------------------------------------------------
if (-not $SkipBuild) {
    Write-Host "building release..."
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" }
}

$exe = Join-Path $repo 'target\release\ngtm.exe'
if (-not (Test-Path $exe)) { throw "release binary not found: $exe" }

# --- portable zip -----------------------------------------------------------
$dist = Join-Path $repo 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$zipPath = Join-Path $dist "NGTM-$version-portable.zip"
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }

$sevenZip = 'C:\Program Files\7-Zip\7z.exe'
if (-not (Test-Path $sevenZip)) {
    $cmd = Get-Command 7z -ErrorAction SilentlyContinue
    if ($cmd) { $sevenZip = $cmd.Source } else { throw '7-Zip not found (needed for the portable zip)' }
}

# Stage the portable contents in a temp dir so the zip layout is exact.
$stage = Join-Path ([System.IO.Path]::GetTempPath()) "ngtm-portable-$version"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item $exe (Join-Path $stage 'ngtm.exe')
foreach ($doc in @('LICENSE', 'README.md', 'THIRD_PARTY_LICENSES.md')) {
    $src = Join-Path $repo $doc
    if (Test-Path $src) { Copy-Item $src $stage }
}
if (Test-Path (Join-Path $repo 'docs')) {
    Copy-Item (Join-Path $repo 'docs') (Join-Path $stage 'docs') -Recurse
}

& $sevenZip a -tzip -mx=9 $zipPath (Join-Path $stage '*') | Out-Null
if ($LASTEXITCODE -ne 0) { throw "7-Zip failed ($LASTEXITCODE)" }
Remove-Item $stage -Recurse -Force

# --- hashes + Scoop manifest --------------------------------------------------
$hash = (Get-FileHash $zipPath -Algorithm SHA256).Hash
$sumsPath = Join-Path $dist 'SHA256SUMS.txt'
"$hash  NGTM-$version-portable.zip" | Set-Content -Encoding ascii $sumsPath

$manifest = Join-Path $repo 'installer\scoop\ngtm.json'
if (Test-Path $manifest) {
    $text = Get-Content $manifest -Raw -Encoding UTF8
    $text = $text -replace '"version":\s*"[^"]+"', "`"version`": `"$version`""
    $text = $text -replace '"hash":\s*"HASH_PLACEHOLDER"', "`"hash`": `"$hash`""
    $text = $text -replace 'NGTM-[\d\.\-]+-portable\.zip', "NGTM-$version-portable.zip"
    # BOM-free UTF-8 (Windows PowerShell 5.1 has no utf8NoBOM; a BOM breaks strict JSON parsers).
    [System.IO.File]::WriteAllText($manifest, $text, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "scoop manifest refreshed: $manifest"
}

# --- installer (optional) ------------------------------------------------------
$iscc = Get-Command iscc -ErrorAction SilentlyContinue
if ($iscc) {
    Write-Host 'compiling installer (Inno Setup)...'
    & $iscc.Source (Join-Path $repo 'installer\NGTM.iss')
    if ($LASTEXITCODE -ne 0) { throw "iscc failed ($LASTEXITCODE)" }
} else {
    Write-Host 'iscc not on PATH - skipping installer (portable zip only).'
}

Write-Host ''
Write-Host "done:"
Write-Host "  portable: $zipPath"
Write-Host "  sha256:   $hash"
$installerPath = Join-Path $dist "NGTM-$version-setup.exe"
if (Test-Path $installerPath) {
    Write-Host "  installer: $installerPath"
}
