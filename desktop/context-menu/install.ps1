[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$Uninstall,
    [switch]$Signed
)

$ErrorActionPreference = 'Stop'
$packageName = 'QuickCopy.ContextMenu'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$desktop = Join-Path $root 'desktop'
$release = Join-Path $desktop 'target\release'
$packageSource = Join-Path $PSScriptRoot 'package'
$manifest = Join-Path $packageSource 'AppxManifest.xml'
$msix = Join-Path $PSScriptRoot 'quickcopy-context-menu.msix'
$dll = Join-Path $PSScriptRoot 'target\release\quickcopy_context_menu.dll'
$exe = Join-Path $release 'quickcopy-desktop.exe'
$installedManifestDir = Join-Path $release 'context-menu'
$installedManifest = Join-Path $installedManifestDir 'AppxManifest.xml'

function Remove-QuickCopyPackage {
    $packages = Get-AppxPackage -Name $packageName -ErrorAction SilentlyContinue
    foreach ($package in $packages) {
        Remove-AppxPackage -Package $package.PackageFullName -ErrorAction Stop
    }
}

function Stop-QuickCopySurrogate {
    Get-Process dllhost -ErrorAction SilentlyContinue | ForEach-Object {
        $process = $_
        try {
            if ($process.Modules | Where-Object { $_.ModuleName -eq 'quickcopy_context_menu.dll' }) {
                Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
            }
        } catch {
            # A surrogate owned by another user cannot be inspected; leave it alone.
        }
    }
    Start-Sleep -Milliseconds 300
}

if ($Uninstall) {
    Remove-QuickCopyPackage
    Stop-QuickCopySurrogate
    Remove-Item -LiteralPath $installedManifestDir -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $release 'quickcopy_context_menu.dll') -Force -ErrorAction SilentlyContinue
    Write-Host 'QuickCopy modern context menu package removed.'
    return
}

if (-not $SkipBuild) {
    Get-Process quickcopy-desktop -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    cargo build --release --locked --manifest-path (Join-Path $desktop 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed.' }
    cargo build --release --locked --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw 'Context-menu build failed.' }
}

if (-not (Test-Path -LiteralPath $exe)) {
    throw "Desktop executable not found: $exe. Run without -SkipBuild or build the desktop app first."
}
if (-not (Test-Path -LiteralPath $dll)) {
    throw "Context-menu DLL not found: $dll. Run without -SkipBuild or build the context-menu crate first."
}

New-Item -ItemType Directory -Path $release -Force | Out-Null
Stop-QuickCopySurrogate
Copy-Item -LiteralPath $dll -Destination (Join-Path $release 'quickcopy_context_menu.dll') -Force
Remove-Item -LiteralPath $installedManifestDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $installedManifestDir -Force | Out-Null
Copy-Item -LiteralPath $manifest -Destination $installedManifest -Force
Copy-Item -LiteralPath (Join-Path $packageSource 'Assets') -Destination $installedManifestDir -Recurse -Force

$devMode = $false
try {
    $unlock = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock' -ErrorAction Stop
    $devMode = ($unlock.AllowDevelopmentWithoutDevLicense -eq 1)
} catch {
    $devMode = $false
}

if ($devMode -and -not $Signed) {
    Remove-QuickCopyPackage
    Add-AppxPackage -Register $installedManifest -ExternalLocation $release -ErrorAction Stop
    Write-Host 'QuickCopy modern context menu registered (Developer Mode loose package).'
    return
}

function Find-SdkTool([string]$name) {
    $command = Get-Command $name -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path -LiteralPath $kits) {
        $found = Get-ChildItem -LiteralPath $kits -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object {
                $candidate = Join-Path $_.FullName "x64\$name"
                if (Test-Path -LiteralPath $candidate) { $candidate }
            } |
            Select-Object -First 1
        if ($found) { return $found }
    }
    throw "Could not find $name. Install the Windows SDK."
}

$makeappx = Find-SdkTool 'makeappx.exe'
$signtool = Find-SdkTool 'signtool.exe'

& $makeappx pack /d $packageSource /p $msix /o /nv | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'MakeAppx failed.' }

$cert = Get-ChildItem Cert:\CurrentUser\My |
    Where-Object { $_.Subject -eq 'CN=QuickCopy' -and $_.HasPrivateKey } |
    Sort-Object NotAfter -Descending |
    Select-Object -First 1
if (-not $cert) {
    $cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=QuickCopy' `
        -KeyUsage DigitalSignature -FriendlyName 'QuickCopy Context Menu' `
        -CertStoreLocation 'Cert:\CurrentUser\My' -KeyExportPolicy Exportable `
        -NotAfter (Get-Date).AddYears(5) `
        -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
}

$cer = Join-Path $env:TEMP 'quickcopy-context.cer'
$pfx = Join-Path $env:TEMP 'quickcopy-context.pfx'
$password = [Guid]::NewGuid().ToString('N')
$secure = ConvertTo-SecureString -String $password -Force -AsPlainText
try {
    Export-Certificate -Cert $cert -FilePath $cer -Force | Out-Null
    certutil -user -addstore TrustedPeople $cer | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not trust the QuickCopy certificate for the current user.' }
    certutil -user -addstore Root $cer | Out-Null
    Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $secure -Force | Out-Null
    & $signtool sign /fd SHA256 /f $pfx /p $password $msix | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'SignTool failed.' }
    $signature = Get-AuthenticodeSignature -LiteralPath $msix
    if ($signature.Status -ne 'Valid') {
        throw "The QuickCopy signing certificate is not valid for package signing ($($signature.StatusMessage)). Remove the CN=QuickCopy certificate from Cert:\CurrentUser\My and re-run."
    }
} finally {
    Remove-Item -LiteralPath $cer, $pfx -Force -ErrorAction SilentlyContinue
}

Remove-QuickCopyPackage
try {
    Add-AppxPackage -Path $msix -ExternalLocation $release -ErrorAction Stop
    Write-Host 'QuickCopy modern context menu registered (signed sparse package).'
} catch {
    throw "Could not register the signed QuickCopy package: $($_.Exception.Message)`nIf Windows reports 0x800B0109, trust the QuickCopy certificate in LocalMachine\TrustedPeople from an elevated prompt, or enable Developer Mode and re-run this script."
}
