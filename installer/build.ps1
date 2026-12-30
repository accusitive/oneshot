<#
.SYNOPSIS
  Build the release exe and the Inno Setup installer.

.DESCRIPTION
  Used both locally and by .github/workflows. Requires Inno Setup 6
  (e.g. `winget install JRSoftware.InnoSetup` or `choco install innosetup`);
  set $env:ISCC_PATH to override the ISCC.exe location. Output:
  target\installer\oneshot-setup.exe (plus its SHA-256 on the console).

.PARAMETER SkipCargoBuild
  Reuse target\release\oneshot.exe instead of running cargo build --release.
#>
param([switch]$SkipCargoBuild)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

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
