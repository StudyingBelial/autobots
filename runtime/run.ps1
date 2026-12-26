param(
    [string]$AppDir = $PSScriptRoot
)

$ErrorActionPreference = "Stop"

$AppDir = (Resolve-Path -LiteralPath $AppDir).Path.TrimEnd("\")
$ConfigPath = Join-Path $AppDir "config.json"

if (-not (Test-Path -LiteralPath $ConfigPath)) {
    Write-Host "No configuration found at: $ConfigPath" -ForegroundColor Yellow
    Write-Host "Please run setup.bat first." -ForegroundColor Cyan
    exit 1
}

try {
    $config = Get-Content -LiteralPath $ConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
} catch {
    Write-Host "ERROR: Failed to parse configuration file: $ConfigPath" -ForegroundColor Red
    Write-Host $_ -ForegroundColor Red
    exit 1
}

$distro = "Debian"
if ($null -ne $config.PSObject.Properties["wsl_distro"] -and -not [string]::IsNullOrWhiteSpace([string]$config.wsl_distro)) {
    $distro = ([string]$config.wsl_distro).Trim()
}

$orchestratorWin = Join-Path $AppDir "orchestrator.sh"
if (-not (Test-Path -LiteralPath $orchestratorWin)) {
    Write-Host "ERROR: orchestrator.sh not found at: $orchestratorWin" -ForegroundColor Red
    exit 1
}

if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
    Write-Host "ERROR: wsl.exe not found. Please run setup.bat first." -ForegroundColor Red
    exit 1
}

function ConvertTo-WslPath {
    param(
        [string]$Distro,
        [string]$WinPath
    )

    if ([string]::IsNullOrWhiteSpace($WinPath)) {
        return ""
    }

    $normalized = $WinPath -replace "\\", "/"
    return (& wsl.exe -d $Distro -- wslpath -u $normalized | Out-String).Trim()
}

$wslCfg = ConvertTo-WslPath -Distro $distro -WinPath $ConfigPath
$wslOrch = ConvertTo-WslPath -Distro $distro -WinPath $orchestratorWin

if ([string]::IsNullOrWhiteSpace($wslCfg) -or [string]::IsNullOrWhiteSpace($wslOrch)) {
    Write-Host "ERROR: Could not translate Windows paths into WSL paths." -ForegroundColor Red
    exit 1
}

Write-Host "Starting orchestrator in WSL ($distro)..." -ForegroundColor Cyan
& wsl.exe -d $distro -- env "AUTOMATIONJOB_CONFIG=$wslCfg" bash $wslOrch
exit $LASTEXITCODE
