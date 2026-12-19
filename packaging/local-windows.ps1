param(
    [Parameter(Mandatory)][ValidateSet('install', 'verify', 'uninstall')][string] $Action,
    [string] $Source
)

$ErrorActionPreference = 'Stop'
# A parent pwsh session can pass its own module search path through mise.
Import-Module "$PSHOME\Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1" -Force
if ([string]::IsNullOrWhiteSpace($env:INSTALL_DIR)) { throw 'Set INSTALL_DIR to a directory.' }
$root = [IO.Path]::GetFullPath($env:INSTALL_DIR).TrimEnd('\', '/')
$binary = Join-Path $root 'hayatty.exe'
$receipt = Join-Path $root '.hayatty.exe.sha256'

function Invoke-CoreCheck([string] $Path) {
    & $Path --check | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Core checks failed: $Path" }
}

# Use the release installer's ownership checks, shortcut and uninstall entry for the GUI.
# Custom INSTALL_DIR values are isolated copies for development and CI.
if ($root -eq (Join-Path $env:LOCALAPPDATA 'Programs\Hayatty')) {
    $uninstaller = Join-Path $root 'uninstall.exe'
    $registration = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Hayatty'
    $shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Hayatty.lnk'
    $location = Get-ItemPropertyValue -LiteralPath $registration -Name InstallLocation -ErrorAction SilentlyContinue
    if ($location -ne $root) {
        if ($location -or (Test-Path -LiteralPath $binary) -or (Test-Path -LiteralPath $uninstaller) -or (Test-Path -LiteralPath $shortcut)) {
            throw "Unrecognized installation or shortcut. Refusing to change $root"
        }
        if ($Action -eq 'uninstall') { exit 0 }
    }
    if ($Action -ne 'verify' -and (Get-Process -Name hayatty -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $binary })) {
        throw "Close the running copy of $binary before updating or removing it."
    }
    if ($Action -eq 'uninstall') {
        $result = Start-Process -FilePath $uninstaller -ArgumentList '/S' -WindowStyle Hidden -PassThru -Wait
        if ($result.ExitCode -or (Test-Path -LiteralPath $binary) -or (Test-Path -LiteralPath $registration) -or (Test-Path -LiteralPath $shortcut)) {
            throw "Unable to uninstall $binary"
        }
        Write-Output "Removed $binary"
        exit 0
    }
    if ($Action -eq 'install') {
        $arguments = '/S'
        if (-not $env:CI) { $arguments += ' /LOCALMENU=1' }
        if (-not [string]::IsNullOrWhiteSpace($env:DESKTOP_SHORTCUT)) {
            if ($env:DESKTOP_SHORTCUT -notin @('0', '1')) { throw 'Set DESKTOP_SHORTCUT to 0 or 1.' }
            $arguments += " /DESKTOP=$env:DESKTOP_SHORTCUT"
        }
        if (-not [string]::IsNullOrWhiteSpace($env:EXPLORER_MENU)) {
            if ($env:EXPLORER_MENU -notin @('0', '1')) { throw 'Set EXPLORER_MENU to 0 or 1.' }
            $arguments += " /EXPLORER=$env:EXPLORER_MENU"
        }
        & "$PSScriptRoot\package-windows.ps1" -Binary $Source -SetupOnly
        $setup = Join-Path $PSScriptRoot '..\dist\hayatty-windows-x64-setup.exe'
        $result = Start-Process -FilePath $setup -ArgumentList $arguments -WindowStyle Hidden -PassThru -Wait
        if ($result.ExitCode -or (Get-FileHash -LiteralPath $binary).Hash -ne (Get-FileHash -LiteralPath $Source).Hash) {
            throw "Unable to install $binary"
        }
        Write-Output "Installed $binary"
    }
    if ((Get-ItemPropertyValue -LiteralPath $registration -Name InstallLocation) -ne $root -or
        -not (Test-Path -LiteralPath $uninstaller -PathType Leaf) -or -not (Test-Path -LiteralPath $shortcut -PathType Leaf)) {
        throw "Incomplete GUI installation in $root"
    }
    Invoke-CoreCheck $binary
    exit 0
}

# Never replace or delete an unrelated app, even if its name matches.
$managed = (Test-Path -LiteralPath $binary) -or (Test-Path -LiteralPath $receipt)
if ($managed) {
    foreach ($path in @($binary, $receipt)) {
        $item = Get-Item -LiteralPath $path -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Expected a regular file: $path"
        }
    }
    if ((Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash -ne [IO.File]::ReadAllText($receipt).Trim()) {
        throw "The installed file has changed. Refusing to modify or run $binary"
    }
}

switch ($Action) {
    'uninstall' {
        if ($managed) {
            & $binary --folder-menu off | Out-Null
            if ($LASTEXITCODE -notin @(0, 2)) { throw 'Cannot remove Explorer folder menu.' }
            & $binary --remove-batch-handler | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'Cannot restore Explorer associations.' }
            Remove-Item -LiteralPath $binary
            Remove-Item -LiteralPath $receipt
            Write-Output "Removed $binary"
        }
        exit 0
    }
    'verify' {
        if (-not $managed) { throw "No local installation in $root" }
        Invoke-CoreCheck $binary
        exit 0
    }
}

$sourcePath = (Get-Item -LiteralPath $Source).FullName
if ($sourcePath -eq $binary) { throw 'Select an INSTALL_DIR outside the build directory.' }
[void][IO.Directory]::CreateDirectory($root)
$stage = Join-Path $root ('.hayatty-' + [guid]::NewGuid().ToString('N'))
$candidate = "$stage.exe"
$digest = "$stage.sha256"
$backup = "$stage.old"
try {
    [IO.File]::Copy($sourcePath, $candidate)
    [IO.File]::WriteAllText($digest, (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash)
    if ($managed) {
        [IO.File]::Replace($candidate, $binary, $backup)
    } else {
        [IO.File]::Move($candidate, $binary)
    }
    try {
        Invoke-CoreCheck $binary
        if ($managed) {
            [IO.File]::Replace($digest, $receipt, "$stage.previous")
        } else {
            [IO.File]::Move($digest, $receipt)
        }
    } catch {
        if ($managed) {
            [IO.File]::Replace($backup, $binary, $candidate)
        } else {
            Remove-Item -LiteralPath $binary
        }
        throw
    }
    Write-Output "Installed $binary"
    if ($managed) { Remove-Item -LiteralPath $backup, "$stage.previous" }
} finally {
    foreach ($path in @($candidate, $digest)) {
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
    }
}
