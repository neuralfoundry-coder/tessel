# Renders assets\tessel.ico from the SVG files. Needed only after changing them.
#   cargo install resvg --root target\tools
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..").Path
$resvg = "$root\target\tools\bin\resvg.exe"
$temp = New-Item -ItemType Directory -Force "$root\target\icon"
$images = foreach ($size in 16, 20, 24, 32, 40, 48, 64, 128, 256) {
    $source = if ($size -le 32) { 'tessel-small.svg' } else { 'tessel.svg' }
    $png = "$temp\$size.png"
    & $resvg -w $size -h $size "$root\assets\$source" $png
    if ($LASTEXITCODE -ne 0) { throw "resvg failed for $size" }
    [pscustomobject]@{ Size = $size; Data = [IO.File]::ReadAllBytes($png) }
}
$stream = New-Object IO.MemoryStream
$writer = New-Object IO.BinaryWriter $stream
$writer.Write([uint16]0); $writer.Write([uint16]1); $writer.Write([uint16]$images.Count)
$offset = 6 + 16 * $images.Count
foreach ($image in $images) {
    # A size of 256 is stored as 0.
    $writer.Write([byte]($image.Size -band 0xFF)); $writer.Write([byte]($image.Size -band 0xFF))
    $writer.Write([uint16]0); $writer.Write([uint16]1); $writer.Write([uint16]32)
    $writer.Write([uint32]$image.Data.Length); $writer.Write([uint32]$offset)
    $offset += $image.Data.Length
}
foreach ($image in $images) { $writer.Write($image.Data) }
[IO.File]::WriteAllBytes("$root\assets\tessel.ico", $stream.ToArray())
"wrote assets\tessel.ico"