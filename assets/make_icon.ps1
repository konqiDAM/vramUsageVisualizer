# Regenerates assets/app.ico (multi-size exe icon) and assets/icon_64.rgba
# (window title-bar icon) from assets/app_preview.png.
# Uses System.Drawing built into Windows PowerShell; no extra packages needed.
param(
    [string]$Source = (Join-Path $PSScriptRoot 'app_preview.png'),
    [string]$IcoPath = (Join-Path $PSScriptRoot 'app.ico'),
    [string]$RgbaPath = (Join-Path $PSScriptRoot 'icon_64.rgba')
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

function Resize-IconBitmap([System.Drawing.Bitmap]$src, [int]$size) {
    $bmp = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceCopy
    $g.DrawImage($src, 0, 0, $size, $size)
    $g.Dispose()
    return $bmp
}

# Top-down, tightly packed BGRA with straight alpha.
function Get-BgraPixels([System.Drawing.Bitmap]$bmp) {
    $w = $bmp.Width
    $h = $bmp.Height
    $rect = New-Object System.Drawing.Rectangle 0, 0, $w, $h
    $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $buf = New-Object byte[] ($data.Stride * $h)
        [Runtime.InteropServices.Marshal]::Copy($data.Scan0, $buf, 0, $buf.Length)
        $stride = $data.Stride
    } finally {
        $bmp.UnlockBits($data)
    }
    $px = New-Object byte[] ($w * $h * 4)
    for ($y = 0; $y -lt $h; $y++) {
        [Array]::Copy($buf, $y * $stride, $px, $y * $w * 4, $w * 4)
    }
    return ,$px
}

# 32bpp icon DIB: BITMAPINFOHEADER + bottom-up BGRA pixels + 1bpp AND mask.
function New-IconDib([byte[]]$px, [int]$w, [int]$h) {
    $andStride = [int]([Math]::Floor(($w + 31) / 32) * 4)
    $xorSize = $w * $h * 4
    $andSize = $andStride * $h
    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter $ms
    $bw.Write([uint32]40)                    # biSize
    $bw.Write([int32]$w)                     # biWidth
    $bw.Write([int32]($h * 2))               # biHeight: XOR + AND
    $bw.Write([uint16]1)                     # biPlanes
    $bw.Write([uint16]32)                    # biBitCount
    $bw.Write([uint32]0)                     # BI_RGB
    $bw.Write([uint32]($xorSize + $andSize)) # biSizeImage
    $bw.Write([int32]0)                      # biXPelsPerMeter
    $bw.Write([int32]0)                      # biYPelsPerMeter
    $bw.Write([uint32]0)                     # biClrUsed
    $bw.Write([uint32]0)                     # biClrImportant
    for ($y = $h - 1; $y -ge 0; $y--) {
        $bw.Write([byte[]]$px, $y * $w * 4, $w * 4)
    }
    $andMask = New-Object byte[] $andSize
    for ($y = 0; $y -lt $h; $y++) {
        $row = $h - 1 - $y
        for ($x = 0; $x -lt $w; $x++) {
            if ($px[($y * $w + $x) * 4 + 3] -eq 0) {
                $idx = $row * $andStride + ($x -shr 3)
                $bit = 0x80 -shr ($x -band 7)
                $andMask[$idx] = $andMask[$idx] -bor $bit
            }
        }
    }
    $bw.Write($andMask, 0, $andMask.Length)
    $bw.Flush()
    $bytes = $ms.ToArray()
    $bw.Dispose()
    $ms.Dispose()
    return ,$bytes
}

function New-IconPng([System.Drawing.Bitmap]$bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bytes = $ms.ToArray()
    $ms.Dispose()
    return ,$bytes
}

$src = [System.Drawing.Bitmap]::FromFile($Source)
try {
    # 16..128 as DIB frames (best compatibility), 256 as PNG (Vista+).
    $sizes = @(16, 24, 32, 48, 64, 128, 256)
    $frames = @()
    foreach ($size in $sizes) {
        $bmp = Resize-IconBitmap $src $size
        try {
            if ($size -eq 256) {
                $blob = New-IconPng $bmp
            } else {
                $px = Get-BgraPixels $bmp
                $blob = New-IconDib $px $size $size
            }
        } finally {
            $bmp.Dispose()
        }
        $frames += [pscustomobject]@{ Size = $size; Data = $blob }
    }

    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter $ms
    $bw.Write([uint16]0)                 # reserved
    $bw.Write([uint16]1)                 # type: icon
    $bw.Write([uint16]$frames.Count)     # image count
    $offset = 6 + 16 * $frames.Count
    foreach ($f in $frames) {
        $dim = if ($f.Size -eq 256) { 0 } else { $f.Size }
        $bw.Write([byte]$dim)
        $bw.Write([byte]$dim)
        $bw.Write([byte]0)               # color count
        $bw.Write([byte]0)               # reserved
        $bw.Write([uint16]1)             # planes
        $bw.Write([uint16]32)            # bit count
        $bw.Write([uint32]$f.Data.Length)
        $bw.Write([uint32]$offset)
        $offset += $f.Data.Length
    }
    foreach ($f in $frames) {
        $bw.Write([byte[]]$f.Data)
    }
    $bw.Flush()
    [IO.File]::WriteAllBytes($IcoPath, $ms.ToArray())
    $bw.Dispose()
    $ms.Dispose()
} finally {
    $src.Dispose()
}

# 64x64 RGBA for ViewportBuilder::with_icon (egui::IconData expects RGBA).
$src64 = [System.Drawing.Bitmap]::FromFile($Source)
try {
    $bmp64 = Resize-IconBitmap $src64 64
    try {
        $bgra = Get-BgraPixels $bmp64
    } finally {
        $bmp64.Dispose()
    }
} finally {
    $src64.Dispose()
}
$rgba = New-Object byte[] $bgra.Length
for ($i = 0; $i -lt $bgra.Length; $i += 4) {
    $rgba[$i] = $bgra[$i + 2]
    $rgba[$i + 1] = $bgra[$i + 1]
    $rgba[$i + 2] = $bgra[$i]
    $rgba[$i + 3] = $bgra[$i + 3]
}
[IO.File]::WriteAllBytes($RgbaPath, $rgba)
Write-Output "Wrote $IcoPath and $RgbaPath"
