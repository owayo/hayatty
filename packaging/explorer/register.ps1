param(
    [Parameter(Mandatory)][ValidateSet('Enable','Remove')][string] $Action,
    [switch] $Interactive
)
$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Version.Build -lt 22000) { exit 0 }
$root = Join-Path $env:LOCALAPPDATA 'Programs\Hayatty'
if ($PSScriptRoot -ne $root) { throw 'Explorer requires the managed Hayatty installation.' }
$package = Join-Path $root 'Hayatty.Explorer.msix'
$name = 'owayo.Hayatty.Explorer'
$current = Get-AppxPackage -Name $name
if ($Action -eq 'Remove') {
    if ($current) { Remove-AppxPackage -Package $current.PackageFullName }
    exit 0
}
if ($current -and $current.Status -eq 'Ok' -and [version]$current.Version -ge [version]'1.0.1.0') { exit 0 }
$signature = Get-AuthenticodeSignature -LiteralPath $package
if ($signature.Status -eq 'Valid') {
    Add-AppxPackage -Path $package -ExternalLocation $root
} elseif ($signature.Status -eq 'NotSigned' -and $Interactive) {
    # Only elevate the Windows package deployment command for local testing.
    $safeRoot = $root.Replace("'", "''")
    $command = "Add-AppxPackage -Path '$safeRoot\Hayatty.Explorer.msix' -ExternalLocation '$safeRoot' -AllowUnsigned -ErrorAction Stop"
    $result = Start-Process -FilePath "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList @('-NoProfile', '-NonInteractive', '-Command', ('"' + $command + '"'))
    if ($result.ExitCode) { throw 'Windows declined the Explorer registration.' }
} else {
    throw 'The classic menu is available. Use a signed package or interactive setup for a local build.'
}
$installed = Get-AppxPackage -Name $name
if (-not $installed -or $installed.Status -ne 'Ok') { throw 'Explorer registration failed.' }
