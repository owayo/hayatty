# A PC that builds Hayatty already has the Visual C++ runtime. Running the app there cannot show
# that other PCs lack a file, so read the DLL names from the executables. dumpbin does the same
# but needs a developer prompt.

# The DLLs that our files use and that Windows includes.
$windowsDlls = @(
    'advapi32.dll', 'bcryptprimitives.dll', 'comctl32.dll', 'd2d1.dll', 'd3d11.dll', 'd3dcompiler_47.dll',
    'dwmapi.dll', 'dwrite.dll', 'dxgi.dll', 'gdi32.dll', 'gdiplus.dll', 'icu.dll', 'imm32.dll',
    'iphlpapi.dll', 'kernel32.dll', 'msimg32.dll', 'ntdll.dll', 'ole32.dll', 'oleaut32.dll',
    'propsys.dll', 'shell32.dll', 'shlwapi.dll', 'uiautomationcore.dll', 'user32.dll', 'userenv.dll', 'usp10.dll',
    'winmm.dll', 'ws2_32.dll'
)

# List the DLLs that load with the file and those that load on first use (delay-loaded).
function Get-HayattyImport([string] $Path, [switch] $CheckDelayLoad) {
    $data = [IO.File]::ReadAllBytes((Get-Item -LiteralPath $Path -Force).FullName)
    function Read-UInt16([long] $At) { [BitConverter]::ToUInt16($data, $At) }
    function Read-UInt32([long] $At) { [BitConverter]::ToUInt32($data, $At) }
    if ($data.Length -lt 64 -or (Read-UInt16 0) -ne 0x5A4D -or (Read-UInt32 (Read-UInt32 0x3C)) -ne 0x4550) {
        throw "Expected a Windows executable: $Path"
    }
    $header = Read-UInt32 0x3C
    $optional = $header + 24
    $sections = $optional + (Read-UInt16 ($header + 20))
    $sectionCount = Read-UInt16 ($header + 6)
    # The setup program is a 32-bit file with a shorter header.
    $directories = $optional + $(if ((Read-UInt16 $optional) -eq 0x20B) { 112 } else { 96 })

    # The tables hold memory addresses. Find the same place in the file.
    function Resolve-Address([long] $Address) {
        for ($i = 0; $i -lt $sectionCount; $i++) {
            $section = $sections + 40 * $i
            $offset = $Address - (Read-UInt32 ($section + 12))
            if ($offset -ge 0 -and $offset -lt (Read-UInt32 ($section + 16))) {
                return $offset + (Read-UInt32 ($section + 20))
            }
        }
        throw "Unreadable import table: $Path"
    }

    # The directory number, the size of a row and the position of the DLL name in it.
    foreach ($table in @(1, 20, 12), @(13, 32, 4)) {
        $number, $size, $name = $table
        $address = Read-UInt32 ($directories + 8 * $number)
        if (-not $address) { continue }
        for ($row = Resolve-Address $address; $address = Read-UInt32 ($row + $name); $row += $size) {
            $start = Resolve-Address $address
            $dll = [Text.Encoding]::ASCII.GetString($data, $start, [Array]::IndexOf($data, [byte]0, $start) - $start)
            if ($CheckDelayLoad -and $number -eq 1 -and $dll -eq 'uiautomationcore.dll') {
                throw "$Path must delay-load UIAutomationCore.dll until a UI Automation client asks for it."
            }
            $dll
        }
    }
}

function Assert-HayattyImport([Parameter(Mandatory)][string[]] $Path) {
    foreach ($file in $Path) {
        # Names such as api-ms-win-crt-heap-l1-1-0.dll stand for parts of Windows.
        $desktop = [IO.Path]::GetFileName($file) -eq 'hayatty.exe'
        $missing = @(Get-HayattyImport $file -CheckDelayLoad:$desktop | Where-Object {
            $_ -notmatch '^(api|ext)-ms-win-' -and $_ -notin $windowsDlls
        })
        if ($missing) {
            throw ("$file needs $($missing -join ', '). PCs without these DLLs cannot run it. " +
                'Link the C runtime into the executable. Cargo ignores .cargo/config.toml when RUSTFLAGS is set ' +
                'or when it runs outside the repository. ' +
                'If Windows includes these DLLs, add them to packaging/imports.ps1.')
        }
    }
}
