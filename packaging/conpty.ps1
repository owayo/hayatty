# A parent pwsh session can pass its own module search path through mise.
Import-Module "$PSHOME\Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1" -Force

# Pinned x64 pair used by hayatty-pty. Keep the archive outside the distribution.
$conptyVersion = '1.25.261109001'
$conptyFiles = @{
    'conpty.dll' = 'e971856f89748dc3b458125e9afdd79b5e9574a7c937676116d3cbbd3b71f492'
    'OpenConsole.exe' = 'b17e48b07ef153b420f0a6e178bacd31fb4c3390e21ae746586213fc0719a775'
}

function Assert-HayattyConPty([string] $Folder) {
    $dir = Get-Item -LiteralPath $Folder -Force
    if (-not $dir.PSIsContainer -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a regular directory: $Folder"
    }
    foreach ($name in @($conptyFiles.Keys) + 'LICENSE.txt') {
        $file = Get-Item -LiteralPath (Join-Path $Folder $name) -Force
        if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Expected a regular file: $file"
        }
        if ($name -eq 'LICENSE.txt') {
            if ([IO.File]::ReadAllText($file.FullName).Replace("`r`n", "`n") -ne
                [IO.File]::ReadAllText("$PSScriptRoot\conpty-LICENSE.txt").Replace("`r`n", "`n")) {
                throw "The ConPTY license has changed: $file"
            }
        } elseif ((Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ne $conptyFiles[$name]) {
            throw "Unexpected ConPTY file: $file"
        }
    }
}

function Remove-HayattyConPty([string] $Folder) {
    foreach ($name in @($conptyFiles.Keys) + 'LICENSE.txt') {
        [IO.File]::Delete((Join-Path $Folder $name))
    }
    if (-not (Get-ChildItem -LiteralPath $Folder -Force)) { [IO.Directory]::Delete($Folder) }
}

function New-HayattyConPty([string] $Folder) {
    $id = 'microsoft.windows.console.conpty'
    $name = "$id.$conptyVersion.nupkg"
    $cache = [IO.Directory]::CreateDirectory("$PSScriptRoot\..\spike\target\conpty-pkg").FullName
    $package = Join-Path $cache $name
    $expected = '3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09'
    if (-not [IO.File]::Exists($package)) {
        $download = "$package.$([guid]::NewGuid()).tmp"
        try {
            $uri = "https://api.nuget.org/v3-flatcontainer/$id/$conptyVersion/$name"
            Invoke-WebRequest -UseBasicParsing -Uri $uri -OutFile $download -TimeoutSec 90
            if ((Get-FileHash -LiteralPath $download).Hash -ne $expected) { throw 'Unexpected ConPTY package' }
            if (-not [IO.File]::Exists($package)) { [IO.File]::Move($download, $package) }
        } finally {
            [IO.File]::Delete($download)
        }
    }
    if ((Get-FileHash -LiteralPath $package).Hash -ne $expected) { throw "Unexpected package: $package" }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $stage = "$Folder.$([guid]::NewGuid()).tmp"
    [void][IO.Directory]::CreateDirectory($stage)
    try {
        $zip = [IO.Compression.ZipFile]::OpenRead($package)
        try {
            foreach ($path in 'runtimes/win-x64/native/conpty.dll', 'build/native/runtimes/x64/OpenConsole.exe') {
                $entry = $zip.GetEntry($path)
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $stage $entry.Name))
            }
        } finally {
            $zip.Dispose()
        }
        [IO.File]::Copy("$PSScriptRoot\conpty-LICENSE.txt", "$stage\LICENSE.txt")
        Assert-HayattyConPty $stage
        [IO.Directory]::Move($stage, $Folder)
    } finally {
        if ([IO.Directory]::Exists($stage)) { Remove-HayattyConPty $stage }
    }
}
