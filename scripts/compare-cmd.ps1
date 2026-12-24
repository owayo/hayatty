# Windows PowerShell 5.1. Run separately from tests on an idle desktop.
param(
    [string] $Target = 'spike/target',
    [ValidateRange(1, 20)][int] $Rounds = 5,
    [ValidateRange(1, 3)][int] $MixedRepeats = 3,
    [ValidateRange(1, 150)][int] $Megabytes = 150,
    [switch] $Bundled,
    [switch] $Both,
    [string] $Report
)
$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false)
if ($Both -and $Bundled) { throw 'Choose either -Both or -Bundled.' }

function Get-Median([double[]] $Values) {
    $ordered = @($Values | Sort-Object)
    $mid = [Math]::Floor($ordered.Count / 2)
    ($ordered[$mid] + $ordered[$ordered.Count - 1 - $mid]) / 2
}

function Show-Comparison($Data) {
    $names = switch ($Data.schema) {
        1 { 'Hayatty','Cmd' }
        2 { 'Inbox','Bundled','Cmd' }
        default { throw "Unknown report schema $($Data.schema)" }
    }
    foreach ($stage in 'idle','ascii_100k','ascii','japanese','sgr','gauge','mixed') {
        $groups = @(foreach ($block in $Data.blocks) {
            $valid = $true
            foreach ($name in $names) {
                $sample = $block.$name.$stage
                if (!$sample -or $sample.bytes -ne $block.Cmd.$stage.bytes) { throw "Unmatched $stage for $name" }
                $expected = if ($name -eq 'Bundled' -or ($name -eq 'Hayatty' -and $Data.bundled)) {
                    'OpenConsole'
                } else { 'conhost' }
                if ($sample.host -ne $expected) { throw "Expected $expected for $name at $stage" }
                if (!$sample.foreground) { $valid = $false }
            }
            if ($valid) { $block }
        })
        if (!$groups.Count) { Write-Warning "No foreground groups for $stage"; continue }
        foreach ($name in $names) {
            $rows = @($groups | ForEach-Object { $_.$name.$stage })
            [pscustomobject]@{
                Stage = $stage
                Terminal = $name
                Rounds = $groups.Count
                'MB/s' = [math]::Round((Get-Median $rows.mb_s), 2)
                'CPU%' = [math]::Round((Get-Median $rows.cpu_percent), 2)
                'CPU(s)' = [math]::Round((Get-Median $rows.cpu_s), 3)
                'Wall(s)' = [math]::Round((Get-Median $rows.seconds), 3)
                'Private(MiB)' = [math]::Round((Get-Median $rows.private_bytes) / 1MB, 2)
                'WS(MiB)' = [math]::Round((Get-Median $rows.working_set_bytes) / 1MB, 2)
            }
        }
    }
}

if ($Report) {
    Show-Comparison (Get-Content -LiteralPath $Report -Raw -Encoding UTF8 | ConvertFrom-Json) | Format-Table -AutoSize
    return
}

