# 計測の前後で使う、共通の関数。ほかのスクリプトから読み込む。
#
# - Wait-Quiet: ほかのプロセスの負荷が上限を下回るまで待つ。
# - Invoke-Measured: 計測の間だけ target/MEASURING を置いて、コマンドを実行する。

$script:Spike = Split-Path -Parent $PSScriptRoot
$script:Flag = Join-Path $script:Spike 'target\MEASURING'
# 負荷を測る道具は、別の場所へ写して使う。計測の途中でビルドし直しても、邪魔をしない。
$script:Probe = Join-Path $script:Spike 'target\pty-tools\loadprobe.exe'

function Get-OtherLoad([double] $Seconds = 2) {
    if (-not (Test-Path $script:Probe)) {
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $script:Probe) | Out-Null
        Copy-Item (Join-Path $script:Spike 'target\release\hayatty-bench.exe') $script:Probe
    }
    $text = & $script:Probe load $Seconds
    return [double]::Parse($text, [Globalization.CultureInfo]::InvariantCulture)
}

# 負荷が上限を下回るまで待つ。待った末に下回らなければ $false を返す。
function Wait-Quiet([double] $MaxLoad = 0.06, [int] $MaxWaitSeconds = 1800) {
    $start = Get-Date
    while ($true) {
        $load = Get-OtherLoad 2
        if ($load -le $MaxLoad) { return $true }
        if (((Get-Date) - $start).TotalSeconds -ge $MaxWaitSeconds) { return $false }
        Start-Sleep -Seconds 5
    }
}

# 計測の間だけ印を置いて、スクリプトブロックを実行する。印は、失敗しても必ず消す。
function Invoke-Measured([scriptblock] $Body) {
    Set-Content -Path $script:Flag -Value "pid $PID" -Encoding ascii
    try { & $Body } finally { Remove-Item $script:Flag -ErrorAction SilentlyContinue }
}
