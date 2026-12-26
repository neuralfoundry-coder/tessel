# Writes THIRD-PARTY-NOTICES.txt: the licenses of everything the programs contain.
# Needed after dependencies change.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
Set-Location $root
$metadata = & cargo metadata --format-version 1 --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$used = @{}
foreach ($node in $metadata.resolve.nodes) { $used[$node.id] = $true }
$own = @{}
foreach ($id in $metadata.workspace_members) { $own[$id] = $true }

# The same text is printed once, with all components it covers.
$texts = [ordered]@{}
$list = New-Object Collections.Generic.List[string]
function Add-Text([string]$Component, [string]$File) {
    $text = [IO.File]::ReadAllText($File).Replace("`r`n", "`n").Trim()
    if (-not $texts.Contains($text)) { $texts[$text] = New-Object Collections.Generic.List[string] }
    $texts[$text].Add($Component)
}

foreach ($package in $metadata.packages | Sort-Object name, version) {
    if ($own[$package.id] -or -not $used[$package.id]) { continue }
    $component = "$($package.name) $($package.version)"
    $list.Add("$component  ($($package.license))  $($package.repository)")
    $folder = Split-Path $package.manifest_path -Parent
    Get-ChildItem $folder -File | Where-Object Name -Match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)' |
        Sort-Object Name | ForEach-Object { Add-Text $component $_.FullName }
}
$list.Add('Microsoft ConPTY: conpty.dll, OpenConsole.exe  (MIT)  https://github.com/microsoft/terminal')
Add-Text 'Microsoft ConPTY' "$root\third_party\conpty\LICENSE"
$list.Add('Cascadia Mono font  (OFL-1.1)  https://github.com/microsoft/cascadia-code')
Add-Text 'Cascadia Mono font' "$root\third_party\cascadia\LICENSE"

$out = New-Object Text.StringBuilder
[void]$out.Append("Tessel contains the following components by other authors. alacritty_terminal was`nmodified; see vendor/alacritty_terminal/TESSEL.md in the source code.`n`n")
[void]$out.Append(($list -join "`n") + "`n")
foreach ($entry in $texts.GetEnumerator()) {
    [void]$out.Append("`n" + ('=' * 80) + "`n" + ($entry.Value -join ', ') + "`n" + ('-' * 80) + "`n`n" + $entry.Key + "`n")
}
[IO.File]::WriteAllText("$root\THIRD-PARTY-NOTICES.txt", $out.ToString(), (New-Object Text.UTF8Encoding($false)))
"$($list.Count) components, $($texts.Count) texts"
