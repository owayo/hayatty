param([Parameter(Mandatory)][string] $Binary, [switch] $SetupOnly)
$ErrorActionPreference = 'Stop'
$version = $env:HAYATTY_VERSION
if (-not $version) { $version = '0.0.0' }
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected a numeric version.' }
$bin = (Get-Item -LiteralPath $Binary).FullName
& $bin --check | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Desktop checks failed.' }
$dist = [IO.Directory]::CreateDirectory((Join-Path $PSScriptRoot '../dist')).FullName
$explorer = Join-Path $PSScriptRoot '..\spike\target\explorer'
& "$PSScriptRoot\explorer\build.ps1" -OutputDir $explorer
& makensis.exe /INPUTCHARSET UTF8 "/DVERSION=$version" "/DBINARY=$bin" "/DEXPLORER_DIR=$explorer" "$PSScriptRoot\windows.nsi"
if ($LASTEXITCODE -ne 0) { throw 'NSIS failed.' }
if ($SetupOnly) { return }
$stage = Join-Path $dist ('portable-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($stage)
try {
    Copy-Item -LiteralPath $bin -Destination "$stage\hayatty.exe"
    Copy-Item -LiteralPath "$PSScriptRoot\..\LICENSE" -Destination $stage
    Compress-Archive -Path "$stage\*" -DestinationPath "$dist\hayatty-windows-x64.zip" -Force
} finally {
    [IO.File]::Delete("$stage\hayatty.exe")
    [IO.File]::Delete("$stage\LICENSE")
    [IO.Directory]::Delete($stage)
}
