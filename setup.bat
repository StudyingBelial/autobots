@echo off
setlocal

set "REPO_DIR=%~dp0"
if "%REPO_DIR:~-1%"=="\" set "REPO_DIR=%REPO_DIR:~0,-1%"

echo ==================================================
echo   AutomationJob - Plug-and-Play Windows Setup
echo ==================================================
echo.

set "WSL_DISTRO_FILE=%TEMP%\automationjob_wsl_distro_%RANDOM%_%RANDOM%.txt"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%REPO_DIR%\scripts\setup_wsl.ps1" -TargetUserProfile "%USERPROFILE%" -OutputDistroFile "%WSL_DISTRO_FILE%"
set "WSL_EXIT=%ERRORLEVEL%"

if "%WSL_EXIT%"=="3010" (
    if exist "%WSL_DISTRO_FILE%" del /f /q "%WSL_DISTRO_FILE%" >nul 2>&1
    echo.
    pause
    exit /b 0
)
if "%WSL_EXIT%"=="2" (
    if exist "%WSL_DISTRO_FILE%" del /f /q "%WSL_DISTRO_FILE%" >nul 2>&1
    echo.
    pause
    exit /b 0
)
if not "%WSL_EXIT%"=="0" (
    if exist "%WSL_DISTRO_FILE%" del /f /q "%WSL_DISTRO_FILE%" >nul 2>&1
    echo.
    echo WSL setup exited with error code %WSL_EXIT%.
    pause
    exit /b %WSL_EXIT%
)

set "SELECTED_DISTRO="
if exist "%WSL_DISTRO_FILE%" (
    set /p SELECTED_DISTRO=<"%WSL_DISTRO_FILE%"
    del /f /q "%WSL_DISTRO_FILE%" >nul 2>&1
)

if "%SELECTED_DISTRO%"=="" (
    echo.
    echo No WSL distro was selected. Setup aborted.
    pause
    exit /b 1
)

echo.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%REPO_DIR%\scripts\setup.ps1" -RepoDir "%REPO_DIR%" -TargetUserProfile "%USERPROFILE%" -WslDistro "%SELECTED_DISTRO%"
set "EXIT_CODE=%ERRORLEVEL%"

echo.
if not "%EXIT_CODE%"=="0" (
    echo Setup exited with error code %EXIT_CODE%.
)
pause
exit /b %EXIT_CODE%
