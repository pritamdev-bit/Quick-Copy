# Small diagnostic workload. Time the CLI only, then verify every output.
param([ValidateRange(1,16)][int[]]$Workers = @(1))
$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot
$cli = Join-Path $project 'target\release\quickcopy.exe'
$scratch = Join-Path $project ('.quickcopy-bench-' + [guid]::NewGuid().ToString('N'))
if (!(Test-Path -LiteralPath $cli)) { throw 'Build the release CLI first.' }
if ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($project)).AvailableFreeSpace -lt 2GB) {
    throw 'The profile run requires 2 GiB of free space.'
}
New-Item -ItemType Directory -Path $scratch | Out-Null
try {
    $random = [Random]::new(20261223)
    $expected = @{}
    foreach ($i in 0..299) {
        $name = "group-$($i % 10)\$i.bin"
        $file = Join-Path $scratch "source\$name"
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file)) | Out-Null
        $bytes = [byte[]]::new((1 + $i % 50) * 1KB)
        $random.NextBytes($bytes)
        [IO.File]::WriteAllBytes($file, $bytes)
        $expected[$name] = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
    }
    # One warmup per setting. Rotate the starting worker count between rounds.
    foreach ($round in 0..5) {
      for ($i = 0; $i -lt $Workers.Length; $i++) {
        $count = $Workers[($i + $round) % $Workers.Length]
        $out = Join-Path $scratch "out-$round-$count"
        Write-Output "Round $round with $count workers"
        & $cli "$scratch\source" $out --profile --workers $count
        if ($LASTEXITCODE -ne 0) { throw "Run $round failed" }
        if ([IO.Directory]::GetFiles($out, '*', 'AllDirectories').Length -ne $expected.Count) {
            throw "Unexpected output count: run $round"
        }
        foreach ($name in $expected.Keys) {
            $bytes = [IO.File]::ReadAllBytes((Join-Path $out $name))
            if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)) -ne $expected[$name]) {
                throw "Content mismatch: $name"
            }
        }
        [IO.Directory]::Delete($out, $true)
      }
    }
} finally {
    [IO.Directory]::Delete($scratch, $true)
}
