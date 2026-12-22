<#
.SYNOPSIS
    Builds the standalone Windows release executable for AI Usage Monitor.
.DESCRIPTION
    Automatically locates the MSVC linker (Visual Studio / Build Tools) if needed,
    compiles a release binary without a console window, and copies it to
    .\dist\ai-usage-monitor.exe so it can be launched with a double-click.
.PARAMETER Run
    Launch the built executable automatically after building.
.PARAMETER OpenFolder
    Open the .\dist folder in File Explorer after building.
.PARAMETER StopRunning
    Stop any currently running ai-usage-monitor.exe process before copying the new binary.
#>
[CmdletBinding()]
param(
    [switch]$Run,
    [switch]$OpenFolder,
    [switch]$StopRunning
)

$ErrorActionPreference = 'Stop'

$ProjectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
Push-Location $ProjectRoot

try {
    Write-Host "==> Building AI Usage Monitor (release)..." -ForegroundColor Cyan

    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "Rust 'cargo' was not found on PATH. Install Rust from https://rustup.rs/ first."
    }

    # Ensure MSVC link.exe environment is available if not already on PATH
    $vcvars = $null
    if (-not (Get-Command link.exe -ErrorAction SilentlyContinue)) {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
        if (Test-Path $vswhere) {
            $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
            if ($vsPath) {
                $candidate = Join-Path $vsPath "VC\Auxiliary\Build\vcvars64.bat"
                if (Test-Path $candidate) {
                    $vcvars = $candidate
                }
            }
        }

        if (-not $vcvars) {
            $fallbacks = @(
                "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat",
                "C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat",
                "C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat",
                "C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat",
                "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat",
                "C:\Program Files (x86)\Microsoft Visual Studio\2019\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
            )
            foreach ($path in $fallbacks) {
                if (Test-Path $path) {
                    $vcvars = $path
                    break
                }
            }
        }
    }

    if ($vcvars) {
        Write-Host "    Initializing MSVC build environment from:" -ForegroundColor DarkGray
        Write-Host "    $vcvars" -ForegroundColor DarkGray
        & cmd.exe /c "`"$vcvars`" && cargo build --release"
    } else {
        & cargo build --release
    }

    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE."
    }

    $BuiltExe = Join-Path $ProjectRoot "target\release\ai-usage-monitor.exe"
    if (-not (Test-Path $BuiltExe)) {
        throw "Expected executable not found at $BuiltExe"
    }

    $DistDir = Join-Path $ProjectRoot "dist"
    if (-not (Test-Path $DistDir)) {
        New-Item -ItemType Directory -Path $DistDir | Out-Null
    }

    $OutExe = Join-Path $DistDir "ai-usage-monitor.exe"
    if ($StopRunning) {
        Get-Process -Name "ai-usage-monitor" -ErrorAction SilentlyContinue | Stop-Process -Force
        Start-Sleep -Milliseconds 300
    }
    try {
        Copy-Item -Path $BuiltExe -Destination $OutExe -Force
    } catch {
        throw "Could not overwrite $OutExe because AI Usage Monitor is currently running. Quit it from the system tray (or run .\build.ps1 -StopRunning) and retry. The freshly compiled binary is at $BuiltExe."
    }

    $SizeMb = [Math]::Round((Get-Item $OutExe).Length / 1MB, 2)
    Write-Host ""
    Write-Host "Build succeeded! ($SizeMb MB)" -ForegroundColor Green
    Write-Host "Double-click to run: $OutExe" -ForegroundColor Yellow

    if ($OpenFolder) {
        Start-Process explorer.exe -ArgumentList "/select,`"$OutExe`""
    }

    if ($Run) {
        Write-Host "Launching AI Usage Monitor..." -ForegroundColor Cyan
        Start-Process $OutExe
    }
}
finally {
    Pop-Location
}
