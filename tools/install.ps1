# Builds Tessel and installs it for the current user. No admin rights needed.
#   powershell -ExecutionPolicy Bypass -File tools\install.ps1
param([switch]$SkipBuild, [string]$TargetDir = "$PSScriptRoot\..\target\main")
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..").Path
$dest = Join-Path $env:LOCALAPPDATA 'Programs\Tessel'

if (-not $SkipBuild) {
    $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
    $env:CARGO_TARGET_DIR = $TargetDir
    # Cargo looks for .cargo\config.toml from the current folder.
    Set-Location $root
    & cargo build --release --manifest-path "$root\Cargo.toml" -p app -p host -p sftp
    if ($LASTEXITCODE -ne 0) { throw 'build failed' }
}

New-Item -ItemType Directory -Force $dest | Out-Null
$files = @("$TargetDir\release\tessel.exe", "$TargetDir\release\tessel-host.exe", "$TargetDir\release\tessel-sftp.exe")
$conpty = "$root\third_party\conpty"
if (Test-Path $conpty) {
    $files += Get-ChildItem $conpty -File | Where-Object Extension -In '.dll', '.exe' | ForEach-Object FullName
}
Get-ChildItem $dest -Filter '*.old-*' | Remove-Item -Force -ErrorAction SilentlyContinue
foreach ($file in $files) {
    $target = Join-Path $dest (Split-Path $file -Leaf)
    if (Test-Path $target) {
        # A running program can be renamed but not overwritten, so live shells
        # keep the old version until they are closed.
        Move-Item $target "$target.old-$([Guid]::NewGuid().ToString('N').Substring(0, 8))"
    }
    Copy-Item $file $target
}
Get-ChildItem $dest -Filter '*.old-*' | Remove-Item -Force -ErrorAction SilentlyContinue

$shell = New-Object -ComObject WScript.Shell
foreach ($app in @('Tessel', 'tessel.exe', 'Tessel terminal'), @('Tessel SFTP', 'tessel-sftp.exe', 'File transfer over SSH')) {
    $link = $shell.CreateShortcut((Join-Path ([Environment]::GetFolderPath('Programs')) "$($app[0]).lnk"))
    $link.TargetPath = Join-Path $dest $app[1]
    $link.WorkingDirectory = $env:USERPROFILE
    $link.Description = $app[2]
    $link.Save()
}
"installed to $dest"
