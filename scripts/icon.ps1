# Draw QuickCopy's two forward chevrons into a multi-resolution Windows icon.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$dir = [IO.Directory]::CreateDirectory((Join-Path $PSScriptRoot '..\desktop\icons'))
$images = foreach ($n in 16,24,32,48,64,128,256) {
    $bmp = [Drawing.Bitmap]::new($n,$n)
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.ScaleTransform(($n / 32), ($n / 32))
    $shape = [Drawing.Drawing2D.GraphicsPath]::new()
    foreach ($corner in @(@(0,0,180),@(16,0,270),@(16,16,0),@(0,16,90))) {
        $shape.AddArc($corner[0],$corner[1],16,16,$corner[2],90)
    }
    $shape.CloseFigure()
    $blue = [Drawing.SolidBrush]::new([Drawing.ColorTranslator]::FromHtml('#1559ce'))
    $g.FillPath($blue,$shape)
    foreach ($x in 6,15) {
        $pen = [Drawing.Pen]::new($(if ($x -eq 6) { [Drawing.Color]::LightSkyBlue } else { [Drawing.Color]::White }),4)
        $pen.LineJoin = 'Round'
        $g.DrawLines($pen,[Drawing.Point[]]@([Drawing.Point]::new($x,8),[Drawing.Point]::new(($x+8),16),[Drawing.Point]::new($x,24)))
        $pen.Dispose()
    }
    $stream = [IO.MemoryStream]::new()
    $bmp.Save($stream,[Drawing.Imaging.ImageFormat]::Png)
    [pscustomobject]@{size=$n % 256; data=$stream.ToArray()}
    foreach ($object in $stream,$blue,$shape,$g,$bmp) { $object.Dispose() }
}
$writer = [IO.BinaryWriter]::new([IO.File]::Create((Join-Path $dir.FullName 'icon.ico')))
try {
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$images.Count)
    $offset = 6 + 16 * $images.Count
    foreach ($image in $images) {
        $writer.Write([byte[]]@($image.size,$image.size,0,0,1,0,32,0))
        $writer.Write([uint32]$image.data.Length)
        $writer.Write([uint32]$offset)
        $offset += $image.data.Length
    }
    foreach ($image in $images) { $writer.Write($image.data) }
} finally { $writer.Dispose() }
