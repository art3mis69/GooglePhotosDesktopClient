param(
    [Parameter(Mandatory = $true)]
    [string]$Owner,

    [string]$Repo = "",
    [string]$Branch = "main",
    [switch]$UpdateCodeowners
)

# Applies branch protection to main so that:
#   - all changes go through pull requests,
#   - the owner's approval is required (CODEOWNERS),
#   - the Windows CI checks must pass,
#   - only the owner can push to the branch,
#   - force pushes and branch deletion are blocked.
#
# The owner is expected to be the repository admin. Admin bypass stays enabled
# (enforce_admins = false) so a solo maintainer can still merge their own PRs;
# everyone else must satisfy the required review and checks.
#
# Requires: GitHub CLI (https://cli.github.com/) authenticated as the owner.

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

$payload = [ordered]@{
    required_status_checks = [ordered]@{
        strict   = $true
        contexts = @("Test workspace", "Build Windows x64 portable + installer")
    }
    enforce_admins                = $false
    required_pull_request_reviews = [ordered]@{
        dismiss_stale_reviews           = $true
        require_code_owner_reviews      = $true
        required_approving_review_count = 1
    }
    restrictions = [ordered]@{
        users = @($Owner)
        teams = @()
        apps  = @()
    }
    required_conversation_resolution = $true
    allow_force_pushes               = $false
    allow_deletions                  = $false
    block_creations                  = $false
    lock_branch                      = $false
    allow_fork_syncing               = $true
} | ConvertTo-Json -Depth 10

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("gphotos-protection-" + [guid]::NewGuid().ToString("N") + ".json")
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($tmp, $payload, $utf8NoBom)
try {
    & gh api --method PUT "repos/$Repo/branches/$Branch/protection" --input $tmp --silent
    if ($LASTEXITCODE -ne 0) {
        throw @"
Failed to apply branch protection to $Repo@$Branch.

Common causes:
  - The repository is private on a free plan (branch protection needs GitHub Pro/Team or a public repository).
  - You are not an administrator of $Repo.
  - The branch '$Branch' does not exist yet.

You can also configure the same rules manually under Settings -> Branches / Rules.
"@
    }
} finally {
    Remove-Item -Force -ErrorAction SilentlyContinue $tmp
}

Write-Host "Applied branch protection to $Repo@$Branch."
Write-Host "  - Changes require a pull request and one approval from @$Owner (CODEOWNERS)."
Write-Host "  - Required checks: 'Test workspace' and 'Build Windows x64 portable + installer'."
Write-Host "  - Only @$Owner may push; force pushes and deletions are blocked."
Write-Host "  - As repository admin, @$Owner can still merge their own PRs (admin bypass)."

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
