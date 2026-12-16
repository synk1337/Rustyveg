# Empaquetage de Rustyveg pour Windows (x64), dans target\paquet :
#   - Rustyveg-<version>-windows-x64.zip : copie portable ;
#   - Rustyveg-<version>-setup.exe : installeur (si Inno Setup 6 est installé) ;
#   - SHA256SUMS.txt : empreintes, vérifiées par la mise à jour automatique.
#
#   powershell -File packaging\package.ps1 [-SkipBuild] [-RequireInstaller] [-Iscc chemin\ISCC.exe]
#
# Compatible Windows PowerShell 5.1 et PowerShell 7.

param(
    [switch]$SkipBuild,
    [switch]$RequireInstaller,
    [string]$Iscc = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Version : celle de [workspace.package].
$match = Select-String -Path "Cargo.toml" -Pattern '^version = "([^"]+)"' | Select-Object -First 1
if (-not $match) { throw "version introuvable dans Cargo.toml" }
$version = $match.Matches[0].Groups[1].Value
$core = ($version -split '[-+]')[0].Split('.')
while ($core.Count -lt 4) { $core += "0" }
$numeric = ($core[0..3]) -join '.'
Write-Host "Rustyveg $version"

if (-not $SkipBuild) {
    cargo build --profile dist -p rustyveg-app -p rustyveg-cli
    if ($LASTEXITCODE -ne 0) { throw "la compilation a échoué" }
}

$out = Join-Path $root "target\paquet"
$stage = Join-Path $out "Rustyveg"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $stage | Out-Null
foreach ($f in @("target\dist\rustyveg.exe", "target\dist\rustyveg-render.exe", "LICENSE-MIT", "LICENSE-APACHE")) {
    Copy-Item (Join-Path $root $f) $stage
}

# Licences des dépendances liées dans les exécutables : chaque texte n'est écrit qu'une fois.
$cargoHome = $env:CARGO_HOME
if (-not $cargoHome) { $cargoHome = Join-Path $env:USERPROFILE ".cargo" }
$tree = cargo tree -p rustyveg-app -p rustyveg-cli -e normal --prefix none --format "{p}|{l}" --target x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw "cargo tree a échoué" }
$seen = @{}
$texts = New-Object System.Collections.Generic.List[string]
$index = @{}
$lines = New-Object System.Collections.Generic.List[string]
foreach ($line in ($tree | Sort-Object -Unique)) {
    if ($line -notmatch '^(\S+) v(\S+)( \([^)]*\))?\|(.*?)( \(\*\))?$') { continue }
    $name = $Matches[1]; $ver = $Matches[2]; $local = $Matches[3]; $license = $Matches[4]
    if ($local) { continue }   # crates du projet
    $key = "$name $ver"
    if ($seen.ContainsKey($key)) { continue }
    $seen[$key] = $true
    $dir = Get-ChildItem -Directory -Path (Join-Path $cargoHome "registry\src\*\$name-$ver") -ErrorAction SilentlyContinue | Select-Object -First 1
    $refs = @()
    if ($dir) {
        $files = Get-ChildItem -File -Path $dir.FullName | Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)' } | Sort-Object Name
        foreach ($file in $files) {
            $text = ([IO.File]::ReadAllText($file.FullName)).Trim()
            if (-not $index.ContainsKey($text)) {
                $texts.Add($text)
                $index[$text] = $texts.Count
            }
            $refs += "[$($index[$text])]"
        }
    }
    if ($refs.Count -eq 0) { $refs = @("(pas de fichier de licence dans le paquet : texte standard de la licence indiquee, voir LICENSE-MIT et LICENSE-APACHE pour MIT et Apache-2.0)") }
    $lines.Add("$name $ver - $license - " + ($refs -join ", "))
}
$doc = New-Object System.Text.StringBuilder
[void]$doc.AppendLine("Rustyveg $version - licences des composants tiers")
[void]$doc.AppendLine("")
[void]$doc.AppendLine("Rustyveg est distribue sous licence MIT ou Apache-2.0 (LICENSE-MIT, LICENSE-APACHE).")
[void]$doc.AppendLine("Il contient les bibliotheques suivantes ; [n] renvoie au n-ieme texte de licence plus bas.")
[void]$doc.AppendLine("FFmpeg n'est pas inclus : il est lance a part s'il est installe.")
[void]$doc.AppendLine("")
foreach ($l in $lines) { [void]$doc.AppendLine($l) }
for ($i = 0; $i -lt $texts.Count; $i++) {
    [void]$doc.AppendLine("")
    [void]$doc.AppendLine("=" * 78)
    [void]$doc.AppendLine("[$($i + 1)]")
    [void]$doc.AppendLine("=" * 78)
    [void]$doc.AppendLine($texts[$i])
}
[IO.File]::WriteAllText((Join-Path $stage "THIRD-PARTY-LICENSES.txt"), $doc.ToString())
Write-Host "$($lines.Count) composants tiers, $($texts.Count) textes de licence"

# Copie portable.
$zip = Join-Path $out "Rustyveg-$version-windows-x64.zip"
Compress-Archive -Path $stage -DestinationPath $zip
$artifacts = @($zip)

# Installeur.
if (-not $Iscc) {
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
        (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe"),
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
    )
    $Iscc = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
}
if ($Iscc) {
    & $Iscc /Q "/DVersion=$version" "/DNumericVersion=$numeric" "/DSourceDir=$stage" "/DOutputDir=$out" (Join-Path $PSScriptRoot "rustyveg.iss")
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup a échoué" }
    $artifacts += (Join-Path $out "Rustyveg-$version-setup.exe")
} elseif ($RequireInstaller) {
    throw "Inno Setup 6 (ISCC.exe) introuvable"
} else {
    Write-Warning "Inno Setup 6 introuvable : pas d'installeur (seulement le zip)."
}

# Empreintes (format de sha256sum, fins de ligne LF, sans BOM).
$sums = ($artifacts | ForEach-Object { (Get-FileHash -Algorithm SHA256 $_).Hash.ToLower() + "  " + (Split-Path -Leaf $_) }) -join "`n"
[IO.File]::WriteAllText((Join-Path $out "SHA256SUMS.txt"), $sums + "`n")
Get-ChildItem $out -File | ForEach-Object { "{0,-40} {1,8:N1} Mo" -f $_.Name, ($_.Length / 1MB) }
