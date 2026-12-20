# 残っている速さの計測を、順に実行する。途中で止めても、もう一度実行すれば、済んでいない所から続ける。
#
# 使い方（spike のディレクトリで）:
#   pwsh -NoProfile -File scripts/resume-measurements.ps1
#   pwsh -NoProfile -File scripts/resume-measurements.ps1 -Steps before-after,pty
#   pwsh -NoProfile -File scripts/resume-measurements.ps1 -Ghostty      # libghostty-vt も比べる
#
# 測るものと順は、次のとおり。結果は target/pty-data/ に置く。
#
#   1. before-after  端末コアを変えた前後の速さ。変える前の実行ファイル（target/frozen/）と、いまのソースから
#                    作った実行ファイルを、交互に測る。`a --only ascii`、`e --only japanese`、`a --only sgr`。
#                    変える前の実行ファイルは 2 つある。この回の変更の全部の前（コミット d407bd6）と、
#                    「次の行へ続く印」の決まりを変える直前（コミット a2c4232）である
#   2. pty           疑似コンソールを通した速さ。入力 5 種類 × 段 A〜D（--plan stages）
#   3. replay        記録を流す速さ。記録ごと。エージェント CLI の記録（agent-cli の直下）は、別の組に
#                    して測る（結果は target/pty-data/replay-agent-cli/）
#   4. pty-extra     1 回に書く大きさと、1 回に読む大きさを変えた計測（ascii と japanese）
#
# どの計測も、機械が静かになるのを待ってから測り、ほかのプロセスの負荷が上限（既定 6%）を超えた回は
# 捨てる。測っている間は target/MEASURING を置く。
#
# 始めに、いまのソースをビルドして、実行ファイルを target/pty-tools/final/ に写す。計測は、その写しで
# 行う。計測の途中でソースを変えても、測っている実行ファイルは変わらない。
param(
    [string[]] $Steps = @('before-after', 'pty', 'replay', 'pty-extra'),
    [double] $MaxLoad = 0.06,
    [string] $Old = 'target/frozen/hayatty-bench-d407bd6.exe',
    # 「次の行へ続く印」の決まりを変える直前（コミット a2c4232）のソースで作った実行ファイル。
    [string] $OldBeforeWrapRule = 'target/frozen/hayatty-bench-a2c4232.exe',
    # 機械が静かになるのを待つ秒数の上限（1 回の試行につき）。超えたら、その計測は途中で終える。
    [int] $MaxWaitSeconds = 600,
    [string] $Recordings = 'C:\temp\hayatty-recordings',
    # libghostty-vt を比べる相手に加える。RESULTS.md の「libghostty-vt との比較」の用意が要る。
    [switch] $Ghostty,
    [string] $GhosttyTargetDir = 'C:\temp\light-terminal\spike\target\ghostty',
    # ビルドと写しを省く（前に実行したときの写しを、そのまま使う）。
    [switch] $SkipBuild,
    [int] $Pairs = 5,
    [int] $Runs = 10
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'gate.ps1')
Set-Location $script:Spike
$Steps = @($Steps | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$final = Join-Path $script:Spike 'target\pty-tools\final'
$finalGhostty = Join-Path $script:Spike 'target\pty-tools\final-ghostty'
$data = Join-Path $script:Spike 'target\pty-data'
New-Item -ItemType Directory -Force -Path $final, $data | Out-Null

if (-not $SkipBuild) {
    mise exec -- cargo build --release --locked --offline
    if ($LASTEXITCODE -ne 0) { throw 'ビルドに失敗した' }
    foreach ($name in 'hayatty-bench.exe', 'hayatty-emit.exe', 'hayatty-ptychild.exe') {
        Copy-Item (Join-Path $script:Spike "target\release\$name") $final -Force
    }
    if ($Ghostty) {
        $env:GHOSTTY_VT_PREBUILT_MSVC = '1'
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = 'rust-lld'
        mise exec -- cargo build --release --locked --offline -p hayatty-bench --features ghostty --target-dir $GhosttyTargetDir
        if ($LASTEXITCODE -ne 0) { throw 'libghostty-vt を加えたビルドに失敗した' }
        New-Item -ItemType Directory -Force -Path $finalGhostty | Out-Null
        Copy-Item (Join-Path $GhosttyTargetDir 'release\hayatty-bench.exe') $finalGhostty -Force
    }
}
$bench = Join-Path $final 'hayatty-bench.exe'
if (-not (Test-Path $bench)) { throw "実行ファイルが無い: $bench" }
# 負荷を測る道具も、いまの実行ファイルから作り直す。
Copy-Item $bench (Join-Path $script:Spike 'target\pty-tools\loadprobe.exe') -Force

try {
    if ($Steps -contains 'before-after') {
        if (-not (Test-Path $Old)) { throw "変える前の実行ファイルが無い: $Old" }
        # 比べる相手ごとに、結果の名前の頭を変える。
        $baselines = @()
        if (Test-Path $OldBeforeWrapRule) {
            $baselines += @{ Exe = $OldBeforeWrapRule; Prefix = 'ba-wrap' }
        } else {
            Write-Host "「次の行へ続く印」の決まりを変える前の実行ファイルが無い。この比較は飛ばす: $OldBeforeWrapRule"
        }
        $baselines += @{ Exe = $Old; Prefix = 'ba' }
        # 入力ごとに、2 つの相手と続けて比べる。短い時間で済む ASCII のログを、先に測る。
        # 採れた組は、途中で終わっても残り、次の実行で続きから採る（before-after.ps1）。
        foreach ($case in @(@('a', 'ascii'), @('e', 'japanese'), @('a', 'sgr'))) {
            foreach ($baseline in $baselines) {
                $name = "$($baseline.Prefix)-$($case[0])-$($case[1])"
                $out = Join-Path $data "$name.json"
                if (Test-Path $out) { Write-Host "前後の比較 ${name}: 済んでいる"; continue }
                & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'before-after.ps1') -Old $baseline.Exe -New $bench `
                    -Command $case[0] -Only $case[1] -Pairs $Pairs -MaxLoad $MaxLoad `
                    -MaxWaitSeconds $MaxWaitSeconds -Out "$out.tmp"
                if (-not (Test-Path "$out.tmp")) { Write-Host "前後の比較 ${name}: 結果が無い"; continue }
                $result = Get-Content "$out.tmp" -Raw | ConvertFrom-Json
                if ($result.pairs -ge $Pairs) {
                    Move-Item "$out.tmp" $out -Force
                    Remove-Item ($out -replace '\.json$', '.partial.json') -ErrorAction SilentlyContinue
                } else {
                    # 途中の値として残す。採った組そのものは、<名前>.json.tmp.pairs.json にある。
                    Move-Item "$out.tmp" ($out -replace '\.json$', '.partial.json') -Force
                }
            }
        }
    }
    if ($Steps -contains 'pty') {
        & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'measure-pty.ps1') -Exe $bench `
            -Inputs ascii,japanese,sgr,scroll,markdown -Plans stages -Runs $Runs -MaxLoad $MaxLoad
    }
    if ($Steps -contains 'replay') {
        $exe = if ($Ghostty -and (Test-Path (Join-Path $finalGhostty 'hayatty-bench.exe'))) {
            Join-Path $finalGhostty 'hayatty-bench.exe'
        } else { $bench }
        & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'measure-replay.ps1') -Exe $exe -Recordings $Recordings `
            -MaxLoad $MaxLoad -MaxWaitSeconds $MaxWaitSeconds
        # エージェント CLI の記録は、別の組にして測る。全角 1 文字ごとにカーソルを置き直す出力は、
        # 作った入力（ascii、japanese、sgr、scroll）には無い。直下の記録だけを測る（下の階層は見ない）。
        $agent = Join-Path $Recordings 'agent-cli'
        if (Test-Path $agent) {
            & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'measure-replay.ps1') -Exe $exe -Recordings $agent `
                -OutDir 'target/pty-data/replay-agent-cli' -MaxLoad $MaxLoad -MaxWaitSeconds $MaxWaitSeconds
        }
    }
    if ($Steps -contains 'pty-extra') {
        & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'measure-pty.ps1') -Exe $bench `
            -Inputs ascii,japanese -Plans chunks,readbuf -Runs $Runs -MaxLoad $MaxLoad
    }
} finally {
    Remove-Item $script:Flag -ErrorAction SilentlyContinue
}

Write-Host ''
Write-Host '--- 済んだ計測 ---'
Get-ChildItem $data -Filter 'ba-*.json' | Where-Object { $_.Name -notmatch 'partial|-v\d' } | ForEach-Object { Write-Host "前後の比較: $($_.Name)" }
if (Test-Path (Join-Path $data 'pty')) {
    Get-ChildItem (Join-Path $data 'pty') -Filter '*.json' | Where-Object { $_.Name -notmatch 'partial|tmp' } | ForEach-Object { Write-Host "疑似コンソール: $($_.Name)" }
}
foreach ($dir in 'replay', 'replay-agent-cli') {
    if (Test-Path (Join-Path $data $dir)) {
        Write-Host "記録を流す速さ（$dir）: $(@(Get-ChildItem (Join-Path $data $dir) -Filter '*.json').Count) 個の記録"
    }
}
