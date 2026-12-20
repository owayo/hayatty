# 2 つの実行ファイルで同じ計測を交互に行い、速さを比べる。
#
# 端末コアを変えた前後で、速さが落ちていないかを確かめるのに使う。古い実行ファイルは、変える前に
# target/frozen/ へ写しておいたものを渡す。
#
# 使い方（spike のディレクトリで）:
#   pwsh -NoProfile -File scripts/before-after.ps1 -Old target/frozen/hayatty-bench-d407bd6.exe `
#        -Command a -Only ascii -Pairs 5
#
# 機械が静かになるのを待ってから、古いほうと新しいほうを続けて測る（順は 1 回ごとに入れ替える）。
# 測っている間のほかのプロセスの負荷が、どちらも上限以下だった組だけを採る。
#
# 採った組は、そのつど <結果の名前>.pairs.json に書いておく。静かな時間が短くて、決めた数の組が
# 採れないまま終わっても、次に同じ条件で実行すれば、続きから採る。2 つの実行ファイルのどちらかが
# 前と違っていたら、前に採った組は捨てて、始めから採り直す。
param(
    [Parameter(Mandatory)] [string] $Old,
    [string] $New = 'target/release/hayatty-bench.exe',
    [ValidateSet('a', 'e')] [string] $Command = 'a',
    [string] $Only = 'ascii',
    [int] $Pairs = 5,
    [int] $Runs = 3,
    [double] $MaxLoad = 0.06,
    [int] $MaxTries = 40,
    # 機械が静かになるのを待つ秒数の上限（1 回の試行につき）。
    [int] $MaxWaitSeconds = 1800,
    [string] $Out = 'target/pty-data/before-after.json'
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'gate.ps1')
Set-Location $script:Spike
$tmp = Join-Path $script:Spike 'target\pty-data'
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

function Invoke-Bench([string] $Exe, [string] $Json) {
    $argv = @($Command, '--only', $Only, '--runs', $Runs, '--max-rounds', $Runs, '--max-secs', 0,
        '--wait-quiet', 0, '--no-probe', '--no-buildlog', '--json', $Json)
    & $Exe @argv | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "計測が失敗した: $Exe" }
    $data = Get-Content $Json -Raw | ConvertFrom-Json
    $item = if ($Command -eq 'a') { $data.a[0] } else { $data.e.inputs[0] }
    $speeds = @{}
    foreach ($e in $item.entries) { $speeds[$e.key] = $e.mb_per_s.median }
    return @{ Load = $item.other_load; Speeds = $speeds }
}

