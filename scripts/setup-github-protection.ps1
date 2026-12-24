param(
    [Parameter(Mandatory = $true)]
    [string]$Owner,

    [string]$Repo = "",
    [switch]$UpdateCodeowners
)

# Applies the repository security settings:
#   - branch ruleset for main: pull requests only (no direct pushes, even for
#     admins), required CI checks, no force pushes, no deletions,
#     conversation resolution required. Bypass list is empty.
#   - repository setting: automatically delete head branches after merge
#     (covers Dependabot branches).
#
# Requires: GitHub CLI (https://cli.github.com/) authenticated as the owner
# with admin access to the repository.

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot

$Owner = $Owner.Trim().TrimStart("@")
if ($Owner -notmatch '^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?$') {
    throw "Invalid GitHub username: $Owner"
}

if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
    throw "GitHub CLI (gh) is required. Install it from https://cli.github.com/ and run 'gh auth login'."
}

& gh auth status *> $null
if ($LASTEXITCODE -ne 0) {
    throw "GitHub CLI is not authenticated. Run 'gh auth login' first."
}

if ([string]::IsNullOrWhiteSpace($Repo)) {
    $Repo = (& gh repo view --json nameWithOwner -q .nameWithOwner 2>$null)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($Repo)) {
        throw "Could not detect the GitHub repository. Pass -Repo owner/name."
    }
    $Repo = $Repo.Trim()
}
if ($Repo -notmatch '^[^/\s]+/[^/\s]+$') {
    throw "Repo must be in owner/name form: $Repo"
}

if ($UpdateCodeowners) {
    $ownersFile = Join-Path $repoRoot ".github/CODEOWNERS"
    if (Test-Path $ownersFile) {
        $content = Get-Content -Raw -Path $ownersFile
        if ($content -match 'YOUR_GITHUB_USERNAME') {
            $content = $content -replace '@YOUR_GITHUB_USERNAME', "@$Owner"
            $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
            [System.IO.File]::WriteAllText($ownersFile, $content, $utf8NoBom)
            Write-Host "Updated .github/CODEOWNERS to @$Owner (remember to commit it)."
        } else {
            Write-Host ".github/CODEOWNERS does not contain the placeholder; leaving it unchanged."
        }
    } else {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText($ownersFile, "* @$Owner`n", $utf8NoBom)
        Write-Host "Created .github/CODEOWNERS with @$Owner (remember to commit it)."
    }
}

$rulesetFile = Join-Path $repoRoot ".github/rulesets/protect-main.json"
if (-not (Test-Path $rulesetFile)) {
    throw "Missing ruleset file: $rulesetFile"
}
$rulesetName = (Get-Content -Raw -Path $rulesetFile | ConvertFrom-Json).name

# Find an existing ruleset with the same name so the script is idempotent.
$existingId = $null
try {
    $existing = & gh api "repos/$Repo/rulesets" 2>$null
    if ($LASTEXITCODE -eq 0 -and $existing) {
        $parsed = $existing | ConvertFrom-Json
        $match = @($parsed) | Where-Object { $_.name -eq $rulesetName } | Select-Object -First 1
        if ($match) { $existingId = $match.id }
    }
} catch {
    $existingId = $null
}

$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("gphotos-ruleset-" + [guid]::NewGuid().ToString("N") + ".json")
Copy-Item -Path $rulesetFile -Destination $tmp -Force
try {
    if ($existingId) {
        & gh api --method PUT "repos/$Repo/rulesets/$existingId" --input $tmp --silent
    } else {
        & gh api --method POST "repos/$Repo/rulesets" --input $tmp --silent
    }
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to apply ruleset '$rulesetName' to $Repo. Check that the repository is public or your plan supports rulesets, and that you are an administrator."
    }
} finally {
    Remove-Item -Force -ErrorAction SilentlyContinue $tmp
}

# Automatically delete head branches (including Dependabot branches) after a
# pull request is merged.
$patchTmp = Join-Path ([System.IO.Path]::GetTempPath()) ("gphotos-repo-patch-" + [guid]::NewGuid().ToString("N") + ".json")
[System.IO.File]::WriteAllText($patchTmp, '{"delete_branch_on_merge":true}', $utf8NoBom)
try {
    & gh api --method PATCH "repos/$Repo" --input $patchTmp --silent
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to enable delete_branch_on_merge on $Repo. Ensure your token has repository administration permission."
    }
} finally {
    Remove-Item -Force -ErrorAction SilentlyContinue $patchTmp
}

Write-Host "Applied ruleset '$rulesetName' to $Repo."
Write-Host "  - Direct pushes to main are blocked for everyone (empty bypass list)."
Write-Host "  - Pull requests are required; required checks: 'Test workspace' and 'Build Windows x64 portable + installer'."
Write-Host "  - Force pushes, branch deletion, and unresolved review threads are blocked."
Write-Host "  - Requested approvals: 0 (solo-maintainer setup; merge after checks pass)."
Write-Host "Enabled automatic deletion of head branches after merge (including Dependabot branches)."

# Warn about anyone else who could merge or close PRs.
try {
    $logins = @(& gh api "repos/$Repo/collaborators?permission=triage" --paginate --jq '.[].login' 2>$null)
    $others = @($logins | Where-Object { $_ -and $_.Trim().ToLowerInvariant() -ne $Owner.ToLowerInvariant() })
    if ($others.Count -gt 0) {
        Write-Warning ("These accounts have write/admin access and may be able to merge or close PRs: " + ($others -join ", ") + ". Remove them under Settings -> Collaborators if only @" + $Owner + " should merge/close PRs.")
    }
} catch {
    # Non-fatal: the API call may be restricted for non-admin tokens.
}

Write-Host "Reminder: only give collaborators read access. Write or triage permission allows merging/closing PRs in GitHub's permission model."
