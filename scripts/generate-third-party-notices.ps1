# Generates THIRD_PARTY_NOTICES.md and THIRD_PARTY_LICENSES.txt from the
# locked Cargo dependency graph (non-workspace crates only).
$ErrorActionPreference = 'Stop'
$root = Split-Path (Split-Path $MyInvocation.MyCommand.Path -Parent) -Parent
Push-Location $root
try {
    $meta = cargo metadata --format-version 1 --locked 2>$null | ConvertFrom-Json
    $workspace = @{}
    foreach ($id in $meta.workspace_members) { $workspace[$id] = $true }
    $packages = @($meta.packages | Where-Object { -not $workspace.ContainsKey($_.id) } | Sort-Object name, version)

    $licenseFiles = [ordered]@{}
    $packageFiles = @{}
    foreach ($p in $packages) {
        $dir = Split-Path $p.manifest_path -Parent
        $found = New-Object System.Collections.Generic.List[string]
        if ($p.license_file) {
            $lf = Join-Path $dir $p.license_file
            if (Test-Path -LiteralPath $lf -PathType Leaf) { $found.Add($lf) }
        }
        Get-ChildItem -LiteralPath $dir -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|UNLICENSE|NOTICE)' } |
            ForEach-Object { $found.Add($_.FullName) }
        $packageFiles[$p.id] = $found
        foreach ($f in $found) { $licenseFiles[$f] = $true }
    }

    $sha = [System.Security.Cryptography.SHA256]::Create()
    $byHash = @{}
    $hashOrder = New-Object System.Collections.Generic.List[string]
    foreach ($path in $licenseFiles.Keys) {
        $bytes = [System.IO.File]::ReadAllBytes($path)
        if ($bytes.Length -eq 0) { continue }
        $hash = [Convert]::ToBase64String($sha.ComputeHash($bytes))
        if (-not $byHash.ContainsKey($hash)) {
            $byHash[$hash] = [pscustomobject]@{
                Bytes = $bytes
                FileNames = New-Object System.Collections.Generic.HashSet[string]
                Crates = New-Object System.Collections.Generic.HashSet[string]
            }
            $hashOrder.Add($hash)
        }
        $entry = $byHash[$hash]
        [void]$entry.FileNames.Add((Split-Path $path -Leaf))
    }
    foreach ($p in $packages) {
        foreach ($f in $packageFiles[$p.id]) {
            $bytes = [System.IO.File]::ReadAllBytes($f)
            if ($bytes.Length -eq 0) { continue }
            $hash = [Convert]::ToBase64String($sha.ComputeHash($bytes))
            [void]$byHash[$hash].Crates.Add("$($p.name) $($p.version)")
        }
    }

    $utf8 = New-Object System.Text.UTF8Encoding($false)
    $md = New-Object System.Text.StringBuilder
    [void]$md.AppendLine('# Third-Party Notices')
    [void]$md.AppendLine('')
    [void]$md.AppendLine('Google Photos Desktop Client includes third-party open-source crates. Their names, versions, SPDX license identifiers, and upstream repositories are listed below, generated from `cargo metadata --locked`. The corresponding license and notice texts are bundled in `THIRD_PARTY_LICENSES.txt`.')
    [void]$md.AppendLine('')
    [void]$md.AppendLine('| Crate | Version | License | Repository |')
    [void]$md.AppendLine('|---|---|---|---|')
    foreach ($p in $packages) {
        $lic = if ($p.license) { $p.license } elseif ($p.license_file) { $p.license_file } else { 'see bundled license text' }
        $repo = if ($p.repository) { $p.repository } else { '' }
        [void]$md.AppendLine("| $($p.name) | $($p.version) | $($lic -replace '\|','/') | $repo |")
    }
    [System.IO.File]::WriteAllText((Join-Path $root 'THIRD_PARTY_NOTICES.md'), $md.ToString(), $utf8)

    $txt = New-Object System.Text.StringBuilder
    [void]$txt.AppendLine('Third-Party License Texts for Google Photos Desktop Client')
    [void]$txt.AppendLine('')
    [void]$txt.AppendLine('This file contains the distinct license and notice texts found in the')
    [void]$txt.AppendLine('third-party Rust crates used by this project. See THIRD_PARTY_NOTICES.md')
    [void]$txt.AppendLine('for the crate-to-license mapping.')
    [void]$txt.AppendLine('')
    # Sort deterministically by crate mapping rather than filesystem order.
    $orderedHashes = @($hashOrder | Sort-Object {
        $entry = $byHash[$_]
        $crates = @($entry.Crates | Sort-Object) -join '|'
        $names = @($entry.FileNames | Sort-Object) -join '|'
        "$crates#$names#$_"
    })
    $n = 0
    foreach ($hash in $orderedHashes) {
        $entry = $byHash[$hash]
        $n++
        $crates = @($entry.Crates | Sort-Object)
        $names = @($entry.FileNames | Sort-Object)
        [void]$txt.AppendLine('=' * 78)
        [void]$txt.AppendLine("License text #$n")
        [void]$txt.AppendLine("Source file names: $($names -join ', ')")
        [void]$txt.AppendLine("Crates: $($crates -join ', ')")
        [void]$txt.AppendLine('=' * 78)
        $text = $utf8.GetString($entry.Bytes).Replace("`r`n", "`n").Replace("`r", "`n")
        $clean = (($text -split "`n") | ForEach-Object { $_.TrimEnd() }) -join "`n"
        [void]$txt.AppendLine($clean.Trim())
        [void]$txt.AppendLine('')
    }
    $finalText = $txt.ToString().TrimEnd() + "`n"
    [System.IO.File]::WriteAllText((Join-Path $root 'THIRD_PARTY_LICENSES.txt'), $finalText, $utf8)
    Write-Host "Wrote THIRD_PARTY_NOTICES.md ($($packages.Count) crates) and THIRD_PARTY_LICENSES.txt ($n distinct texts)"
} finally {
    Pop-Location
}
