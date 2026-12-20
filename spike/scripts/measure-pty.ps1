# 疑似コンソールを通した速さを、入力ごとに測る。
#
# 測るコマンド（hayatty-bench pty）は、機械が静かなときにだけ測り、ほかのプロセスの負荷が上限以下
# だった回だけを採る。このスクリプトは、入力と条件の組を順に回すだけである。
#
# 使い方（spike のディレクトリで）:
#   pwsh -NoProfile -File scripts/measure-pty.ps1
#   pwsh -NoProfile -File scripts/measure-pty.ps1 -Inputs ascii -Plans chunks,readbuf
#
# 結果は target/pty-data/pty/ に、入力と組ごとの JSON と Markdown で置く。すでにあるものは飛ばす。
param(
    [string] $Exe = 'target/release/hayatty-bench.exe',
    [string[]] $Inputs = @('ascii', 'japanese', 'sgr', 'scroll', 'markdown'),
    [string[]] $Plans = @('stages'),
    [string] $OutDir = 'target/pty-data/pty',
    [int] $Runs = 10,
    [double] $SizeMib = 8,
    [double] $BundledSizeMib = 64,
    [double] $MaxLoad = 0.06,
    [int] $MaxSecs = 1500,
    [string] $Priority = 'normal'
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'gate.ps1')
Set-Location $script:Spike
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$Inputs = @($Inputs | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$Plans = @($Plans | ForEach-Object { $_ -split ',' } | Where-Object { $_ })

try {
    foreach ($plan in $Plans) {
        foreach ($name in $Inputs) {
            $base = Join-Path $OutDir "$name-$plan-$Priority"
            if (Test-Path "$base.json") { continue }
            Write-Host "=== $name / $plan ==="
            & $Exe pty --input $name --plan $plan --runs $Runs --size-mib $SizeMib --bundled-size-mib $BundledSizeMib `
                --max-load $MaxLoad --max-rounds ($Runs * 3) --max-secs $MaxSecs --wait-quiet 30 `
                --priority $Priority --json "$base.json.tmp" | Set-Content -Path "$base.md" -Encoding utf8
            if ($LASTEXITCODE -ne 0) { Write-Host "失敗: $name / $plan"; continue }
            # 採れた回が少ない条件があれば、済んだことにしない。次に実行したときに、測り直す。
            $data = Get-Content "$base.json.tmp" -Raw | ConvertFrom-Json
            $counts = @($data.adopted | Group-Object key | ForEach-Object { $_.Count })
            $fewest = if ($counts.Count -gt 0) { ($counts | Measure-Object -Minimum).Minimum } else { 0 }
            if ($fewest -ge [math]::Ceiling($Runs / 2)) {
                Move-Item "$base.json.tmp" "$base.json" -Force
                Write-Host "$name / ${plan}: 済んだ（条件ごとに採れた回は最少 $fewest）"
            } else {
                Move-Item "$base.json.tmp" "$base.partial.json" -Force
                Move-Item "$base.md" "$base.partial.md" -Force
                Write-Host "$name / ${plan}: 採れた回が足りない（最少 $fewest）。途中の値として残した"
            }
        }
    }
} finally {
    # 測るコマンドが途中で止められた場合に備えて、印を消す。
    Remove-Item $script:Flag -ErrorAction SilentlyContinue
}