function Invoke-ConsoleTrial($Name, $Index) {
    $useBundled = $Name -eq 'Bundled' -or ($Name -eq 'Hayatty' -and $Bundled)
    $case = Join-Path $root "$Name-$Index"
    $config = [IO.Directory]::CreateDirectory("$case\hayatty").FullName
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $case
    $batch = "@echo off"
    if ($Name -ne 'Cmd') {
        $start.EnvironmentVariables['XDG_CONFIG_HOME'] = $case
        $settings = @(
            'show-sidebar = false', 'show-git-diff = false', 'single-window = false',
            'terminal-font-size = 13', 'confirm-workspace-close = false',
            ('bundled-conpty = ' + $useBundled.ToString().ToLowerInvariant()),
            '[scrollback]', 'limit-per-terminal = "16MiB"'
        )
        [IO.File]::WriteAllLines("$config\config.toml", $settings, $utf8)
        [IO.File]::WriteAllText("$config\window-size.json", "[$($window -join ',')]", $utf8)
        $start.FileName = "$root\hayatty.exe"
        $start.Arguments = '--batch run.cmd'
    } else {
        # Launch a standalone console even when the driver has redirected I/O.
        $start.UseShellExecute = $true
        $batch += [Environment]::NewLine + '@"%SystemRoot%\System32\mode.com" con cols=120 lines=40'
        # A 32-bit make starts 32-bit PowerShell, where System32 has no conhost.exe.
        $system = if ([Environment]::Is64BitProcess) { 'System32' } else { 'Sysnative' }
        $start.FileName = "$env:SystemRoot\$system\conhost.exe"
        $start.Arguments = '"' + $env:SystemRoot + '\System32\cmd.exe" /d /v:off /c run.cmd'
    }
    $batch += [Environment]::NewLine + "..\writer.exe $Index $MixedRepeats"
    [IO.File]::WriteAllText("$case\run.cmd", $batch, $utf8)
    Write-Host "Round $($Index + 1): $Name"
    $process = [Diagnostics.Process]::Start($start)
    try {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $hostId = $process.Id
        if ($Name -ne 'Cmd') {
            $exe = if ($useBundled) { 'OpenConsole.exe' } else { 'conhost.exe' }
            do {
                Start-Sleep -Milliseconds 200
                $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($process.Id) AND Name='$exe'")
            } while (!$children.Count -and !$process.HasExited -and $clock.Elapsed.TotalSeconds -lt 12)
            if ($children.Count -ne 1) { throw "Cannot identify $exe for this Hayatty instance" }
            $hostId = $children[0].ProcessId
        }
        [IO.File]::WriteAllText("$case\owner.tmp", "$($process.Id),$hostId", $utf8)
        [IO.File]::Move("$case\owner.tmp", "$case\owner")
        while (!(Test-Path -LiteralPath "$case\done")) {
            if (Test-Path -LiteralPath "$case\failed") { throw [IO.File]::ReadAllText("$case\failed") }
            if ($process.HasExited -or $clock.Elapsed.TotalSeconds -gt 900) {
                throw "$Name ended early or timed out"
            }
            Start-Sleep -Milliseconds 250
        }
        $samples = @{}
        foreach ($row in (Import-Csv -LiteralPath "$case\samples.csv")) {
            $seconds = [double]$row.seconds
            $cpu = [double]$row.host_cpu_s + [double]$row.app_cpu_s
            $samples[$row.stage] = [ordered]@{
                bytes = [long]$row.bytes
                seconds = $seconds
                mb_s = [long]$row.bytes / 1e6 / $seconds
                cpu_s = $cpu
                cpu_percent = 100 * $cpu / $seconds
                private_bytes = [long]$row.host_private + [long]$row.app_private
                working_set_bytes = [long]$row.host_ws + [long]$row.app_ws
                foreground = $row.front_start -eq 'True' -and $row.front_end -eq 'True' -and $row.front_settled -eq 'True'
                host = $row.host
                host_cpu_s = [double]$row.host_cpu_s
                host_private = [long]$row.host_private
                host_working_set = [long]$row.host_ws
            }
        }
        if ($samples.Count -ne 7) { throw 'Incomplete result' }
        return $samples
    } finally {
        if (!$process.HasExited -and $Name -ne 'Cmd') { [void]$process.CloseMainWindow() }
        if (!$process.WaitForExit(5000)) { $process.Kill(); $process.WaitForExit() }
        $process.Dispose()
    }
}

$targetDir = (Resolve-Path -LiteralPath $Target).Path
$release = Join-Path $targetDir 'release'
# Outer size for 120 x 40 in logical pixels. The tests check it against the app's layout.
$window = (Get-Content -LiteralPath "$PSScriptRoot\measurement-window.json" -Raw | ConvertFrom-Json).windows_outer
$root = Join-Path ([IO.Path]::GetTempPath()) ("hayatty-cmd-" + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($root)
try {
    Copy-Item -LiteralPath "$release\hayatty.exe" -Destination $root
    if ($Bundled -or $Both) {
        . "$PSScriptRoot\..\packaging\conpty.ps1"
        New-HayattyConPty "$root\ConPTY"
    }
    Add-Type -Path "$PSScriptRoot\console-usage.cs" -OutputAssembly "$root\writer.exe" -OutputType ConsoleApplication
    & "$release\examples\throughput-inputs.exe" "$root\inputs" $Megabytes
    if ($LASTEXITCODE) { throw 'Could not generate synthetic inputs' }
    $data = [ordered]@{
        schema = if ($Both) { 2 } else { 1 }
        commit = (git rev-parse HEAD)
        cpu = (Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0').ProcessorNameString
        windows = [Environment]::OSVersion.Version.ToString()
        grid = @(120,40)
        megabytes = $Megabytes
        mixed_repeats = $MixedRepeats
        blocks = @()
    }
    if (!$Both) { $data.bundled = $Bundled.IsPresent }
    if ($Both -or $Bundled) { $data.bundled_version = $conptyPackage.Version }
    $names = if ($Both) { 'Inbox','Bundled','Cmd' } else { 'Hayatty','Cmd' }
    $path = Join-Path $targetDir ("cmd-" + (Get-Date -Format 'yyyyMMdd-HHmmss') + "-$PID.json")
    for ($i = 0; $i -lt $Rounds; $i++) {
        # Rotate the first terminal independently of the four input types.
        $group = [ordered]@{}
        for ($j = 0; $j -lt $names.Count; $j++) {
            $name = $names[($i + $j) % $names.Count]
            $group[$name] = Invoke-ConsoleTrial $name $i
        }
        $data.blocks += $group
        [IO.File]::WriteAllText($path, ($data | ConvertTo-Json -Depth 8), $utf8)
        Write-Host $path
    }
    Show-Comparison $data | Format-Table -AutoSize
} finally {
    if ([IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($root)) -eq [IO.Path]::GetTempPath().TrimEnd('\') -and
        [IO.Path]::GetFileName($root) -match '^hayatty-cmd-[0-9a-f]{32}$') {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
