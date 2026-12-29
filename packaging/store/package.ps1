param([Parameter(Mandatory)][string] $Binary, [switch] $TestOnly)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\conpty.ps1"
. "$PSScriptRoot\..\imports.ps1"

function Save-StoreLogo([Drawing.Image] $Source, [string] $Path, [int] $Size) {
    $bitmap = New-Object Drawing.Bitmap $Size, $Size
    try {
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        try {
            $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            # Center samples to keep the bottom-right corner transparent at 16 and 20 px.
            $graphics.PixelOffsetMode = [Drawing.Drawing2D.PixelOffsetMode]::Half
            $graphics.DrawImage($Source, 0, 0, $Size, $Size)
        } finally {
            $graphics.Dispose()
        }
        $bitmap.Save($Path, [Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $bitmap.Dispose()
    }
}

function Assert-StoreLogo([string] $Path, [int] $Size) {
    $bitmap = [Drawing.Image]::FromFile($Path)
    try {
        if ($bitmap.Width -ne $Size -or $bitmap.Height -ne $Size) {
            throw "Expected a ${Size}x${Size} logo: $Path"
        }
        $last = $Size - 1
        foreach ($x in 0, $last) {
            foreach ($y in 0, $last) {
                if ($bitmap.GetPixel($x, $y).A -ne 0) {
                    throw "Expected a transparent corner at ($x, $y): $Path"
                }
            }
        }
    } finally {
        $bitmap.Dispose()
    }
}

$binaryPath = (Get-Item -LiteralPath $Binary).FullName
Assert-HayattyImport $binaryPath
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
    Where-Object { Test-Path -LiteralPath (Join-Path $_.DirectoryName 'makepri.exe') -PathType Leaf } |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
if (!$makeappx) { throw 'Install the Windows SDK with MakeAppx.exe and MakePri.exe.' }
$makepri = Join-Path $makeappx.DirectoryName 'makepri.exe'
$root = [IO.Path]::GetFullPath("$PSScriptRoot\..\..")
$work = Join-Path ([IO.Path]::GetTempPath()) ('hayatty-store-' + [guid]::NewGuid().ToString('N'))
$stage = Join-Path $work 'app'
[void][IO.Directory]::CreateDirectory("$stage\Assets")
try {
    $xml.Save("$stage\AppxManifest.xml")
    Add-Type -AssemblyName System.Drawing
    $baseLogos = @{ 'Square44x44Logo.png' = 44; 'StoreLogo.png' = 50; 'Square150x150Logo.png' = 150 }
    # Include the 24px taskbar icon at 100%, 125%, 150% and 200% scaling.
    $targetSizes = 16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256
    $unplatedForms = 'unplated', 'lightunplated'
    $icon = [Drawing.Image]::FromFile("$root\assets\icons\app_512.png")
    try {
        foreach ($name in $baseLogos.Keys) {
            Save-StoreLogo $icon "$stage\Assets\$name" $baseLogos[$name]
        }
        foreach ($size in $targetSizes) {
            $target = "$stage\Assets\Square44x44Logo.targetsize-$size"
            Save-StoreLogo $icon "$target.png" $size
            foreach ($form in $unplatedForms) {
                Copy-Item -LiteralPath "$target.png" -Destination "${target}_altform-$form.png"
            }
        }
    } finally {
        $icon.Dispose()
    }

    # Index the shell assets before staging binaries. Keep the SDK configuration outside the package.
    $config = "$work\priconfig.xml"
    & $makepri createconfig /cf $config /dq en-US /pv 10.0.0 /o
    if ($LASTEXITCODE) { throw 'MakePri createconfig failed.' }
    & $makepri new /pr $stage /cf $config /mn "$stage\AppxManifest.xml" /of "$stage\resources.pri" /o
    if ($LASTEXITCODE) { throw 'MakePri new failed.' }

    Copy-Item -LiteralPath $binaryPath -Destination "$stage\hayatty.exe"
    & "$PSScriptRoot\..\explorer\build.ps1" -OutputDir "$work\explorer" -Store
    Copy-Item -LiteralPath "$work\explorer\Hayatty.Store.Explorer.dll" -Destination $stage
    Copy-Item -LiteralPath "$root\LICENSE" -Destination "$stage\LICENSE.txt"
    Copy-Item -LiteralPath "$root\THIRD-PARTY-NOTICES.txt" -Destination $stage
    New-HayattyConPty "$stage\ConPTY"

    # Keep MakeAppx semantic validation enabled. Check the actual package before exporting it.
    $msix = "$work\Hayatty.msix"
    & $makeappx.FullName pack /d $stage /p $msix /o
    if ($LASTEXITCODE) { throw 'MakeAppx pack failed.' }
    & $makeappx.FullName unpack /p $msix /d "$work\unpacked" /o
    if ($LASTEXITCODE) { throw 'MakeAppx unpack failed.' }
    if ((Get-FileHash -LiteralPath "$work\unpacked\THIRD-PARTY-NOTICES.txt").Hash -ne
        (Get-FileHash -LiteralPath "$root\THIRD-PARTY-NOTICES.txt").Hash) {
        throw 'Unexpected third-party notices in the MSIX.'
    }
    $manifest = New-Object System.Xml.XmlDocument
    $manifest.XmlResolver = $null
    $manifest.Load("$work\unpacked\AppxManifest.xml")
    $languages = @($manifest.Package.Resources.Resource | ForEach-Object { $_.Language })
    if ($languages.Count -ne 2 -or $languages -notcontains 'en-us' -or $languages -notcontains 'ja-jp') {
        throw "Unexpected display languages in MSIX: $($languages -join ', ')"
    }
    $visuals = $manifest.Package.Applications.Application.VisualElements
    if ($visuals.BackgroundColor -ne 'transparent' -or $visuals.Square44x44Logo -ne 'Assets\Square44x44Logo.png') {
        throw 'Expected a transparent Square44x44Logo in the packaged manifest.'
    }
    foreach ($name in $baseLogos.Keys) {
        Assert-StoreLogo "$work\unpacked\Assets\$name" $baseLogos[$name]
    }

    & $makepri dump /if "$work\unpacked\resources.pri" /of "$work\dump.xml" /dt detailed /o
    if ($LASTEXITCODE) { throw 'MakePri dump failed.' }
    $index = New-Object System.Xml.XmlDocument
    $index.XmlResolver = $null
    $index.Load("$work\dump.xml")
    $uri = "ms-resource://$($manifest.Package.Identity.Name)/Files/Assets/Square44x44Logo.png"
    $logo = $index.SelectSingleNode("//NamedResource[@uri='$uri']")
    if (!$logo -or !$logo.SelectSingleNode("Candidate[Value='Assets\Square44x44Logo.png' and not(QualifierSet/Qualifier)]")) {
        throw "Missing default logo in resources.pri: $uri"
    }
    foreach ($size in $targetSizes) {
        foreach ($form in @('') + $unplatedForms) {
            $suffix = if ($form) { "_altform-$form" } else { '' }
            $path = "Assets\Square44x44Logo.targetsize-$size$suffix.png"
            $candidate = $logo.SelectSingleNode("Candidate[@type='Path' and Value='$path']")
            if (!$candidate -or
                $candidate.SelectSingleNode("QualifierSet/Qualifier[@name='TargetSize']").value -ne "$size" -or
                [string]$candidate.SelectSingleNode("QualifierSet/Qualifier[@name='AlternateForm']").value -ne $form) {
                throw "Missing or incorrectly qualified logo in resources.pri: $path"
            }
            Assert-StoreLogo "$work\unpacked\$path" $size
        }
    }

    # The manifest declares no framework packages, so nothing else can provide a missing DLL.
    $programs = @(Get-ChildItem -LiteralPath "$work\unpacked" -Recurse -File | Where-Object { $_.Extension -in '.exe', '.dll' })
    Assert-HayattyImport $programs.FullName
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
