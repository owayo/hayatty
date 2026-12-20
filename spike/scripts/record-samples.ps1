# 技術検証用の記録を、まとめて採る。読むだけの、害の無いコマンドしか動かさない。
#
# 使い方（spike のディレクトリで）:
#   pwsh -NoProfile -File scripts/record-samples.ps1 -Backend inbox
#   pwsh -NoProfile -File scripts/record-samples.ps1 -Backend bundled -Only cargo-build,pwsh
#
# 記録は、リポジトリの外（既定は C:\temp\hayatty-recordings）に置く。出力には、画面に出た内容が
# そのまま入る。
param(
    [ValidateSet('inbox', 'bundled')] [string] $Backend = 'inbox',
    [string] $OutDir = 'C:\temp\hayatty-recordings',
    [string[]] $Only = @()
)

$ErrorActionPreference = 'Stop'
# `-File` で呼ぶと、コンマで区切った名前が 1 つの文字列として届く。分けておく。
$Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$spike = Split-Path -Parent $PSScriptRoot
$repo = Split-Path -Parent $spike
$rec = Join-Path $spike 'target\release\hayatty-rec.exe'
$scripts = Join-Path $PSScriptRoot 'rec'
if (-not (Test-Path $rec)) { throw "先にリポジトリ直下で mise exec -- make release を実行してください。見つからないファイルは $rec です。" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$common = @('record', '--unattended', '--backend', $Backend, '--out-dir', $OutDir,
    '--conpty-dir', (Join-Path $spike 'target\conpty-pkg\x64'))
$buildDir = "target/rec-build-$Backend"
$vim = 'C:\Program Files\Git\usr\bin\vim.exe'
$history = Join-Path $spike 'target\rec-pwsh-history.txt'

# 名前、作業ディレクトリ、追加の指定、コマンド。コマンドが文字列なら、そのままコマンドラインにする。
$samples = @(
    @{ Name = 'cargo-build'; Cwd = $spike; Extra = @('--max-duration', '900000');
       Before = { if (Test-Path (Join-Path $spike $buildDir)) { Remove-Item -Recurse -Force (Join-Path $spike $buildDir) } };
       Args = @('cargo', 'build', '--offline', '--target-dir', $buildDir) },
    @{ Name = 'cargo-test'; Cwd = $spike; Extra = @('--max-duration', '900000');
       Args = @('cargo', 'test', '--offline', '--target-dir', $buildDir, '-p', 'hayatty-vt', '-p', 'hayatty-rec') },
    @{ Name = 'git-log'; Cwd = $repo; Extra = @();
       Args = @('git', '--no-pager', 'log', '--graph', '--color', '--stat', '-n', '200') },
    @{ Name = 'git-log-pager'; Cwd = $repo; Extra = @('--script', (Join-Path $scripts 'git-log-pager.hscript'), '--idle-timeout', '4000');
       Args = @('git', 'log', '--graph', '--color', '--stat', '-n', '200') },
    @{ Name = 'git-diff'; Cwd = $repo; Extra = @();
       Args = @('git', '--no-pager', 'diff', '--color', 'HEAD~3') },
    @{ Name = 'rg'; Cwd = $repo; Extra = @();
       Args = @('rg', '--color=always', '-n', 'fn |struct |impl ', 'spike/crates', 'docs') },
    @{ Name = 'pwsh'; Cwd = $repo; Extra = @('--script', (Join-Path $scripts 'pwsh.hscript'), '--idle-timeout', '8000');
       # 利用者の履歴を読み書きしないように、履歴の場所を作業用のファイルに変え、保存もしない。
       Raw = "pwsh -NoLogo -NoProfile -NoExit -Command `"Set-PSReadLineOption -HistorySavePath '$history' -HistorySaveStyle SaveNothing; [Microsoft.PowerShell.PSConsoleReadLine]::ClearHistory()`"" },
    @{ Name = 'cmd-type-65001'; Cwd = $repo; Extra = @();
       Raw = 'cmd /c "chcp 65001 >nul & type docs\design\07-japanese.md"' },
    @{ Name = 'cmd-type-932'; Cwd = $repo; Extra = @();
       Raw = 'cmd /c "type docs\design\07-japanese.md"' },
    @{ Name = 'vim'; Cwd = $repo; Extra = @('--script', (Join-Path $scripts 'vim.hscript'), '--idle-timeout', '5000');
       # 読み取り専用。スワップファイルも、設定も、履歴のファイルも使わない。
       Args = @($vim, '-R', '-n', '-i', 'NONE', '-u', 'NONE', '--cmd', 'set encoding=utf-8', 'spike\RESULTS.md') }
)

foreach ($s in $samples) {
    if ($Only.Count -gt 0 -and $Only -notcontains $s.Name) { continue }
    Write-Host "=== $($s.Name) ($Backend) ==="
    if ($s.Before) { & $s.Before }
    $argv = $common + @('--label', $s.Name, '--cwd', $s.Cwd) + $s.Extra
    if ($s.Raw) { $argv += @('--raw-command', $s.Raw) } else { $argv += @('--') + $s.Args }
    & $rec @argv
    if ($LASTEXITCODE -ne 0) { Write-Host "失敗: $($s.Name)（終了コード $LASTEXITCODE）" }
}
