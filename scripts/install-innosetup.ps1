# Install the pinned Inno Setup 6.7.1 compiler for release packaging.
$ErrorActionPreference = 'Stop'
$version = '6.7.1'
$packageUrl = "https://community.chocolatey.org/api/v2/package/innosetup/$version"
$packageSha256 = 'a0dad33db33099d9cd2b89ac2d08b5d70c589b15118ced3b95f469f044f99950'
$installerSha256 = '4d11e8050b6185e0d49bd9e8cc661a7a59f44959a621d31d11033124c4e8a7b0'

$tempRoot = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [System.IO.Path]::GetTempPath() }
$work = Join-Path $tempRoot "innosetup-$version-install"
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Force -Path $work | Out-Null
try {
    $package = Join-Path $work "innosetup-$version.nupkg"
    Invoke-WebRequest -Uri $packageUrl -OutFile $package -UseBasicParsing
    $actualPackageHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $package).Hash.ToLowerInvariant()
    if ($actualPackageHash -ne $packageSha256) {
        throw "Inno Setup package checksum mismatch (got $actualPackageHash)"
    }

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $extractDir = Join-Path $work 'extracted'
    [System.IO.Compression.ZipFile]::ExtractToDirectory($package, $extractDir)
    $installer = Join-Path $extractDir "tools\innosetup-$version.exe"
    if (-not (Test-Path -LiteralPath $installer)) {
        throw "Inno Setup installer not found inside package"
    }
    $actualInstallerHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash.ToLowerInvariant()
    if ($actualInstallerHash -ne $installerSha256) {
        throw "Inno Setup installer checksum mismatch (got $actualInstallerHash)"
    }

    $proc = Start-Process -FilePath $installer `
        -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-' `
        -Wait -PassThru
    if ($proc.ExitCode -notin @(0, 3010, 1641)) {
        throw "Inno Setup installer failed with exit code $($proc.ExitCode)"
    }
    Write-Host "Installed Inno Setup $version."
} finally {
    if (Test-Path -LiteralPath $work) {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}
