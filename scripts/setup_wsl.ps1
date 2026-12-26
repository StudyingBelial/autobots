param(
    [string]$TargetUserProfile = $env:USERPROFILE,

    [string]$OutputDistroFile = "",

    [switch]$WslInstallOnly,

    [string]$DistroName = "Debian"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$BaseRamGb = 1.5
$HeadroomRamGb = 0.5
$TotalRamGb = $BaseRamGb + $HeadroomRamGb
$TotalRamMb = [int][Math]::Round($TotalRamGb * 1024)
$MemorySetting = if (($TotalRamMb % 1024) -eq 0) {
    "$([int]($TotalRamMb / 1024))GB"
} else {
    "${TotalRamMb}MB"
}

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Invoke-WslCommand {
    param(
        [string[]]$Arguments,
        [switch]$UnicodeOutput
    )

    $prevEap = $ErrorActionPreference
    $prevEncoding = [Console]::OutputEncoding
    try {
        $ErrorActionPreference = "Continue"
        if ($UnicodeOutput) {
            [Console]::OutputEncoding = [System.Text.Encoding]::Unicode
        }
        $raw = & wsl.exe @Arguments 2>&1
        $exitCode = $LASTEXITCODE
        $lines = @()
        foreach ($item in @($raw)) {
            if ($null -eq $item) { continue }
            if ($item -is [System.Management.Automation.ErrorRecord]) {
                $lines += [string]$item.Exception.Message
            } else {
                $lines += [string]$item
            }
        }
        $text = (($lines -join "`n") -replace "\0", "").Trim()
        return [PSCustomObject]@{
            ExitCode = $exitCode
            Output   = $text
        }
    } finally {
        [Console]::OutputEncoding = $prevEncoding
        $ErrorActionPreference = $prevEap
    }
}

function Test-WslNeedsUpdate {
    param([string]$Text)

    if ([string]::IsNullOrWhiteSpace($Text)) {
        return $false
    }
    return ($Text -match "must be updated|wsl\.exe\s+--update|wsl\s+--update")
}

function Get-WslState {
    if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
        return [PSCustomObject]@{
            Available   = $false
            NeedsUpdate = $false
            Distros     = @()
            Message     = ""
        }
    }

    $res = Invoke-WslCommand -Arguments @("-l", "-q") -UnicodeOutput
    if ($res.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($res.Output) -or (Test-WslNeedsUpdate -Text $res.Output)) {
        return [PSCustomObject]@{
            Available   = $true
            NeedsUpdate = (Test-WslNeedsUpdate -Text $res.Output)
            Distros     = @()
            Message     = $res.Output
        }
    }

    $list = @()
    foreach ($line in ($res.Output -split "\r?\n")) {
        $clean = $line.Trim()
        if ($clean -ne "") {
            $list += $clean
        }
    }

    return [PSCustomObject]@{
        Available   = $true
        NeedsUpdate = $false
        Distros     = $list
        Message     = ""
    }
}

function Get-WslDistros {
    return @((Get-WslState).Distros)
}

function Get-RunningWslDistros {
    if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
        return @()
    }
    $res = Invoke-WslCommand -Arguments @("-l", "--running", "-q") -UnicodeOutput
    if ($res.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($res.Output)) {
        return @()
    }
    $list = @()
    foreach ($line in ($res.Output -split "\r?\n")) {
        $clean = $line.Trim()
        if ($clean -ne "") {
            $list += $clean
        }
    }
    return @($list)
}

function Invoke-WslUpdate {
    Write-Host ""
    Write-Host "Updating Windows Subsystem for Linux..." -ForegroundColor Cyan
    $updateRes = Invoke-WslCommand -Arguments @("--update") -UnicodeOutput
    if ($updateRes.Output -ne "") {
        Write-Host $updateRes.Output
    }
    if ($updateRes.Output -match "restart|reboot") {
        return 3010
    }
    return $updateRes.ExitCode
}

