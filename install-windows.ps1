#Requires -Version 5.1
<#
.SYNOPSIS
    Build and install mcctl on Windows.
.DESCRIPTION
    Builds the Rust TUI (mcctl-rs.exe), installs it to
    %LOCALAPPDATA%\Programs\mcctl, creates the mcctl.cmd wrapper and adds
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

# Locate the shared Python CLI if this repository layout is present.
$Cli = Join-Path (Split-Path -Parent $Here) 'mcctl\mcctl.py'
$PythonExe = $null
$PythonArgs = ''
if (Test-Path $Cli) {
    $pyLauncher = Get-Command py -ErrorAction SilentlyContinue
    $python = Get-Command python -ErrorAction SilentlyContinue
    if ($pyLauncher) {
        $PythonExe = $pyLauncher.Path
        $PythonArgs = '-3 '
    } elseif ($python) {
        $PythonExe = $python.Path
    }
}

$Wrapper = @'
@echo off
setlocal
if "%~1"=="" goto tui
if /I "%~1"=="ui" goto tui
if /I "%~1"=="tui" goto tui
goto cli
:tui
"%~dp0mcctl-rs.exe" %*
exit /b %ERRORLEVEL%
:cli
'@
if ($PythonExe -and (Test-Path $Cli)) {
    $Wrapper += "`r`n`"$PythonExe`" $PythonArgs`"$Cli`" %*`r`nexit /b %ERRORLEVEL%`r`n"
} else {
    $Wrapper += "`r`necho Python CLI not found. Launch mcctl with no arguments for the TUI.`r`nexit /b 1`r`n"
}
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
Write-Host "Installed: $(Join-Path $Prefix 'mcctl.cmd') (TUI + CLI wrapper)"
if (-not $NoPath) {
    Write-Host "Added $Prefix to your user PATH. Open a new terminal to use 'mcctl'."
}
Write-Host "Note: the server backend currently targets Linux (tmux + /proc)."
