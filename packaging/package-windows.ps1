param([Parameter(Mandatory)][string] $Binary, [switch] $SetupOnly)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\conpty.ps1"
. "$PSScriptRoot\imports.ps1"
$bin = (Get-Item -LiteralPath $Binary).FullName
Assert-HayattyImport $bin
$version = & "$PSScriptRoot\windows-version.ps1" -Binary $bin
& $bin --check | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Desktop checks failed.' }
$dist = [IO.Directory]::CreateDirectory((Join-Path $PSScriptRoot '../dist')).FullName
$explorer = Join-Path $PSScriptRoot '..\spike\target\explorer'
& "$PSScriptRoot\explorer\build.ps1" -OutputDir $explorer
$stage = Join-Path $dist ('portable-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($stage)
try {
    New-HayattyConPty "$stage\ConPTY"
    Assert-HayattyImport "$explorer\Hayatty.Explorer.dll", "$stage\ConPTY\conpty.dll", "$stage\ConPTY\OpenConsole.exe"
    & makensis.exe /INPUTCHARSET UTF8 "/DVERSION=$version" "/DBINARY=$bin" "/DEXPLORER_DIR=$explorer" "/DCONPTY_DIR=$stage\ConPTY" "$PSScriptRoot\windows.nsi"
    if ($LASTEXITCODE -ne 0) { throw 'NSIS failed.' }
    Assert-HayattyImport "$dist\hayatty-windows-x64-setup.exe"
    if ($SetupOnly) { return }
    Copy-Item -LiteralPath $bin -Destination "$stage\hayatty.exe"
    Copy-Item -LiteralPath "$PSScriptRoot\..\LICENSE" -Destination $stage
    Copy-Item -LiteralPath "$PSScriptRoot\..\THIRD-PARTY-NOTICES.txt" -Destination $stage
    $zip = "$dist\hayatty-windows-x64.zip"
    Compress-Archive -Path "$stage\*" -DestinationPath $zip -Force
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $entry = $archive.GetEntry('THIRD-PARTY-NOTICES.txt')
        if (!$entry) { throw 'Missing third-party notices in the ZIP.' }
        $stream = $entry.Open()
        try {
            if ((Get-FileHash -InputStream $stream).Hash -ne
                (Get-FileHash -LiteralPath "$PSScriptRoot\..\THIRD-PARTY-NOTICES.txt").Hash) {
                throw 'Unexpected third-party notices in the ZIP.'
            }
        } finally { $stream.Dispose() }
    } finally { $archive.Dispose() }
} finally {
    if ([IO.Directory]::Exists("$stage\ConPTY")) { Remove-HayattyConPty "$stage\ConPTY" }
    [IO.File]::Delete("$stage\hayatty.exe")
    [IO.File]::Delete("$stage\LICENSE")
    [IO.File]::Delete("$stage\THIRD-PARTY-NOTICES.txt")
    [IO.Directory]::Delete($stage)
}
