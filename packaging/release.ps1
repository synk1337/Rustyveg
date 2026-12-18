# Publishes a new version of Rustyveg:
#   powershell -File packaging\release.ps1 0.2.0
#
# Sets the project version, runs the tests, commits, tags v0.2.0 and pushes.
# GitHub Actions (.github/workflows/release.yml) then builds the zip, the installer and the
# checksums, and publishes the release; installed editors offer it when they start.
# Release notes come from packaging\notes\<version>.md (otherwise GitHub generates them).

param(
    [Parameter(Mandatory = $true)][string]$Version,
    [switch]$SkipTests
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if ($Version -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$') { throw "invalid version: $Version (expected: 1.2.3 or 1.2.3-beta.1)" }
if (git status --porcelain) { throw "uncommitted changes: commit or stash them first" }
$branch = git rev-parse --abbrev-ref HEAD
if ($branch -ne "main") { throw "releases are made from main (current branch: $branch)" }
if (git tag --list "v$Version") { throw "tag v$Version already exists" }
if (-not (Test-Path "packaging\notes\$Version.md")) { Write-Warning "packaging\notes\$Version.md is missing: GitHub will generate the notes." }

# Project version ([workspace.package]).
$text = [IO.File]::ReadAllText((Join-Path $root "Cargo.toml"))
$regex = New-Object System.Text.RegularExpressions.Regex('(?m)^version = "[^"]+"')
$text = $regex.Replace($text, "version = `"$Version`"", 1)
[IO.File]::WriteAllText((Join-Path $root "Cargo.toml"), $text)
cargo update --workspace
if ($LASTEXITCODE -ne 0) { throw "cargo update failed" }

if (-not $SkipTests) {
    cargo test --workspace --release
    if ($LASTEXITCODE -ne 0) { throw "tests fail: nothing was published (git checkout -- Cargo.toml Cargo.lock to undo)" }
}

if (git status --porcelain) {
    git commit -am "Rustyveg $Version"
    if ($LASTEXITCODE -ne 0) { throw "git commit failed" }
}
git tag -a "v$Version" -m "Rustyveg $Version"
git push origin main
git push origin "v$Version"
if ($LASTEXITCODE -ne 0) { throw "git push failed" }
Write-Host "v$Version pushed: follow the build at https://github.com/synk1337/Rustyveg/actions"
