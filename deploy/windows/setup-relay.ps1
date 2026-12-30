<#
.SYNOPSIS
    Installs, upgrades, reloads, or uninstalls Stream.Bond Relay as a background Windows Service.
.DESCRIPTION
    Sets up `stream-bond-relay.exe` as an auto-starting Windows Service (`StreamBondRelay`)
    with automatic crash recovery, rotating file logging, live disk hot-reload on
    `linux-relay.toml`, and an inbound Windows Defender Firewall rule for UDP ingress.
.EXAMPLE
    .\setup-relay.ps1
    Installs (or upgrades) the StreamBondRelay Windows Service and opens UDP port 41000.
.EXAMPLE
    .\setup-relay.ps1 -Reload
    Immediately triggers a zero-downtime config reload from disk (Windows equivalent of SIGHUP).
.EXAMPLE
    .\setup-relay.ps1 -Uninstall
    Stops and removes the StreamBondRelay Windows Service and firewall rule.
#>
[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Uninstall,
    [switch]$Reload,
    [int]$Port = 41000,
    [string]$InstallDir = "C:\ProgramData\StreamBond\relay",
    [string]$ServiceName = "StreamBondRelay"
)

$ErrorActionPreference = "Stop"

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-IsAdmin)) {
    Write-Error "Please run this script from an elevated Administrator PowerShell prompt."
    exit 1
}

$FirewallRuleName = "StreamBond Relay UDP $Port"

if ($Reload) {
    Write-Host "Sending live config reload signal (PARAMCHANGE) to $ServiceName..." -ForegroundColor Cyan
    & sc.exe paramchange $ServiceName
    if ($LASTEXITCODE -ne 0) {
        Write-Error "Failed to signal $ServiceName (exit code $LASTEXITCODE). Ensure the service is running."
        exit $LASTEXITCODE
    }
    Write-Host "Live reload signal delivered. Check $InstallDir\relay.log for confirmation." -ForegroundColor Green
    exit 0
}

if ($Uninstall) {
    Write-Host "Removing Windows Service '$ServiceName'..." -ForegroundColor Yellow
    $existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if ($existing) {
        if ($existing.Status -ne "Stopped") {
            Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
            Start-Sleep -Seconds 2
        }
        & sc.exe delete $ServiceName | Out-Null
        Write-Host "Service '$ServiceName' deleted." -ForegroundColor Green
    } else {
        Write-Host "Service '$ServiceName' is not installed." -ForegroundColor Gray
    }

    $fw = Get-NetFirewallRule -DisplayName $FirewallRuleName -ErrorAction SilentlyContinue
    if ($fw) {
        Remove-NetFirewallRule -DisplayName $FirewallRuleName
        Write-Host "Firewall rule '$FirewallRuleName' removed." -ForegroundColor Green
    }

    Write-Host "Config and logs in '$InstallDir' were preserved. Delete that folder manually if no longer needed." -ForegroundColor Cyan
    exit 0
}

# Default action is Install / Upgrade
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Resolve-Path (Join-Path $ScriptDir "..\..") -ErrorAction SilentlyContinue

# Locate stream-bond-relay.exe (either adjacent in release ZIP or built from repo)
$CandidateBins = @(
    (Join-Path $ScriptDir "stream-bond-relay.exe"),
    (Join-Path (Get-Location) "stream-bond-relay.exe")
)
if ($RepoRoot) {
    $CandidateBins += (Join-Path $RepoRoot "target\release\stream-bond-relay.exe")
}

