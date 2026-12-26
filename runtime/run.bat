@echo off
setlocal

set "APP_DIR=%~dp0"
if "%APP_DIR:~-1%"=="\" set "APP_DIR=%APP_DIR:~0,-1%"

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%APP_DIR%\run.ps1" -AppDir "%APP_DIR%"
set "EXIT_CODE=%ERRORLEVEL%"

echo.
if not "%EXIT_CODE%"=="0" (
    echo Orchestrator exited with code %EXIT_CODE%.
)
pause
exit /b %EXIT_CODE%