function Invoke-WslInstall {
    param([string]$Distro)

    if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
        Write-Host "ERROR: wsl.exe was not found on this Windows system." -ForegroundColor Red
        Write-Host "Please ensure Windows 10 (version 2004+) or Windows 11 is installed and up to date." -ForegroundColor Yellow
        return 1
    }

    $updated = $false
    $state = Get-WslState
    if ($state.NeedsUpdate) {
        $updateCode = Invoke-WslUpdate
        $updated = $true
        if ($updateCode -ne 0) {
            return $updateCode
        }
        $afterUpdate = @(Get-WslDistros)
        foreach ($d in $afterUpdate) {
            if ($d -ieq $Distro) {
                return 0
            }
        }
    }

    Write-Host ""
    Write-Host "Installing/enabling WSL and '$Distro'..." -ForegroundColor Cyan
    Write-Host "This may take a few minutes depending on your internet connection." -ForegroundColor Gray

    $installRes = Invoke-WslCommand -Arguments @("--install", "-d", $Distro, "--no-launch") -UnicodeOutput
    $exitCode = $installRes.ExitCode
    $outputText = $installRes.Output
    if ($outputText -ne "") {
        Write-Host $outputText
    }

    if ($exitCode -ne 0 -and $exitCode -ne 3010 -and -not $updated -and (Test-WslNeedsUpdate -Text $outputText)) {
        $updateCode = Invoke-WslUpdate
        $updated = $true
        if ($updateCode -ne 0) {
            return $updateCode
        }
        $afterUpdate = @(Get-WslDistros)
        foreach ($d in $afterUpdate) {
            if ($d -ieq $Distro) {
                return 0
            }
        }
        $installRes = Invoke-WslCommand -Arguments @("--install", "-d", $Distro, "--no-launch") -UnicodeOutput
        $exitCode = $installRes.ExitCode
        $outputText = $installRes.Output
        if ($outputText -ne "") {
            Write-Host $outputText
        }
    }

    if ($exitCode -ne 0 -and $exitCode -ne 3010) {
        if ($outputText -match "no-launch|Unknown command|Unrecognized|Invalid command line") {
            Write-Host "Retrying WSL install without --no-launch..." -ForegroundColor Yellow
            $installRes = Invoke-WslCommand -Arguments @("--install", "-d", $Distro) -UnicodeOutput
            $exitCode = $installRes.ExitCode
            $outputText = $installRes.Output
            if ($outputText -ne "") {
                Write-Host $outputText
            }
        }
    }

    if ($outputText -match "restart|reboot") {
        return 3010
    }

    return $exitCode
}

if ($WslInstallOnly) {
    $code = Invoke-WslInstall -Distro $DistroName
    exit $code
}

function Read-Default {
    param(
        [string]$Prompt,
        [string]$Default = ""
    )

    if ($Default -ne "") {
        $reply = Read-Host "$Prompt [$Default]"
    } else {
        $reply = Read-Host "$Prompt"
    }

    if ([string]::IsNullOrWhiteSpace($reply)) {
        return $Default
    }
    return $reply.Trim()
}

function Get-RecommendedWslProcessors {
    $total = [Environment]::ProcessorCount
    if ($total -lt 1) {
        $total = 1
    }
    return [Math]::Max(1, [int][Math]::Floor($total / 4))
}

function Get-WslConfigInfo {
    param([string]$ConfigPath)

    $info = [PSCustomObject]@{
        Exists     = $false
        HasWsl2    = $false
        Memory     = ""
        Processors = ""
    }

    if (-not (Test-Path -LiteralPath $ConfigPath -PathType Leaf)) {
        return $info
    }

    $info.Exists = $true
    $lines = @(Get-Content -LiteralPath $ConfigPath -Encoding UTF8)
    $inWsl2 = $false
    foreach ($line in $lines) {
        $trimmed = $line.Trim()
        if ($trimmed -match "^\[(.+)\]$") {
            $inWsl2 = ($Matches[1].Trim() -ieq "wsl2")
            if ($inWsl2) {
                $info.HasWsl2 = $true
            }
            continue
        }
        if ($inWsl2) {
            if ($trimmed -match "^memory\s*=\s*(.+)$") {
                $info.Memory = $Matches[1].Trim()
            } elseif ($trimmed -match "^processors\s*=\s*(.+)$") {
                $info.Processors = $Matches[1].Trim()
            }
        }
    }

    return $info
}