# 前に採った組があれば、読み込む。条件と、2 つの実行ファイルが同じ場合だけ使う。
$state = "$Out.pairs.json"
$oldHash = (Get-FileHash $Old -Algorithm SHA256).Hash
$newHash = (Get-FileHash $New -Algorithm SHA256).Hash
function ConvertTo-Speeds($Object) {
    $table = @{}
    foreach ($p in $Object.PSObject.Properties) { $table[$p.Name] = [double] $p.Value }
    return $table
}
function Save-Pairs($Kept) {
    $list = @($Kept | ForEach-Object {
            [pscustomobject]@{ old_load = $_.Old.Load; new_load = $_.New.Load; old = $_.Old.Speeds; new = $_.New.Speeds }
        })
    [pscustomobject]@{
        command = $Command; only = $Only; runs = $Runs; max_load = $MaxLoad
        old_hash = $oldHash; new_hash = $newHash; pairs = $list
    } | ConvertTo-Json -Depth 6 | Set-Content -Path $state -Encoding utf8
}
$kept = @()
if (Test-Path $state) {
    $saved = Get-Content $state -Raw | ConvertFrom-Json
    $same = ($saved.old_hash -eq $oldHash) -and ($saved.new_hash -eq $newHash) -and ($saved.command -eq $Command) `
        -and ($saved.only -eq $Only) -and ($saved.runs -eq $Runs) -and ([double] $saved.max_load -eq $MaxLoad)
    if ($same) {
        foreach ($p in @($saved.pairs)) {
            $kept += @{
                Old = @{ Load = [double] $p.old_load; Speeds = (ConvertTo-Speeds $p.old) }
                New = @{ Load = [double] $p.new_load; Speeds = (ConvertTo-Speeds $p.new) }
            }
        }
        Write-Host "前に採った組を引き継ぐ: $($kept.Count) 組"
    } else {
        Write-Host '前に採った組は、条件か実行ファイルが違うので使わない'
        Remove-Item $state
    }
}
$resumed = $kept.Count
$tries = 0
while ($kept.Count -lt $Pairs -and $tries -lt $MaxTries) {
    $tries++
    if (-not (Wait-Quiet $MaxLoad $MaxWaitSeconds)) { Write-Host '機械が静かにならない'; break }
    $oldFirst = ($tries % 2) -eq 1
    $pair = $null
    Invoke-Measured {
        if ($oldFirst) {
            $o = Invoke-Bench $Old (Join-Path $tmp 'ba-old.json')
            $n = Invoke-Bench $New (Join-Path $tmp 'ba-new.json')
        } else {
            $n = Invoke-Bench $New (Join-Path $tmp 'ba-new.json')
            $o = Invoke-Bench $Old (Join-Path $tmp 'ba-old.json')
        }
        $script:pair = @{ Old = $o; New = $n }
    }
    $pair = $script:pair
    $ok = ($pair.Old.Load -le $MaxLoad) -and ($pair.New.Load -le $MaxLoad)
    Write-Host ("試行 {0}: 負荷 古 {1:P1} 新 {2:P1} {3}" -f $tries, $pair.Old.Load, $pair.New.Load, $(if ($ok) { '採る' } else { '捨てる' }))
    if ($ok) {
        $kept += $pair
        Save-Pairs $kept
    }
}

function Median([double[]] $Values) {
    $sorted = $Values | Sort-Object
    $n = $sorted.Count
    if ($n -eq 0) { return [double]::NaN }
    if ($n % 2 -eq 1) { return $sorted[($n - 1) / 2] }
    return ($sorted[$n / 2 - 1] + $sorted[$n / 2]) / 2
}

$rows = @()
if ($kept.Count -gt 0) {
    foreach ($key in ($kept[0].New.Speeds.Keys | Sort-Object)) {
        if (-not $kept[0].Old.Speeds.ContainsKey($key)) { continue }
        $olds = $kept | ForEach-Object { $_.Old.Speeds[$key] }
        $news = $kept | ForEach-Object { $_.New.Speeds[$key] }
        $ratios = for ($i = 0; $i -lt $kept.Count; $i++) { $news[$i] / $olds[$i] }
        $rows += [pscustomobject]@{
            key = $key
            old = [math]::Round((Median $olds), 1)
            new = [math]::Round((Median $news), 1)
            ratio = [math]::Round((Median $ratios), 3)
            ratio_min = [math]::Round(($ratios | Measure-Object -Minimum).Minimum, 3)
            ratio_max = [math]::Round(($ratios | Measure-Object -Maximum).Maximum, 3)
        }
    }
}
# 変数の名前は、大文字と小文字を区別しない。上限（$MaxLoad）とは、別の名前にする。
$worstLoad = if ($kept.Count -gt 0) { ($kept | ForEach-Object { [math]::Max($_.Old.Load, $_.New.Load) } | Measure-Object -Maximum).Maximum } else { $null }
$result = [pscustomobject]@{
    command = $Command; only = $Only; pairs = $kept.Count; tries = $tries; runs = $Runs
    # 前の実行から引き継いだ組の数。試行の数（tries）は、今回の実行のぶんだけである。
    pairs_from_earlier_runs = $resumed
    max_load_limit = $MaxLoad; max_other_load = $worstLoad
    old = (Split-Path -Leaf $Old); old_sha256 = $oldHash; new_sha256 = $newHash
    rows = $rows
}
$result | ConvertTo-Json -Depth 5 | Set-Content -Path $Out -Encoding utf8
if ($kept.Count -ge $Pairs) { Remove-Item $state -ErrorAction SilentlyContinue }
if ($kept.Count -gt 0) {
    "{0} --only {1}: 採った組 {2}（うち、前の実行から {3}。今回の試行 {4}）、採った組の負荷の最大 {5:P1}" -f $Command, $Only, $kept.Count, $resumed, $tries, $worstLoad
} else {
    "{0} --only {1}: 採れた組は無い（今回の試行 {2}）" -f $Command, $Only, $tries
}
$rows | Format-Table -AutoSize | Out-String -Width 200
