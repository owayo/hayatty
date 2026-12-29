# Hayatty デスクトップアプリと検証ツール

この Rust ワークスペースには Windows 版と macOS 版の本体（`crates/hayatty`）、端末コア（`crates/hayatty-vt`）、検証・計測ツールが入っている。ビルドとテストの手順は[開発ガイド](../docs/development.ja.md)にある。

`spike` は、開発当初に端末コアの試作を置いたときの名前である。当時の計測結果は次の 2 つの文書にある。

| 文書 | 内容 |
|---|---|
| [RESULTS.md](RESULTS.md) | 端末コアだけの計測（解析の速さ、履歴のメモリ、幅の変更）と、設計の見込みごとの判定 |
| [RESULTS-pty.md](RESULTS-pty.md) | Windows の疑似コンソール（ConPTY）の振る舞い、実際の出力の記録とその内訳、ほかの端末コアとの突き合わせ、疑似コンソールを通した速さ |

## 中身

| 場所 | 内容 |
|---|---|
| `crates/hayatty-vt` | 本体と検証ツールが使う、OS に依存しない端末コア |
| `crates/hayatty` | 自作コアを使うデスクトップ端末。`--check` で日本語、折り返し、圧縮した履歴を検証する。[Windows と Mac への導入手順](../README.md#インストール) |
| `tools/icons` | 2 枚の PNG から README 用の画像と Windows・Mac のアイコンを書き出す |
| `crates/hayatty-pty` | Windows の疑似コンソールの包み。OS 標準と、同梱できる版の両方を使える。振る舞いを調べる道具（`hayatty-ptyprobe`）と、計測用の子プロセス（`hayatty-emit`、`hayatty-ptychild`）を含む |
| `crates/hayatty-rec` | 端末の出力を記録する道具（`hayatty-rec`）と、記録の形式（`.hrec`） |
| `crates/hayatty-bench` | 計測のプログラム。記録を調べるコマンドと、ほかの端末コアとの差分テストを含む |
| `scripts/` | 記録をまとめて採るスクリプト、入力を自動で送る台本、機械が静かなときにだけ測るためのスクリプト |

`hayatty-vt` の部品と作りは、次のとおり。

| 部品 | 作り |
|---|---|
| パーサ | DEC 互換端末の状態機械。制御バイトまでを SIMD で探し、表示できる ASCII の連なりをまとめてセルへ書く |
| 画面 | 1 セル 8 バイトの固定幅の配列。行の並びは番号の輪で持ち、スクロールでセルを動かさない |
| 履歴 | 論理行（UTF-8 の文字列と、連長のスタイルの区間）を 64 KiB 前後のブロックに詰め、LZ4 で圧縮する。画面から出た行は、ASCII の連なりと全角文字の連なりごとに、まとめて文字列へ直す |
| 折り返し | 履歴は幅を変えても書き換えない。表示する行だけを、そのときの幅で折り返す |

対応するシーケンスは、計測と、採った記録に要る範囲に限っている。端末への問い合わせには応答を作り、呼び出し側が `Terminal::take_replies` で取り出す。実行しなかったシーケンスは、種類ごとに数える（`Terminal::unhandled`）。作っていないものは、RESULTS.md の「実装していないこと」と、RESULTS-pty.md の「作っていないこと」に並べた。

## 用意するもの

Rust と開発ツールの版はリポジトリ直下の [mise.toml](../mise.toml) で固定している。初回は[開発環境の準備](../docs/development.ja.md#動作環境)に従って `make setup` を実行する。依存するクレートは crates.io から取得する。

Windows 11（x64、MSVC）で試験した。macOS（Apple silicon）向けには、Windows から Clippy で検査した。Mac 実機ではまだ試験していない。`hayatty-pty` と、それを使う部分（記録、疑似コンソールを通した計測）は、Windows でだけ動く。

同梱版を試す場合は、[Directory.Packages.props](../packaging/Directory.Packages.props) に指定した版の Microsoft.Windows.Console.ConPTY を NuGet から取得する。x64 の `conpty.dll` と `OpenConsole.exe` を取り出し、`target/conpty-pkg/x64` に置く。`hayatty-pty` は、SHA-256 が所定の値と一致したファイルだけを読み込む。ファイルがなければ OS 標準の疑似コンソールだけを使う。

## ビルドと試験

リポジトリ直下で `make ci` を実行すると、整形の確認、Clippy、試験を順に行う。性能は測らない。以下のコマンドは `spike/` で実行する。

```powershell
mise exec -- cargo build --release --locked --workspace
mise exec -- cargo test --locked --workspace
mise exec -- cargo clippy --locked --workspace --all-targets -- -D warnings
```

`cargo test` は、`hayatty-vt` の試験と、alacritty_terminal との差分テストを実行する。行を文字列へ直す 2 つの方法（まとめて直す、1 セルずつ直す）が同じ履歴を作ることも、ここで確かめる。Windows では、疑似コンソールの下で `cmd.exe` と試験用の子プロセスを実際に動かす試験も実行する。

## 計測

```powershell
mise exec -- cargo run --release --locked -p hayatty-bench -- all
```

A から D までを順に測り、表を標準出力に書く。同じ内容の数値を `target/bench-data/results.json` にも書く。

| 記号 | 測るもの |
|---|---|
| A | 解析の速さ。alacritty_terminal と比べる |
| B | 履歴のメモリ |
| C | 幅の変更にかかる時間と、履歴の表示行を取り出す時間 |
| D | 行を足し続けたときの速さ |

RESULTS.md の計測では、12 分かかった。このときは、ほかのプログラムが CPU を使っていたので、負荷の小さい回を集めるために時間が延びている（A の入力 1 つにつき、最大で 4 分）。ほかのプログラムが動いていなければ、これより短く済む。

- 入力は、初回に作って `target/bench-data/` に置く。乱数の種を固定しているので、毎回同じバイト列になる
- B では、このワークスペースを別の出力先へ実際にビルドして、そのログを入力の 1 つに使う。ログにはこの機械のパスが入るので、`target/` の外へは書かない
- 計測中にほかのプロセスが使っていた CPU の割合を測り、表に書く

`all` の代わりに `a`、`b`、`c`、`d` を指定すると、1 つだけを測る。`--quick` を付けると、小さい規模で動作だけを確かめる。オプションの一覧は `--help` で出る。

RESULTS.md の A の表は、行を 1 セルずつ文字列へ直していた時点の値である。その後、まとめて直す方法（RESULTS.md の「対策 1 の検証」）を既定にした。A の表と同じ条件で測り直すときは、`--convert per-cell` を付ける。

対策の前後を同じ実行の中で比べる計測は、`all` とは別のコマンドにしてある。

```powershell
mise exec -- cargo run --release --locked -p hayatty-bench -- e
```

`e` に関係するコマンドとオプションは、次のとおり。

| 指定 | 内容 |
|---|---|
| `e-micro` | 端末を通さずに、行を履歴へ渡す処理だけの時間を測る。計測の入力に無い種類の行（キリル文字、罫線、絵文字、色の付いた日本語など）も測る |
| `--only INPUT` | 入力を 1 つに絞る（`ascii`、`japanese`、`sgr`、`scroll`） |
| `--pin-threads apart` | 解析のスレッドと圧縮のスレッドを、別々のコアに固定する。`same-core` を指定すると、同じコアの 2 つの論理 CPU に固定する。Windows でだけ働く |
| `--priority normal` | プロセスの優先度を上げずに測る。既定（`high`）では、ほかのプロセスに割り込まれにくいように優先度を上げる。製品は優先度を上げないので、スレッドの置き場所を調べるときに使う |
| `--max-rounds N`、`--max-secs SECS` | 負荷の小さい巡を集めるために測る回数と、待つ秒数の上限を変える |

結果は `target/bench-data/results-e.json` にも出る。

libghostty-vt を比較に加える方法は、RESULTS.md の「libghostty-vt との比較」に書いた。

## 記録と、疑似コンソールの計測

端末の出力を記録して、調べる。結果と読み方は RESULTS-pty.md にある。

```powershell
mise exec -- cargo build --release --locked --workspace
pwsh -NoProfile -File scripts/record-samples.ps1 -Backend inbox
mise exec -- cargo run --release --locked -p hayatty-bench -- census
mise exec -- cargo run --release --locked -p hayatty-bench -- diff
```

| コマンド | 内容 |
|---|---|
| `hayatty-rec record --unattended [オプション] -- <プログラム> [引数...]` | 表示を持たずに、プログラムを疑似コンソールの下で動かして記録する。`--script` で、入力を自動で送る台本を渡せる。`--backend bundled` で、同梱できる版の疑似コンソールを使う |
| `hayatty-rec info <記録>`、`hayatty-rec dump <記録>` | 記録の見出しと、出来事の一覧を出す。出力の中身は出さない |
| `hayatty-bench census [記録...]` | 記録の内訳を数える。制御シーケンスの種類ごとの件数と、端末コアがそれをどう扱ったか |
| `hayatty-bench diff [記録...]` | 記録を hayatty-vt と alacritty_terminal に流して、画面と履歴を比べる。`--core head` を付けると、この回の変更の前のコアの動きを再現して比べる。同期出力の枠の中で比べた時点は、別に数える |
| `hayatty-bench replay [記録...]` | 記録を、待ち時間を入れずに流して、解析の速さを測る |
| `hayatty-bench pty --input <入力> --plan <組>` | 疑似コンソールを通した速さを測る。読んで捨てる段、解釈まで行う段、端末コアだけの段を、同じ巡の中で測る |
| `hayatty-bench pty --input <入力> --fidelity-only` | 時間を測らずに、疑似コンソールが届けた出力が元と同じかだけを確かめる |
| `hayatty-bench pty-loss` | 子プロセスがすぐ終わる場合に、終わりぎわの出力が欠けないかを確かめる |
| `hayatty-ptyprobe` | 疑似コンソールの振る舞い（問い合わせの行き先、応答の順、コードページ、文字の幅、終わり方）を調べて、表にする |

`census` と `diff` は、記録を組に分けて、組ごとに別々に集計する。引数を省くと、組は 2 つになる。既定の場所の直下にある記録が「基本の操作」、その下の `agent-cli` の直下にある記録が「エージェント CLI」である。組を自分で決めるときは、`--group 名前=場所` を、組の数だけ書く。ファイルやディレクトリをそのまま引数に書くと、まとめて 1 つの組になる。

記録には、画面に出た内容がそのまま入る。記録の置き場所は、既定ではリポジトリの外の `C:\temp\hayatty-recordings` である。記録の中身を、文書や、リポジトリの中のファイルに書かないこと。

記録を比較に使う前に、`hayatty-rec info <記録>` で末尾の状態を確かめる。「出力を読み切った」はパイプの終端まで読んだことを示す。「抜けがある」と併記されていれば、記録には残っていない部分がある。`gap` の行に区間数、抜けた出来事の数、出力のバイト数が出る。

書き込みが追いつかなかった場合と、終了処理で保持する出力が 64 MiB を超えた場合に、抜けが生じる。読み取りに失敗した場合は、それまでの記録を残し、終了理由を `recorder-error` とする。通常は終了コード 2 を返す。台本が先に打ち切っていた場合は、終了コード 3 を優先する。

エージェント CLI（Codex）の記録は、別のスクリプトで採る。利用者のアカウントで質問を送り、Codex が自分で常駐プロセスを入れることもある。実行の前に、スクリプトの先頭の注意を読むこと。

```powershell
pwsh -NoProfile -File scripts/record-agent-cli.ps1 -Backend bundled
```

台本（`scripts/rec/*.hscript`）には、1 行に 1 つの手順を書く。待つ手順は、時間切れのときの動きで 2 通りに分かれる。

| 手順 | 時間切れのとき |
|---|---|
| `wait-quiet`、`wait-text` | 先へ進む |
| `expect`、`expect-gone` | 記録を打ち切る |

確認の問いかけ（信頼するか、許可するか、更新するか）が出る可能性があるときは、入力の前に `expect` で入力待ちの状態を確かめる。待つだけの手順で組むと、問いかけに台本の入力が届く。

`forbid "<文字列>"` で指定した文字列を画面に見つけると、以後は台本の入力も問い合わせへの応答も送らず、記録を打ち切る。終了コードは 3 で、その時点の画面が `.screen.txt` に残る。検査は出力を画面に反映するたびに行う。1 回の読み取りの中で現れて消えた文字列や、3 行以上にまたがる文字列は見つからない。手順と制約の一覧は `crates/hayatty-rec/src/script.rs` の先頭にある。

速さを測るコマンドは、ほかのプロセスが CPU を使っていると、値が小さく出る。`scripts/measure-pty.ps1`、`scripts/measure-replay.ps1`、`scripts/before-after.ps1` は、機械が静かになるのを待ってから測り、負荷の小さかった結果だけを残す。測っている間は `target/MEASURING` を置く。

速さの計測は、次のスクリプトでまとめて実行できる。結果のファイルがあるものは飛ばすので、途中で止めても同じ操作で続けられる。機械をほかに使っていないときに実行し、測っている間は機械に触らない。

libghostty-vt も比べるときは `-Ghostty` を付ける。ほかのプロセスが CPU を使ってよい割合は `-MaxLoad` で指定する。既定の上限は 0.06 で、RESULTS-pty.md の計測では 0.08 にした。

```powershell
pwsh -NoProfile -File scripts/resume-measurements.ps1
```

測るものと順、条件、結果の置き場所は、RESULTS-pty.md の「計測のやり直し方」に書いた。

## 計測で作られるファイル

どれも `target/` の下にあり、Git の管理に入らない。`cargo clean` で消える。

| 場所 | 内容 |
|---|---|
| `target/bench-data/*-v1-*.bin` | 作った入力（4 種類、各 64 MiB） |
| `target/bench-data/buildlog-v1.bin` | 取り込んだビルドログ |
| `target/bench-data/results.json` | 計測の結果（`e` は `results-e.json`、`e-micro` は `results-e-micro.json`） |
| `target/pty-data/` | 記録の内訳、突き合わせ、疑似コンソールを通した計測の結果。疑似コンソールが届けたバイト列（`captured/`）と、計測の入力（`inputs/`）も、ここに置く |
| `target/conpty-pkg/` | 同梱できる版の疑似コンソール |
| `target/frozen/` | 端末コアを変える前のソースで作った実行ファイル。前後の速さを比べる相手にする。`hayatty-bench-d407bd6.exe`（この回の変更の前）と、`hayatty-bench-a2c4232.exe`（行が次へ続く印の決まりを変える直前）。作り直し方は、RESULTS-pty.md の「計測のやり直し方」 |
| `target/pty-tools/` | 計測に使う実行ファイルの写し。計測の途中でビルドし直しても、測っている実行ファイルが変わらないようにする |
| `target/rec-build-*` | 記録を採るときに、このワークスペースをビルドする出力先 |
