# Windows PowerShell 5.1. Run separately from tests on an idle desktop.
param(
    [string] $Target = 'spike/target',
    [ValidateRange(1, 20)][int] $Rounds = 5,
    [ValidateRange(1, 3)][int] $MixedRepeats = 3,
    [ValidateRange(1, 150)][int] $Megabytes = 150,
    [switch] $Bundled,
    [string] $Report
)
$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false)

function Get-Median([double[]] $Values) {
    $ordered = @($Values | Sort-Object)
    $mid = [Math]::Floor($ordered.Count / 2)
    ($ordered[$mid] + $ordered[$ordered.Count - 1 - $mid]) / 2
}

function Show-Comparison($Data) {
    foreach ($stage in 'idle','ascii_100k','ascii','japanese','sgr','gauge','mixed') {
        $pairs = @($Data.blocks | Where-Object {
            $left = $_.Hayatty.$stage
            $right = $_.Cmd.$stage
            if (!$left -or !$right -or $left.bytes -ne $right.bytes) { throw "Unpaired $stage" }
            $left.foreground -and $right.foreground
        })
        if (!$pairs.Count) { Write-Warning "No foreground pairs for $stage"; continue }
        foreach ($name in 'Hayatty','Cmd') {
            $rows = @($pairs | ForEach-Object { $_.$name.$stage })
            [pscustomobject]@{
                Stage = $stage
                Terminal = $name
                Pairs = $pairs.Count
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
    $case = Join-Path $root "$Name-$Index"
    $config = [IO.Directory]::CreateDirectory("$case\hayatty").FullName
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $case
    $batch = "@echo off"
    if ($Name -eq 'Hayatty') {
        $start.EnvironmentVariables['XDG_CONFIG_HOME'] = $case
        $settings = @(
            'show-sidebar = false', 'show-git-diff = false', 'single-window = false',
            'terminal-font-size = 13', 'confirm-workspace-close = false',
            ('bundled-conpty = ' + $Bundled.IsPresent.ToString().ToLowerInvariant()),
            '[scrollback]', 'limit-per-terminal = "16MiB"'
        )
        [IO.File]::WriteAllLines("$config\config.toml", $settings, $utf8)
        [IO.File]::WriteAllText("$config\window-size.json", '[1015,777]', $utf8)
        $start.FileName = "$root\hayatty.exe"
        $start.Arguments = '--batch run.cmd'
    } else {
        # Launch a standalone console even when the driver has redirected I/O.
        $start.UseShellExecute = $true
        $batch += [Environment]::NewLine + '@"%SystemRoot%\System32\mode.com" con cols=120 lines=40'
        $start.FileName = "$env:SystemRoot\System32\conhost.exe"
        $start.Arguments = '"' + $env:SystemRoot + '\System32\cmd.exe" /d /v:off /c run.cmd'
    }
    $batch += [Environment]::NewLine + "..\writer.exe $Index $MixedRepeats"
    [IO.File]::WriteAllText("$case\run.cmd", $batch, $utf8)
    Write-Host "Round $($Index + 1): $Name"
    $process = [Diagnostics.Process]::Start($start)
    try {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $hostId = $process.Id
        if ($Name -eq 'Hayatty') {
            $exe = if ($Bundled) { 'OpenConsole.exe' } else { 'conhost.exe' }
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
        if (!$process.HasExited -and $Name -eq 'Hayatty') { [void]$process.CloseMainWindow() }
        if (!$process.WaitForExit(5000)) { $process.Kill(); $process.WaitForExit() }
        $process.Dispose()
    }
}

$targetDir = (Resolve-Path -LiteralPath $Target).Path
$release = Join-Path $targetDir 'release'
$root = Join-Path ([IO.Path]::GetTempPath()) ("hayatty-cmd-" + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($root)
try {
    Copy-Item -LiteralPath "$release\hayatty.exe" -Destination $root
    if ($Bundled) {
        . "$PSScriptRoot\..\packaging\conpty.ps1"
        New-HayattyConPty "$root\ConPTY"
    }
    Add-Type -Path "$PSScriptRoot\console-usage.cs" -OutputAssembly "$root\writer.exe" -OutputType ConsoleApplication
    & "$release\examples\throughput-inputs.exe" "$root\inputs" $Megabytes
    if ($LASTEXITCODE) { throw 'Could not generate synthetic inputs' }
    $data = [ordered]@{
        schema = 1
        commit = (git rev-parse HEAD)
        cpu = (Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0').ProcessorNameString
        windows = [Environment]::OSVersion.Version.ToString()
        grid = @(120,40)
        megabytes = $Megabytes
        bundled = $Bundled.IsPresent
        mixed_repeats = $MixedRepeats
        blocks = @()
    }
    $path = Join-Path $targetDir ("cmd-" + (Get-Date -Format 'yyyyMMdd-HHmmss') + "-$PID.json")
    for ($i = 0; $i -lt $Rounds; $i++) {
        $pair = @{}
        $order = if ($i % 2) { 'Cmd','Hayatty' } else { 'Hayatty','Cmd' }
        foreach ($name in $order) { $pair[$name] = Invoke-ConsoleTrial $name $i }
        $data.blocks += $pair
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
