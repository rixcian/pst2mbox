@echo off
rem Double-click this file, or drop a .pst file onto it.
set "FIRST=%~1"
if not defined FIRST goto plain
if "%FIRST:~0,1%"=="-" goto plain
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0benchmark.ps1" -Pst %*
goto end
:plain
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0benchmark.ps1" %*
:end
pause
