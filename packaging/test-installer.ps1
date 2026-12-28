# Tries the installer built by package.ps1 (used by GitHub Actions, on a throwaway machine):
# silent install into a temporary folder, checks, uninstall.
#   powershell -File packaging\test-installer.ps1

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$setup = Get-ChildItem (Join-Path $root "target\paquet\*-setup.exe") | Select-Object -First 1
if (-not $setup) { throw "no installer in target\paquet" }
$version = $setup.Name -replace '^Rustyveg-(.+)-setup\.exe$', '$1'
$dir = Join-Path ([IO.Path]::GetTempPath()) "rustyveg-essai-installeur"
if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }

Write-Host "Installing $($setup.Name) into $dir"
$p = Start-Process $setup.FullName -ArgumentList "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-", "/CURRENTUSER", "/DIR=`"$dir`"", "/TASKS=`"`"", "/LANCER=0" -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "the installer failed (code $($p.ExitCode))" }
foreach ($f in @("rustyveg.exe", "rustyveg-render.exe", "unins000.exe", "THIRD-PARTY-LICENSES.txt", "LICENSE-MIT", "LICENSE-APACHE", "ai-engine\onnxruntime.dll", "ai-engine\DirectML.dll", "ai-engine\msvcp140.dll", "ai-engine\cutout.models", "ai-engine\between.models", "ai-engine\apart.models", "ai-engine\RIFE-LICENSE.txt", "ai-engine\DBS-TIGER-LICENSE.txt", "ai-engine\SCNET-LICENSE.txt", "ai-engine\README.txt")) {
    if (-not (Test-Path (Join-Path $dir $f))) { throw "$f is missing after installation" }
}
$log = Join-Path $dir "version.txt"
Start-Process (Join-Path $dir "rustyveg.exe") -ArgumentList "--version" -Wait -NoNewWindow -RedirectStandardOutput $log
$shown = (Get-Content $log -Raw).Trim()
Remove-Item $log
if ($shown -ne "Rustyveg $version") { throw "unexpected installed version: '$shown' instead of 'Rustyveg $version'" }
Write-Host "Installed: $shown"
$p = Start-Process (Join-Path $dir "rustyveg.exe") -ArgumentList "--try-ai" -Wait -NoNewWindow -PassThru -RedirectStandardOutput $log
Get-Content $log
Remove-Item $log
if ($p.ExitCode -ne 0) { throw "the AI engine does not work once installed" }

Start-Process (Join-Path $dir "unins000.exe") -ArgumentList "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART" -Wait
# The uninstaller restarts itself from the temporary folder: wait until it is done.
for ($i = 0; $i -lt 60 -and (Test-Path (Join-Path $dir "rustyveg.exe")); $i++) { Start-Sleep -Milliseconds 500 }
if (Test-Path (Join-Path $dir "rustyveg.exe")) { throw "uninstalling did not remove rustyveg.exe" }
Write-Host "Uninstalled cleanly."
