# Puts the libraries of the AI engine beside an editor, in its folder "ai-engine" (Windows, x64):
#   powershell -File packaging\ai-engine.ps1 [-To target\release]
#
# - ONNX Runtime and DirectML, from the package that Microsoft publishes: downloaded once into
#   target\, and checked;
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
if (-not (Test-Path $package)) {
    New-Item -ItemType Directory -Force (Split-Path -Parent $package) | Out-Null
    Write-Host "Downloading ONNX Runtime and DirectML (26 MB)"
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $ProgressPreference = "SilentlyContinue"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile "$package.part"
    Move-Item -Force "$package.part" $package
}
$found = (Get-FileHash -Algorithm SHA256 $package).Hash.ToLower()
if ($found -ne $sha256) { throw "$package is not the expected file (SHA-256 $found): delete it and try again" }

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

# The most recent C++ runtime of this computer that may be shipped with a program.
$crt = @(${env:ProgramFiles}, ${env:ProgramFiles(x86)}) | Where-Object { $_ } |
    ForEach-Object { Get-ChildItem -Directory (Join-Path $_ "Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT") -ErrorAction SilentlyContinue } |
    Sort-Object { [Version](Get-Item (Join-Path $_.FullName "msvcp140.dll")).VersionInfo.FileVersionRaw } | Select-Object -Last 1
if (-not $crt) { throw "no C++ runtime found: Visual Studio or its Build Tools are needed, with their C++ part" }
foreach ($f in @("msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll")) {
    Copy-Item -Force (Join-Path $crt.FullName $f) $folder
}

$about = @(
    "The AI engine of Rustyveg uses these files of Microsoft, shipped as they were published.",
    "",
    "onnxruntime.dll (ONNX Runtime 1.24.4): MIT license, see ONNX-RUNTIME-LICENSE.txt and THIRD-PARTY-NOTICES.txt.",
    "DirectML.dll (DirectML 1.15.4): free of charge, not open source, for Windows only. Its terms:",
    "  https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4/License",
    "msvcp140.dll, msvcp140_1.dll, vcruntime140.dll, vcruntime140_1.dll: Microsoft Visual C++ runtime. Its terms:",
    "  https://visualstudio.microsoft.com/license-terms/",
    "",
    "Without this folder Rustyveg works, except its AI tools."
) -join "`r`n"
[IO.File]::WriteAllText((Join-Path $folder "README.txt"), $about + "`r`n")
$size = (Get-ChildItem $folder -File | Measure-Object Length -Sum).Sum / 1MB
Write-Host ("AI engine: {0} ({1:N0} MB)" -f $folder, $size)
