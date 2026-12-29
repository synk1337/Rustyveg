# Packages Rustyveg for Windows (x64), into target\paquet:
#   - Rustyveg-<version>-windows-x64.zip: portable copy;
#   - Rustyveg-<version>-setup.exe: installer (if Inno Setup 6 is installed);
#   - SHA256SUMS.txt: checksums, verified by the automatic update;
#   - Rustyveg-<version>-symbols.zip: debug info of the executables, not shipped: with it,
#     packaging\symbolize.ps1 names the functions of a crash report.
#
#   powershell -File packaging\package.ps1 [-SkipBuild] [-RequireInstaller] [-Iscc path\ISCC.exe]
#
# Works with Windows PowerShell 5.1 and PowerShell 7.

param(
    [switch]$SkipBuild,
    [switch]$RequireInstaller,
    [string]$Iscc = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Version: the one of [workspace.package].
$match = Select-String -Path "Cargo.toml" -Pattern '^version = "([^"]+)"' | Select-Object -First 1
if (-not $match) { throw "no version in Cargo.toml" }
$version = $match.Matches[0].Groups[1].Value
$core = ($version -split '[-+]')[0].Split('.')
while ($core.Count -lt 4) { $core += "0" }
$numeric = ($core[0..3]) -join '.'
Write-Host "Rustyveg $version"

if (-not $SkipBuild) {
    cargo build --profile dist -p rustyveg-app -p rustyveg-cli
    if ($LASTEXITCODE -ne 0) { throw "the build failed" }
}

$out = Join-Path $root "target\paquet"
$stage = Join-Path $out "Rustyveg"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $stage | Out-Null
foreach ($f in @("target\dist\rustyveg.exe", "target\dist\rustyveg-render.exe", "LICENSE-MIT", "LICENSE-APACHE")) {
    Copy-Item (Join-Path $root $f) $stage
}

# The AI engine runs in a process of its own, with these libraries.
& (Join-Path $PSScriptRoot "ai-engine.ps1") -To $stage

# Licenses of the dependencies linked into the executables: each text is written once.
$cargoHome = $env:CARGO_HOME
if (-not $cargoHome) { $cargoHome = Join-Path $env:USERPROFILE ".cargo" }
$tree = cargo tree -p rustyveg-app -p rustyveg-cli -e normal --prefix none --format "{p}|{l}" --target x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw "cargo tree failed" }
$seen = @{}
$texts = New-Object System.Collections.Generic.List[string]
$index = @{}
$lines = New-Object System.Collections.Generic.List[string]
foreach ($line in ($tree | Sort-Object -Unique)) {
    if ($line -notmatch '^(\S+) v(\S+)( \([^)]*\))?\|(.*?)( \(\*\))?$') { continue }
    $name = $Matches[1]; $ver = $Matches[2]; $local = $Matches[3]; $license = $Matches[4]
    if ($local) { continue }   # crates of the project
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
    if ($refs.Count -eq 0) { $refs = @("(no license file in the package: standard text of the stated license, see LICENSE-MIT and LICENSE-APACHE for MIT and Apache-2.0)") }
    $lines.Add("$name $ver - $license - " + ($refs -join ", "))
}
$doc = New-Object System.Text.StringBuilder
# The model that finds the faces, whose weights are in the executables.
$texts.Add(([IO.File]::ReadAllText((Join-Path $root "crates\rveg-video\assets\yunet.LICENSE"))).Trim())
$lines.Add("YuNet (face_detection_yunet_2023mar, weights converted) - MIT - [$($texts.Count)]")
$texts.Add(([IO.File]::ReadAllText((Join-Path $root "crates\rveg-audio\assets\yamnet.LICENSE"))).Trim())
$lines.Add("YAMNet (weights converted) - Apache-2.0 - [$($texts.Count)]")
$texts.Add(([IO.File]::ReadAllText((Join-Path $root "crates\rveg-audio\assets\deepfilternet.LICENSE"))).Trim())
$lines.Add("DeepFilterNet 3 (weights converted) - MIT - [$($texts.Count)]")
# The two descriptions the plug-ins of others follow, written again in Rust from the original ones.
$texts.Add(([IO.File]::ReadAllText((Join-Path $root "crates\rveg-plugins\clap.LICENSE"))).Trim())
$lines.Add("CLAP (interface of plug-ins) - MIT - [$($texts.Count)]")
$texts.Add(([IO.File]::ReadAllText((Join-Path $root "crates\rveg-plugins\vst3.LICENSE"))).Trim())
$lines.Add("VST 3 (interface of plug-ins; VST is a trademark of Steinberg Media Technologies GmbH) - MIT - [$($texts.Count)]")
$texts.Add(([IO.File]::ReadAllText((Join-Path $root "LICENSE-APACHE"))).Trim())
$lines.Add("Segment Anything Model 2.1 (tiny, by Meta; weights converted: small tables in the executables, the rest in ai-engine\cutout.models) - Apache-2.0 - [$($texts.Count)]")
$lines.Add("RIFE 4.25 (by hzwer; weights converted: ai-engine\between.models) - MIT - ai-engine\RIFE-LICENSE.txt")
$lines.Add("DBS-TIGER-DnR (by Kai Li and others; weights converted: ai-engine\apart.models) - Apache-2.0 - ai-engine\DBS-TIGER-LICENSE.txt")
$lines.Add("SCNet (by starrytong; weights converted: ai-engine\apart.models) - MIT - ai-engine\SCNET-LICENSE.txt")
[void]$doc.AppendLine("Rustyveg $version - third-party licenses")
[void]$doc.AppendLine("")
[void]$doc.AppendLine("Rustyveg is distributed under the MIT or Apache-2.0 license (LICENSE-MIT, LICENSE-APACHE).")
[void]$doc.AppendLine("It contains the following libraries; [n] refers to the n-th license text below.")
[void]$doc.AppendLine("FFmpeg is not included: it runs as a separate program if it is installed.")
[void]$doc.AppendLine("The folder ai-engine holds libraries of Microsoft, under their own terms, and models: see its README.txt.")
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
Write-Host "$($lines.Count) third-party components, $($texts.Count) license texts"

# Portable copy.
$zip = Join-Path $out "Rustyveg-$version-windows-x64.zip"
Compress-Archive -Path $stage -DestinationPath $zip
$artifacts = @($zip)

# Debug info, apart (not in SHA256SUMS: the automatic update never downloads it).
$pdbs = @("target\dist\rustyveg.pdb", "target\dist\rustyveg_render.pdb") | ForEach-Object { Join-Path $root $_ }
foreach ($p in $pdbs) { if (-not (Test-Path $p)) { throw "missing debug info: $p" } }
Compress-Archive -Path $pdbs -DestinationPath (Join-Path $out "Rustyveg-$version-symbols.zip")

# Installer.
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
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed" }
    $artifacts += (Join-Path $out "Rustyveg-$version-setup.exe")
} elseif ($RequireInstaller) {
    throw "Inno Setup 6 (ISCC.exe) not found"
} else {
    Write-Warning "Inno Setup 6 not found: no installer (zip only)."
}

# Checksums (sha256sum format, LF line endings, no BOM).
$sums = ($artifacts | ForEach-Object { (Get-FileHash -Algorithm SHA256 $_).Hash.ToLower() + "  " + (Split-Path -Leaf $_) }) -join "`n"
[IO.File]::WriteAllText((Join-Path $out "SHA256SUMS.txt"), $sums + "`n")
Get-ChildItem $out -File | ForEach-Object { "{0,-40} {1,8:N1} MB" -f $_.Name, ($_.Length / 1MB) }
