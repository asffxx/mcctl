@echo off
rem One-click installer for the prebuilt Windows release. No admin required.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-windows.ps1" %*
if errorlevel 1 pause
