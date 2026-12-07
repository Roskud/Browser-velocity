@echo off
rem Starts the GitHub Actions runner of this machine, which runs the CEF
rem self-test (workflow "CEF") on it. Keep the window open while it works.
setlocal
set "RUNNER=%USERPROFILE%\actions-runner"
if not exist "%RUNNER%\run.cmd" (
  echo The Actions runner is not in "%RUNNER%".
  echo Edit RUNNER in this file to the folder where run.cmd is.
  pause
  exit /b 1
)
title GitHub Actions runner - Velocity
cd /d "%RUNNER%"
call run.cmd
pause
