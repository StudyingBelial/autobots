param(
    [Parameter(Mandatory = $true)]
    [string]$RepoDir,

    [string]$TargetUserProfile = $env:USERPROFILE,

    [switch]$WslInstallOnly,

    [string]$DistroName = "Debian",

    [string]$WslDistro = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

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
    return (Get-WslState).Distros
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
        $afterUpdate = Get-WslDistros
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
        $afterUpdate = Get-WslDistros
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

if ([string]::IsNullOrWhiteSpace($WslDistro)) {
    $wslBootstrap = Join-Path $PSScriptRoot "setup_wsl.ps1"
    if (Test-Path -LiteralPath $wslBootstrap) {
        $tmpDistroFile = [System.IO.Path]::GetTempFileName()
        try {
            & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $wslBootstrap -TargetUserProfile $TargetUserProfile -OutputDistroFile $tmpDistroFile
            $wslExit = $LASTEXITCODE
            if ($wslExit -eq 3010 -or $wslExit -eq 2) {
                exit 0
            }
            if ($wslExit -ne 0) {
                exit $wslExit
            }
            $WslDistro = (Get-Content -LiteralPath $tmpDistroFile -Raw -Encoding UTF8).Trim()
            if ([string]::IsNullOrWhiteSpace($WslDistro)) {
                Write-Host "No WSL distro was selected. Setup aborted." -ForegroundColor Yellow
                exit 1
            }
        } finally {
            Remove-Item -LiteralPath $tmpDistroFile -Force -ErrorAction SilentlyContinue
        }
    }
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

function ConvertTo-WslPath {
    param(
        [string]$Distro,
        [string]$User = "",
        [string]$WinPath
    )

    if ([string]::IsNullOrWhiteSpace($WinPath)) {
        return ""
    }

    $normalized = $WinPath -replace "\\", "/"
    if ($User -ne "") {
        $res = Invoke-WslCommand -Arguments @("-d", $Distro, "-u", $User, "--", "wslpath", "-u", $normalized)
    } else {
        $res = Invoke-WslCommand -Arguments @("-d", $Distro, "--", "wslpath", "-u", $normalized)
    }
    if ($res.ExitCode -ne 0) {
        return ""
    }
    return $res.Output
}

function Get-ModelIdFromPath {
    param([string]$LoaderPath)

    $clean = Strip-Quotes $LoaderPath
    if ([string]::IsNullOrWhiteSpace($clean)) {
        return ""
    }

    $genericNames = @(
        "start", "run", "load", "launch", "serve", "server",
        "start_server", "start-server", "load_model", "load-model",
        "run_model", "run-model", "model", "bat", "init", "boot"
    )

    $fileName = [System.IO.Path]::GetFileNameWithoutExtension($clean)
    if (-not [string]::IsNullOrWhiteSpace($fileName) -and ($genericNames -notcontains $fileName.ToLowerInvariant())) {
        return $fileName.Trim()
    }

    $parent = Split-Path -Parent $clean
    if (-not [string]::IsNullOrWhiteSpace($parent)) {
        $parentName = Split-Path -Leaf $parent
        if (-not [string]::IsNullOrWhiteSpace($parentName) -and $parentName -notmatch "^[A-Za-z]:\\?$") {
            return $parentName.Trim()
        }
    }

    if (-not [string]::IsNullOrWhiteSpace($fileName)) {
        return $fileName.Trim()
    }

    return ""
}

function Get-PortFromLoaderBat {
    param([string]$LoaderPath)

    $clean = Strip-Quotes $LoaderPath
    if ([string]::IsNullOrWhiteSpace($clean) -or -not (Test-Path -LiteralPath $clean -PathType Leaf)) {
        return ""
    }

    try {
        $text = Get-Content -LiteralPath $clean -Raw -Encoding UTF8
        $patterns = @(
            "--port(?:=|\s+)(\d+)",
            "(?:^|\s)-p\s+(\d+)",
            "\bPORT\s*=\s*""?(\d+)""?"
        )
        foreach ($pattern in $patterns) {
            if ($text -match $pattern) {
                $port = [int]$Matches[1]
                if ($port -ge 1 -and $port -le 65535) {
                    return [string]$port
                }
            }
        }
    } catch {
    }

    return ""
}

function Normalize-JobsDir {
    param(
        [string]$RawPath,
        [string]$BaseDir
    )

    $clean = (Strip-Quotes $RawPath).TrimEnd("\")
    if ([string]::IsNullOrWhiteSpace($clean)) {
        return (Join-Path $BaseDir "jobs")
    }

    $leaf = Split-Path -Leaf $clean
    if ($leaf -ieq "jobs") {
        return $clean
    }

    return (Join-Path $clean "jobs")
}

function Strip-Quotes {
    param([string]$Value)
    if ($null -eq $Value) { return "" }
    return $Value.Trim().Trim('"').Trim("'")
}

function Normalize-BaseUrl {
    param([string]$RawInput)

    $v = (Strip-Quotes $RawInput).TrimEnd("/")
    if ([string]::IsNullOrWhiteSpace($v)) {
        return ""
    }

    if ($v -notmatch "^https?://") {
        $v = "http://$v"
    }

    try {
        $uri = [Uri]$v
        if ($uri.AbsolutePath -eq "/" -or [string]::IsNullOrWhiteSpace($uri.AbsolutePath)) {
            $v = "$($v.TrimEnd('/'))/v1"
        }
    } catch {
    }

    return $v
}

function Derive-HealthUrl {
    param([string]$BaseUrl)

    if ([string]::IsNullOrWhiteSpace($BaseUrl)) {
        return ""
    }

    try {
        $uri = [Uri]$BaseUrl
        $portPart = ""
        if (-not $uri.IsDefaultPort) {
            $portPart = ":$($uri.Port)"
        }
        return "$($uri.Scheme)://$($uri.Host)$portPart/health"
    } catch {
        return ""
    }
}

function Get-ConfigValue {
    param(
        $ConfigObj,
        [string]$Name,
        [string]$Fallback = ""
    )

    if ($null -eq $ConfigObj) { return $Fallback }
    $prop = $ConfigObj.PSObject.Properties[$Name]
    if ($null -eq $prop -or $null -eq $prop.Value) { return $Fallback }
    $str = [string]$prop.Value
    if ($str -eq "") { return $Fallback }
    return $str
}

function Get-DefaultProfiles {
    return [ordered]@{
        common = [ordered]@{
            tools      = @("read", "bash", "edit", "write", "grep", "find", "ls")
            extensions = @()
            skills     = @()
        }
        coding = [ordered]@{
            tools      = @()
            extensions = @()
            skills     = @()
        }
        research = [ordered]@{
            tools      = @("web_search", "fetch_content", "get_search_content", "source_check")
            extensions = @()
            skills     = @()
        }
        automation = [ordered]@{
            tools      = @()
            extensions = @()
            skills     = @()
        }
    }
}

function Test-WslDistroReady {
    param([string]$Distro)

    $res = Invoke-WslCommand -Arguments @("-d", $Distro, "-u", "root", "--", "true")
    return ($res.ExitCode -eq 0)
}

function Get-DefaultDebianUser {
    param([string]$Distro)

    $res = Invoke-WslCommand -Arguments @("-d", $Distro, "-u", "root", "--", "awk", "-F:", '$3 >= 1000 && $1 != "nobody" {print $1; exit}', "/etc/passwd")
    if ($res.ExitCode -eq 0 -and $res.Output -ne "") {
        return ($res.Output -split "\r?\n" | Select-Object -First 1).Trim()
    }
    return ""
}

function Ensure-DebianUser {
    param([string]$Distro)

    $existing = Get-DefaultDebianUser -Distro $Distro
    if ($existing -ne "") {
        Write-Host "Using existing '$Distro' user: $existing" -ForegroundColor Green
        return $existing
    }

    Write-Host ""
    Write-Host "Fresh '$Distro' install detected (no default Linux user yet)." -ForegroundColor Cyan

    $sanitized = ($env:USERNAME.ToLower() -replace "[^a-z0-9_-]", "")
    if ([string]::IsNullOrWhiteSpace($sanitized) -or $sanitized -notmatch "^[a-z_]") {
        $sanitized = "automation"
    }

    $unixUser = ""
    while ($true) {
        $unixUser = (Read-Default -Prompt "Enter a Linux username for '$Distro'" -Default $sanitized).ToLower()
        if ($unixUser -match "^[a-z_][a-z0-9_-]*$" -and $unixUser -ne "root") {
            break
        }
        Write-Host "Invalid username. Use lowercase letters, numbers, '-' or '_', starting with a letter." -ForegroundColor Yellow
    }

    Write-Host "Creating Linux user '$unixUser' in '$Distro'..." -ForegroundColor Cyan
    $idRes = Invoke-WslCommand -Arguments @("-d", $Distro, "-u", "root", "--", "id", $unixUser)
    if ($idRes.ExitCode -ne 0) {
        & wsl.exe -d $Distro -u root -- useradd -m -s /bin/bash -G sudo $unixUser
        if ($LASTEXITCODE -ne 0) {
            throw "Failed to create Linux user '$unixUser' in '$Distro'."
        }
    }

    $setPwd = Read-Default -Prompt "Set a password for '$unixUser' now (needed for sudo inside '$Distro')? (y/N)" -Default "N"
    if ($setPwd -match "^[Yy]") {
        & wsl.exe -d $Distro -u root -- passwd $unixUser
    }

    Write-Host "Setting '$unixUser' as the default user in /etc/wsl.conf..." -ForegroundColor Cyan
    $wslConfLines = @(
        'user="$1"'
        'conf="/etc/wsl.conf"'
        'if [ ! -f "$conf" ]; then'
        '    printf "[user]\ndefault=%s\n" "$user" > "$conf"'
        'elif grep -q "^\[user\]" "$conf"; then'
        '    awk -v u="$user" ''/^\[user\]$/{in_u=1;print;next} /^\[/{if(in_u&&!done){print "default=" u;done=1};in_u=0;print;next} in_u&&/^[[:space:]]*default[[:space:]]*=/{print "default=" u;done=1;next} {print} END{if(in_u&&!done)print "default=" u}'' "$conf" > "$conf.tmp" && mv "$conf.tmp" "$conf"'
        'else'
        '    printf "\n[user]\ndefault=%s\n" "$user" >> "$conf"'
        'fi'
    )
    $tmpConfScript = [System.IO.Path]::GetTempFileName()
    $utf8NoBomLocal = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($tmpConfScript, (($wslConfLines -join "`n") + "`n"), $utf8NoBomLocal)
    try {
        $wslTmpConf = ConvertTo-WslPath -Distro $Distro -User "root" -WinPath $tmpConfScript
        if ([string]::IsNullOrWhiteSpace($wslTmpConf)) {
            throw "Failed to translate temporary config script path into WSL path."
        }
        & wsl.exe -d $Distro -u root -- bash $wslTmpConf $unixUser
        if ($LASTEXITCODE -ne 0) {
            throw "Failed to update /etc/wsl.conf."
        }
    } finally {
        Remove-Item -LiteralPath $tmpConfScript -Force -ErrorAction SilentlyContinue
    }

    $null = Invoke-WslCommand -Arguments @("--terminate", $Distro) -UnicodeOutput
    Write-Host "Default '$Distro' user configured as '$unixUser'." -ForegroundColor Green
    return $unixUser
}

function Get-AgentSummary {
    param([string]$AgentFolder)

    $name = Split-Path -Leaf $AgentFolder
    $agentsMd = Join-Path $AgentFolder "AGENTS.md"
    $skillsDir = Join-Path $AgentFolder "skills"
    $hasMd = Test-Path -LiteralPath $agentsMd
    $hasSkills = Test-Path -LiteralPath $skillsDir
    $summary = ""

    if ($hasMd) {
        try {
            $lines = Get-Content -LiteralPath $agentsMd -Encoding UTF8 -TotalCount 20
            foreach ($line in $lines) {
                $trimmed = $line.Trim()
                if ($trimmed -eq "" -or $trimmed -eq "---") { continue }
                if ($trimmed -match "^#+\s*(.+)$") {
                    $summary = $Matches[1].Trim()
                    break
                }
                $summary = $trimmed
                break
            }
        } catch {
            $summary = ""
        }
    }

    if ($summary.Length -gt 72) {
        $summary = $summary.Substring(0, 69) + "..."
    }

    return [PSCustomObject]@{
        Name      = $name
        Path      = $AgentFolder
        HasMd     = $hasMd
        HasSkills = $hasSkills
        Summary   = $summary
    }
}

function Get-PackagedAgents {
    param([string]$RepoPath)

    $packagedDir = Join-Path $RepoPath "agents"
    if (-not (Test-Path -LiteralPath $packagedDir)) {
        return @()
    }

    $dirs = Get-ChildItem -LiteralPath $packagedDir -Directory -ErrorAction SilentlyContinue | Sort-Object Name
    if (-not $dirs) {
        return @()
    }

    $result = @()
    foreach ($d in $dirs) {
        $result += Get-AgentSummary -AgentFolder $d.FullName
    }
    return $result
}

function Show-PackagedAgents {
    param(
        [string]$RepoPath,
        [string]$Heading = "Packaged default agents (from repo 'agents\' folder):"
    )

    $packagedDir = Join-Path $RepoPath "agents"
    $agents = @(Get-PackagedAgents -RepoPath $RepoPath)

    Write-Host ""
    Write-Host $Heading -ForegroundColor Cyan
    if ($agents.Count -eq 0) {
        Write-Host "  (none found in $packagedDir)" -ForegroundColor Gray
        return $agents
    }

    for ($i = 0; $i -lt $agents.Count; $i++) {
        $a = $agents[$i]
        $tags = @()
        if ($a.HasMd) { $tags += "AGENTS.md" } else { $tags += "no AGENTS.md" }
        if ($a.HasSkills) { $tags += "skills" }
        $tagText = $tags -join ", "
        if ($a.Summary -ne "") {
            Write-Host ("  {0}) {1} [{2}] - {3}" -f ($i + 1), $a.Name, $tagText, $a.Summary) -ForegroundColor White
        } else {
            Write-Host ("  {0}) {1} [{2}]" -f ($i + 1), $a.Name, $tagText) -ForegroundColor White
        }
    }
    return $agents
}

function Copy-PackagedAgents {
    param(
        [string]$RepoPath,
        [string]$TargetDir
    )

    $packaged = @(Get-PackagedAgents -RepoPath $RepoPath)
    if ($packaged.Count -eq 0) {
        return 0
    }

    if (-not (Test-Path -LiteralPath $TargetDir)) {
        New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
    }

    $copied = 0
    foreach ($a in $packaged) {
        $dest = Join-Path $TargetDir $a.Name
        if (-not (Test-Path -LiteralPath $dest)) {
            Copy-Item -LiteralPath $a.Path -Destination $dest -Recurse -Force
            Write-Host "  Copied default agent: $($a.Name) -> $dest" -ForegroundColor Green
            $copied++
        } else {
            Write-Host "  Kept existing agent:  $($a.Name) (already exists in $TargetDir)" -ForegroundColor Gray
        }
    }
    return $copied
}

function Show-ActiveAgents {
    param([string]$TargetDir)

    Write-Host ""
    Write-Host "Configured agents directory ($TargetDir):" -ForegroundColor Cyan
    if (-not (Test-Path -LiteralPath $TargetDir)) {
        Write-Host "  (directory does not exist yet)" -ForegroundColor Gray
        return
    }

    $dirs = Get-ChildItem -LiteralPath $TargetDir -Directory -ErrorAction SilentlyContinue | Sort-Object Name
    if (-not $dirs) {
        Write-Host "  (no agent folders found)" -ForegroundColor Gray
        return
    }

    for ($i = 0; $i -lt $dirs.Count; $i++) {
        $a = Get-AgentSummary -AgentFolder $dirs[$i].FullName
        $tags = @()
        if ($a.HasMd) { $tags += "AGENTS.md" } else { $tags += "no AGENTS.md" }
        if ($a.HasSkills) { $tags += "skills" }
        $tagText = $tags -join ", "
        if ($a.Summary -ne "") {
            Write-Host ("  {0}) {1} [{2}] - {3}" -f ($i + 1), $a.Name, $tagText, $a.Summary) -ForegroundColor White
        } else {
            Write-Host ("  {0}) {1} [{2}]" -f ($i + 1), $a.Name, $tagText) -ForegroundColor White
        }
    }
}

function Copy-RuntimeFiles {
    param(
        [string]$RepoPath,
        [string]$TargetDir
    )

    $runtimeDir = Join-Path $RepoPath "runtime"
    if (-not (Test-Path -LiteralPath $runtimeDir)) {
        throw "Missing runtime directory: $runtimeDir"
    }

    if (-not (Test-Path -LiteralPath $TargetDir)) {
        New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
    }

    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $items = Get-ChildItem -LiteralPath $runtimeDir -Recurse -Force -ErrorAction SilentlyContinue
    if ($null -eq $items) {
        return
    }

    foreach ($item in $items) {
        $rel = $item.FullName.Substring($runtimeDir.Length).TrimStart("\")
        $dest = Join-Path $TargetDir $rel
        if ($item.PSIsContainer) {
            if (-not (Test-Path -LiteralPath $dest)) {
                New-Item -ItemType Directory -Force -Path $dest | Out-Null
            }
            continue
        }
        $parent = Split-Path -Parent $dest
        if (-not (Test-Path -LiteralPath $parent)) {
            New-Item -ItemType Directory -Force -Path $parent | Out-Null
        }
        $ext = $item.Extension.ToLowerInvariant()
        if ($ext -eq ".sh") {
            $content = ((Get-Content -LiteralPath $item.FullName -Raw -Encoding UTF8) -replace "`r`n", "`n") -replace "`r", "`n"
            [System.IO.File]::WriteAllText($dest, $content, $utf8NoBom)
        } elseif ($ext -eq ".bat" -or $ext -eq ".ps1") {
            $content = (((Get-Content -LiteralPath $item.FullName -Raw -Encoding UTF8) -replace "`r`n", "`n") -replace "`r", "`n") -replace "`n", "`r`n"
            [System.IO.File]::WriteAllText($dest, $content, $utf8NoBom)
        } else {
            Copy-Item -LiteralPath $item.FullName -Destination $dest -Force
        }
        Write-Host "  Installed runtime file: $dest" -ForegroundColor Green
    }
}

$RepoDir = (Resolve-Path -LiteralPath $RepoDir).Path.TrimEnd("\")
$TargetUserProfile = $TargetUserProfile.TrimEnd("\")
$ConfigDir = Join-Path $TargetUserProfile ".automationjob"
$ConfigPath = Join-Path $ConfigDir "config.json"
$DefaultAgentsDir = Join-Path $ConfigDir "agents"
$PackagedAgentsDir = Join-Path $RepoDir "agents"

if (-not (Test-Path -LiteralPath $ConfigDir)) {
    New-Item -ItemType Directory -Force -Path $ConfigDir | Out-Null
    Write-Host "Created config folder: $ConfigDir" -ForegroundColor Green
} else {
    Write-Host "Using config folder:   $ConfigDir" -ForegroundColor Gray
}

$null = Show-PackagedAgents -RepoPath $RepoDir -Heading "=== DEFAULT PACKAGED AGENTS (repo 'agents\') ==="

$existing = $null
if (Test-Path -LiteralPath $ConfigPath) {
    try {
        $existing = Get-Content -LiteralPath $ConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
        Write-Host "WARNING: Existing config.json could not be parsed and will be regenerated." -ForegroundColor Yellow
        $existing = $null
    }
}

$keepExisting = $false
if ($null -ne $existing) {
    Write-Host ""
    Write-Host "Existing configuration found at: $ConfigPath" -ForegroundColor Cyan
    Write-Host ("  Model Name:      " + (Get-ConfigValue $existing "model_name" ""))
    Write-Host ("  Model IP / URL:  " + (Get-ConfigValue $existing "model_base_url" ""))
    Write-Host ("  Model Loader:    " + (Get-ConfigValue $existing "model_load_bat" "(none)"))
    Write-Host ("  Jobs Dir:        " + (Get-ConfigValue $existing "jobs_dir" (Join-Path $ConfigDir "jobs")))
    Write-Host ""
    $keepReply = Read-Default -Prompt "Keep existing configuration? (Y/n)" -Default "Y"
    if ($keepReply -match "^[Yy]") {
        $keepExisting = $true
    }
}

if ($keepExisting) {
    if (-not [string]::IsNullOrWhiteSpace($WslDistro)) {
        $wslDistro = $WslDistro.Trim()
    } else {
        $wslDistro = Get-ConfigValue $existing "wsl_distro" "Debian"
    }
    $modelLoadBat = Strip-Quotes (Get-ConfigValue $existing "model_load_bat" "")
    $modelName = Get-ConfigValue $existing "model_name" ""
    if ($modelName -eq "" -and $modelLoadBat -ne "") {
        $modelName = Get-ModelIdFromPath $modelLoadBat
    }
    $modelBaseUrl = Normalize-BaseUrl (Get-ConfigValue $existing "model_base_url" "http://auto:8080/v1")
    $modelHealthUrl = Derive-HealthUrl $modelBaseUrl
    $rawTimeout = Get-ConfigValue $existing "model_start_timeout" "180"
    if ($rawTimeout -match "^[0-9]+$") {
        $modelStartTimeout = [int]$rawTimeout
    } else {
        $modelStartTimeout = 180
    }
    $agentsDir = $DefaultAgentsDir
    $baseDir = $ConfigDir
    $jobsDir = Normalize-JobsDir -RawPath (Get-ConfigValue $existing "jobs_dir" (Join-Path $ConfigDir "jobs")) -BaseDir $baseDir
    $logsDir = Join-Path $baseDir "logs"

    $piProfiles = Get-DefaultProfiles
    if ($null -ne $existing -and $null -ne $existing.PSObject.Properties["pi_profiles"]) {
        $piProfiles = $existing.pi_profiles
    }

    $config = [ordered]@{
        wsl_distro          = $wslDistro
        model_provider      = "local"
        model_name          = $modelName
        model_api           = "openai-completions"
        model_base_url      = $modelBaseUrl
        model_health_url    = $modelHealthUrl
        model_api_key       = "local"
        model_load_bat      = $modelLoadBat
        model_start_timeout = $modelStartTimeout
        agents_dir          = $agentsDir
        base_dir            = $baseDir
        jobs_dir            = $jobsDir
        logs_dir            = $logsDir
        pi_profiles         = $piProfiles
    }

    $json = ($config | ConvertTo-Json -Depth 10) -replace "`r`n", "`n"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($ConfigPath, "$json`n", $utf8NoBom)
} else {
    Write-Host ""
    Write-Host "=== LOCAL CONFIGURATION ===" -ForegroundColor Cyan
    Write-Host "Press Enter to accept the default value in [brackets]." -ForegroundColor Gray
    Write-Host ""

    if (-not [string]::IsNullOrWhiteSpace($WslDistro)) {
        $wslDistro = $WslDistro.Trim()
    } else {
        $wslDistro = Get-ConfigValue $existing "wsl_distro" "Debian"
    }
    $modelProvider = "local"
    $modelApi = "openai-completions"
    $modelApiKey = "local"

    $rawTimeout = Get-ConfigValue $existing "model_start_timeout" "180"
    if ($rawTimeout -match "^[0-9]+$") {
        $modelStartTimeout = [int]$rawTimeout
    } else {
        $modelStartTimeout = 180
    }

    $defLoader = Get-ConfigValue $existing "model_load_bat" ""
    $rawLoader = Read-Default -Prompt "1) Model loader .bat path" -Default $defLoader
    if ($rawLoader -match "^(none|-)$" -or [string]::IsNullOrWhiteSpace($rawLoader)) {
        $modelLoadBat = ""
    } else {
        $modelLoadBat = Strip-Quotes $rawLoader
        if (-not (Test-Path -LiteralPath $modelLoadBat)) {
            Write-Host "   NOTE: '$modelLoadBat' does not exist yet (saved anyway)." -ForegroundColor Yellow
        }
    }

    $detectedModel = Get-ModelIdFromPath $modelLoadBat
    $defModel = ""
    if ($detectedModel -ne "") {
        $defModel = $detectedModel
    } else {
        $defModel = Get-ConfigValue $existing "model_name" ""
    }

    while ($true) {
        $modelName = Read-Default -Prompt "2) Model name" -Default $defModel
        if (-not [string]::IsNullOrWhiteSpace($modelName)) {
            break
        }
        Write-Host "   Please enter a model name." -ForegroundColor Yellow
    }

    $detectedPort = Get-PortFromLoaderBat $modelLoadBat
    $defBaseUrl = Get-ConfigValue $existing "model_base_url" ""
    if ($defBaseUrl -eq "") {
        if ($detectedPort -ne "") {
            $defBaseUrl = "http://auto:$detectedPort/v1"
        } else {
            $defBaseUrl = "http://auto:8080/v1"
        }
    } elseif ($detectedPort -ne "" -and $defBaseUrl -match "://auto:\d+/") {
        $defBaseUrl = "http://auto:$detectedPort/v1"
    }

    $rawBaseUrl = Read-Default -Prompt "3) Local model IP / host:port" -Default $defBaseUrl
    $modelBaseUrl = Normalize-BaseUrl $rawBaseUrl
    $modelHealthUrl = Derive-HealthUrl $modelBaseUrl

    $agentsDir = $DefaultAgentsDir
    $baseDir = $ConfigDir
    $logsDir = Join-Path $baseDir "logs"

    $defJobsDir = Normalize-JobsDir -RawPath (Get-ConfigValue $existing "jobs_dir" (Join-Path $baseDir "jobs")) -BaseDir $baseDir
    $rawJobsDir = Read-Default -Prompt "4) Jobs directory (folder will be named 'jobs')" -Default $defJobsDir
    $jobsDir = Normalize-JobsDir -RawPath $rawJobsDir -BaseDir $baseDir

    $piProfiles = Get-DefaultProfiles
    if ($null -ne $existing -and $null -ne $existing.PSObject.Properties["pi_profiles"]) {
        $piProfiles = $existing.pi_profiles
    }

    $config = [ordered]@{
        wsl_distro          = $wslDistro
        model_provider      = $modelProvider
        model_name          = $modelName
        model_api           = $modelApi
        model_base_url      = $modelBaseUrl
        model_health_url    = $modelHealthUrl
        model_api_key       = $modelApiKey
        model_load_bat      = $modelLoadBat
        model_start_timeout = $modelStartTimeout
        agents_dir          = $agentsDir
        base_dir            = $baseDir
        jobs_dir            = $jobsDir
        logs_dir            = $logsDir
        pi_profiles         = $piProfiles
    }

    $json = ($config | ConvertTo-Json -Depth 10) -replace "`r`n", "`n"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($ConfigPath, "$json`n", $utf8NoBom)

    Write-Host ""
    Write-Host "Saved configuration to: $ConfigPath" -ForegroundColor Green
}

foreach ($dir in @($agentsDir, $baseDir, $jobsDir, $logsDir)) {
    if (-not [string]::IsNullOrWhiteSpace($dir) -and -not (Test-Path -LiteralPath $dir)) {
        try {
            New-Item -ItemType Directory -Force -Path $dir | Out-Null
            Write-Host "Created directory: $dir" -ForegroundColor Gray
        } catch {
            Write-Host "WARNING: Could not create directory '$dir': $_" -ForegroundColor Yellow
        }
    }
}

Write-Host ""
Write-Host "Installing runtime files into: $ConfigDir" -ForegroundColor Cyan
Copy-RuntimeFiles -RepoPath $RepoDir -TargetDir $ConfigDir

$usingDefaultAgents = ($agentsDir.TrimEnd("\") -ieq $DefaultAgentsDir.TrimEnd("\"))
if ($usingDefaultAgents) {
    $packagedList = @(Get-PackagedAgents -RepoPath $RepoDir)
    if ($packagedList.Count -gt 0) {
        Write-Host ""
        Write-Host "Syncing packaged default agents into: $agentsDir" -ForegroundColor Cyan
        $null = Copy-PackagedAgents -RepoPath $RepoDir -TargetDir $agentsDir
    }
} else {
    $existingCustom = Get-ChildItem -LiteralPath $agentsDir -Directory -ErrorAction SilentlyContinue
    if (-not $existingCustom) {
        $packagedList = @(Get-PackagedAgents -RepoPath $RepoDir)
        if ($packagedList.Count -gt 0) {
            Write-Host ""
            Write-Host "Custom agents directory '$agentsDir' is currently empty." -ForegroundColor Yellow
            $copyDefaults = Read-Default -Prompt "Copy packaged default agents into it? (Y/n)" -Default "Y"
            if ($copyDefaults -match "^[Yy]") {
                $null = Copy-PackagedAgents -RepoPath $RepoDir -TargetDir $agentsDir
            }
        }
    }
}

Show-ActiveAgents -TargetDir $agentsDir

Write-Host ""
Write-Host "=== WSL & $wslDistro SETUP ===" -ForegroundColor Cyan

$wslState = Get-WslState
$distros = $wslState.Distros
$distroInstalled = $false
foreach ($d in $distros) {
    if ($d -ieq $wslDistro) {
        $distroInstalled = $true
        break
    }
}

if (-not $distroInstalled) {
    if ($wslState.NeedsUpdate) {
        Write-Host "WSL must be updated to the latest version before checking '$wslDistro'." -ForegroundColor Yellow
    } else {
        Write-Host "'$wslDistro' is not installed on WSL yet." -ForegroundColor Yellow
    }

    if (Test-IsAdmin) {
        $installCode = Invoke-WslInstall -Distro $wslDistro
    } else {
        Write-Host "Administrator privileges are required to enable WSL and install '$wslDistro'." -ForegroundColor Yellow
        Write-Host "A UAC prompt will appear now..." -ForegroundColor Cyan

        $scriptPath = $MyInvocation.MyCommand.Path
        $argList = @(
            "-NoProfile",
            "-ExecutionPolicy", "Bypass",
            "-File", "`"$scriptPath`"",
            "-RepoDir", "`"$RepoDir`"",
            "-TargetUserProfile", "`"$TargetUserProfile`"",
            "-WslInstallOnly",
            "-DistroName", "`"$wslDistro`""
        )

        $proc = Start-Process -FilePath "powershell.exe" -ArgumentList $argList -Verb RunAs -Wait -PassThru
        $installCode = $proc.ExitCode
    }

    if ($installCode -eq 3010) {
        Write-Host ""
        Write-Host "==================================================" -ForegroundColor Yellow
        Write-Host "  WINDOWS RESTART REQUIRED" -ForegroundColor Yellow
        Write-Host "==================================================" -ForegroundColor Yellow
        Write-Host "Your configuration is already saved in:" -ForegroundColor White
        Write-Host "  $ConfigPath" -ForegroundColor Cyan
        Write-Host ""
        Write-Host "Please restart Windows, then double-click setup.bat again" -ForegroundColor White
        Write-Host "to finish installing dependencies and Pi inside $wslDistro." -ForegroundColor White
        exit 0
    }

    if ($installCode -ne 0) {
        Write-Host ""
        Write-Host "ERROR: WSL/$wslDistro installation failed (exit code $installCode)." -ForegroundColor Red
        Write-Host "If Windows asked for a reboot or WSL was just enabled, restart Windows and re-run setup.bat." -ForegroundColor Yellow
        exit $installCode
    }
}

if (-not (Test-WslDistroReady -Distro $wslDistro)) {
    Write-Host ""
    Write-Host "WSL distro '$wslDistro' is installed but not yet ready to launch." -ForegroundColor Yellow
    Write-Host "This usually means Windows needs a restart after enabling WSL2." -ForegroundColor Yellow
    Write-Host "Your configuration is saved at: $ConfigPath" -ForegroundColor Cyan
    Write-Host "Restart Windows and double-click setup.bat again to finish setup." -ForegroundColor White
    exit 0
}

Write-Host "'$wslDistro' is installed and ready." -ForegroundColor Green

$debianSetupScript = Join-Path $RepoDir "scripts\setup_debian.sh"
if (-not (Test-Path -LiteralPath $debianSetupScript)) {
    Write-Host "ERROR: Missing script: $debianSetupScript" -ForegroundColor Red
    exit 1
}

$tmpDebianScriptWin = [System.IO.Path]::GetTempFileName()
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$lfScript = ((Get-Content -LiteralPath $debianSetupScript -Raw -Encoding UTF8) -replace "`r`n", "`n") -replace "`r", "`n"
[System.IO.File]::WriteAllText($tmpDebianScriptWin, $lfScript, $utf8NoBom)

try {
    $wslScriptPath = ConvertTo-WslPath -Distro $wslDistro -User "root" -WinPath $tmpDebianScriptWin
    $wslConfigPath = ConvertTo-WslPath -Distro $wslDistro -User "root" -WinPath $ConfigPath

    if ([string]::IsNullOrWhiteSpace($wslScriptPath) -or [string]::IsNullOrWhiteSpace($wslConfigPath)) {
        Write-Host "ERROR: Could not translate Windows paths into WSL paths." -ForegroundColor Red
        exit 1
    }

    Write-Host ""
    Write-Host "=== INSTALLING SYSTEM DEPENDENCIES (as root) ===" -ForegroundColor Cyan
    & wsl.exe -d $wslDistro -u root -- bash $wslScriptPath --system
    if ($LASTEXITCODE -ne 0) {
        Write-Host "ERROR: System dependency installation failed inside $wslDistro." -ForegroundColor Red
        exit $LASTEXITCODE
    }

    $debianUser = Ensure-DebianUser -Distro $wslDistro

    Write-Host ""
    Write-Host "=== INSTALLING PI & CONFIGURING AGENT (as $debianUser) ===" -ForegroundColor Cyan
    & wsl.exe -d $wslDistro -u $debianUser -- bash $wslScriptPath --user $wslConfigPath
    if ($LASTEXITCODE -ne 0) {
        Write-Host "ERROR: Pi installation/configuration failed inside $wslDistro." -ForegroundColor Red
        exit $LASTEXITCODE
    }
} finally {
    Remove-Item -LiteralPath $tmpDebianScriptWin -Force -ErrorAction SilentlyContinue
}

$orchestratorPath = Join-Path $ConfigDir "orchestrator.sh"
if (Test-Path -LiteralPath $orchestratorPath) {
    $wslOrchPath = ConvertTo-WslPath -Distro $wslDistro -User $debianUser -WinPath $orchestratorPath
    if (-not [string]::IsNullOrWhiteSpace($wslOrchPath)) {
        $null = Invoke-WslCommand -Arguments @("-d", $wslDistro, "-u", $debianUser, "--", "chmod", "+x", $wslOrchPath)
    }
}

Write-Host ""
Write-Host "==================================================" -ForegroundColor Green
Write-Host "  SETUP COMPLETE" -ForegroundColor Green
Write-Host "==================================================" -ForegroundColor Green
Write-Host "Config saved to:  $ConfigPath" -ForegroundColor White
Write-Host "Runtime folder:   $ConfigDir" -ForegroundColor White
Write-Host "Agents directory: $agentsDir" -ForegroundColor White
Write-Host "Jobs directory:   $jobsDir" -ForegroundColor White
Write-Host "Logs directory:   $logsDir" -ForegroundColor White
Write-Host "WSL distro:       $wslDistro (user: $debianUser)" -ForegroundColor White
Show-ActiveAgents -TargetDir $agentsDir
Write-Host ""
Write-Host "Next steps:" -ForegroundColor Cyan
Write-Host "  1. Review or customize agents inside '$agentsDir' (each subfolder has an AGENTS.md file)."
Write-Host "  2. Create a job folder inside '$jobsDir' (project_dir.txt, execution_order.sh, numbered tasks)."
Write-Host "  3. Run '$ConfigDir\run.bat' to launch the orchestrator."
exit 0
