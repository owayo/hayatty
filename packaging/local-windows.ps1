param(
    [Parameter(Mandatory)][ValidateSet('install', 'verify', 'uninstall')][string] $Action,
    [string] $Source
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($env:INSTALL_DIR)) { throw 'Set INSTALL_DIR to a directory.' }
$root = [IO.Path]::GetFullPath($env:INSTALL_DIR).TrimEnd('\', '/')
$binary = Join-Path $root 'hayatty.exe'
$receipt = Join-Path $root '.hayatty.exe.sha256'
. "$PSScriptRoot\conpty.ps1"
. "$PSScriptRoot\imports.ps1"
$bundle = Join-Path $root 'ConPTY'

function Invoke-CoreCheck([string] $Path) {
    Assert-HayattyImport $Path
    & $Path --check | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Core checks failed: $Path" }
}

function Remove-HayattyBackup([string] $Path) {
    # Windows can briefly keep the old executable mapped after the process exits.
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        try {
            [IO.File]::Delete($Path)
            return
        } catch [UnauthorizedAccessException], [IO.IOException] {
            if ($timer.ElapsedMilliseconds -ge 5000) { throw }
            Start-Sleep -Milliseconds 100
        }
    }
}

function Get-HayattyProcessId([string] $Path) {
    # Get-Process.Path can be empty. Query the Unicode image path directly,
    # and compare it with the installation path even for headless bridges.
    $images = Get-CimInstance -ClassName Win32_Process -Filter "Name='hayatty.exe'" -Property ProcessId,ExecutablePath
    foreach ($image in $images) {
        if (-not $image.ExecutablePath) { continue }
        $file = $image.ExecutablePath
        if ($file.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            $file = '\\' + $file.Substring(8)
        } elseif ($file -match '^\\\\\?\\[a-z]:\\') {
            $file = $file.Substring(4)
        }
        if ([IO.Path]::GetFullPath($file).Equals($Path, [StringComparison]::OrdinalIgnoreCase)) {
            $image.ProcessId
        }
    }
}

function Stop-HayattyForUpdate([string] $Path) {
    # Only the verified installation is ours to stop. A second copy may be a
    # different build, and --mcp processes have no window to close.
    $running = @(Get-HayattyProcessId $Path)
    if (-not $running.Count) { return }

    # Killing our own terminal also tears down the shell running this update.
    $ancestor = $PID
    $seen = @{}
    while ($ancestor -and -not $seen.ContainsKey($ancestor)) {
        if ($ancestor -in $running) {
            throw 'Run install.bat from another terminal. This Hayatty window is hosting the installer.'
        }
        $seen[$ancestor] = $true
        $parent = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$ancestor" -Property ParentProcessId
        $ancestor = $parent.ParentProcessId
    }

    foreach ($processId in $running) {
        $process = Get-Process -Id $processId -ErrorAction SilentlyContinue
        if (-not $process) { continue }
        try {
            if ($process.HasExited) { continue }
            # Pin the process object and confirm its image before termination.
            [void]$process.Handle
            if ($processId -notin @(Get-HayattyProcessId $Path)) { continue }
            Write-Output "Stopping $Path (PID $($process.Id)) for update"
            $process.Kill()
            if (-not $process.WaitForExit(5000)) {
                throw "Timed out waiting for $Path (PID $($process.Id)) to exit."
            }
        } catch {
            # The last window may already have stopped its MCP bridges.
            if (-not $process.HasExited) { throw }
        } finally {
            $process.Dispose()
        }
    }
    if (Get-HayattyProcessId $Path) {
        throw "Another copy of $Path started. Close the app or its MCP client and retry."
    }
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
    if ($Action -eq 'uninstall' -and (Get-HayattyProcessId $binary)) {
        throw "Close the running copy of $binary before removing it."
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
        Stop-HayattyForUpdate $binary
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
    Assert-HayattyConPty $bundle
    Invoke-CoreCheck $binary
    exit 0
}

function Get-HayattyInstallHash([string] $Exe = $binary, [string] $ReceiptPath = $receipt) {
    foreach ($path in @($Exe, $ReceiptPath)) {
        $item = Get-Item -LiteralPath $path -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Expected a regular file: $path"
        }
    }
    $expected = [IO.File]::ReadAllText($ReceiptPath).Trim()
    if (-not $expected -or (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash -ne $expected) {
        throw "The installed file has changed. Refusing to modify or run $Exe"
    }
    return $expected
}

function Remove-HayattyInstall {
    # A sharing violation on any one file must leave the whole set verifiable.
    # Stage only the known names, on the same volume, leaving other files in place.
    $files = @($binary, $receipt)
    if ($hasBundle) {
        foreach ($name in $conptyNames) { $files += Join-Path $bundle $name }
    }
    $stage = Join-Path $root ('.hayatty-' + [guid]::NewGuid().ToString('N'))
    $moved = [ordered]@{}
    [void][IO.Directory]::CreateDirectory($stage)
    try {
        foreach ($file in $files) {
            $item = Get-Item -LiteralPath $file -Force
            if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
                ($item.Directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw "Expected a regular file and directory: $file"
            }
            # Windows can rename a read-only file but cannot delete it.
            if ($item.Attributes -band [IO.FileAttributes]::ReadOnly) {
                throw "Cannot remove a read-only file: $file"
            }
            $target = Join-Path $stage ([IO.Path]::GetFileName($file))
            [IO.File]::Move($file, $target)
            $moved[$file] = $target
        }

        # A file may have changed while the Explorer commands were running.
        if ((Get-HayattyInstallHash $moved[$binary] $moved[$receipt]) -ne $installedHash) {
            throw "Another update changed $binary"
        }
        if ($hasBundle) {
            Assert-HayattyConPty $stage
            if (-not (Get-ChildItem -LiteralPath $bundle -Force)) { [IO.Directory]::Delete($bundle) }
        }
    } catch {
        foreach ($file in $moved.Keys) {
            # Never overwrite a file created during the uninstall.
            try { [IO.File]::Move($moved[$file], $file) }
            catch { Write-Warning "Cannot restore $file from $($moved[$file]): $_" }
        }
        if (-not (Get-ChildItem -LiteralPath $stage -Force)) { [IO.Directory]::Delete($stage) }
        throw
    }

    foreach ($file in $moved.Values) { Remove-HayattyBackup $file }
    [IO.Directory]::Delete($stage)
}

# Never replace or delete an unrelated app, even if its name matches.
$managed = (Test-Path -LiteralPath $binary) -or (Test-Path -LiteralPath $receipt)
if ($managed) {
    $installedHash = Get-HayattyInstallHash
}

$hasBundle = Test-Path -LiteralPath $bundle
if ($hasBundle) {
    if (-not $managed) { throw "Unrecognized directory: $bundle" }
    Assert-HayattyConPty $bundle
}
switch ($Action) {
    'uninstall' {
        if ($managed) {
            if ([IO.File]::GetAttributes($root) -band [IO.FileAttributes]::ReparsePoint) {
                throw "Expected a regular directory: $root"
            }
            if (Get-HayattyProcessId $binary) {
                throw "Close the running copy of $binary before removing it."
            }
            & $binary --folder-menu off | Out-Null
            if ($LASTEXITCODE -notin @(0, 2)) { throw 'Cannot remove Explorer folder menu.' }
            & $binary --remove-batch-handler | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'Cannot restore Explorer associations.' }
            Remove-HayattyInstall
            Write-Output "Removed $binary"
        }
        exit 0
    }
    'verify' {
        if (-not $managed) { throw "No local installation in $root" }
        if (-not $hasBundle) { throw "Missing $bundle" }
        Invoke-CoreCheck $binary
        exit 0
    }
}

