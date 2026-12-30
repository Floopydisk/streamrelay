<#
.SYNOPSIS
    Builds a self-contained, single-EXE Windows installer for Stream.Bond.
.DESCRIPTION
    1. Compiles `win-agent` (`stream-bond-agent.exe`) in --release mode with static CRT (+crt-static)
       so the installed app runs on fresh Windows 10/11 machines without VC++ Redistributable.
    2. Compresses and embeds `stream-bond-agent.exe`, default `win-agent.toml`, `streambond.ico`,
       and `README.md` into `win-installer` (`StreamBond-Setup-<version>-x64.exe`).
    3. Copies the final standalone installer to `dist\StreamBond-Setup-<version>-x64.exe` and
       verifies embedded payload integrity (size + CRC32) and SHA-256 digest.
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [switch]$Offline,
    [switch]$DynamicCrt
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Push-Location $RepoRoot

try {
    if ([string]::IsNullOrWhiteSpace($Version)) {
        $CargoToml = Get-Content -Raw (Join-Path $RepoRoot "Cargo.toml")
        if ($CargoToml -match '(?ms)\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
            $Version = $Matches[1]
        } else {
            throw "Could not parse [workspace.package] version from Cargo.toml"
        }
    }
    Write-Host "==> Building Stream.Bond v$Version Windows release artifacts" -ForegroundColor Cyan

    $CargoArgs = @("build", "--release")
    if ($Offline) {
        $CargoArgs += "--offline"
    }

    if (-not $DynamicCrt) {
        $env:RUSTFLAGS = "-C target-feature=+crt-static"
        Write-Host "==> Using static CRT (+crt-static) for zero-dependency Windows portability" -ForegroundColor Cyan
    }

    Write-Host "==> [1/3] Building stream-bond-agent.exe (--release)..." -ForegroundColor Green
    & cargo @CargoArgs -p win-agent
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build -p win-agent failed with exit code $LASTEXITCODE"
    }

    $AgentExe = Join-Path $RepoRoot "target\release\stream-bond-agent.exe"
    if (-not (Test-Path $AgentExe)) {
        throw "Expected release binary not found at $AgentExe"
    }
    $AgentMb = [math]::Round((Get-Item $AgentExe).Length / 1MB, 2)
    Write-Host "    Built stream-bond-agent.exe ($AgentMb MB)" -ForegroundColor DarkGray

    Write-Host "==> [2/3] Embedding compressed payload into single-EXE installer..." -ForegroundColor Green
    $env:STREAM_BOND_AGENT_EXE = $AgentExe
    & cargo @CargoArgs -p win-installer
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build -p win-installer failed with exit code $LASTEXITCODE"
    }

    $SetupBuilt = Join-Path $RepoRoot "target\release\stream-bond-setup.exe"
    if (-not (Test-Path $SetupBuilt)) {
        throw "Expected installer binary not found at $SetupBuilt"
    }

    $DistDir = Join-Path $RepoRoot "dist"
    New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
    $OutExe = Join-Path $DistDir "StreamBond-Setup-$Version-x64.exe"
    Copy-Item -Force $SetupBuilt $OutExe

    Write-Host "==> [3/3] Verifying embedded installer payload and Windows PE icons..." -ForegroundColor Green
    $verifyProc = Start-Process -FilePath $OutExe -ArgumentList "--verify-payload" -Wait -PassThru
    if ($verifyProc.ExitCode -ne 0) {
        throw "Embedded payload verification failed with exit code $($verifyProc.ExitCode)!"
    }

    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class IconCheck {
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    public static extern uint ExtractIconEx(string lpszFile, int nIconIndex, IntPtr[] phiconLarge, IntPtr[] phiconSmall, uint nIcons);
}
"@ -ErrorAction SilentlyContinue
    foreach ($binPath in @($AgentExe, $OutExe)) {
        $iconCount = [IconCheck]::ExtractIconEx($binPath, -1, $null, $null, 0)
        if ($iconCount -lt 1) {
            throw "Embedded Windows app icon missing in $binPath (ExtractIconEx returned $iconCount)!"
        }
        Write-Host "    Verified embedded PE icon ($iconCount icon group) in $(Split-Path -Leaf $binPath)" -ForegroundColor DarkGray
    }

    $OutMb = [math]::Round((Get-Item $OutExe).Length / 1MB, 2)
    $Hash = (Get-FileHash -Algorithm SHA256 $OutExe).Hash

    Write-Host ""
    Write-Host "========================================================================" -ForegroundColor Cyan
    Write-Host " Stream.Bond Single-EXE Windows Installer Ready!" -ForegroundColor Green
    Write-Host "========================================================================" -ForegroundColor Cyan
    Write-Host " Output : $OutExe"
    Write-Host " Size   : $OutMb MB (self-contained, compressed)"
    Write-Host " SHA256 : $Hash"
    Write-Host ""
    Write-Host " Copy this single .exe to your target Windows machine (e.g. Aurora R16)"
    Write-Host " and double-click to install, or run silently:"
    Write-Host "   .\StreamBond-Setup-$Version-x64.exe --silent"
    Write-Host "========================================================================" -ForegroundColor Cyan
}
finally {
    Remove-Item Env:\STREAM_BOND_AGENT_EXE -ErrorAction SilentlyContinue
    Pop-Location
}
