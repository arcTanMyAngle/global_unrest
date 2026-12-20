# Regenerates the desktop app icon: assets/icon/live-earth-signals.ico
# (16-256 px) and a 256 px PNG used for the window icon. Deterministic: same
# script, same pixels. Windows PowerShell 5.1+. The exe embeds the .ico via
# apps/global-signal-desktop/build.rs; rebuild after regenerating.
#
#   powershell -ExecutionPolicy Bypass -File scripts/generate-icon.ps1

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$outDir = Join-Path $root 'assets\icon'
New-Item -ItemType Directory -Force $outDir | Out-Null

function New-Color([int]$a, [int]$r, [int]$g, [int]$b) {
    [System.Drawing.Color]::FromArgb($a, $r, $g, $b)
}

function Draw-Icon([int]$size) {
    $bmp = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    $s = $size / 256.0
    $c = $size / 2.0
    $r = 118 * $s
    $small = $size -le 32

    # Ocean disc with a soft top-left light.
    $disc = New-Object System.Drawing.RectangleF ([single]($c - $r)), ([single]($c - $r)), ([single](2 * $r)), ([single](2 * $r))
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $path.AddEllipse($disc)
    $grad = New-Object System.Drawing.Drawing2D.PathGradientBrush $path
    $grad.CenterPoint = New-Object System.Drawing.PointF ([single]($c - 34 * $s)), ([single]($c - 40 * $s))
    $grad.CenterColor = New-Color 255 38 104 140
    $grad.SurroundColors = @(New-Color 255 9 26 44)
    $g.FillEllipse($grad, $disc)

    # Graticule: equator, two parallels, central meridian, two meridian arcs.
    $lineW = [single]([Math]::Max(1.0, 3.2 * $s))
    $grid = New-Object System.Drawing.Pen (New-Color 120 120 210 230), $lineW
    $g.SetClip($path)
    $g.DrawLine($grid, [single]($c - $r), [single]$c, [single]($c + $r), [single]$c)
    $g.DrawLine($grid, [single]$c, [single]($c - $r), [single]$c, [single]($c + $r))
    if (-not $small) {
        foreach ($k in @(0.5, -0.5)) {
            $y = $c + $k * $r
            $half = [Math]::Sqrt(1 - $k * $k) * $r
            $g.DrawLine($grid, [single]($c - $half), [single]$y, [single]($c + $half), [single]$y)
        }
        $mw = 0.52 * $r
        $g.DrawEllipse($grid, [single]($c - $mw), [single]($c - $r), [single](2 * $mw), [single](2 * $r))
    }
    $g.ResetClip()

    # Rim.
    $rimW = [single]([Math]::Max(1.0, 6 * $s))
    $rim = New-Object System.Drawing.Pen (New-Color 255 92 196 222), $rimW
    $inset = $rimW / 2
    $g.DrawEllipse($rim, [single]($c - $r + $inset), [single]($c - $r + $inset), [single](2 * $r - $rimW), [single](2 * $r - $rimW))

    # Signals: a hot amber pulse with rings, a red event, a small teal ping.
    function Draw-Pulse($x, $y, $dot, $rgb, $rings) {
        $px = $c + $x * $s; $py = $c + $y * $s; $d = $dot * $s
        for ($i = $rings; $i -ge 1; $i--) {
            $rr = $d + $i * 13 * $s
            $alpha = [int](200 / ($i + 0.6))
            $pen = New-Object System.Drawing.Pen (New-Color $alpha $rgb[0] $rgb[1] $rgb[2]), ([single]([Math]::Max(1.0, 4 * $s)))
            $g.DrawEllipse($pen, [single]($px - $rr), [single]($py - $rr), [single](2 * $rr), [single](2 * $rr))
            $pen.Dispose()
        }
        $brush = New-Object System.Drawing.SolidBrush (New-Color 255 $rgb[0] $rgb[1] $rgb[2])
        $g.FillEllipse($brush, [single]($px - $d), [single]($py - $d), [single](2 * $d), [single](2 * $d))
        $brush.Dispose()
    }
    if ($small) {
        Draw-Pulse 22 -22 22 @(255, 179, 71) 1
        Draw-Pulse -44 40 14 @(255, 90, 78) 0
    } else {
        Draw-Pulse 30 -28 15 @(255, 179, 71) 3
        Draw-Pulse -50 38 10 @(255, 90, 78) 1
        Draw-Pulse 52 58 6 @(120, 230, 200) 0
    }

    $g.Dispose()
    return $bmp
}

# Sizes below 256 are stored as classic 32-bit DIBs (BITMAPINFOHEADER with a
# doubled height, bottom-up BGRA rows, then a 1-bpp AND mask): GDI+ and some
# shell paths cannot decode PNG-compressed entries at small sizes. 256 stays
# PNG, which every Vista+ consumer expects.
function Get-DibBytes($bmp) {
    $n = $bmp.Width
    $rect = New-Object System.Drawing.Rectangle 0, 0, $n, $n
    $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $raw = New-Object byte[] ($data.Stride * $n)
    [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $raw, 0, $raw.Length)
    $bmp.UnlockBits($data)

    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter $ms
    $bw.Write([UInt32]40); $bw.Write([Int32]$n); $bw.Write([Int32](2 * $n))
    $bw.Write([UInt16]1); $bw.Write([UInt16]32); $bw.Write([UInt32]0)
    $maskStride = [int]([Math]::Ceiling($n / 32.0) * 4)
    $bw.Write([UInt32]($n * $n * 4 + $maskStride * $n))
    $bw.Write([Int32]0); $bw.Write([Int32]0); $bw.Write([UInt32]0); $bw.Write([UInt32]0)
    for ($y = $n - 1; $y -ge 0; $y--) { $bw.Write($raw, $y * $data.Stride, $n * 4) }
    $bw.Write((New-Object byte[] ($maskStride * $n)))  # all-zero mask: alpha decides
    $bw.Flush()
    return , $ms.ToArray()
}

$sizes = @(16, 24, 32, 48, 64, 128, 256)
$pngs = @()
foreach ($size in $sizes) {
    $bmp = Draw-Icon $size
    if ($size -ge 256) {
        $ms = New-Object System.IO.MemoryStream
        $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Save((Join-Path $outDir 'live-earth-signals.png'), [System.Drawing.Imaging.ImageFormat]::Png)
        $pngs += , $ms.ToArray()
    } else {
        $pngs += , (Get-DibBytes $bmp)
    }
    $bmp.Dispose()
}

# ICO container: ICONDIR, one ICONDIRENTRY per image, then the PNG payloads.
$ico = New-Object System.IO.MemoryStream
$w = New-Object System.IO.BinaryWriter $ico
$w.Write([UInt16]0); $w.Write([UInt16]1); $w.Write([UInt16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $dim = if ($sizes[$i] -ge 256) { 0 } else { $sizes[$i] }
    $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([UInt16]1); $w.Write([UInt16]32)
    $w.Write([UInt32]$pngs[$i].Length); $w.Write([UInt32]$offset)
    $offset += $pngs[$i].Length
}
foreach ($p in $pngs) { $w.Write($p) }
$w.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $outDir 'live-earth-signals.ico'), $ico.ToArray())
Write-Host "wrote $outDir\live-earth-signals.ico and live-earth-signals.png"
