param(
    [ValidateSet("x64", "arm64")]
    [string]$Arch = "x64",
    [string]$Version = "",
    [switch]$SkipBuild,
    [switch]$Installer
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if ([string]::IsNullOrWhiteSpace($Version)) {
    $m = Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if ($m) { $Version = $m.Matches[0].Groups[1].Value } else { $Version = "0.1.0" }
}

$target = if ($Arch -eq "arm64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }

if (-not $SkipBuild) {
    try { rustup target add $target | Out-Host } catch { Write-Host "rustup target add skipped: $_" }
    cargo build --release --locked --target $target -p lv-app -p lv-video
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}

$binDir = Join-Path $root "target\$target\release"
$appExe = Join-Path $binDir "GooglePhotosDesktopClient.exe"
$videoExe = Join-Path $binDir "lv-video.exe"
if (-not (Test-Path $appExe)) { throw "missing build output: $appExe" }
if (-not (Test-Path $videoExe)) { throw "missing build output: $videoExe" }

function Find-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
    if (Test-Path $kits) {
        $cand = Get-ChildItem $kits -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } |
            Sort-Object FullName -Descending | Select-Object -First 1
        if ($cand) { return $cand.FullName }
    }
    return $null
}

$signPfx = $null
$signTemp = $null
$signTool = $null
$signCertThumbprint = $null
$signCertImported = $false
$signPassword = $env:GPDC_SIGN_PFX_PASSWORD
if ($env:GPDC_SIGN_PFX_BASE64) {
    $signTemp = Join-Path $env:TEMP ("gphotos_codesign_" + [guid]::NewGuid().ToString("N") + ".pfx")
    [System.IO.File]::WriteAllBytes($signTemp, [Convert]::FromBase64String($env:GPDC_SIGN_PFX_BASE64))
    $signPfx = $signTemp
} elseif ($env:GPDC_SIGN_PFX_PATH) {
    $signPfx = $env:GPDC_SIGN_PFX_PATH
}

function Sign-Artifact([string]$path) {
    if (-not $script:signCertThumbprint) { return }
    if (-not $script:signTool) { $script:signTool = Find-SignTool }
    if (-not $script:signTool) { throw "signtool.exe not found (install the Windows SDK) for code signing" }
    & $script:signTool sign /fd SHA256 /td SHA256 /tr "http://timestamp.digicert.com" /sha1 $script:signCertThumbprint $path
    if ($LASTEXITCODE -ne 0) { throw "codesign failed for $path" }
    Write-Host "Signed: $path"
}

try {
    if ($signPfx) {
        # Import the PFX into the temporary current-user store so the password
        # is not passed to signtool on the command line (visible in process lists).
        $secure = if ([string]::IsNullOrEmpty($signPassword)) {
            New-Object System.Security.SecureString
        } else {
            ConvertTo-SecureString $signPassword -AsPlainText -Force
        }
        $cert = Import-PfxCertificate -FilePath $signPfx -CertStoreLocation Cert:\CurrentUser\My -Password $secure -ErrorAction Stop
        $signCertThumbprint = $cert.Thumbprint
        $signCertImported = $true
        Write-Host "Code signing enabled (Authenticode PFX imported into temporary user certificate store)."
        Sign-Artifact $appExe
        Sign-Artifact $videoExe
    } else {
        Write-Host "Code signing is not configured (set GPDC_SIGN_PFX_BASE64 or GPDC_SIGN_PFX_PATH). Artifacts will be unsigned."
    }

$distRoot = Join-Path $root "dist"
$portableDir = Join-Path $distRoot "windows-$Arch\Google Photos Desktop Client"
if (Test-Path $portableDir) { Remove-Item -Recurse -Force $portableDir }
New-Item -ItemType Directory -Force $portableDir | Out-Null

Copy-Item $appExe $portableDir
Copy-Item $videoExe $portableDir
Copy-Item (Join-Path $root "LICENSE") $portableDir
Copy-Item (Join-Path $root "THIRD_PARTY_NOTICES.md") $portableDir
Copy-Item (Join-Path $root "THIRD_PARTY_LICENSES.txt") $portableDir
Copy-Item (Join-Path $root "README.md") $portableDir
Set-Content -Path (Join-Path $portableDir "portable.txt") -Value "Portable mode: settings, library index and caches are stored in the data folder next to this executable." -Encoding ASCII

$zipPath = Join-Path $distRoot "google-photos-desktop-client-$Version-windows-$Arch-portable.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path (Join-Path $portableDir "*") -DestinationPath $zipPath -Force
Write-Host "Portable archive: $zipPath"

if ($Installer) {
    $candidates = @(
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    )
    $iscc = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) {
        $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
        if ($cmd) { $iscc = $cmd.Source }
    }
    if (-not $iscc) {
        throw "Inno Setup (ISCC.exe) not found but -Installer was requested. Install Inno Setup 6.3+."
    } else {
        & $iscc "/DAppVersion=$Version" "/DArch=$Arch" "/DSourceDir=$portableDir" (Join-Path $root "packaging\windows\installer.iss")
        if ($LASTEXITCODE -ne 0) { throw "Inno Setup build failed" }
        $installerPath = Join-Path $distRoot "google-photos-desktop-client-$Version-windows-$Arch-setup.exe"
        if ($signPfx) { Sign-Artifact $installerPath }
        Write-Host "Installer: $installerPath"
    }
}
} finally {
    if ($signCertImported -and $signCertThumbprint) {
        Remove-Item -Path "Cert:\CurrentUser\My\$signCertThumbprint" -Force -ErrorAction SilentlyContinue
    }
    if ($signTemp -and (Test-Path $signTemp)) { Remove-Item -Force $signTemp -ErrorAction SilentlyContinue }
}
