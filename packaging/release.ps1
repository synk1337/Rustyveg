# Publie une nouvelle version de Rustyveg :
#   powershell -File packaging\release.ps1 0.2.0
#
# Change la version du projet, lance les tests, valide, pose l'étiquette v0.2.0 et pousse.
# GitHub Actions (.github/workflows/release.yml) construit alors le zip, l'installeur et les
# empreintes, puis publie la version ; les éditeurs installés la proposent à leur démarrage.
# Les notes viennent de packaging\notes\<version>.md (sinon, GitHub les génère).

param(
    [Parameter(Mandatory = $true)][string]$Version,
    [switch]$SkipTests
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if ($Version -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$') { throw "version invalide : $Version (attendu : 1.2.3 ou 1.2.3-beta.1)" }
if (git status --porcelain) { throw "des modifications ne sont pas validées : validez-les ou mettez-les de côté d'abord" }
$branch = git rev-parse --abbrev-ref HEAD
if ($branch -ne "main") { throw "la publication se fait depuis main (branche actuelle : $branch)" }
if (git tag --list "v$Version") { throw "l'étiquette v$Version existe déjà" }
if (-not (Test-Path "packaging\notes\$Version.md")) { Write-Warning "packaging\notes\$Version.md absent : GitHub générera les notes." }

# Version du projet ([workspace.package]).
$text = [IO.File]::ReadAllText((Join-Path $root "Cargo.toml"))
$regex = New-Object System.Text.RegularExpressions.Regex('(?m)^version = "[^"]+"')
$text = $regex.Replace($text, "version = `"$Version`"", 1)
[IO.File]::WriteAllText((Join-Path $root "Cargo.toml"), $text)
cargo update --workspace
if ($LASTEXITCODE -ne 0) { throw "cargo update a échoué" }

if (-not $SkipTests) {
    cargo test --workspace --release
    if ($LASTEXITCODE -ne 0) { throw "les tests échouent : rien n'est publié (git checkout -- Cargo.toml Cargo.lock pour annuler)" }
}

if (git status --porcelain) {
    git commit -am "Rustyveg $Version"
    if ($LASTEXITCODE -ne 0) { throw "git commit a échoué" }
}
git tag -a "v$Version" -m "Rustyveg $Version"
git push origin main
git push origin "v$Version"
if ($LASTEXITCODE -ne 0) { throw "git push a échoué" }
Write-Host "v$Version poussée : suivez la construction sur https://github.com/synk1337/Rustyveg/actions"
