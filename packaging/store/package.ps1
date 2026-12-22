param([Parameter(Mandatory)][string] $Binary, [switch] $TestOnly)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\conpty.ps1"

$binaryPath = (Get-Item -LiteralPath $Binary).FullName
$appVersion = (& $binaryPath --version | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $appVersion -cnotmatch '^hayatty ([1-9][0-9]*\.[0-9]+\.[0-9]+)$') {
    throw 'Expected a three-component Hayatty release version.'
}
$version = $Matches[1]
$xml = New-Object System.Xml.XmlDocument
$xml.XmlResolver = $null
$xml.Load("$PSScriptRoot\AppxManifest.xml")
$identity = $xml.Package.Identity
$identity.Version = "$version.0"
if (!$TestOnly) {
    if ($env:STORE_IDENTITY_NAME -cnotmatch '^[A-Za-z0-9.-]{3,50}$' -or
        $env:STORE_IDENTITY_NAME -eq $identity.Name -or
        $env:STORE_PUBLISHER -cnotmatch '^CN=.+' -or
        $env:STORE_PUBLISHER -eq $identity.Publisher -or
        [string]::IsNullOrWhiteSpace($env:STORE_PUBLISHER_DISPLAY_NAME)) {
        throw 'Set STORE_IDENTITY_NAME, STORE_PUBLISHER and STORE_PUBLISHER_DISPLAY_NAME from Partner Center product identity.'
    }
    $identity.Name = $env:STORE_IDENTITY_NAME
    $identity.Publisher = $env:STORE_PUBLISHER
    $xml.Package.Properties.PublisherDisplayName = $env:STORE_PUBLISHER_DISPLAY_NAME
}

$sdk = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots').KitsRoot10
$makeappx = Get-ChildItem -Path "$sdk\bin\10.*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
if (!$makeappx) { throw 'Install the Windows SDK with MakeAppx.exe.' }
$root = [IO.Path]::GetFullPath("$PSScriptRoot\..\..")
$work = Join-Path ([IO.Path]::GetTempPath()) ('hayatty-store-' + [guid]::NewGuid().ToString('N'))
$stage = Join-Path $work 'app'
[void][IO.Directory]::CreateDirectory("$stage\Assets")
try {
    $xml.Save("$stage\AppxManifest.xml")
    Copy-Item -LiteralPath $binaryPath -Destination "$stage\hayatty.exe"
    & "$PSScriptRoot\..\explorer\build.ps1" -OutputDir "$work\explorer" -Store
    Copy-Item -LiteralPath "$work\explorer\Hayatty.Store.Explorer.dll" -Destination $stage
    Copy-Item -LiteralPath "$root\LICENSE" -Destination "$stage\LICENSE.txt"
    New-HayattyConPty "$stage\ConPTY"
    Add-Type -AssemblyName System.Drawing
    $icon = [Drawing.Image]::FromFile("$root\assets\icons\app_512.png")
    try {
        foreach ($size in 44, 50, 150) {
            $name = if ($size -eq 50) { 'StoreLogo' } else { "Square${size}x${size}Logo" }
            $bitmap = New-Object Drawing.Bitmap $size, $size
            $graphics = [Drawing.Graphics]::FromImage($bitmap)
            try {
                $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                $graphics.DrawImage($icon, 0, 0, $size, $size)
                $bitmap.Save("$stage\Assets\$name.png", [Drawing.Imaging.ImageFormat]::Png)
            } finally {
                $graphics.Dispose()
                $bitmap.Dispose()
            }
        }
    } finally {
        $icon.Dispose()
    }

    # Keep MakeAppx semantic validation enabled. Check the actual package before exporting it.
    $msix = "$work\Hayatty.msix"
    & $makeappx.FullName pack /d $stage /p $msix /o
    if ($LASTEXITCODE) { throw 'MakeAppx pack failed.' }
    & $makeappx.FullName unpack /p $msix /d "$work\unpacked" /o
    if ($LASTEXITCODE) { throw 'MakeAppx unpack failed.' }
    $manifest = New-Object System.Xml.XmlDocument
    $manifest.XmlResolver = $null
    $manifest.Load("$work\unpacked\AppxManifest.xml")
    $languages = @($manifest.Package.Resources.Resource | ForEach-Object { $_.Language })
    if ($languages.Count -ne 2 -or $languages -notcontains 'en-us' -or $languages -notcontains 'ja-jp') {
        throw "Unexpected display languages in MSIX: $($languages -join ', ')"
    }
    Assert-HayattyConPty "$work\unpacked\ConPTY"
    & "$work\explorer\check.exe" "$work\unpacked\Hayatty.Store.Explorer.dll"
    if ($LASTEXITCODE) { throw 'Packaged Store Explorer command failed its activation test.' }
    & "$work\unpacked\hayatty.exe" --check | Out-Host
    if ($LASTEXITCODE) { throw 'Packaged terminal checks failed.' }
    if (!$TestOnly) {
        $dist = [IO.Directory]::CreateDirectory("$root\dist\store").FullName
        $output = "$dist\hayatty-$version-windows-x64.msix"
        Copy-Item -LiteralPath $msix -Destination $output -Force
        Get-FileHash -LiteralPath $output -Algorithm SHA256 | Format-List Path, Hash
    }
} finally {
    if ((Split-Path -Parent $work) -eq [IO.Path]::GetTempPath().TrimEnd('\') -and
        (Split-Path -Leaf $work) -cmatch '^hayatty-store-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $work -Recurse -Force
    }
}
