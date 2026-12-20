param([Parameter(Mandatory)][string] $OutputDir)
$ErrorActionPreference = 'Stop'
$out = [IO.Directory]::CreateDirectory($OutputDir).FullName
$stage = [IO.Directory]::CreateDirectory((Join-Path $out 'sparse')).FullName
$vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'Install the Visual Studio C++ desktop workload and Windows SDK.' }
& "$vs\Common7\Tools\Launch-VsDevShell.ps1" -Arch amd64 -HostArch amd64 -SkipAutomaticLocation
& cl.exe /nologo /std:c++17 /utf-8 /O2 /W4 /EHsc /MT /LD /guard:cf "$PSScriptRoot\command.cpp" "/Fo$out\command.obj" "/Fe$out\Hayatty.Explorer.dll" /link "/DEF:$PSScriptRoot\command.def" /guard:cf /DYNAMICBASE /NXCOMPAT shlwapi.lib shell32.lib ole32.lib oleaut32.lib advapi32.lib runtimeobject.lib uuid.lib
if ($LASTEXITCODE) { throw 'Failed to build the Explorer command.' }
& cl.exe /nologo /std:c++17 /utf-8 /O2 /EHsc /MT "$PSScriptRoot\check.cpp" "/Fo$out\check.obj" "/Fe$out\check.exe" ole32.lib uuid.lib
if ($LASTEXITCODE) { throw 'Failed to compile the Explorer integration test.' }
& "$out\check.exe" "$out\Hayatty.Explorer.dll"
if ($LASTEXITCODE) { throw 'The Explorer command failed its activation test.' }
Copy-Item -LiteralPath "$PSScriptRoot\AppxManifest.xml" -Destination "$stage\AppxManifest.xml" -Force
Copy-Item -LiteralPath "$PSScriptRoot\..\..\assets\icons\app_128.png" -Destination "$stage\Logo.png" -Force
& makeappx.exe pack /o /nv /d $stage /p "$out\Hayatty.Explorer.msix"
if ($LASTEXITCODE) { throw 'Failed to package the Explorer command.' }
