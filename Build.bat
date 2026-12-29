@echo off
rem Usage: Build.bat [x64 | arm64 | both | clean]   (asks when nothing is given)
chcp 65001 >nul
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\build.ps1" %*
exit /b %ERRORLEVEL%