function Set-WslConfigResources {
    param(
        [string]$ConfigPath,
        [string]$Memory,
        [int]$Processors
    )

    $dir = Split-Path -Parent $ConfigPath
    if (-not [string]::IsNullOrWhiteSpace($dir) -and -not (Test-Path -LiteralPath $dir)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }

    $lines = @()
    if (Test-Path -LiteralPath $ConfigPath -PathType Leaf) {
        $raw = Get-Content -LiteralPath $ConfigPath -Raw -Encoding UTF8
        if ($null -ne $raw -and $raw.Length -gt 0) {
            $normalized = ($raw -replace "`r`n", "`n") -replace "`r", "`n"
            $lines = @($normalized -split "`n")
            if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq "") {
                $lines = if ($lines.Count -gt 1) { @($lines[0..($lines.Count - 2)]) } else { @() }
            }
        }
    }

    $output = New-Object System.Collections.Generic.List[string]
    $foundWsl2 = $false
    $inWsl2 = $false
    $wroteMemory = $false
    $wroteProcessors = $false

    foreach ($line in $lines) {
        $trimmed = $line.Trim()
        if ($trimmed -match "^\[(.+)\]$") {
            if ($inWsl2) {
                if (-not $wroteMemory) {
                    $output.Add("memory=$Memory")
                    $wroteMemory = $true
                }
                if (-not $wroteProcessors) {
                    $output.Add("processors=$Processors")
                    $wroteProcessors = $true
                }
            }
            $sectionName = $Matches[1].Trim()
            $inWsl2 = ($sectionName -ieq "wsl2")
            if ($inWsl2) {
                $foundWsl2 = $true
            }
            $output.Add($line)
            continue
        }

        if ($inWsl2 -and $trimmed -match "^memory\s*=") {
            if (-not $wroteMemory) {
                $output.Add("memory=$Memory")
                $wroteMemory = $true
            }
            continue
        }

        if ($inWsl2 -and $trimmed -match "^processors\s*=") {
            if (-not $wroteProcessors) {
                $output.Add("processors=$Processors")
                $wroteProcessors = $true
            }
            continue
        }

        $output.Add($line)
    }

    if ($inWsl2) {
        if (-not $wroteMemory) {
            $output.Add("memory=$Memory")
        }
        if (-not $wroteProcessors) {
            $output.Add("processors=$Processors")
        }
    } elseif (-not $foundWsl2) {
        if ($output.Count -gt 0 -and $output[$output.Count - 1].Trim() -ne "") {
            $output.Add("")
        }
        $output.Add("[wsl2]")
        $output.Add("memory=$Memory")
        $output.Add("processors=$Processors")
    }

    $content = ($output -join "`r`n") + "`r`n"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($ConfigPath, $content, $utf8NoBom)
}

function Save-SelectedDistro {
    param(
        [string]$Distro,
        [string]$FilePath
    )

    if (-not [string]::IsNullOrWhiteSpace($FilePath)) {
        $dir = Split-Path -Parent $FilePath
        if (-not [string]::IsNullOrWhiteSpace($dir) -and -not (Test-Path -LiteralPath $dir)) {
            New-Item -ItemType Directory -Force -Path $dir | Out-Null
        }
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText($FilePath, $Distro, $utf8NoBom)
    }
}

function Write-RestartBanner {
    param(
        [string]$Distro,
        [bool]$WroteWslConfig,
        [string]$WslConfigPath
    )

    Write-Host ""
    Write-Host "==================================================" -ForegroundColor Yellow
    Write-Host "  WINDOWS RESTART REQUIRED" -ForegroundColor Yellow
    Write-Host "==================================================" -ForegroundColor Yellow
    if ($WroteWslConfig) {
        Write-Host "WSL2 limits are saved in:" -ForegroundColor White
        Write-Host "  $WslConfigPath" -ForegroundColor Cyan
    }
    Write-Host "Please restart Windows, then double-click setup.bat again" -ForegroundColor White
    Write-Host "and choose option 1 if '$Distro' is already listed." -ForegroundColor White
}

