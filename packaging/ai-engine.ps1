# Puts the AI engine beside an editor, in its folder "ai-engine" (Windows, x64):
#   powershell -File packaging\ai-engine.ps1 [-To target\release]
#
# - ONNX Runtime and DirectML, from the package that Microsoft publishes: downloaded once into
#   target\, and checked;
# - the models of its tools (cutout.models), from the graphs of SAM 2.1 as they are published:
#   downloaded once into target\cutout, checked, then made lighter and put in one file;
# - the model of the slow motion (between.models), from the weights of RIFE 4.25 that its author publishes:
#   downloaded once into target\between, checked, then made lighter; its graph is written by rveg-ai;
# - those that take a sound apart (apart.models), from the weights of DBS-TIGER-DnR and SCNet that their authors
#   publish: the same, in target\apart;
# - the C++ runtime they need, from Visual Studio or its Build Tools: Windows does not have it.
#
# Without them the editor works, but not its AI tools. package.ps1 calls this script.
# Works with Windows PowerShell 5.1 and PowerShell 7.

param([string]$To = "target\release")

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not [IO.Path]::IsPathRooted($To)) { $To = Join-Path $root $To }

# The package made for Python: the smallest one with both libraries. This address never changes.
$url = "https://files.pythonhosted.org/packages/b7/04/816932a3ade867a687e406716ca76e0774c6b921545b45818e3ebfcc54ce/onnxruntime_directml-1.24.4-cp314-cp314-win_amd64.whl"
$sha256 = "51d86bb949488e572b00422f344990a4a81d982416d73b6c0e4ced2bcd423d19"
$package = Join-Path $root "target\ai-engine-1.24.4.zip"

# A file downloaded once, and checked each time.
function Receive-File([string]$Url, [string]$Path, [string]$Sha256, [string]$What) {
    if (-not (Test-Path $Path)) {
        New-Item -ItemType Directory -Force (Split-Path -Parent $Path) | Out-Null
        Write-Host "Downloading $What"
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = "SilentlyContinue"
        Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile "$Path.part"
        Move-Item -Force "$Path.part" $Path
    }
    $found = (Get-FileHash -Algorithm SHA256 $Path).Hash.ToLower()
    if ($found -ne $Sha256) { throw "$Path is not the expected file (SHA-256 $found): delete it and try again" }
}
Receive-File $url $package $sha256 "ONNX Runtime and DirectML (26 MB)"

# SAM 2.1 (tiny), as graphs for ONNX Runtime. The address names a version that never changes.
$graphs = "https://huggingface.co/jax-image-tools/sam21-tiny-video-onnx/resolve/3cb090d9d0b4c897281fdcac7765c0f3a888c49f"
$cutout = Join-Path $root "target\cutout"
Receive-File "$graphs/vision_encoder.onnx" "$cutout\vision_encoder.onnx" "98311f41182f40c57cac2522180fff34b53931ce981412ddd8643ec27fb830e3" "the first graph of SAM 2.1 (110 MB)"
Receive-File "$graphs/mask_decoder.onnx" "$cutout\mask_decoder.onnx" "6e75023b52586314ab1dcf5a49fb9731a983ffe2b7b2a419bd42cd2b2e77effa" "the second one (18 MB)"
Receive-File "$graphs/memory_attention.onnx" "$cutout\memory_attention.onnx" "afd5045a8fe48628d4da49a82b77351a43f7554f1f101a5052ab74aae69e3737" "the third one (32 MB)"
Receive-File "$graphs/memory_encoder.onnx" "$cutout\memory_encoder.onnx" "3a97e8ba25180b39e938ab52a0c4d085007b25f3e919f5672d4ecbcdd2ab9ee3" "the last one (6 MB)"

# RIFE 4.25, from the page of its author (https://github.com/hzwer/Practical-RIFE): only its weights are used.
$between = Join-Path $root "target\between"
Receive-File "https://drive.usercontent.google.com/download?id=1ZKjcbmt1hypiFprJPIKW0Tt0lr_2i7bg&export=download&confirm=t" "$between\RIFEv4.25_0919.zip" "e63d481b7ae5d4a4e6ad7ac5b410ff78f3bf7be3b51b2e38ca8152747abde5b4" "the weights of RIFE 4.25 (23 MB)"

# DBS-TIGER-DnR (voice, music, sound effects) and SCNet (voice, instruments): only their weights are used. The first
# address names a version that never changes; the second one is that of its author's page
# (https://github.com/starrytong/SCNet).
$apart = Join-Path $root "target\apart"
Receive-File "https://huggingface.co/JusperLee/DBS-TIGER-DnR/resolve/22da7d4cd3ea63f9365181008bff1c0d2ab6fb2b/model.safetensors" "$apart\model.safetensors" "3d8205743f2a6f5a6704f5d4104d7cf5bf7bf02dab2fd728da31f4c69225cadb" "the weights of DBS-TIGER-DnR (4 MB)"
Receive-File "https://drive.usercontent.google.com/download?id=1CdEIIqsoRfHn1SJ7rccPfyYioW3BlXcW&export=download&confirm=t" "$apart\checkpoint.th" "f8aff3bc8dd816aad392800d9d69519add719a2fbd22550af6f8cb2138d25ff5" "the weights of SCNet (42 MB)"

