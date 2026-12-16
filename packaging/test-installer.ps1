# Essai de l'installeur construit par package.ps1 (utilisé par GitHub Actions, sur une machine
# jetable) : installation silencieuse dans un dossier temporaire, vérifications, désinstallation.
#   powershell -File packaging\test-installer.ps1

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$setup = Get-ChildItem (Join-Path $root "target\paquet\*-setup.exe") | Select-Object -First 1
if (-not $setup) { throw "installeur introuvable dans target\paquet" }
$version = $setup.Name -replace '^Rustyveg-(.+)-setup\.exe$', '$1'
$dir = Join-Path ([IO.Path]::GetTempPath()) "rustyveg-essai-installeur"
if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }

Write-Host "Installation de $($setup.Name) dans $dir"
$p = Start-Process $setup.FullName -ArgumentList "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-", "/CURRENTUSER", "/DIR=`"$dir`"", "/TASKS=`"`"", "/LANCER=0" -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "l'installeur a échoué (code $($p.ExitCode))" }
foreach ($f in @("rustyveg.exe", "rustyveg-render.exe", "unins000.exe", "THIRD-PARTY-LICENSES.txt", "LICENSE-MIT", "LICENSE-APACHE")) {
    if (-not (Test-Path (Join-Path $dir $f))) { throw "$f manque après l'installation" }
}
$log = Join-Path $dir "version.txt"
Start-Process (Join-Path $dir "rustyveg.exe") -ArgumentList "--version" -Wait -NoNewWindow -RedirectStandardOutput $log
$shown = (Get-Content $log -Raw).Trim()
Remove-Item $log
if ($shown -ne "Rustyveg $version") { throw "version installée inattendue : « $shown » au lieu de « Rustyveg $version »" }
Write-Host "Installé : $shown"

Start-Process (Join-Path $dir "unins000.exe") -ArgumentList "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART" -Wait
# Le désinstalleur se relance depuis le dossier temporaire : on attend qu'il ait fini.
for ($i = 0; $i -lt 60 -and (Test-Path (Join-Path $dir "rustyveg.exe")); $i++) { Start-Sleep -Milliseconds 500 }
if (Test-Path (Join-Path $dir "rustyveg.exe")) { throw "la désinstallation n'a pas retiré rustyveg.exe" }
Write-Host "Désinstallé proprement."