function Invoke-DebianInstallFlow {
    param(
        [string]$WslConfigPath,
        [int]$RecommendedCpus,
        [int]$TotalCpus
    )

    $debianAlreadyExists = $false
    $state = Get-WslState
    foreach ($d in @($state.Distros)) {
        if ($d -ieq "Debian") {
            $debianAlreadyExists = $true
            break
        }
    }

    Write-Host ""
    Write-Host "=== DEBIAN WSL INSTALL ===" -ForegroundColor Cyan
    Write-Host "Planned WSL2 resource limits ($WslConfigPath):" -ForegroundColor White
    Write-Host "  memory     = $MemorySetting  ($BaseRamGb GB + $HeadroomRamGb GB headroom)" -ForegroundColor Gray
    Write-Host "  processors = $RecommendedCpus  (1/4 of $TotalCpus logical CPU(s), min 1)" -ForegroundColor Gray

    $existingCfg = Get-WslConfigInfo -ConfigPath $WslConfigPath
    $shouldWriteConfig = $false

    if ($existingCfg.Exists) {
        Write-Host ""
        Write-Host "Existing .wslconfig detected at: $WslConfigPath" -ForegroundColor Yellow
        if ($existingCfg.Memory -ne "" -or $existingCfg.Processors -ne "") {
            $memLabel = if ($existingCfg.Memory -ne "") { $existingCfg.Memory } else { "(not set)" }
            $cpuLabel = if ($existingCfg.Processors -ne "") { $existingCfg.Processors } else { "(not set)" }
            Write-Host "  Current [wsl2] memory     = $memLabel" -ForegroundColor Gray
            Write-Host "  Current [wsl2] processors = $cpuLabel" -ForegroundColor Gray
        }
        Write-Host "  Other settings in .wslconfig will be preserved." -ForegroundColor Gray
        while ($true) {
            $cfgReply = (Read-Default -Prompt "Update .wslconfig to memory=$MemorySetting and processors=${RecommendedCpus}? (y/n/c to cancel)" -Default "n").ToLowerInvariant()
            if ($cfgReply -match "^y") {
                $shouldWriteConfig = $true
                break
            } elseif ($cfgReply -match "^n") {
                $shouldWriteConfig = $false
                break
            } elseif ($cfgReply -match "^c") {
                return [PSCustomObject]@{ ExitCode = 2; Distro = "" }
            }
            Write-Host "Please enter y, n, or c." -ForegroundColor Yellow
        }
    } else {
        $shouldWriteConfig = $true
    }

    Write-Host ""
    if ($debianAlreadyExists) {
        Write-Host "'Debian' is already installed in WSL." -ForegroundColor Green
        $confirmUse = Read-Default -Prompt "Use existing 'Debian' install? (Y/n)" -Default "Y"
        if ($confirmUse -notmatch "^[Yy]") {
            return [PSCustomObject]@{ ExitCode = 2; Distro = "" }
        }
    } else {
        $summary = if ($shouldWriteConfig) {
            "Proceed with writing .wslconfig ($MemorySetting RAM, $RecommendedCpus CPU) and installing Debian? (y/N)"
        } else {
            "Proceed with installing Debian in WSL (keeping existing .wslconfig)? (y/N)"
        }
        $confirmInstall = Read-Default -Prompt $summary -Default "N"
        if ($confirmInstall -notmatch "^[Yy]") {
            return [PSCustomObject]@{ ExitCode = 2; Distro = "" }
        }
    }

    if ($shouldWriteConfig) {
        Set-WslConfigResources -ConfigPath $WslConfigPath -Memory $MemorySetting -Processors $RecommendedCpus
        Write-Host "Updated $WslConfigPath (memory=$MemorySetting, processors=$RecommendedCpus)." -ForegroundColor Green
    }

    if (-not $debianAlreadyExists) {
        if (Test-IsAdmin) {
            $installCode = Invoke-WslInstall -Distro "Debian"
        } else {
            Write-Host ""
            Write-Host "Administrator privileges are required to enable WSL and install Debian." -ForegroundColor Yellow
            Write-Host "A UAC prompt will appear now..." -ForegroundColor Cyan

            $scriptPath = $PSCommandPath
            $argList = @(
                "-NoProfile",
                "-ExecutionPolicy", "Bypass",
                "-File", "`"$scriptPath`"",
                "-TargetUserProfile", "`"$TargetUserProfile`"",
                "-WslInstallOnly",
                "-DistroName", "`"Debian`""
            )

            $proc = Start-Process -FilePath "powershell.exe" -ArgumentList $argList -Verb RunAs -Wait -PassThru
            $installCode = $proc.ExitCode
        }

        if ($installCode -eq 3010) {
            Write-RestartBanner -Distro "Debian" -WroteWslConfig $shouldWriteConfig -WslConfigPath $WslConfigPath
            return [PSCustomObject]@{ ExitCode = 3010; Distro = "" }
        }

        if ($installCode -ne 0) {
            Write-Host ""
            Write-Host "ERROR: WSL/Debian installation failed (exit code $installCode)." -ForegroundColor Red
            return [PSCustomObject]@{ ExitCode = $installCode; Distro = "" }
        }
    }

    if ($shouldWriteConfig) {
        $running = @(Get-RunningWslDistros)
        if ($running.Count -eq 0) {
            $null = Invoke-WslCommand -Arguments @("--shutdown") -UnicodeOutput
        } else {
            Write-Host ""
            Write-Host "NOTE: Other WSL distro(s) are currently running: $($running -join ', ')." -ForegroundColor Yellow
            $shutNow = Read-Default -Prompt "Run 'wsl --shutdown' now to apply the new .wslconfig limits? (y/N)" -Default "N"
            if ($shutNow -match "^[Yy]") {
                $null = Invoke-WslCommand -Arguments @("--shutdown") -UnicodeOutput
                Write-Host "WSL shutdown complete; new limits will apply on next launch." -ForegroundColor Green
            } else {
                Write-Host "Run 'wsl --shutdown' later for the new .wslconfig limits to take effect." -ForegroundColor Gray
            }
        }
    }

    return [PSCustomObject]@{ ExitCode = 0; Distro = "Debian" }
}

$TargetUserProfile = $TargetUserProfile.TrimEnd("\")
$WslConfigPath = Join-Path $TargetUserProfile ".wslconfig"
$TotalCpus = [Environment]::ProcessorCount
if ($TotalCpus -lt 1) { $TotalCpus = 1 }
$RecommendedCpus = Get-RecommendedWslProcessors

Write-Host "==================================================" -ForegroundColor Cyan
Write-Host "  Step 0: WSL Linux Environment" -ForegroundColor Cyan
Write-Host "==================================================" -ForegroundColor Cyan
Write-Host "Do you already have a Debian or Ubuntu WSL install, or do you want to install Debian?" -ForegroundColor White
Write-Host ""
Write-Host "  1) I already have Debian or Ubuntu installed" -ForegroundColor White
Write-Host "  2) Install Debian ($MemorySetting RAM [$BaseRamGb GB + $HeadroomRamGb GB headroom], $RecommendedCpus CPU core(s) [1/4 of $TotalCpus])" -ForegroundColor White
Write-Host "  3) Cancel setup" -ForegroundColor Gray
Write-Host ""

$choice = ""
while ($true) {
    $choice = (Read-Host "Select an option (1, 2, or 3)").Trim()
    if ($choice -in @("1", "2", "3")) {
        break
    }
    Write-Host "Please enter 1, 2, or 3." -ForegroundColor Yellow
}

if ($choice -eq "3") {
    Write-Host "Setup cancelled." -ForegroundColor Yellow
    exit 2
}

if ($choice -eq "2") {
    $res = Invoke-DebianInstallFlow -WslConfigPath $WslConfigPath -RecommendedCpus $RecommendedCpus -TotalCpus $TotalCpus
    if ($res.ExitCode -eq 0) {
        Save-SelectedDistro -Distro $res.Distro -FilePath $OutputDistroFile
    } elseif ($res.ExitCode -eq 2) {
        Write-Host "Setup cancelled." -ForegroundColor Yellow
    }
    exit $res.ExitCode
}

$wslState = Get-WslState
if (-not $wslState.Available) {
    Write-Host ""
    Write-Host "wsl.exe was not found on this system." -ForegroundColor Red
    $switchInstall = Read-Default -Prompt "Cannot detect existing distros. Switch to Debian install? (y/N)" -Default "N"
    if ($switchInstall -notmatch "^[Yy]") {
        Write-Host "Setup cancelled." -ForegroundColor Yellow
        exit 2
    }
    $res = Invoke-DebianInstallFlow -WslConfigPath $WslConfigPath -RecommendedCpus $RecommendedCpus -TotalCpus $TotalCpus
    if ($res.ExitCode -eq 0) {
        Save-SelectedDistro -Distro $res.Distro -FilePath $OutputDistroFile
    } elseif ($res.ExitCode -eq 2) {
        Write-Host "Setup cancelled." -ForegroundColor Yellow
    }
    exit $res.ExitCode
}

if ($wslState.NeedsUpdate) {
    Write-Host ""
    Write-Host "WSL reports that it must be updated before listing installed distros." -ForegroundColor Yellow
    if ($wslState.Message -ne "") {
        Write-Host $wslState.Message -ForegroundColor Gray
    }
    Write-Host "Please run 'wsl --update' (or choose option 2 to install Debian) and re-run setup.bat." -ForegroundColor Yellow
    exit 1
}

$allDistros = @($wslState.Distros)
$matchingDistros = @()
foreach ($d in $allDistros) {
    if ($d -match "(?i)(debian|ubuntu)") {
        $matchingDistros += $d
    }
}

$selectedDistro = ""

if ($allDistros.Count -eq 0) {
    Write-Host ""
    Write-Host "No WSL distributions were detected on this machine." -ForegroundColor Yellow
    $installInstead = Read-Default -Prompt "Install Debian instead ($MemorySetting RAM, $RecommendedCpus CPU)? (y/N)" -Default "N"
    if ($installInstead -notmatch "^[Yy]") {
        Write-Host "Setup cancelled." -ForegroundColor Yellow
        exit 2
    }
    $res = Invoke-DebianInstallFlow -WslConfigPath $WslConfigPath -RecommendedCpus $RecommendedCpus -TotalCpus $TotalCpus
    if ($res.ExitCode -eq 0) {
        Save-SelectedDistro -Distro $res.Distro -FilePath $OutputDistroFile
    } elseif ($res.ExitCode -eq 2) {
        Write-Host "Setup cancelled." -ForegroundColor Yellow
    }
    exit $res.ExitCode
}

$displayList = @(if ($matchingDistros.Count -gt 0) { $matchingDistros } else { $allDistros })
Write-Host ""
if ($matchingDistros.Count -gt 0) {
    Write-Host "Detected Debian/Ubuntu WSL distro(s):" -ForegroundColor Cyan
} else {
    Write-Host "No distro named Debian/Ubuntu matched automatically. Installed WSL distro(s):" -ForegroundColor Yellow
}

for ($i = 0; $i -lt $displayList.Count; $i++) {
    Write-Host ("  {0}) {1}" -f ($i + 1), $displayList[$i]) -ForegroundColor White
}

if ($matchingDistros.Count -eq 0 -and $allDistros.Count -gt 0) {
    Write-Host "  (You can also type 'install' to install Debian instead.)" -ForegroundColor Gray
}

$defaultIdx = 1
for ($i = 0; $i -lt $displayList.Count; $i++) {
    if ($displayList[$i] -ieq "Debian") {
        $defaultIdx = $i + 1
        break
    }
}

while ($true) {
    $pick = Read-Default -Prompt "Select distro number (or type distro name, or 'install' for Debian)" -Default ([string]$defaultIdx)
    if ($pick -ieq "install") {
        $res = Invoke-DebianInstallFlow -WslConfigPath $WslConfigPath -RecommendedCpus $RecommendedCpus -TotalCpus $TotalCpus
        if ($res.ExitCode -eq 0) {
            Save-SelectedDistro -Distro $res.Distro -FilePath $OutputDistroFile
        } elseif ($res.ExitCode -eq 2) {
            Write-Host "Setup cancelled." -ForegroundColor Yellow
        }
        exit $res.ExitCode
    }
    if ($pick -match "^\d+$") {
        $idx = [int]$pick
        if ($idx -ge 1 -and $idx -le $displayList.Count) {
            $selectedDistro = $displayList[$idx - 1]
            break
        }
        Write-Host "Please enter a number between 1 and $($displayList.Count)." -ForegroundColor Yellow
        continue
    }
    $exact = $null
    foreach ($d in $allDistros) {
        if ($d -ieq $pick) {
            $exact = $d
            break
        }
    }
    if ($null -ne $exact) {
        $selectedDistro = $exact
        break
    }
    Write-Host "Distro '$pick' was not found in installed WSL distros ($($allDistros -join ', '))." -ForegroundColor Yellow
}

Write-Host "Using existing WSL distro: $selectedDistro" -ForegroundColor Green
Save-SelectedDistro -Distro $selectedDistro -FilePath $OutputDistroFile
exit 0