$folder = Join-Path $To "ai-engine"
New-Item -ItemType Directory -Force $folder | Out-Null
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($package)
try {
    $wanted = @{
        "onnxruntime/capi/onnxruntime.dll" = "onnxruntime.dll"
        "onnxruntime/capi/DirectML.dll" = "DirectML.dll"
        "onnxruntime/LICENSE" = "ONNX-RUNTIME-LICENSE.txt"
        "onnxruntime/ThirdPartyNotices.txt" = "THIRD-PARTY-NOTICES.txt"
    }
    foreach ($name in $wanted.Keys) {
        $entry = $zip.GetEntry($name)
        if (-not $entry) { throw "$name is not in the package" }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $folder $wanted[$name]), $true)
    }
} finally { $zip.Dispose() }

$weights = Join-Path $between "flownet.pkl"
$zip = [IO.Compression.ZipFile]::OpenRead("$between\RIFEv4.25_0919.zip")
try {
    $entry = $zip.GetEntry("train_log/flownet.pkl")
    if (-not $entry) { throw "the weights of RIFE are not in their package" }
    [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $weights, $true)
} finally { $zip.Dispose() }

# The models, lighter: fewer bits, only what the editor uses, a file for each tool.
Push-Location $root
try {
    cargo run --quiet --release -p rveg-ai --bin rveg-ai-pack -- cutout $cutout (Join-Path $folder "cutout.models")
    if ($LASTEXITCODE -ne 0) { throw "the models of the cutout tool could not be made" }
    cargo run --quiet --release -p rveg-ai --bin rveg-ai-pack -- between $weights (Join-Path $folder "between.models")
    if ($LASTEXITCODE -ne 0) { throw "the model of the slow motion could not be made" }
    cargo run --quiet --release -p rveg-ai --bin rveg-ai-pack -- apart "$apart\model.safetensors" "$apart\checkpoint.th" (Join-Path $folder "apart.models")
    if ($LASTEXITCODE -ne 0) { throw "the models that take a sound apart could not be made" }
} finally { Pop-Location }
foreach ($f in @("RIFE-LICENSE.txt", "DBS-TIGER-LICENSE.txt", "SCNET-LICENSE.txt")) {
    Copy-Item -Force (Join-Path $PSScriptRoot $f) $folder
}
Copy-Item -Force (Join-Path $root "LICENSE-APACHE") (Join-Path $folder "SAM-2.1-LICENSE.txt")

# The most recent C++ runtime of this computer that may be shipped with a program.
$crt = @(${env:ProgramFiles}, ${env:ProgramFiles(x86)}) | Where-Object { $_ } |
    ForEach-Object { Get-ChildItem -Directory (Join-Path $_ "Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT") -ErrorAction SilentlyContinue } |
    Sort-Object { [Version](Get-Item (Join-Path $_.FullName "msvcp140.dll")).VersionInfo.FileVersionRaw } | Select-Object -Last 1
if (-not $crt) { throw "no C++ runtime found: Visual Studio or its Build Tools are needed, with their C++ part" }
foreach ($f in @("msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll")) {
    Copy-Item -Force (Join-Path $crt.FullName $f) $folder
}

$about = @(
    "The AI engine of Rustyveg uses these files. Those of Microsoft are shipped as they were published.",
    "",
    "onnxruntime.dll (ONNX Runtime 1.24.4): MIT license, see ONNX-RUNTIME-LICENSE.txt and THIRD-PARTY-NOTICES.txt.",
    "DirectML.dll (DirectML 1.15.4): free of charge, not open source, for Windows only. Its terms:",
    "  https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4/License",
    "msvcp140.dll, msvcp140_1.dll, vcruntime140.dll, vcruntime140_1.dll: Microsoft Visual C++ runtime. Its terms:",
    "  https://visualstudio.microsoft.com/license-terms/",
    "",
    "cutout.models: Segment Anything Model 2.1 (tiny), by Meta: https://github.com/facebookresearch/sam2",
    "  Apache License 2.0, see SAM-2.1-LICENSE.txt. Changed for Rustyveg: its numbers are kept on fewer bits,",
    "  its graphs are cut and joined otherwise, from their ONNX version:",
    "  https://huggingface.co/jax-image-tools/sam21-tiny-video-onnx",
    "",
    "between.models: RIFE 4.25, by hzwer: https://github.com/hzwer/Practical-RIFE",
    "  MIT license, see RIFE-LICENSE.txt. Changed for Rustyveg: its numbers are kept on fewer bits, its graph was",
    "  written anew and says where the points of a picture come from, in place of the picture.",
    "",
    "apart.models: two networks, each with its graph written anew for Rustyveg and its numbers on fewer bits.",
    "  DBS-TIGER-DnR, by Kai Li and others: https://huggingface.co/JusperLee/DBS-TIGER-DnR",
    "  Apache License 2.0, see DBS-TIGER-LICENSE.txt.",
    "  SCNet, by starrytong: https://github.com/starrytong/SCNet",
    "  MIT license, see SCNET-LICENSE.txt.",
    "",
    "Without this folder Rustyveg works, except its AI tools."
) -join "`r`n"
[IO.File]::WriteAllText((Join-Path $folder "README.txt"), $about + "`r`n")
$size = (Get-ChildItem $folder -File | Measure-Object Length -Sum).Sum / 1MB
Write-Host ("AI engine: {0} ({1:N0} MB)" -f $folder, $size)
