# エージェント CLI（Codex）の記録を採る。ツールを使わない質問と、ファイルを読むだけの質問しか送らない。
#
# 使い方（spike のディレクトリで）:
#   pwsh -NoProfile -File scripts/record-agent-cli.ps1 -Backend bundled
#   pwsh -NoProfile -File scripts/record-agent-cli.ps1 -Backend inbox -Only codex-chat
#
# 知っておくこと:
# - 利用者の Codex のアカウントで、質問を 10 個ほど送る（1 回の実行につき）。
# - Codex は、読み取り専用（-s read-only -a never）で起動する。ファイルを書けず、実行の許可を求める
#   問いかけも出ない。
# - 更新の確認は切る（-c check_for_update_on_startup=false）。切らないと、始まりに「いま更新するか」の
#   選択が出ることがあり、台本の入力がそこへ届く。
# - 台本は、想定と違う画面を見つけると、何も送らずに記録を打ち切る（hayatty-rec の終了コード 3）。
#   打ち切りが出たら、このスクリプトも残りを実行せずに止まる。
# - 作業用のフォルダ（-Sandbox）は、Codex が信頼済みのフォルダの下にする。信頼するかの問いかけが
#   出た場合、台本は答えずに打ち切る。
# - 記録は、リポジトリの外（既定は C:\temp\hayatty-recordings\agent-cli）に置く。出力には、画面に出た
#   内容がそのまま入る。
# - Codex の対話画面は、常駐プロセス（app-server）を自分で入れて起動する。新しい版があれば、自分で
#   ダウンロードして入れ替える（2026-12-18 に、0.178.0 で起きた。約 400 MB）。対話なしの実行
#   （codex exec）では起きなかった。止めるコマンドは `codex app-server daemon stop` である。対話画面
#   には `--no-daemon` があるが、これで避けられるかは確かめていない。
# - 利用者の Codex の設定にあるフック（Stop フックなど）は、作業用のフォルダでも動く。見本の
#   プロジェクトは、clippy と fmt を通してある。通らないと、フックが失敗して、Codex がもう 1 回動く。
# - 質問は、Codex の記録の一覧（codex resume）に残る。
#
# Claude Code の記録は、まだ無い。この機械の CLI がログインしていなかったので、画面の出方を確かめて
# いない。台本は、画面を確かめてから足す。
param(
    [ValidateSet('inbox', 'bundled')] [string] $Backend = 'bundled',
    [string] $OutDir = 'C:\temp\hayatty-recordings\agent-cli',
    [string] $Sandbox = 'C:\temp\hayatty-rec-sandbox',
    [string] $Recorder = '',
    [ValidateSet('low', 'medium', 'high')] [string] $Effort = 'low',
    [string[]] $Only = @()
)

$ErrorActionPreference = 'Stop'
# `-File` で呼ぶと、コンマで区切った名前が 1 つの文字列として届く。分けておく。
$Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$spike = Split-Path -Parent $PSScriptRoot
$scripts = Join-Path $PSScriptRoot 'rec'
if (-not $Recorder) { $Recorder = Join-Path $spike 'target\release\hayatty-rec.exe' }
if (-not (Test-Path $Recorder)) { throw "先にリポジトリ直下で mise exec -- make release を実行してください。見つからないファイルは $Recorder です。" }

$codex = (Get-Command codex -ErrorAction Stop).Source
& $codex login status *> $null
if ($LASTEXITCODE -ne 0) { throw 'Codex がログインしていない。codex login を、利用者が自分で実行すること。' }

# 見本のプロジェクトを、作業用のフォルダへ写す。Codex は、このフォルダの中で動く。
$sample = Join-Path $scripts 'sample-project'
New-Item -ItemType Directory -Force -Path (Join-Path $Sandbox 'src'), (Join-Path $Sandbox 'data') | Out-Null
foreach ($f in 'README.md', 'Cargo.toml', 'src\main.rs', 'data\sample.txt') {
    Copy-Item (Join-Path $sample $f) (Join-Path $Sandbox $f) -Force
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$common = @('record', '--unattended', '--backend', $Backend, '--out-dir', $OutDir, '--cwd', $Sandbox,
    '--conpty-dir', (Join-Path $spike 'target\conpty-pkg\x64'), '--max-duration', '2400000')
# このスクリプトを、ほかのアプリ（Claude のデスクトップアプリなど）の中から呼んだ場合に、そのアプリが
# 置いた変数を子プロセスへ渡さない。`CLAUDE_CODE_` で始まる変数は、記録の道具が自分で取り除く。
foreach ($name in 'ANTHROPIC_BASE_URL', 'CLAUDE_AGENT_SDK_MCP_NO_PREFIX', 'CLAUDE_AGENT_SDK_VERSION', 'CLAUDE_PID',
    'CLAUDE_PREVIEW_CLASSIFIER_FLOOR', 'DISABLE_MICROCOMPACT', 'MCP_CONNECTION_NONBLOCKING',
    'MCP_SERVER_CONNECTION_BATCH_SIZE') {
    $common += @('--unset', $name)
}

$quiet = @('-c', "model_reasoning_effort=$Effort", '-c', 'check_for_update_on_startup=false')
$readOnly = @('-s', 'read-only', '-a', 'never')
$sessions = @(
    # 代替画面を使う、ふつうの対話画面。質問 6 個と、画面の大きさの変更。
    @{ Name = 'codex-chat'; Cols = 120; Rows = 40; Script = 'codex-chat.hscript';
       Args = @($codex) + $readOnly + $quiet },
    # 代替画面を使わない形。答えが、端末の履歴へ流れる。質問 3 個。
    @{ Name = 'codex-inline'; Cols = 100; Rows = 30; Script = 'codex-inline.hscript';
       Args = @($codex) + $readOnly + $quiet + @('--no-alt-screen') },
    # 対話画面を持たない実行。質問 1 個。
    @{ Name = 'codex-exec'; Cols = 120; Rows = 40; Script = $null;
       Args = @($codex, 'exec', '-s', 'read-only', '--skip-git-repo-check') + $quiet +
           @('ツールを使わずに答えてください。端末の代替画面とは何かを、日本語の表と箇条書きで、20 行ほどで説明してください。') }
)

foreach ($s in $sessions) {
    if ($Only.Count -gt 0 -and $Only -notcontains $s.Name) { continue }
    Write-Host "=== $($s.Name) ($Backend) ==="
    $argv = $common + @('--label', $s.Name, '--cols', "$($s.Cols)", '--rows', "$($s.Rows)")
    if ($s.Script) { $argv += @('--script', (Join-Path $scripts $s.Script), '--idle-timeout', '8000') }
    $argv += @('--') + $s.Args
    & $Recorder @argv
    if ($LASTEXITCODE -eq 3) {
        Write-Host '台本が記録を打ち切った。想定と違う画面が出ている。画面の写し（.screen.txt）で原因を確かめること。残りは実行しない。'
        exit 3
    }
    if ($LASTEXITCODE -ne 0) {
        Write-Host "失敗: $($s.Name)（終了コード $LASTEXITCODE）。残りは実行しない。"
        exit $LASTEXITCODE
    }
}