$sourcePath = (Get-Item -LiteralPath $Source).FullName
if ($sourcePath -eq $binary) { throw 'Select an INSTALL_DIR outside the build directory.' }
# Refuse a bad build before changing anything in the destination.
Assert-HayattyImport $sourcePath
[void][IO.Directory]::CreateDirectory($root)
$stage = Join-Path $root ('.hayatty-' + [guid]::NewGuid().ToString('N'))
$candidate = "$stage.exe"
$digest = "$stage.sha256"
$backup = "$stage.old"
$createdBundle = $false
try {
    [IO.File]::Copy($sourcePath, $candidate)
    [IO.File]::WriteAllText($digest, (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash)
    if (-not $hasBundle) {
        New-HayattyConPty $bundle
        $createdBundle = $true
    }
    if ($managed) {
        Invoke-CoreCheck $candidate
        Stop-HayattyForUpdate $binary
        # WaitForExit can return before Windows releases the image mapping.
        # Retry ERROR_SHARING_VIOLATION only, with the original ownership proof.
        $timer = [Diagnostics.Stopwatch]::StartNew()
        $waiting = $false
        while ($true) {
            if ((Get-HayattyInstallHash) -ne $installedHash) {
                throw "Another update changed $binary"
            }
            try {
                [IO.File]::Replace($candidate, $binary, $backup)
                break
            } catch [IO.IOException] {
                if ($_.Exception.GetBaseException().HResult -ne 0x80070020 -or
                    $timer.ElapsedMilliseconds -ge 5000) { throw }
                if (-not $waiting) {
                    Write-Output "Waiting for file release: $binary"
                    $waiting = $true
                }
                Start-Sleep -Milliseconds 100
            }
        }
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
    $createdBundle = $false
    if ($managed) {
        Remove-HayattyBackup $backup
        Remove-HayattyBackup "$stage.previous"
    }
    Write-Output "Installed $binary"
} finally {
    if ($createdBundle) { Remove-HayattyConPty $bundle }
    foreach ($path in @($candidate, $digest)) {
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
    }
}
