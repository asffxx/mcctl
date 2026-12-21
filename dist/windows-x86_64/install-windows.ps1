#Requires -Version 5.1
<#
.SYNOPSIS
    Install the prebuilt mcctl Windows release.
.DESCRIPTION
    Copies the bundled mcctl-rs.exe, creates the mcctl.cmd wrapper, and adds
    the install folder to the user PATH. No Rust or build tools are needed.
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
    $parts = $current -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ine $Dir.TrimEnd('\')) }
    [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
}

if ($Uninstall) {
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Prefix 'mcctl-rs.exe')
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Prefix 'mcctl.cmd')
    if ((Test-Path $Prefix) -and -not (Get-ChildItem -Force $Prefix)) {
        Remove-Item $Prefix
    }
    Remove-FromUserPath $Prefix
    Write-Host "Uninstalled mcctl from $Prefix"
    exit 0
}

$Source = Join-Path $Here 'mcctl-rs.exe'
if (-not (Test-Path $Source)) {
    throw "mcctl-rs.exe not found next to install-windows.ps1"
}

New-Item -ItemType Directory -Force -Path $Prefix | Out-Null
Copy-Item -Force $Source (Join-Path $Prefix 'mcctl-rs.exe')

$Wrapper = @'
@echo off
setlocal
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
Write-Host "Installed: $(Join-Path $Prefix 'mcctl.cmd')"
if (-not $NoPath) {
    Write-Host "Added $Prefix to your user PATH. Open a new terminal to use 'mcctl'."
}
Write-Host "No Rust, Cargo, Python, or compiler needed."
Write-Host "Runtime: Java is needed to run the server; console commands use RCON."
