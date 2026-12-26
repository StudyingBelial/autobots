@echo off
setlocal

set "REPO_DIR=%~dp0"
if "%REPO_DIR:~-1%"=="\" set "REPO_DIR=%REPO_DIR:~0,-1%"

echo ==================================================
echo   AutomationJob - Plug-and-Play Windows Setup
echo ==================================================
echo.

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%REPO_DIR%\scripts\setup.ps1" -RepoDir "%REPO_DIR%" -TargetUserProfile "%USERPROFILE%"
set "EXIT_CODE=%ERRORLEVEL%"

echo.
if not "%EXIT_CODE%"=="0" (
    echo Setup exited with error code %EXIT_CODE%.
)
pause
exit /b %EXIT_CODE%
