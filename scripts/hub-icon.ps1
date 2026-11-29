$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$destination = Join-Path $PSScriptRoot '../rust-hub/assets'
New-Item -ItemType Directory -Force -Path $destination | Out-Null

function New-RoundedPath([single]$x, [single]$y, [single]$w, [single]$h, [single]$r) {
    $path = [Drawing.Drawing2D.GraphicsPath]::new()
    $d = $r * 2
    $path.AddArc($x, $y, $d, $d, 180, 90)
    $path.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $path.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $path.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    return $path
}

$images = @()
foreach ($size in @(16, 24, 32, 48, 64, 128, 256)) {
    $bitmap = [Drawing.Bitmap]::new($size, $size)
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    $graphics.SmoothingMode = 'AntiAlias'
    $graphics.Clear([Drawing.Color]::Transparent)
    $scale = $size / 64.0

    $background = New-RoundedPath 0 0 $size $size (14 * $scale)
    $blue = [Drawing.SolidBrush]::new([Drawing.Color]::FromArgb(47, 111, 228))
    $graphics.FillPath($blue, $background)
    $background.Dispose()

    $white = [Drawing.SolidBrush]::new([Drawing.Color]::White)
    foreach ($x in @(9, 35)) {
        foreach ($y in @(9, 35)) {
            $tile = New-RoundedPath ($x * $scale) ($y * $scale) (20 * $scale) (20 * $scale) (5 * $scale)
            $graphics.FillPath($white, $tile)
            $tile.Dispose()
        }
    }

    $memory = [IO.MemoryStream]::new()
    $bitmap.Save($memory, [Drawing.Imaging.ImageFormat]::Png)
    $images += , @{ Size = $size; Bytes = $memory.ToArray() }
    $memory.Dispose(); $graphics.Dispose(); $bitmap.Dispose(); $blue.Dispose(); $white.Dispose()
}

$file = [IO.File]::Create((Join-Path $destination 'thodhub.ico'))
$writer = [IO.BinaryWriter]::new($file)
try {
    $writer.Write([uint16]0); $writer.Write([uint16]1); $writer.Write([uint16]$images.Count)
    $offset = 6 + 16 * $images.Count
    foreach ($image in $images) {
        $s = if ($image.Size -eq 256) { 0 } else { $image.Size }
        $writer.Write([byte]$s); $writer.Write([byte]$s); $writer.Write([uint16]0); $writer.Write([uint16]1)
        $writer.Write([uint16]32); $writer.Write([uint32]$image.Bytes.Length); $writer.Write([uint32]$offset)
        $offset += $image.Bytes.Length
    }
    foreach ($image in $images) { $writer.Write([byte[]]$image.Bytes) }
} finally {
    $writer.Dispose(); $file.Dispose()
}
