# Builds dist\Tessel-Setup-<version>.exe. Needs Inno Setup 6:
#   winget install JRSoftware.InnoSetup
# -Test makes a separately named copy that does not touch the installed Tessel.
param([switch]$SkipBuild, [switch]$Test)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$target = "$root\target\main"
$iscc = $env:LOCALAPPDATA, ${env:ProgramFiles(x86)}, $env:ProgramFiles |
    ForEach-Object { "$_\Inno Setup 6\ISCC.exe"; "$_\Programs\Inno Setup 6\ISCC.exe" } |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is not installed' }
if (-not $SkipBuild) {
    $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
    $env:CARGO_TARGET_DIR = $target
    # Cargo looks for .cargo\config.toml from the current folder.
    Set-Location $root
    & cargo build --release --manifest-path "$root\Cargo.toml" -p app -p host
    if ($LASTEXITCODE -ne 0) { throw 'build failed' }
}
$manifest = [IO.File]::ReadAllText("$root\Cargo.toml")
$version = [regex]::Match($manifest, '(?m)^version = "([\d.]+)"').Groups[1].Value
$out = "$root\dist"
$options = @("/DAppVersion=$version", "/DBinDir=$target\release", "/DRoot=$root", '/Qp')
if ($Test) {
    $out = "$root\target\installer-test"
    $options += '/DAppName=TesselTest', '/DAppGuid=0B1C6F0E-52C4-4C0C-8A3F-2D0C9E7B1F10'
}
& $iscc @options "/DOutDir=$out" "$root\installer\tessel.iss"
if ($LASTEXITCODE -ne 0) { throw 'the installer could not be built' }
Get-ChildItem $out -Filter '*.exe' | ForEach-Object FullName
