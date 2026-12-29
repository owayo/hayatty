param([Parameter(Mandatory)][string] $Binary)
$ErrorActionPreference = 'Stop'

$version = $env:HAYATTY_VERSION
if (-not $version) {
    $output = (& $Binary --version | Out-String).TrimEnd([char[]]"`r`n")
    if ($LASTEXITCODE -ne 0 -or $output -cnotmatch '\Ahayatty (.+)\z') {
        throw 'Cannot read the Hayatty version.'
    }
    $version = $Matches[1]
}
if ($version -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+\z') { throw 'Expected a numeric version.' }
$version
