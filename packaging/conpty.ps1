# A parent pwsh session can pass its own module search path through mise.
Import-Module "$PSHOME\Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1" -Force
Import-Module "$PSHOME\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1" -Force

# The archive and the two x64 binaries share the same pins as hayatty-pty.
function Read-HayattyConPtyPackage {
    $xml = New-Object System.Xml.XmlDocument
    $xml.XmlResolver = $null
    $xml.Load("$PSScriptRoot\Directory.Packages.props")
    $pins = $xml.SelectNodes('/Project/ItemGroup/PackageVersion[@Include="Microsoft.Windows.Console.ConPTY"]')
    if ($pins.Count -ne 1) { throw 'Expected one Microsoft.Windows.Console.ConPTY declaration.' }
    $pin = $pins[0]
    $version = $pin.GetAttribute('Version')
    if ($version -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+(\.[0-9]+)?$') { throw 'Expected a stable ConPTY version.' }
    $hashes = @{}
    foreach ($line in ($pin.DepupSha256 -split '\r?\n')) {
        if (-not $line.Trim()) { continue }
        if ($line.Trim() -cnotmatch '^([0-9a-fA-F]{64})\s+(\S+)$' -or $hashes.ContainsKey($Matches[2])) {
            throw 'Invalid or duplicate ConPTY checksum.'
        }
        $hashes[$Matches[2]] = $Matches[1]
    }
    $paths = @('runtimes/win-x64/native/conpty.dll', 'build/native/runtimes/x64/OpenConsole.exe')
    if ($hashes.Count -ne 3 -or -not $hashes['.']) { throw 'Expected ConPTY package and binary checksums.' }
    $files = @{}
    foreach ($path in $paths) {
        if (-not $hashes[$path]) { throw "Missing ConPTY checksum for $path" }
        $files[[IO.Path]::GetFileName($path)] = $hashes[$path]
    }
    return @{
        Id = $pin.GetAttribute('Include').ToLowerInvariant()
        Version = $version
        Archive = $hashes['.']
        Paths = $paths
        Files = $files
        License = [IO.File]::ReadAllText("$PSScriptRoot\conpty-LICENSE.txt").Replace('{version}', $version)
    }
}
$conptyPackage = Read-HayattyConPtyPackage
$conptyFiles = $conptyPackage.Files
$conptyNames = @($conptyFiles.Keys) + 'LICENSE.txt'

function Assert-HayattyConPty([string] $Folder, $Package = $conptyPackage) {
    $dir = Get-Item -LiteralPath $Folder -Force
    if (-not $dir.PSIsContainer -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a regular directory: $Folder"
    }
    foreach ($name in $conptyNames) {
        $file = Get-Item -LiteralPath (Join-Path $Folder $name) -Force
        if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            $file.LinkType -eq 'HardLink') {
            throw "Expected a regular file: $file"
        }
        if ($name -eq 'LICENSE.txt') {
            if ([IO.File]::ReadAllText($file.FullName).Replace("`r`n", "`n") -cne
                $Package.License.Replace("`r`n", "`n")) {
                throw "The ConPTY license has changed: $file"
            }
        } elseif ((Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ne $Package.Files[$name]) {
            throw "Unexpected ConPTY file: $file"
        }
    }
}

function Remove-HayattyConPty([string] $Folder) {
    foreach ($name in $conptyNames) {
        [IO.File]::Delete((Join-Path $Folder $name))
    }
    if (-not (Get-ChildItem -LiteralPath $Folder -Force)) { [IO.Directory]::Delete($Folder) }
}

function New-HayattyConPty([string] $Folder) {
    $id = $conptyPackage.Id
    $conptyVersion = $conptyPackage.Version
    $name = "$id.$conptyVersion.nupkg"
    $cache = [IO.Directory]::CreateDirectory("$PSScriptRoot\..\spike\target\conpty-pkg").FullName
    $package = Join-Path $cache $name
    $expected = $conptyPackage.Archive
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
            foreach ($path in $conptyPackage.Paths) {
                $entry = $zip.GetEntry($path)
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $stage $entry.Name))
            }
        } finally {
            $zip.Dispose()
        }
        [IO.File]::WriteAllText("$stage\LICENSE.txt", $conptyPackage.License)
        Assert-HayattyConPty $stage
        # depup computes hashes from the chosen package. Verify its publisher independently.
        foreach ($file in $conptyFiles.Keys) {
            $signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $stage $file)
            if ($signature.Status -ne 'Valid' -or
                $signature.SignerCertificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false) -ne 'Microsoft Corporation') {
                throw "Expected a valid Microsoft signature on $file"
            }
        }
        [IO.Directory]::Move($stage, $Folder)
    } finally {
        if ([IO.Directory]::Exists($stage)) { Remove-HayattyConPty $stage }
    }
}
