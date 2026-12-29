@echo off
rem Usage: Build.bat [x64 | arm64 | both | clean]   (default: both)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build.ps1" %*
exit /b %ERRORLEVEL%