$SourceBin = $CandidateBins | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $SourceBin -and $RepoRoot -and (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host "Building stream-bond-relay.exe in release mode..." -ForegroundColor Cyan
    Push-Location $RepoRoot
    try {
        & cargo build --release -p linux-relay --bin stream-bond-relay
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
    $SourceBin = Join-Path $RepoRoot "target\release\stream-bond-relay.exe"
}

if (-not $SourceBin -or -not (Test-Path $SourceBin)) {
    Write-Error "Could not locate stream-bond-relay.exe next to this script or in target\release."
    exit 1
}

# Locate sample linux-relay.toml
$CandidateConfigs = @(
    (Join-Path $ScriptDir "linux-relay.toml"),
    (Join-Path $ScriptDir "config\linux-relay.toml")
)
if ($RepoRoot) {
    $CandidateConfigs += (Join-Path $RepoRoot "config\linux-relay.toml")
}
$SourceConfig = $CandidateConfigs | Where-Object { Test-Path $_ } | Select-Object -First 1

$TargetBin = Join-Path $InstallDir "stream-bond-relay.exe"
$TargetConfig = Join-Path $InstallDir "linux-relay.toml"
$TargetLog = Join-Path $InstallDir "relay.log"

Write-Host "Installing Stream.Bond Relay into $InstallDir..." -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

# Stop existing service cleanly before replacing binary
$ExistingService = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($ExistingService -and $ExistingService.Status -ne "Stopped") {
    Write-Host "Stopping existing $ServiceName service for upgrade..." -ForegroundColor Yellow
    Stop-Service -Name $ServiceName -Force
    Start-Sleep -Seconds 2
}

Copy-Item -Path $SourceBin -Destination $TargetBin -Force

if (-not (Test-Path $TargetConfig)) {
    if ($SourceConfig) {
        Copy-Item -Path $SourceConfig -Destination $TargetConfig -Force
        Write-Host "Created default config at $TargetConfig" -ForegroundColor Green
    } else {
        @"
[ingress]
bind_addr = "0.0.0.0:$Port"
auth_token = ""
socket_recv_buffer_bytes = 8388608
socket_send_buffer_bytes = 8388608

[reorder]
max_window = 2048
max_jitter_delay_ms = 60
metrics_interval_secs = 10
"@ | Set-Content -Path $TargetConfig -Encoding UTF8
        Write-Host "Generated default config at $TargetConfig" -ForegroundColor Green
    }
} else {
    Write-Host "Preserving existing config at $TargetConfig" -ForegroundColor Gray
}

Write-Host "Validating relay configuration..." -ForegroundColor Cyan
& $TargetBin --config $TargetConfig --validate-config
if ($LASTEXITCODE -ne 0) {
    Write-Error "Config validation failed for $TargetConfig. Fix the file and re-run setup-relay.ps1."
    exit $LASTEXITCODE
}

# Ensure inbound UDP firewall rule exists
$ExistingRule = Get-NetFirewallRule -DisplayName $FirewallRuleName -ErrorAction SilentlyContinue
if (-not $ExistingRule) {
    New-NetFirewallRule `
        -DisplayName $FirewallRuleName `
        -Direction Inbound `
        -Action Allow `
        -Protocol UDP `
        -LocalPort $Port `
        -Program $TargetBin `
        -Profile Any | Out-Null
    Write-Host "Opened Windows Firewall inbound UDP port $Port." -ForegroundColor Green
} else {
    Write-Host "Windows Firewall rule '$FirewallRuleName' already exists." -ForegroundColor Gray
}

# Build SCM binPath with explicit --service, --config, and --log-file
$BinPath = "`"$TargetBin`" --service --config `"$TargetConfig`" --log-file `"$TargetLog`""

if ($ExistingService) {
    Write-Host "Updating existing Windows Service '$ServiceName'..." -ForegroundColor Cyan
    & sc.exe config $ServiceName binPath= $BinPath start= auto | Out-Null
} else {
    Write-Host "Registering Windows Service '$ServiceName'..." -ForegroundColor Cyan
    & sc.exe create $ServiceName binPath= $BinPath start= auto DisplayName= "Stream.Bond Cloud Relay" | Out-Null
}
if ($LASTEXITCODE -ne 0) {
    Write-Error "Failed to register/update Windows Service '$ServiceName' (exit code $LASTEXITCODE)."
    exit $LASTEXITCODE
}

& sc.exe description $ServiceName "Stream.Bond multi-path UDP stream bonding relay with live disk hot-reload and remote admin RPC." | Out-Null
# Automatic crash recovery: restart after 2 seconds on every failure, reset counter daily
& sc.exe failure $ServiceName reset= 86400 actions= restart/2000/restart/2000/restart/5000 | Out-Null

Write-Host "Starting $ServiceName..." -ForegroundColor Cyan
Start-Service -Name $ServiceName
Start-Sleep -Seconds 1
$Svc = Get-Service -Name $ServiceName

Write-Host ""
Write-Host "=== Stream.Bond Relay Installed & Running ===" -ForegroundColor Green
Write-Host "  Service Name : $ServiceName ($($Svc.Status))"
Write-Host "  Binary       : $TargetBin"
Write-Host "  Config       : $TargetConfig (edits auto-reload live within 250ms)"
Write-Host "  Log File     : $TargetLog"
Write-Host "  Firewall     : Inbound UDP $Port allowed"
Write-Host ""
Write-Host "Useful commands:" -ForegroundColor Cyan
Write-Host "  View live logs : Get-Content `"$TargetLog`" -Tail 40 -Wait"
Write-Host "  Manual reload  : .\setup-relay.ps1 -Reload   (or: sc.exe paramchange $ServiceName)"
Write-Host "  Restart        : Restart-Service $ServiceName"
Write-Host "  Uninstall      : .\setup-relay.ps1 -Uninstall"
