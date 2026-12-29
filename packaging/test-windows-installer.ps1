# Installs the per-user NSIS package on a clean Windows runner.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') {
    throw 'This test changes the Start menu, desktop and Explorer settings. Run it on a clean GitHub Actions runner.'
}
$setup = (Get-Item -LiteralPath "$PSScriptRoot\..\dist\hayatty-windows-x64-setup.exe").FullName
$root = Join-Path $env:LOCALAPPDATA 'Programs\Hayatty'
$notices = Join-Path $root 'THIRD-PARTY-NOTICES.txt'
$expectedNotices = (Get-FileHash -LiteralPath "$PSScriptRoot\..\THIRD-PARTY-NOTICES.txt").Hash
$start = Join-Path ([Environment]::GetFolderPath('Programs')) 'Hayatty.lnk'
$desktop = Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Hayatty.lnk'
$shell = New-Object -ComObject WScript.Shell

function Test-HayattyMenu([bool] $enabled) {
    $verbs = @{ 'Directory' = '%1'; 'Directory\Background' = '%V' }
    foreach ($folder in $verbs.Keys) {
        $key = "HKCU:\Software\Classes\$folder\shell\Hayatty.OpenHere"
        if ((Test-Path -LiteralPath $key) -ne $enabled) { throw "Unexpected Explorer menu state for $folder" }
        if ($enabled) {
            $expected = '"{0}\hayatty.exe" --directory "{1}\."' -f $root, $verbs[$folder]
            if ((Get-Item -LiteralPath "$key\command").GetValue('') -cne $expected) { throw "Wrong Explorer command for $folder" }
        }
    }
}

function Invoke-HayattySetup([string] $options) {
    $result = Start-Process -FilePath $setup -ArgumentList $options -WindowStyle Hidden -Wait -PassThru
    return $result.ExitCode
}

function Invoke-HayattyRemoval {
    $result = Start-Process -FilePath "$root\uninstall.exe" -ArgumentList "/S _?=$root" -WindowStyle Hidden -Wait -PassThru
    return $result.ExitCode
}

function Get-HayattyInstallState {
    $paths = @($start, $desktop) + (Get-ChildItem -LiteralPath $root -File -Recurse).FullName
    [ordered]@{
        Files = Get-FileHash -LiteralPath ($paths | Sort-Object)
        Registration = Get-ItemProperty -LiteralPath $registration |
            Select-Object InstallLocation, DisplayName, DisplayVersion, UninstallString, DesktopShortcut, FolderMenuConfigured
    } | ConvertTo-Json -Compress -Depth 3
}

function Test-HayattySetup([string] $options, [bool] $expectedDesktop, [bool] $expectedMenu) {
    if (Invoke-HayattySetup $options) { throw 'Installation failed' }
    if ((Get-FileHash -LiteralPath $notices).Hash -ne $expectedNotices) { throw 'Installed third-party notices differ' }
    if ((Get-ItemPropertyValue -LiteralPath $registration -Name DisplayName) -ne 'Hayatty') { throw 'Missing uninstall entry' }
    if ($shell.CreateShortcut($start).TargetPath -ne "$root\hayatty.exe") { throw 'Start menu shortcut missing' }
    if ((Test-Path -LiteralPath $desktop) -ne $expectedDesktop) { throw 'Unexpected desktop shortcut state' }
    if ($expectedDesktop -and $shell.CreateShortcut($desktop).TargetPath -ne "$root\hayatty.exe") { throw 'Wrong desktop shortcut target' }
    Test-HayattyMenu $expectedMenu
}

# Windows 11 blocks script files by default. Windows Server does not.
$env:PSExecutionPolicyPreference = 'Restricted'
$registration = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Hayatty'
if ((Test-Path -LiteralPath $root) -or (Test-Path -LiteralPath $start) -or
    (Test-Path -LiteralPath $desktop) -or (Test-Path -LiteralPath $registration)) {
    throw 'Expected a clean runner for the first installation'
}
Test-HayattyMenu $false
[void][IO.Directory]::CreateDirectory($root)
foreach ($path in @("$root\hayatty.exe", $start)) {
    [IO.File]::WriteAllText($path, 'unmanaged')
    if ((Invoke-HayattySetup '/S') -eq 0 -or (Test-Path -LiteralPath $registration) -or [IO.File]::ReadAllText($path) -cne 'unmanaged') {
        throw "Setup took ownership of $path"
    }
    Remove-Item -LiteralPath $path
}

# Block directory creation after the executable is in place, then retry.
New-Item -ItemType File -Path "$root\ConPTY" | Out-Null
if ((Invoke-HayattySetup '/S') -eq 0 -or -not (Test-Path -LiteralPath "$root\hayatty.exe") -or
    (Get-ItemPropertyValue -LiteralPath $registration -Name InstallLocation) -ne $root -or
    (Get-Item -LiteralPath $registration).GetValueNames() -contains 'DisplayName') {
    throw 'Unexpected state after an interrupted installation'
}
Remove-Item -LiteralPath "$root\ConPTY"
Test-HayattySetup '/S' $true $true

# An MCP relay holds the executable open without a window. Keep stdin open until both checks finish.
$info = [Diagnostics.ProcessStartInfo]::new("$root\hayatty.exe", '--mcp')
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.RedirectStandardInput = $true
$relay = [Diagnostics.Process]::Start($info)
try {
    $before = Get-HayattyInstallState
    if ((Invoke-HayattySetup '/S /DESKTOP=0 /EXPLORER=0') -eq 0 -or (Get-HayattyInstallState) -cne $before) {
        throw 'Update did not leave the running installation intact'
    }
    Test-HayattyMenu $true
    if ((Invoke-HayattyRemoval) -eq 0 -or (Get-HayattyInstallState) -cne $before) {
        throw 'Removal did not leave the running installation intact'
    }
    Test-HayattyMenu $true
    if ($relay.HasExited) { throw 'MCP relay exited unexpectedly' }
} finally {
    $relay.StandardInput.Close()
    if (-not $relay.WaitForExit(15000) -or $relay.ExitCode) { throw 'MCP relay did not exit cleanly' }
    $relay.Dispose()
}

Test-HayattySetup '/S /DESKTOP=0' $false $true
Test-HayattySetup '/S /EXPLORER=0' $false $false
Test-HayattySetup '/S /DESKTOP=1' $true $false
Test-HayattySetup '/S /EXPLORER=1' $true $true
& "$root\hayatty.exe" --folder-menu off | Out-Host
if ($LASTEXITCODE) { throw 'Cannot disable the Explorer menu' }
Test-HayattySetup '/S' $true $false
Test-HayattySetup '/S /EXPLORER=1' $true $true
& "$root\hayatty.exe" --check | Out-Host
if ($LASTEXITCODE) { throw 'Installed checks failed' }
$license = & "$root\hayatty.exe" --license | Out-String
if ($LASTEXITCODE -or $license.IndexOf($notices, [StringComparison]::OrdinalIgnoreCase) -lt 0) { throw 'Missing notices path in --license' }
if ((Invoke-HayattyRemoval) -or (Test-Path -LiteralPath $notices) -or (Test-Path -LiteralPath "$root\hayatty.exe") -or
    (Test-Path -LiteralPath $registration) -or (Test-Path -LiteralPath $start) -or (Test-Path -LiteralPath $desktop)) {
    throw 'Removal failed'
}
Test-HayattyMenu $false
