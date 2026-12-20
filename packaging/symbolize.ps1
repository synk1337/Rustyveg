# Names the functions of a crash report (%APPDATA%\Rustyveg\crash-report.txt): each line
# "0x... = ...\rustyveg.exe + 0xOFFSET" gets the function, file and line, read from the debug
# info of the same build.
#
#   powershell -File packaging\symbolize.ps1 crash-report.txt -Symbols FOLDER
#
# FOLDER holds rustyveg.exe and rustyveg.pdb of the version that wrote the report: the
# executable of Rustyveg-x.y.z-windows-x64.zip with the .pdb of Rustyveg-x.y.z-symbols.zip, or
# target\release of a local build. The other modules of the report (Windows, drivers) stay as
# they are. dbghelp.dll comes with Windows.
#
# Works with Windows PowerShell 5.1 and PowerShell 7.

param(
    [Parameter(Mandatory = $true)][string]$Report,
    [Parameter(Mandatory = $true)][string]$Symbols
)

$ErrorActionPreference = "Stop"
$Symbols = (Resolve-Path $Symbols).Path

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class RustyvegSymbols {
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SymInitializeW(IntPtr process, string path, bool invade);
    [DllImport("dbghelp.dll")]
    static extern uint SymSetOptions(uint options);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern ulong SymLoadModuleExW(IntPtr process, IntPtr file, string image, string module, ulong baseAddress, uint size, IntPtr data, uint flags);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SymFromAddrW(IntPtr process, ulong address, out ulong displacement, IntPtr symbol);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SymGetLineFromAddrW64(IntPtr process, ulong address, out uint displacement, ref Line line);

    [StructLayout(LayoutKind.Sequential)]
    struct Line { public uint Size; public IntPtr Key; public uint Number; public IntPtr File; public ulong Address; }

    // Not a real process: an identifier for dbghelp, which reads files only.
    static readonly IntPtr Session = new IntPtr(0x52564547);
    static ulong next = 0x10000000000;

    public static void Start(string path) {
        // SYMOPT_UNDNAME | SYMOPT_LOAD_LINES (loading the .pdb right away: deferred, it fails)
        SymSetOptions(0x2 | 0x10);
        if (!SymInitializeW(Session, path, false)) throw new Exception("SymInitialize: " + Marshal.GetLastWin32Error());
    }

    // Where the module is loaded for dbghelp, 0 if it cannot be.
    public static ulong Load(string image) {
        ulong at = next;
        next += 0x100000000;
        return SymLoadModuleExW(Session, IntPtr.Zero, image, null, at, 0, IntPtr.Zero, 0);
    }

    public static string Describe(ulong address) {
        // SYMBOL_INFOW: 88 bytes, then the name (MaxNameLen at 80, NameLen at 76, Name at 84).
        IntPtr info = Marshal.AllocHGlobal(88 + 2 * 2048);
        try {
            for (int i = 0; i < 88; i++) Marshal.WriteByte(info, i, 0);
            Marshal.WriteInt32(info, 0, 88);
            Marshal.WriteInt32(info, 80, 2048);
            ulong displacement;
            if (!SymFromAddrW(Session, address, out displacement, info)) return null;
            string name = Marshal.PtrToStringUni(new IntPtr(info.ToInt64() + 84), Marshal.ReadInt32(info, 76));
            Line line = new Line();
            line.Size = (uint)Marshal.SizeOf(typeof(Line));
            uint column;
            if (SymGetLineFromAddrW64(Session, address, out column, ref line)) {
                name += " (" + Marshal.PtrToStringUni(line.File) + ":" + line.Number + ")";
            }
            return name;
        } finally {
            Marshal.FreeHGlobal(info);
        }
    }
}
"@

[RustyvegSymbols]::Start($Symbols)
$loaded = @{}
$inStack = $false
foreach ($line in [IO.File]::ReadAllLines((Resolve-Path $Report).Path)) {
    $m = [regex]::Match($line, '= (?:.*\\)?(?<file>[^\\]+\.(?:exe|dll)) \+ 0x(?<offset>[0-9A-Fa-f]+)')
    $frame = $line -match '^\s+0x[0-9A-Fa-f]+'
    if ($m.Success) {
        $file = $m.Groups["file"].Value
        if (-not $loaded.ContainsKey($file)) {
            $image = Join-Path $Symbols $file
            $loaded[$file] = if (Test-Path $image) { [RustyvegSymbols]::Load($image) } else { [uint64]0 }
        }
        $base = $loaded[$file]
        if ($base -ne 0) {
            $offset = [Convert]::ToUInt64($m.Groups["offset"].Value, 16)
            # A return address follows the call: one byte back is the call's line. Not for the
            # first frame of a stack, nor for the place of an exception.
            if ($frame -and $inStack) { $offset -= 1 }
            $name = [RustyvegSymbols]::Describe($base + $offset)
            if ($name) { $line = "$line`n      $name" }
        }
    }
    $inStack = $frame
    $line
}
