<#
.SYNOPSIS
  Build the release exe and the Inno Setup installer.

.DESCRIPTION
  Used both locally and by .github/workflows. Requires Inno Setup 6
  (e.g. `winget install JRSoftware.InnoSetup` or `choco install innosetup`);
  set $env:ISCC_PATH to override the ISCC.exe location. Output:
  target\installer\oneshot-setup.exe (plus its SHA-256 on the console).
  Also builds config-ui\ (the separate C++ oneshot-config.exe launched
  from the tray's Configure... item; needs CMake, and clang-cl + Ninja
  when available — the default MSVC generator is the fallback) into
  target\release\ next to the daemon.

.PARAMETER SkipCargoBuild
  Reuse target\release\oneshot.exe instead of running cargo build --release
  (the config-ui binary is likewise reused when it is already built).
#>
param([switch]$SkipCargoBuild)

$ErrorActionPreference = 'Stop'
# This script lives in packaging\windows\; the repo root is two levels up.
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

$version = (Select-String -Path "$root\Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
if (-not $version) { throw "could not determine version from Cargo.toml" }

Push-Location $root
try {
    if (-not $SkipCargoBuild) {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
    }
    if (-not (Test-Path "$root\target\release\oneshot.exe")) {
        throw "target\release\oneshot.exe not found (run without -SkipCargoBuild)"
    }

    # Configure... UI: a separate C++ binary sitting next to the daemon.
    $configExe = "$root\target\release\oneshot-config.exe"
    if (-not ($SkipCargoBuild -and (Test-Path $configExe))) {
        if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) {
            throw "cmake not found; required to build config-ui\oneshot-config.exe (or install CMake and retry)."
        }
        # clang everywhere is preferred: Ninja + clang-cl when present,
        # else the default (Visual Studio/MSVC) generator as before.
        $useClang = (Get-Command clang-cl -ErrorAction SilentlyContinue) -and
                    (Get-Command ninja -ErrorAction SilentlyContinue)
        if ($useClang) {
            cmake -S "$root\config-ui" -B "$root\target\config-ui" -G Ninja `
                -DCMAKE_BUILD_TYPE=Release `
                -DCMAKE_C_COMPILER=clang-cl -DCMAKE_CXX_COMPILER=clang-cl
        } else {
            Write-Warning "clang-cl and/or ninja not found; building config-ui with the default MSVC generator instead (install LLVM to use clang)."
            cmake -S "$root\config-ui" -B "$root\target\config-ui"
        }
        if ($LASTEXITCODE -ne 0) { throw "cmake configure for config-ui failed" }
        # Debug and Release share bin\oneshot-config.exe; force a fresh
        # Release link so a stale Debug exe can never be packaged.
        Remove-Item "$root\target\config-ui\bin\oneshot-config.exe" -Force -ErrorAction SilentlyContinue
        if ($useClang) {
            cmake --build "$root\target\config-ui"
        } else {
            cmake --build "$root\target\config-ui" --config Release
        }
        if ($LASTEXITCODE -ne 0) { throw "config-ui build failed" }
        Copy-Item "$root\target\config-ui\bin\oneshot-config.exe" $configExe -Force
    }
    if (-not (Test-Path $configExe)) {
        throw "target\release\oneshot-config.exe not found after config-ui build"
    }

    $iscc = $null
    $candidates = @(
        $env:ISCC_PATH,
        (Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source),
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
        "C:\ProgramData\chocolatey\bin\ISCC.exe"
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path $candidate)) { $iscc = $candidate; break }
    }
    if (-not $iscc) {
        throw "Inno Setup 6 (ISCC.exe) not found. Install it with 'winget install JRSoftware.InnoSetup' or 'choco install innosetup', or set ISCC_PATH."
    }

    New-Item -ItemType Directory -Force "$root\target\installer" | Out-Null
    & $iscc "/DMyAppVersion=$version" "$PSScriptRoot\oneshot.iss"
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup compilation failed" }

    $setup = "$root\target\installer\oneshot-setup.exe"
    $hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    Write-Host "Built $setup"
    Write-Host "SHA-256: $hash"
}
finally {
    Pop-Location
}
