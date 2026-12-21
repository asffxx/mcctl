#Requires -Version 5.1
<#
.SYNOPSIS
    Build and install mcctl on Windows.
.DESCRIPTION
    Builds the Rust TUI + CLI (mcctl-rs.exe), installs it to
    %LOCALAPPDATA%\Programs\mcctl, creates the mcctl.cmd launcher and adds
    the install folder to the user PATH.
.PARAMETER Prefix
    Install directory. Defaults to %LOCALAPPDATA%\Programs\mcctl.
.PARAMETER NoPath
    Do not add the install directory to the user PATH.
.PARAMETER Uninstall
    Remove the installed files and the PATH entry.
#>
param(
    [string]$Prefix = (Join-Path $env:LOCALAPPDATA 'Programs\mcctl'),
    [switch]$NoPath,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$Here = Split-Path -Parent $MyInvocation.MyCommand.Path

function Remove-FromUserPath([string]$Dir) {
    $current = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not $current) { return }
    $parts = $current -split ';' | Where-Object { $_ -and ($_ -ne $Dir) }
    [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
}

if ($Uninstall) {
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Prefix 'mcctl-rs.exe')
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Prefix 'mcctl.cmd')
    if ((Test-Path $Prefix) -and -not (Get-ChildItem -Force $Prefix)) {
        Remove-Item -Force $Prefix
    }
    Remove-FromUserPath $Prefix
    Write-Host "Uninstalled mcctl from $Prefix"
    exit 0
}

# Find cargo, including a default rustup install that may not be on PATH yet.
$Cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $Cargo) {
    $candidate = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path $candidate) { $Cargo = Get-Item $candidate }
}
if (-not $Cargo) {
    Write-Error "cargo not found. Install Rust first: https://rustup.rs"
    exit 1
}
$CargoPath = $Cargo.Path

Push-Location $Here
try {
    & $CargoPath build --release --manifest-path (Join-Path $Here 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}

$SourceBin = Join-Path $Here 'target\release\mcctl-rs.exe'
if (-not (Test-Path $SourceBin)) {
    throw "Build succeeded but $SourceBin was not found"
}

New-Item -ItemType Directory -Force -Path $Prefix | Out-Null
Copy-Item -Force $SourceBin (Join-Path $Prefix 'mcctl-rs.exe')

$Wrapper = @'
@echo off
"%~dp0mcctl-rs.exe" %*
exit /b %ERRORLEVEL%
'@
Set-Content -Path (Join-Path $Prefix 'mcctl.cmd') -Value $Wrapper -Encoding ASCII

if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = @()
    if ($userPath) { $parts = $userPath -split ';' | Where-Object { $_ } }
    if (-not ($parts | Where-Object { $_.TrimEnd('\') -ieq $Prefix.TrimEnd('\') })) {
        [Environment]::SetEnvironmentVariable('Path', (($parts + $Prefix) -join ';'), 'User')
    }
}

Write-Host "Installed: $(Join-Path $Prefix 'mcctl-rs.exe')"
Write-Host "Installed: $(Join-Path $Prefix 'mcctl.cmd') (launcher for mcctl-rs.exe)"
if (-not $NoPath) {
    Write-Host "Added $Prefix to your user PATH. Open a new terminal to use 'mcctl'."
}
Write-Host "Runtime: Java is needed to run the server; console commands on Windows use RCON."
