# 記録を流す速さを、記録ごとに測る。機械が静かなときにだけ測り、負荷の小さかった結果だけを残す。
#
# 使い方（spike のディレクトリで）:
#   pwsh -NoProfile -File scripts/measure-replay.ps1
#   pwsh -NoProfile -File scripts/measure-replay.ps1 -Exe C:\temp\light-terminal\spike\target\ghostty\release\hayatty-bench.exe
#
# 結果は target/pty-data/replay/ に、記録ごとの JSON で置く。すでにあるものは飛ばす。
param(
    [string] $Exe = 'target/release/hayatty-bench.exe',
    # 記録のあるディレクトリ。コンマで区切って、いくつも書ける。それぞれの直下の記録を測る。
    [string] $Recordings = 'C:\temp\hayatty-recordings',
    [string] $OutDir = 'target/pty-data/replay',
    [int] $Runs = 5,
    [double] $MaxLoad = 0.06,
    [int] $MaxTries = 6,
    # 機械が静かになるのを待つ秒数の上限（1 回の試行につき）。超えたら、残りの記録は測らずに終える。
    [int] $MaxWaitSeconds = 1800,
    [string] $Priority = 'high'
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'gate.ps1')
Set-Location $script:Spike
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$dirs = @($Recordings -split ',' | Where-Object { $_ })
foreach ($file in ($dirs | ForEach-Object { Get-ChildItem $_ -Filter *.hrec } | Sort-Object Name)) {
    $out = Join-Path $OutDir ($file.BaseName + '.json')
    if (Test-Path $out) { continue }
    for ($try = 1; $try -le $MaxTries; $try++) {
        if (-not (Wait-Quiet $MaxLoad $MaxWaitSeconds)) { Write-Host '機械が静かにならない'; exit 1 }
        $tmp = "$out.tmp"
        Invoke-Measured {
            & $Exe replay $file.FullName --runs $Runs --max-rounds ($Runs * 2) --max-secs 60 --wait-quiet 3 `
                --max-load $MaxLoad --priority $Priority --json $tmp | Out-Null
        }
        if ($LASTEXITCODE -ne 0) { throw "計測が失敗した: $($file.Name)" }
        $data = Get-Content $tmp -Raw | ConvertFrom-Json
        $worst = ($data.results | ForEach-Object { $_.other_load } | Measure-Object -Maximum).Maximum
        if ($worst -le $MaxLoad) {
            Move-Item $tmp $out -Force
            Write-Host ("{0}: 採った（負荷の最大 {1:P1}、試行 {2}）" -f $file.BaseName, $worst, $try)
            break
        }
        Remove-Item $tmp -ErrorAction SilentlyContinue
        Write-Host ("{0}: 捨てた（負荷の最大 {1:P1}、試行 {2}）" -f $file.BaseName, $worst, $try)
    }
}
