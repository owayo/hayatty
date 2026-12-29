param([switch] $Interactive)
$ErrorActionPreference = 'Stop'
# PowerShell 7 passes its own module search path to the installer and Hayatty.
Import-Module "$PSHOME\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1" -Force
if ([Environment]::OSVersion.Version.Build -lt 22000) { exit 0 }
$root = Join-Path $env:LOCALAPPDATA 'Programs\Hayatty'
if ($PSScriptRoot -ne $root) { throw 'Explorer requires the managed Hayatty installation.' }
$package = Join-Path $root 'Hayatty.Explorer.msix'
$name = 'owayo.Hayatty.Explorer'
$current = Get-AppxPackage -Name $name
if ($current -and $current.Status -eq 'Ok' -and [version]$current.Version -ge [version]'1.0.1.0') { exit 0 }
$signature = Get-AuthenticodeSignature -LiteralPath $package
if ($signature.Status -eq 'Valid') {
    Add-AppxPackage -Path $package -ExternalLocation $root
} elseif ($signature.Status -eq 'NotSigned' -and $Interactive) {
    # Only elevate the Windows package deployment command for local testing.
    $safeRoot = $root.Replace("'", "''")
    $command = "Add-AppxPackage -Path '$safeRoot\Hayatty.Explorer.msix' -ExternalLocation '$safeRoot' -AllowUnsigned -ErrorAction Stop"
    try {
        $result = Start-Process -FilePath "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList @('-NoProfile', '-NonInteractive', '-Command', ('"' + $command + '"'))
    } catch {
        # Windows PowerShell can wrap ERROR_CANCELLED in a localized message.
        $cause = $_.Exception.GetBaseException()
        if ($cause.NativeErrorCode -eq 1223 -or $cause.Message.Contains([ComponentModel.Win32Exception]::new(1223).Message)) {
            exit 1223
        }
        throw
    }
    if ($result.ExitCode) { throw 'Windows declined the Explorer registration.' }
} else {
    throw 'The classic menu is available. Use a signed package or interactive setup for a local build.'
}
$installed = Get-AppxPackage -Name $name
if (-not $installed -or $installed.Status -ne 'Ok') { throw 'Explorer registration failed.' }
