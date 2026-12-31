# Hayatty の開発

[README](../README.md) · [English](development.md)

## 動作環境

| 対象 | ビルドに必要なツール |
|---|---|
| Windows x64 | MSVC の C++ ビルドツールと Windows SDK |
| macOS（Apple silicon のみ） | Xcode Command Line Tools |

[mise](https://mise.jdx.dev/) を使って [mise.toml](../mise.toml) に指定した版のツールを用意します。ConPTY の操作と端末出力の記録には Windows が必要です。

CI とリリースでは [mise.lock](../mise.lock) に記録されたツールを使います。ツールの版を変更したときは、リポジトリ直下で `mise lock -p windows-x64 -p macos-arm64 -p linux-x64` を実行し、更新したロックファイルもコミットしてください。

## インストール

初回は [mise.toml](../mise.toml) の内容を確認し、リポジトリ直下で `mise trust` を実行します。次に、使っている OS に合わせて下のコマンドを実行します。

| OS | コマンド | インストール先 |
|---|---|---|
| Windows x64（PowerShell） | `.\install.bat` | `%LOCALAPPDATA%\Programs\Hayatty\hayatty.exe` |
| macOS（Apple silicon） | `./install.sh` | `/Applications/Hayatty.app` |

どちらのスクリプトも `mise install` と `mise exec -- make install` を実行します。アプリをビルドし、インストール先で `--check` を実行します。更新するときも同じコマンドを使います。PATH は変更しません。

Windows の `install.bat`、`make install`、`make dev` は、更新直前にインストール先の `hayatty.exe` をすべて強制終了します。画面のない MCP 中継も対象です。**作業中のシェルも終了するので、作業を保存してから実行してください。** 更新対象の Hayatty で実行するとインストーラー自身が終了してしまうため、別のターミナルから実行します。別の場所にある Hayatty は終了しません。`make verify-install` でも実行中のプロセスは終了しません。

Mac で更新や削除の対象が使用中の場合、インストーラーは処理を中断します。作業を保存し、対象の Hayatty とその MCP サーバーを使うクライアントを終了してから、別のターミナルで再実行してください。

既定の場所にインストールすると、検証後に新しいアプリを開きます。以前の既定の場所（`~/Applications`）にこのインストーラーで導入したコピーがあれば、使用中でないことを確認して移行後に取り除きます。

Mac でローカル版の更新後も同じ証明書を使うには、`security find-identity -v -p codesigning` で証明書を選び、`git config --local hayatty.codesignIdentity "<証明書のハッシュ値>"` を一度実行します。署名を切り替えたときは、macOS でアクセス権の再許可が必要になることがあります。

この設定は、この作業コピーから `/Applications` にインストールするときだけ使います。指定した証明書で署名できない場合は更新を中止します。`git config --local --unset hayatty.codesignIdentity` で既定のアドホック署名に戻せます。

`install.bat` はリリース版と同じインストーラーを使い、スタートメニューに Hayatty を登録します。デスクトップのショートカットは初回はオンで、更新時には前回の選択を引き継ぎます。手元でビルドするときは `mise exec -- make install DESKTOP_SHORTCUT=0` で省略でき、`1` で再び作成できます。

保存先を変えるには、各コマンドで同じ `INSTALL_DIR` を指定してください。例えば、mise の準備が済んでいれば、Git の管理外にあるビルド用フォルダで導入から削除までを試せます。

```bash
mise exec -- make install INSTALL_DIR="spike/target/local bin"
mise exec -- make verify-install INSTALL_DIR="spike/target/local bin"
mise exec -- make uninstall INSTALL_DIR="spike/target/local bin"
```

別の `INSTALL_DIR` を指定した Windows 版は、ショートカットや「インストールされているアプリ」への登録を省きます。この場合と Mac へのローカル導入では、インストール先に SHA-256 を記録します。照合できないファイルは上書きも削除もしません。更新後の検証に失敗した場合は、元の実行ファイルを復元します。

Windows でソースから導入するときや、導入テスト、配布物の作成では、初回に NuGet から `Microsoft.Windows.Console.ConPTY` を取得します。版と SHA-256 は [packaging/Directory.Packages.props](../packaging/Directory.Packages.props) にあります。オフラインでビルドする場合は、その版の `microsoft.windows.console.conpty.<バージョン>.nupkg` を `spike/target/conpty-pkg/` に置きます。`packaging/conpty.ps1` はパッケージと x64 の DLL・EXE の SHA-256 および両ファイルの Microsoft 署名を照合し、MIT ライセンスと一緒にセットアップ EXE と ZIP に入れます。

通常の依存更新で ConPTY も対象になります。ConPTY だけを確認するには、リポジトリのルートで `mise exec -- depup --nuget --dry-run --diff` を実行します。適用するには `mise exec -- depup --nuget` を実行します。公開期間を満たす安定版があれば、`PackageVersion` の `Version` と depup 独自の `DepupSha256` の3行が一緒に更新されます。`.` はパッケージ全体、残りの2行はその中のファイルです。変更後はライセンスとパスを確認し、`make test-install` で本体が新しいファイルを受け入れることを確認してください。OpenConsole の起動のしかたは公開されていないため、同じ版の [microsoft/terminal](https://github.com/microsoft/terminal) にある `src/winconpty/winconpty.cpp` と [launch.rs](../spike/crates/hayatty-pty/src/launch.rs) を見比べます。最後に、[端末を並べて長く動かす道具](#windows-で端末を並べて長く動かす)で新しい版を 60 分動かします。NuGet 対応の depup は初回に mise がソースからビルドします。

インストーラーの **右クリックに「Hayatty で開く」を追加** は初回はオンです。インストール後も「設定」で変更でき、更新時にはその選択を引き継ぎます。ローカルでは `mise exec -- make install EXPLORER_MENU=0` でオフに、`1` でオンにできます。

## 開発

初回は `make setup` を実行します。`make ci` で整形の確認、Clippy、テストを実行できます。シェルで mise を有効にしていない場合は、コマンドの先頭に `mise exec --` を付けてください。

`main` への push と `main` 向けの PR では、ルートの README と `docs/` だけの変更なら CI を省きます。ただし、[技術選定の記録](adr/12-decisions.md)を変えた場合は、見出しと一覧を照合するテストがあるため CI を実行します。

PR に push すると、その PR の古い実行は取り消されます。`main` では push ごとに Ubuntu と Windows の結果が残ります。macOS のジョブは、実行中の 1 つと、待っている中で最も新しい 1 つだけを残します。

Ubuntu では `make ci-linux` でワークスペース全体の書式を確認し、`hayatty` を除く端末コアや検証ツールで Clippy とテストを実行します。本体には `make check-targets` で Windows と macOS に向けた Clippy だけをかけ、片方の OS のコードだけにある間違いを macOS のランナーを待たずに見つけます。C と C++ のコード、リンク、実行時の動作は確かめません。Windows x64 と Apple silicon では、本体のビルド、OS 固有のテスト、インストールの確認を行います。macOS では [1 台のランナー](adr/0148-macos-ci.md)で検査からアンインストールまで順に実行します。

初回ビルドでは[絵文字の検索辞書](../spike/crates/hayatty/build/emoji.rs)をダウンロードし、SHA-256 を照合してから `$CARGO_HOME/hayatty/emoji` に保存します。保存先は `HAYATTY_EMOJI_CACHE` で変更できます。検索時の通信はありません。

| コマンド | 内容 |
|---|---|
| `make setup` | mise で開発ツールを導入し、依存するクレートを取得する |
| `make build` | デバッグ用にビルドする |
| `make release` | リリース用にビルドする |
| `make icons` | README、Windows、macOS 用のアイコンを書き出す |
| `make run` | デバッグ版を直接実行する（引数は `ARGS="..."` で指定） |
| `make measure-ui` | リリース版で起動・入力・描画・待機中の負荷を測り、JSON に保存する |
| `make compare-builds ARGS="<前> <後>"` | 2 つのコミットまたは実行ファイルを `make measure-ui` と同じ計測で交互に測る |
| `make test-compare-builds` | 交互に測るスクリプトの順序、取り直し、集計を、ウィンドウを開かずに確かめる |
| `make compare-ghostty` | macOS で Hayatty と Ghostty のログ処理速度を比較する |
| `make compare-ghostty-resources` | macOS で Hayatty と Ghostty のメモリ使用量と CPU 負荷を比較する |
| `make installer` | `dist` にインストーラーとポータブル版を作成する |
| `make install` | リリース版のアプリを `INSTALL_DIR` に入れて検証する |
| `make dev` | デバッグ版のアプリを `INSTALL_DIR` に入れて検証する |
| `make verify-install` | インストール済みのアプリをビルドし直さずに検証する |
| `make test-install` | 一時フォルダで新規導入、更新、削除を試す |
| `make uninstall` | 導入したアプリを `INSTALL_DIR` から削除する |
| `make test` | テストを実行する |
| `make lint` | Clippy の警告をエラーとして扱う |
| `make fmt` | コードを整形してファイルを書き換える |
| `make fmt-check` | ファイルを変更せずに整形を確認する |
| `make check` | 整形を確認して Clippy を実行する |
| `make ci` | Windows または macOS で本体を含む検査とテストを実行する |
| `make check-targets` | 本体に Windows と macOS に向けた Clippy をかける（`rustup target add` で両方のターゲットを追加しておく） |
| `make ci-linux` | 全体の書式と Linux で動く共通コードを検査し、本体に両方の OS に向けた Clippy をかける |
| `make help` | コマンドの一覧を表示する |

`make release` は手元にアプリと検証ツールを作ります。`make installer` は Windows でユーザーごとのセットアップ EXE（NSIS）と ZIP、Mac で arm64 の DMG（推奨）、PKG、Hayatty.app を含む tar.gz を作ります。

Windows の実行ファイルには C ランタイムを組み込み、Visual C++ 再頒布可能パッケージが入っていない PC でも起動するようにしています。指定は [.cargo/config.toml](../.cargo/config.toml) にあり、Cargo をリポジトリの中で動かしたときに効きます。環境変数 `RUSTFLAGS` があると Cargo はこの指定を使わないので、外してからビルドしてください。

`make install`、`make dev`、`make verify-install`、`make installer`、`make store` は、Windows では実行ファイルと DLL が必要とする DLL を調べ、[Hayatty が使う Windows の DLL の一覧](../packaging/imports.ps1)に無いものがあれば止まります。必要な DLL の名前は、リポジトリ直下の PowerShell で次のように表示できます。`VCRUNTIME140.dll` が出なければ、組み込めています。

```powershell
. .\packaging\imports.ps1
Get-HayattyImport "$env:LOCALAPPDATA\Programs\Hayatty\hayatty.exe"
```

OS の DLL を新しく使うときは、上の一覧に足してください。MCP の中継（`hayatty --mcp`）が使わない DLL は、[build.rs](../spike/crates/hayatty/build.rs) の `delay_load` の一覧にも足し、最初に使うときに読み込ませます。こちらに足せるのは、Windows に必ず含まれる DLL だけです。

GitHub Actions の [Release](../.github/workflows/release.yml) では、`dry_run` は既定でオフです。`main` でそのまま実行すると、版更新コミットと注釈付きタグをまとめて push し、そのタグから Windows 版と Mac 版をビルドします。検証に成功すると配布ファイルと SHA256SUMS を公開します。ビルドや検証に失敗しても、コミットとタグは残ります。

正式版を公開すると、[Update Homebrew](../.github/workflows/homebrew.yml) が Microsoft Store への提出と並行して [Homebrew の Cask](https://github.com/owayo/homebrew-hayatty/blob/main/Casks/hayatty.rb) を更新します。公開した DMG の SHA-256 が同じ版の `SHA256SUMS` と一致したときだけ、版とハッシュをまとめて変更します。`dry_run` では更新しません。

公開直後に確認が失敗したら、同じ実行の **失敗したジョブだけ** を再実行してください。同じタグの正式版があれば、再公開せず、配布ファイル 5 点と SHA256SUMS の名前と SHA-256 をビルドの成果物と照合します。欠落や不一致があるときは、公開済みのファイルを変更せずに停止します。

Homebrew だけを復旧するときは、`main` で `gh workflow run homebrew.yml --ref main` を実行します。最新の正式版と一致すれば、コミットを作らずに `git push --dry-run` で書き込み権限を確認します。同じ版のハッシュが変わった場合や Cask の方が新しい場合は停止します。`make test-homebrew` で、公開の再試行と Cask の更新処理を検査できます。

`owayo/homebrew-hayatty` 専用のデプロイキーは、`main` だけに許可した `Homebrew` 環境で使います。鍵を取得できないと、チェックアウト前に停止します。手動実行だけ成功する場合は、[Release](../.github/workflows/release.yml) の `homebrew` ジョブが[配布先のワークフロー](../.github/workflows/homebrew.yml)に鍵を渡しているか確認してください。

**公開せずに検証する場合は、実行前に `dry_run` にチェックを入れてください。** コミット、タグ、Release を作成せずに両 OS のインストーラーを検証します。成果物は実行結果からダウンロードできます。

Windows のセットアップと Mac の PKG は未署名です。Mac のアプリにはアドホック署名を付けます。公証は行いません。

## 動作確認

### Ghostty との速度比較

Apple silicon の Mac で `/Applications/Ghostty.app` と約 650 MB の一時領域を用意します。初回の `make setup` が終わり、ほかの処理が落ち着いてから、リポジトリ直下で次のコマンドを実行してください。

```bash
make compare-ghostty
```

[検証スクリプト](../scripts/compare-ghostty.py)は、リリースビルドの Hayatty を一時フォルダに作ります。普段のアプリや設定は変更しません。Hayatty → Ghostty → Ghostty → Hayatty の順に専用ウィンドウが開くので、測定中はそのまま最前面に置いてください。

- [入力生成器](../spike/crates/hayatty-bench/examples/throughput-inputs.rs)で 4 種類のログを作り、各アプリの起動後に種類ごとに先頭 10 万行を流してから、順番を変えながら各 3 回測ります。
- `/bin/cat` の起動直前から、出力後のカーソル位置の問い合わせ（`CSI 6 n`）に端末が 40 行 1 列と返すまでを測ります。1 MB は 100 万バイトです。
- 同じ順番の試行を対にします。どちらかが開始時か終了時に背面にあれば、両方を除きます。速度比は Hayatty の中央値を Ghostty の中央値で割った値です。

全試行のデータは既定で `spike/target/throughput-*.json` に残ります。README の表は次のコマンドで再集計できます。

```bash
/usr/bin/python3 -I scripts/compare-ghostty.py --report docs/benchmarks/throughput-2026-12-28.json
```

### メモリ使用量と CPU 負荷の比較

速度比較と同じ環境で `make compare-ghostty-resources` を単独で実行します。各アプリを 4 回ずつ新しいプロセスで起動し、組ごとにどちらを先に起動するかを入れ替えます。1 ウィンドウ、1 タブでカーソルを隠し、各組で以下の順に測ります。

1. 画面を消して 1 秒待ち、約 5 秒間の CPU 使用率と 1 秒あたりの割り込み起床回数、待機終了時のメモリ使用量を記録します。
2. ASCII ログの先頭 10 万行を流し、画面のバッファが落ち着くのを待ってメモリ使用量を記録します。
3. 4 種類のログを順番を変えながら 3 周、計約 1.8 GB を 1 回の `cat` で続けて流します。開始前からカーソル位置の応答直後までの CPU 使用率と CPU 時間を測り、同じように待ってからメモリ使用量を記録します。
4. 1 セルごとに色が違う虹色の動画を毎秒 30 コマで 3 秒間表示し、CPU 使用率を測ります。上半分のブロック `▀` に 24 ビットの前景色と背景色を付けて、毎回すべてのセルを書き換えます。
5. 背景色の付いた 6 色の差分を毎秒 60 行で 3 秒間流し、CPU 使用率を測ります。
6. 緑の文字が上から落ちる画面を毎秒 30 コマで 3 秒間表示し、CPU 使用率を測ります。半角カタカナ、数字、記号を使い、前のコマから変わったセルだけを書きます。

[計測用のプログラム](../scripts/terminal-usage.c)が macOS の `proc_pid_rusage` で端末プロセスのカウンターを読みます。メモリは各時点の物理フットプリント（`ri_phys_footprint`）です。CPU 時間はユーザー時間とシステム時間の合計で、これを経過時間で割った値が CPU 使用率です。`cat`、計測用プロセス、WindowServer は含めません。Ghostty は GPU で描くので、その負荷もこの値には出ません。

手順 4 以降は、端末が前のコマや行を処理してから次を送ります。`Rainbow video frames/s` と `Falling letters frames/s` が 30 を、`Scrolling diff lines/s` が 60 を大きく下回ったら、その端末は追いついていないので、CPU 使用率だけでは比べられません。どれも出力を処理した速さです。別のスレッドで描く端末は途中のコマを省くことがあり、30 でもすべてのコマが表示されたとは限りません。

出力の後のメモリは、余った画面のバッファが解放されてから読みます。Hayatty の最後の描画の後も、macOS の Core Animation は 2 枚を余分に持ち、1〜45 秒後に解放します。そこで、出力が終わって 2 秒たってから `vmmap` でバッファを数え、1 枚以下になるまで待ちます。60 秒たっても減らなければ、そのまま読みます。

Ghostty は、ウィンドウが見えている間は自分のバッファを 3 枚持ち続けるので、2 秒後に読みます。待った秒数は結果の JSON の `settled_seconds` に、Hayatty を読む直前の枚数は `settled_buffers` に残ります。`vmmap` が失敗したときと、macOS がバッファに別の名前を付けているときは、枚数を 0 としてすぐに読みます。1 枚以外で終わった回があれば、表の行名に `Hayatty buffers unsettled in 1/4` のように回数を付けます。

どちらかのアプリが区間の開始時や終了時、メモリの測定時のいずれかに背面にあれば、その組を全指標から除きます。全試行は既定で `spike/target/resources-*.json` に保存されます。README の表は次のコマンドで再集計できます。

```bash
/usr/bin/python3 -I scripts/compare-ghostty.py --report docs/benchmarks/resources-2026-12-28.json
```

### インストールしたコアを確かめる

PowerShell では `& "$env:LOCALAPPDATA\Programs\Hayatty\hayatty.exe" --check | Out-Host`、Mac は `/Applications/Hayatty.app/Contents/MacOS/hayatty --check` で確認できます。リポジトリ直下なら両方の OS で次のコマンドが使えます。

```bash
mise exec -- make verify-install
```

`--check` は試験用のデータをコアに渡し、`A日本語B` が 8 セルに収まること、折り返した行に余分な空白や改行が入らないこと、幅を変えた後も圧縮した履歴から元の行を取り出せることを確かめます。3 行とも `OK` なら終了コードは 0 です。検証に失敗すると 1 を返します。記録や性能計測は行いません。

既定の場所から削除するには `mise exec -- make uninstall` を実行します。

### コピーした文字列を確かめる

```bash
mise exec -- cargo test --locked --manifest-path spike/Cargo.toml -p hayatty-vt --test softwrap_copy
```

[コピーのテスト](../spike/crates/hayatty-vt/tests/softwrap_copy.rs)では、端末が折り返した位置に改行が入らないことを確かめます。画面にある間、履歴に移った後、端末の幅を変えた後に同じコマンドを取り出します。

例えば、幅 80 桁の端末で半角の `x` に続けて全角の日本語を書くと、右端に 1 セル余り、次の文字は次の行に移ります。この行をコピーしても、余分な空白や改行が入らないことを確かめます。

### 編集操作の結果を比べる

```bash
mise exec -- cargo test --locked --manifest-path spike/Cargo.toml -p hayatty-bench --test editing_differential
```

[差分テスト](../spike/crates/hayatty-bench/tests/editing_differential.rs)では、Hayatty と Alacritty に同じ入力を与えます。想定外の違いがあればテストは失敗します。どちらのテストも試験用に作ったデータで動きます。

### Windows Terminal と比べる

README の比較では、ほかの Windows Terminal を終了し、同梱版 ConPTY の Hayatty と Windows Terminal を 1 つずつ前面で開きました。両方とも 120 列 × 40 行です。Windows Terminal は `wt.exe -w new --size 120,40` で起動し、各回で先に開く端末を交互に変えました。

[書き込みプログラム](../scripts/console-usage.cs)の起動処理を Windows Terminal にも対応させ、同じ合成ログを 64 KiB ずつ同期書き込みしました。速度は最後の書き込みが戻るまでを測り、CPU とメモリは各端末の本体と専用の `OpenConsole.exe` の値を合計しました。

[各回の値](benchmarks/windows-terminal-2026-12-28.json) · [計測条件と操作試験の結果](https://github.com/owayo/hayatty/issues/575#issuecomment-8142379534)

### Windows のコマンドプロンプトと比べる

Windows 11 x64 で `make compare-cmd` を実行します。計測中はウィンドウを操作せず、前面に置いてください。全試行に数十分かかることがあります。従来の 3 構成を同じ入力で測るには、次のコマンドを使います。

```powershell
make compare-cmd ARGS="-Both -Rounds 5 -Megabytes 20 -MixedRepeats 1"
powershell.exe -NoProfile -File scripts/compare-cmd.ps1 -Report docs/benchmarks/cmd-conpty-2026-12-24.json
```

[スクリプト](../scripts/compare-cmd.ps1)は通常のリリースビルドの Hayatty と Windows の conhost.exe に、それぞれ cmd.exe を接続します。同じ[書き込みプログラム](../scripts/console-usage.cs)を使い、120 列 × 40 行、UTF-8、VT 出力で測ります。Hayatty の履歴は一時設定で 16 MiB に固定します。引数を付けなければ OS 標準の ConPTY、`-Bundled` では同梱版、`-Both` ではその両方をコマンドプロンプトと比較します。同梱版は配布時と同じ検証を通して一時ディレクトリに配置し、Hayatty が OpenConsole.exe を起動したことを確認します。

既定は 5 組です。約 5 秒の待機、ASCII 10 万行、各約 150 MB の ASCII・日本語・ANSI 色付き・ゲージ、4 種類を 3 巡する連続出力の順に測ります。組ごとに最初に起動する端末と、最初に出力するログを変えます。`-Megabytes` は 1〜150、`-MixedRepeats` は 1〜3 です。速度の終点は 64 KiB 単位の同期書き込みの完了です。ConPTY が問い合わせに応答する場合があるため、macOS のカーソル位置応答と同じ意味にはなりません。

CPU は 1 コアを 100% とし、メモリは各区間の約 2 秒後に取得します。専用バイト数はプロセス専用に確保したコミット量です。ワーキングセットは共有ページを含む常駐量で、合計には重複があり得ます。Hayatty 本体とそのコンソールホストの合計を、コマンドプロンプト側のコンソールホストと比べます。いずれも cmd.exe と書き込みプログラムは集計から除きます。区間の前後とメモリ取得時に全構成がそれぞれ前面にあった組だけを集計し、除外した試行も JSON に残します。

各回の結果は `spike/target/cmd-<日時>-<PID>.json` に保存されます。`-Report` は以前の 2 構成の結果（[履歴圧縮の変更前](benchmarks/cmd-2026-12-21.json)・[変更後](benchmarks/cmd-history-2026-12-21.json)）にも使えます。

### Windows でプロンプトが届くまでの時間を測る

新しいプロセスで毎回実行し、実体の追跡あり（`track`）と通常の起動（`normal`）を交互に比べます。引数は 1 または 20 です。OS 標準版で測り、次に `HAYATTY_CONPTY_DIR` に同梱版のフォルダーを指定して繰り返します。各セッションで作成開始から cmd の最初のプロンプトを受け取るまでの時間（µs）と、全セッションの起動後に計測プロセスが待機中の 2 秒間に使った CPU 時間（ms）、専用バイト数を出力します。描画と子プロセスの資源使用量は含みません。

```powershell
mise exec -- cargo build --locked --release --manifest-path spike/Cargo.toml -p hayatty-bench --example conpty_prompt
foreach ($n in 1, 20) {
    1..5 | ForEach-Object {
        ./spike/target/release/examples/conpty_prompt.exe track $n
        ./spike/target/release/examples/conpty_prompt.exe normal $n
    }
}
```

### Windows で端末を並べて長く動かす

ConPTY の版を更新したときと、PTY の処理を変えたときに実行します。端末 20 個を本体のタブと同じ入出力スレッドにつなぎ、番号つきの行を書き続けて、行の欠け・重複・順番、入力への応答、終了コードを確かめます。半分の端末は最後まで動かし、残りは開閉を繰り返します。途中で大きさを変え、端末の中で別のプロセスも動かします。出力は本体と同じように、短い時間ためてから受け取ります。受け取るはずの時刻から 1 秒を過ぎたら、異常とみなします。

```powershell
. ./packaging/conpty.ps1
New-HayattyConPty "$env:TEMP/hayatty-conpty" # 前に取り出したフォルダがあれば、先に消す
$env:HAYATTY_CONPTY_DIR = "$env:TEMP/hayatty-conpty" # 指定しなければ OS 標準で動かす
mise exec -- cargo build --locked --release --manifest-path spike/Cargo.toml -p hayatty-bench --example conpty_soak
./spike/target/release/examples/conpty_soak.exe quick
./spike/target/release/examples/conpty_soak.exe 60 > spike/target/conpty-soak.json
```

`quick` は 1 分以内に終わります。わざと起こした異常を見つけられるかを確かめた後、すべての動作を 30 秒で一巡します。長く動かすときは分数を指定します。続けて端末の数（既定は 20）と、1 端末が 1 秒間に書く量（KB、既定は 64）も指定できます。ConPTY の版を更新したときは 60 分動かしてください。端末を 2,500 回以上開くので、500 回に 1 回ほどしか起きない起動時の異常も見つけられます。

異常が 1 つでもあれば終了コード 1 で終わり、内容が標準エラー出力と JSON の `failures` に残ります。JSON の `opened` は開いた端末の数、`deaf` は入力が一度も処理されなかった端末の数、`ungreeted` は同梱版で始まりの問い合わせが届かなかった端末の数です。メモリ、ハンドル、スレッドは 1 分ごとに `samples` に記録し、増え続けた場合は異常とみなします。OpenConsole のメモリは、漏れがなくても数 GB 流すまでは増えます。そのため、始めの 2 倍を超えて増え続けた場合だけ異常とします。

入力の往復時間（`round_trips`）には、出力をためておく時間（最大で約 16 ミリ秒）も入ります。ほかのプロセスの負荷でも延びるので、比べるときは、`samples` のうち機械全体の CPU 使用率（`machine_cpu_percent`）が低い記録を使ってください。途中で止めても、子プロセスは残りません。

### PTY と描画の処理時間を分けて測る

Windows と macOS の両方で `make measure-pty` を使います。4 種類の合成ログを各約 150 MB、5 巡測り、結果を `spike/target/hayatty-pty-<時刻>-<PID>.json` に保存します。`HAYATTY_PTY_MB`（1〜150）と `HAYATTY_PTY_ROUNDS`（1〜100）で短縮できます。端末の操作は控えてください。Windows では OS 標準の ConPTY に接続した cmd.exe から hayatty-emit を実行します。macOS は /bin/cat の出力を、通知ごとに 1 回読む `single`、最大 64 回読み都度渡す `drain`、まとめて渡す `batch`、連続出力中に最大 32 回読み直す `retry`、さらに QoS を指定する `native` で比べます。キューの上限は共通です。

どの段階も 120 列 × 40 行で測ります。試行が終わるたびに端末の大きさを確かめ、違っていれば、その大きさを表示して止まります。結果は保存しません。Windows では、ウィンドウが画面に収まらない場合や、拡大率が標準の値（25% 刻み）でない場合に起こることがあります。

ウィンドウの大きさは [measurement-window.json](../scripts/measurement-window.json) にまとめてあり、Ghostty やコマンドプロンプトとの比較にも使います。余白などの配置を変えて、この大きさで 120 列 × 40 行にならなくなると、`make test` が失敗します。

`HAYATTY_PTY_LOG=1` を設定して `make measure-pty` を実行すると、両 OS で同じ合成ログを `--log` のパイプ経由で測れます。`core` は引き続き入力ファイルを直接解析します。`window` は開始合図から出力終了を反映した描画までを測ります。通常の PTY と比べるときはこの変数を解除し、同じ入力、画面サイズ、履歴上限で測ってください。

`hidden` と `window` は macOS では `HAYATTY_PTY_START=ready` が既定です。起動完了後、ウィンドウが前面に見えていて、書き手が待機し、画面の更新間隔を空けてメインキューを 2 回確認しても描画回数が増えないときに開始します。`HAYATTY_PTY_START=first` では初回描画の直後に開始します。Windows は `first` のみです。同じ開始条件の試行同士を比較してください。

`metrics` の `first_frame_ms`、`ui_ready_ms`（macOS のみ）、`start_ms` は試行の初期化から初回描画、UI の準備完了、計測開始までの経過時間です。`first` では出力中にも準備完了を記録するので、描画が止まるのは待ちません。`first_handoff_ms` は最初のデータのキュー投入開始から消費開始まで、`queue_wait_ms` はキューの空きを待った時間の合計です。

`hidden` の計測区間に描画が入った試行は `samples` から外し、`excluded_samples` に理由 `hidden_painted` と描画回数を残します。除外した試行には速度 `mb_s` を付けません。開始待ちは 10 秒、親プロセスが試行全体を待つ上限は 240 秒です。

`HAYATTY_PTY_INPUT=ascii` と `HAYATTY_PTY_STAGE=window` で、入力と段階を絞れます。`core` と `history` にも本体と同じ圧縮処理を使います。`make measure-history` では ASCII 150 MB の端末コアについて、同期圧縮と本体の方式を 5 巡比べ、圧縮待ちを毎回解消した場合の保持行数と照合します。他プロセスの負荷が 8% を超えた測定は最大 5 回までやり直します。中央値には 8% 以下の行を使ってください。

| 段階 | 計時する範囲 |
|---|---|
| core | メモリ上の入力を 64 KiB ずつ端末コアに渡す。履歴を含む |
| discard / handoff | PTY から読み捨てる / キューの受け取りまで進める |
| parse / history | 受け取ったデータを履歴なし / ありで解析する |
| hidden / window | 実際の UI で出力による再描画を抑える / 最終描画まで待つ |

`window` と `hidden` の速度差に加え、毎秒の描画回数 `paints_per_s` と 1 回の平均時間 `mean_paint_ms` を比較できます。PTY の段階は書き手の起動と終了を含みます。速度は元の入力バイト数で計算し、変換後の受信量は `read_bytes` に記録します。読み取りサイズのヒストグラムは各区間の上限を含みます。キューの最大量には送信中の 1 件を含みます。`feed_ms` は解析と履歴の合計で、そのうち同期圧縮が `terminal.inline_ms` です。行の変換は 128 行に 1 回を目安に標本を採ります。読み取りと受け取りの CPU 時間は別々に記録するため、壁時計の時間と足し合わせないでください。

`empty_drains` は UI がキューを調べても受信バイト数が増えなかった回数です。終了処理を含む回を `empty_end`、残りのうち履歴を更新した回を `empty_history` にも数えます。タイマーだけの処理はキューを調べないため含みません。

### 起動、入力、再描画、待機中の負荷を比べる

Windows x64 または Apple silicon のデスクトップで、ほかの負荷が落ち着いてからリポジトリのルートで実行します。準備、テスト、CI には計測を含めていません。

```bash
make measure-ui
```

一時設定と空の Git リポジトリでウィンドウが開きます。閉じると、動画と落ちる文字を測るウィンドウが 1 つずつ続けて開きます。どれも閉じるまで手前に表示したまま、入力やサイズ変更を控えてください。試験用のスレッドが文字をそのまま返すので、シェルや PTY の処理時間は含みません。画面や端末の内容は保存しません。

結果は毎回 `spike/target/hayatty-ui-<時刻>-<PID>.json` に残ります。出力先を変えるには `CARGO_TARGET_DIR` を指定します。変更前後で同じマシン、倍率、画面の更新頻度を使って数回ずつ測り、初回と 2 回目以降を分けて比べてください。`head` は計測時の Git の HEAD です。未コミットの差分は含みません。

`valid` が `false` の試行は比較に使わないでください。前面にないウィンドウは、OS がスレッドを遅らせるため、遅い版と見分けが付かない値になります。画面外に描く項目は判定に含めません。`video` と `rain` には、それぞれの `valid` と `reasons` が付きます。`reasons` に入る理由は次のとおりです。

- `not_focused`: 前面でない状態で計測を始めた
- `focus_lost`: 初回の表示から計測が終わるまでに、一度でも前面を外れた
- `busy`: ほかのプロセスの CPU 使用率が、どれかの区間で 8% を超えた
- `incomplete`: 計測を最後まで終えられなかった。測った値は残らず、コマンドも失敗で終わります

| 項目 | 読み方 |
|---|---|
| `process_to_first_paint_ms` | OS が記録したプロセスの開始から、疑似シェルのプロンプトを初めて描き終えるまで。`launch_to_first_paint_ms` は親が起動を要求した時点から測ります。 |
| `typing` | 40 回の文字入力。エコーの描画完了から次の入力まで 35〜65 ms 待ちます。入力の受け取りからエコーを反映した描画までの時間が `echo_ms`、余分な描画を含む 1 打鍵あたりの回数が `paints_per_key` です。 |
| `rapid_typing` | 次の入力までの待ち時間を 8〜14 ms にして、さらに 40 回測ります。60 Hz の画面で直前の描画から 1 周期以内に届くエコーの遅れを確認できます。 |
| `output` | 4 ms 間隔を目安に 400 行流した間の描画頻度と、各描画にかかった時間の中央値と 99% 点（`draw_ms`）。`events` は描画の回数と合計時間、まとめて送った UI 通知の回数、Git の起動数です。疑似シェルが送り終えるまでの時間は `producer_ms`、そのうち眠っていた時間は `producer_sleep_ms` です。`seconds` が延びても `producer_sleep_ms` が同じだけ延びていれば、遅れたのは送る側です。 |
| `blink` | カーソルが点滅している間の負荷です。最後の出力から 2 秒待ち、10 秒間のプロセス CPU 時間、起床、描画、Git の起動数を測ります。`events.blinks` は、本文を描かずに点灯と消灯を切り替えた回数です。子プロセスはこの条件で本体が起動する Git だけを数えます。Windows は `GetMessageW` と `MsgWaitForMultipleObjectsEx` が戻った回数、macOS はプロセスの割り込みによる起床です。 |
| `idle` | 続けて 5 秒待ち、点滅が止まってから同じ値を 10 秒間測ります。Windows で点滅を止めない設定にしている場合は点滅中の値になるため、`events.blinks` が 0 か確認してください。`blink` と `idle` の `threads` は、CPU 時間を計測用のスレッド（`measure_cpu_ms`）とアプリのほかのスレッド（`app_cpu_ms`）に分けた値です。 |
| `memory` | `idle` を測り終えてから読んだメモリの量です。macOS は常駐メモリ（`rss_bytes`）、`phys_footprint_bytes`、ウィンドウの描画先の枚数（`drawables`）、Windows はワーキングセット（`working_set_bytes`）とプライベートバイト（`private_bytes`）を残します。 |
| `offscreen` | プロンプト、ASCII、色付き、ゲージ、日本語、半角と全角を分けた行、混在させた行、コマンドの範囲線付き、虹色の画像（`rainbow`）、落ちる文字の 1 コマ（`rain`）の 10 種類を 120 列 × 40 行、1120 × 710、1920 × 1080、3840 × 2160 で描きます。倍率 1 のビットマップを再利用し、初回を除いた 31 回の中央値と 99% 点を `draw_ms`、合計を `total_draw_ms` に残します。`rain` は、ほかの場面の値を変えないように `updates` の後で描きます。 |
| `updates` | 1 行ずつ流れる出力を 31 回受け取り、変わった範囲を画面外のビットマップに描きます。色付きのログ（`log`）、MCP で共有中のタブ（`shared`）、単語を選択したままのタブ（`selection`）、下の 8 行を残して上だけが流れる実行中のコマンド（`region`）、一致が見えている検索欄（`search`）と、出力を止めてリンクの行をポインターが横切る場合（`hover`）、1 行を変えるために全行を書き直す同期出力が 2 回に分かれて届く場合（`sync`）と 1 回で届く場合（`rewrite`）を、1120 × 710 と 2510 × 1370 で測ります。`full_paints` はウィンドウ全体を描いた回数、`rows_per_update` は 1 回に描いた行数の平均、`receive_ms` と `draw_ms` は受信と描画の時間です。`rewrite` では 1 行だけが変わるので、`rows_per_update` は 1 が目標です。macOS では、字形が隣の行へ届くと増えます。また、行が流れるたびに全体を描きます。 |
| `operations` | タブ、ペイン、設定、フィルタを 1120 × 710 で操作し、結果を画面外のビットマップに描きます。場面と値の読み方は[次の節](#操作の時間を比べる)にあります。 |
| `video` | 1 セルごとに色が違う虹色の動画を、毎秒 30 コマで 3 秒間表示します。文字で画像や動画を描くツールの画面に当たります。ほかの項目の値を変えないよう、最後に別のアプリとして起動し、120 列 × 40 行で開きます（実際の大きさは `grid`）。`cpu_percent` は 1 コアを 100% とした CPU 使用率、`paints_per_s` は毎秒の描画回数、`draw_ms` は描画 1 回の時間です。`paints_per_s` が 30 を大きく下回ったら追いついていないので、`draw_ms` で比べてください。 |
| `rain` | 緑の文字が上から落ちる画面を、`video` と同じ速さと長さで、別のアプリとして表示します。半角カタカナ 46 文字（小さい文字、濁点、半濁点を除く全部）と数字・記号 18 種類を 8 色で描き、最初のコマの後は変わったセルだけを書き換えます。120 列 × 40 行では、1 コマで画面の 1〜3 割が変わります。ASCII 以外の文字が 1 文字ずつ違う色で並ぶ画面と、画面のあちこちが少しずつ変わる描き直しの負荷が分かります。値の読み方は `video` と同じです。 |

画面を出して測る区間（`typing`、`rapid_typing`、`output`、`blink`、`idle` など）には、前後の差から求めた次の値も付きます。途中で読むと負荷と起床が増えるため、区間の間は何も読みません。取得できない値は 0 ではなく `null` です。

- `other_cpu_percent`: ほかのプロセスの CPU 使用率。全コアの合計を 100% とします
- `instructions` と `cycles`: プロセスが実行した命令数と CPU のサイクル数（macOS だけ）。ほかの負荷で時間が揺れるときも、処理の量を比べられます

`drawables` は、OS の `vmmap` を `idle` の後に 1 回だけ動かして数えます。描画先は 1 枚で約 11 MiB あり、描画の直後は枚数が変わります。メモリの差が枚数の違いによるものかを確かめてください。`HAYATTY_MEASURE_SETTLE` を `1` に設定すると、1 枚以下になるまで最長 60 秒待ってからメモリを読み、待った時間を `settle_seconds` に残します。ほかの計測の前に変数を削除してください。

macOS では `HAYATTY_MEASURE_LOG=1 make measure-ui` で固定ログを残した入力と色数別の全面描画を測れます。Menlo 13、サイドバーなし、120 列 × 40 行で、上の 39 行を空行、単色、2〜6 色、記号と絵文字の混ざった行（`symbols` が `true`）に変えます。各画面の描画から 100 ms 待って最下行に 40 文字を入力し、`rapid_typing` と同じ間隔で測った結果を `fixed_log` に保存します。1 打鍵の描画時間は `typing.events` の `paint_ms` を `paints` で割って求めます。40 回の p99 はその試行の最大値です。

環境変数 `HAYATTY_MEASURE_STYLES` を `1` に設定すると、`make measure-ui` の `offscreen` に太字、背景色付きの色分け、6 色の差分（`diff-color`）、日本語と英数字の差分（`diff-japanese`）、上半分のブロックを並べた 216 色の画像（`half-block`）、ハングル（`hangul`）、濁点と半濁点が分かれたファイル名の一覧と合成済みの同じ一覧（`kana-decomposed`、`kana-composed`）、行末までの背景色、縦罫線の表、点の多い点字と少ない点字、画面と履歴の横罫線、角付きの枠、罫線と文字が混ざった表、太線（`heavy`）、二重線（`double`）、太線と細線が混ざった表（`heavy-table`）、キリル文字、上線、各行の文字列の先頭 1/8 と全体に波線を引いた 2 種類、斜体、太字斜体、日本語の斜体などの場面が加わります。同じ大きさの `ascii` と比べます。ふだんの画面に近い、行ごとに文字が違う場面も加わります。行番号の右に `│` がある色付きのコード（`code-rule`）、左右に分けた画面（`split-rule`）、罫線の表（`table-rule`）は、罫線を `|` と `-` に替えた同じ画面（`code-ascii`、`split-ascii`、`table-ascii`）と比べます。クリックで選んだコマンドの出力（`command-selected`）は、選ぶ前（`command`）と比べます。`listing` は、英数字の後に日本語のファイル名が続く一覧です。`first_draw_ms` は各場面の最初の 1 回、`draw_ms.p50` はその後の 31 回の中央値です。`cpu_ms` には画面外の描画先の準備と 32 回の描画を含むプロセスの CPU 時間を、取得できる場合に記録します。計測後は変数を削除してください。

環境変数 `HAYATTY_MEASURE_HEADERS` を `1` に設定して `make measure-ui` を実行すると、背面 19 タブを静止させた場合（`idle`）と、各タブが 50 ms ごとに時刻をずらして進捗（`progress`）やタイトル（`title`）を更新する場合を比較できます。Git の差分表示は無効です。`headers` の各結果で、指定した大きさ（`requested_size`）、実際の描画領域（`size`）、列数と行数（`grid`）、見えているタブ数（`visible_tabs`）を確認してください。前面に 40 回キーを送り、応答の行を描き終えるまでの p99 が静止時からどれだけ延びたかを `p99_delta_ms` に記録します。目標は 2 ms 以内です。`events.full_paints` は入力中、`without_input.full_paints` はその前の 0.5 秒間の全面描画回数です。見出しだけの変更では 0 回が目標です。ほかの計測の前に変数を削除してください。

`HAYATTY_MEASURE_TERMINALS=1` を設定して `make measure-ui` を実行すると、本物の端末（Windows は ConPTY、macOS は PTY）を 1 個だけ開いた場合と 20 個開いた場合の入力の遅れを比べます。前面の端末に 200 回キーを送り、送信からエコーの行を描き終えるまでを測ります。その間、背面の 19 個は待機（`idle`）、毎秒 30 回の小さな描き直し（`agent`）、毎秒 300 行のログ（`log`）、休みのない出力（`flood`）の順に動きます。続く 2 つの場面では、1 個だけが出力します。`stream` では背面の 1 個が毎秒 8 MB を流し、`status` では前面の端末自身が、別の行を毎秒 500 回、短い書き込みに分けて書き換えます。`terminals` の各結果で次の値を確認してください。

- `p99_delta_ms`: 端末が 1 個で待機しているときと比べた p99 の差。目標は 2 ms 以内です。`flood` では子プロセスが CPU を使い切るため、目標には含めません
- `threads`: プロセスのスレッド数。端末の数で変わらないことを確かめます。macOS では負荷で増減する dispatch のワーカーも数えるので、それを除いた `threads_without_workers` で比べます
- `cpu_percent` と `background_mb_per_s`: 本体の CPU 使用率（1 コアで 100%）と、背面の出力を処理した速度

Windows では、既定で OS 標準の ConPTY を使います。同梱版で測るには、`HAYATTY_CONPTY_DIR` に `conpty.dll` と `OpenConsole.exe` のあるフォルダを指定します。計測後は、設定した変数を削除してください。

Windows で `HAYATTY_MEASURE_DRAG=1` を設定して `make measure-ui` を実行すると、試験用ウィンドウに 2 秒間で 250 回のマウス移動を送り、文字を選択します。自動コピーは無効です。`HAYATTY_MEASURE_ROWS=1` を併用すると 2510 × 1370 を指定できます。実際の大きさと倍率は `drag.window_px` と `drag.dpi` で確認します。`drag.ui_cpu_ms` は UI スレッドの CPU 時間、`drag.full_paints` は押下直後を含む全面描画回数です。試験中はウィンドウを前面に保ち、ポインターを動かさないでください。試験後は両方の変数を削除してください。

Windows で `HAYATTY_MEASURE_WHEEL=1` を設定して `make measure-ui` を実行すると、合成ログ 2,100 行の履歴をホイールで上下に 30 段ずつ移動します。1 段ごとに 3 行の移動を確かめ、送信から描画終了までの時間を測ります。`wheel.up` と `wheel.down` の `step_ms`、`full_paints`、`rows` を比べてください。30 回の p99 は最も遅い 1 回です。その後、動く先のないホイールを 8 ms ごとに 1 段ずつ、下へ 125 段回します。最新の行を表示しているときの結果が `wheel.latest`、マウスを使わない全画面のアプリの上で回したときの結果が `wheel.alternate` です。画面は変わらないので、`events.paints`（描画の回数）と `full_paints`（ウィンドウ全体を描いた回数）はどちらも 0 回が目標です。`process_cpu_percent` は 1 コアを 100% とした CPU 使用率です。`HAYATTY_MEASURE_ROWS=1` を併用した場合は `wheel.client_px` で実際の描画領域を確認し、計測後は両方の変数を削除してください。

Windows で `HAYATTY_MEASURE_COMMANDS=1` を設定して `make measure-ui` を実行すると、合成シェルで 1.2 秒ずつ間隔を空けて Enter を 7 回送ります。成功と失敗を交互に返し、OSC 133 の次のプロンプトを描き終えるまでの時間を `commands.enter_to_paint_ms` に、全面描画の合計を `commands.full_paints` に記録します。`commands.samples` には各回の値と終了コードが残ります。`HAYATTY_MEASURE_ROWS=1` を併用すると大きい画面で比較できます。計測後は両方の変数を削除してください。

環境変数 `HAYATTY_MEASURE_ROWS` を `1` に設定して `make measure-ui` を実行すると、入力行だけを更新する場合（`single`）と最下行も更新する場合（`pair`）を各 40 打鍵で比較できます。続いて ASCII と日本語を 16 ms 間隔で 200 行ずつ流します。`grid` で実際の列数と行数を確認してください。`events.paint_ms` は描画処理の合計で、描画前のスクロール処理は含みません。`cpu_percent` はスクロール処理も含むプロセス全体の CPU 使用率です。ほかの計測の前に変数を削除してください。

環境変数 `HAYATTY_MEASURE_SPLIT` を `1` に設定して `make measure-ui` を実行すると、疑似エコーがカーソルを隠し、1 ms 後に文字を送り、カーソルを戻します。`typing` と `rapid_typing` は文字を含む描画までを測ります。`typing_under_load` は 256 MiB の連続出力中に 83 ms 間隔でキーを送り、毎秒の描画回数、CPU 使用率（1 コアで 100%）、処理速度（MB/s）を記録します。ほかの計測の前に変数を削除してください。

環境変数 `HAYATTY_MEASURE_ECHO_FRAMES` を `1` に設定して `make measure-ui` を実行すると、別の行を 33 ms ごとに書き換え続けるアプリに 60 回ずつ文字を打ち、応答の届き方で比べます。同期出力が 1 回で届く場合（`complete`）、2 回に分かれる場合（`split`）、タイトルの更新が先に届く場合（`title`）です。`echo_frames` の `echo_ms` に時間、`over_5_ms` に 5 ms を超えた回数、`max_delta_ms` に `complete` の最大値との差が残ります。ほかの計測の前に変数を削除してください。

`HAYATTY_MEASURE_ECHO_FRAMES` を `braille` にすると、入力行の下で 76 列 × 22 行の点字グラフを 33 ms ごとに更新し、同じ 3 通りの応答を測ります。山の位置が 5 列ずつ左右に動きます。端末には入力行を含めて 76 列 × 23 行以上が必要です。JSON の `background` は点字グラフなら `braille`、1 文字の更新なら `spinner` です。`echo_frames` の各 `frames` は送った更新の回数です。

カラー絵文字を含む場合は環境変数 `HAYATTY_MEASURE_EMOJI` を `1` に設定して `make measure-ui` を実行します。2 打鍵ごとに「✅ done」を別の行に出力します。`typing.echo_ms` で応答時間を、`offscreen` の `emoji` と `ascii` で各行の先頭に絵文字がある場合とない場合の描画時間を比較できます。通常の計測に戻すときは変数を削除します。

このモードの `offscreen` には単色と 2〜6 色の ASCII を使います。120 列 × 40 行では 1 行 96 文字、3840 × 2160 では 384 文字で、4 文字ごとに色を切り替えます。

`mixed` は時刻、ログレベル、ID、処理結果、件数を含む行です。`grouped` は同じ文字を半角、全角の順に並べます。120 列のときはどちらも 1 行 96 セルで、文字幅が切り替わる頻度の影響を比べられます。

`budgets` は[性能目標](adr/11-performance.md)です。描画の終点は画面に表示される前です。入力の目標は最小構成アプリとの差なので、`echo_ms` 単独では合否を判定できません。起床の数え方も OS ごとに異なります。

#### 操作の時間を比べる

`operations` は、`updates` とは別に、操作 1 回の時間を測ります。両 OS で同じ場面を同じ大きさ（1120 × 710、倍率 1、文字 13、サイドバー 228）で操作します。クリックやドラッグは、ウィンドウと同じマウスの処理に渡します。設定、フィルタへの入力、履歴の移動はキーやホイールと同じ処理を呼びます。まとまりごとに新しいアプリの状態を作るので、前の場面のタブやペインは残りません。

| 場面 | 操作 |
|---|---|
| `tab-create` | タブが 1 枚の状態で追加ボタンを押す |
| `tab-switch` | 画面いっぱいに出力のある 5 枚のタブを順に選ぶ |
| `divider-right-drag`、`divider-down-drag` | 右、下の順に分割した 3 ペインで、左右の境界を ±32、上下の境界を ±3 行動かす。背面のタブは出力を続ける |
| `divider-right-release`、`divider-down-release` | 元の位置で境界を放す |
| `settings-open`、`settings-close` | 設定を開く、閉じる |
| `filter-open` | 1,000 行の出力でフィルタを開き、全行を読み終える |
| `filter-search` | 最後の 1 行だけに一致する語を入れ、検索を終える |
| `filter-append` | 語を入れたまま、新しく届いた 10 行を調べて結果に加える |
| `filter-scroll` | 絞り込んでいない一覧をホイールで 3 行ずつ動かす |
| `filter-copy` | 出力のコピーボタンを押し、全行の文字列を作る。クリップボードには書き込まない |
| `filter-paged-*` | 同じ 5 つの操作を 4,000 行で繰り返す。256 KiB を超える出力は、写しを持たず少しずつ読む |
| `split-right-hover`、`split-down-hover` | ポインターを分割ボタンに載せ、分割後の位置を表示する |
| `split-right-output`、`split-down-output` | 位置を表示したまま、出力を 1 行受け取る |
| `split-leave` | ポインターを端末へ戻す |
| `split-right`、`split-down` | 分割ボタンを押す |
| `tab-title-1`、`tab-title-2`、`tab-title-10` | 日本語と絵文字の長い名前を付けたタブが 1、2、10 枚ある画面全体を描き直す |

`operation_ms` は操作の処理、`draw_ms` は画面外の描画、`total_ms` は操作を始めてから描き終えるまでの時間です。`first` は初回の値、`repeated` は 2 回目以降の中央値（`p50`）と最大値（`max`）、`trials` は初回を含む回数です。`full_paints` は、そのうちウィンドウ全体を描いた回数です。

操作のたびに、タブの枚数、境界の位置、一致した行数などが期待どおりかを確かめます。違えばそのまとまりの全場面が失敗になり、時間の代わりに理由が `failed` に残ります。

`total_ms` には、OS に再描画を頼んでから描画が始まるまでの待ち時間と、画面に表示されるまでの時間が入りません。ウィンドウを操作して測った時間とは、終点が違うので直接比べられません。ネイティブのメニューとタブのツールチップも対象外です。`operations` を足したことで、計測 1 回の時間は数秒延びます。

### 2 つの版を交互に測る

変更前後の差を調べるときは、2 つの版を同じ条件で交互に測ります。続けて測ると、機械の温度やほかの負荷の変化が片方の版だけに乗るためです。

```bash
make compare-builds ARGS="main HEAD"
```

`ARGS` には、コミット（ブランチやタグも可）か、`measure-ui` の機能を付けてビルドした実行ファイルを、比べる元、調べる版の順に 2 つ渡します。コミットは一時の worktree で先にビルドし、両方のビルドが終わってから計測を始めます。未コミットの差分は含まないので、測りたいときは実行ファイルを渡してください。

順番は A→B→B→A、B→A→A→B で、版ごとに 4 回ずつ測ります。`valid` が `false` の試行や、300 秒を過ぎて打ち切った試行は、理由とともに残したうえで取り直します。計測が終わるまで、機械には触らないでください。

| 引数 | 内容 |
|---|---|
| `--rounds <数>` | 4 回ずつの組を何度繰り返すか。既定は 2 |
| `--retries <数>` | 無効な試行を取り直す上限（0〜5）。既定は 2 |

指標ごとに、版ごとの中央値と範囲、隣り合う 2 回の差の中央値、範囲が重なるかを `spike/target/hayatty-compare-<時刻>.json` に残します。画面には主な指標と、範囲が重ならなかった指標を表示します。片方の版だけにある指標は `only_in` に残るので、失敗した場面もここで分かります。取り直しても無効な試行が残ると、コマンドは失敗で終わります。

範囲が重ならないだけでは、差があるとは言い切れません。4 回ずつの計測では、同じ版どうしでも 1 つの指標につき約 3% の確率で範囲が離れます。指標は数百あるので、いくつかは偶然に離れます。気になる指標は `--rounds 4` で測り直してください。

### Windows で記録ツールの使い方を調べる

```powershell
mise exec -- cargo run --locked --manifest-path spike/Cargo.toml -p hayatty-rec -- --help
```

このコマンドは使い方を表示するだけで、記録を始めません。実際の記録には非公開の出力が含まれることがあるので、Git の管理から外してください。

### AppleScript の確認

リポジトリのルートで `osascript scripts/check-applescript.applescript` を実行すると、[確認用スクリプト](../scripts/check-applescript.applescript) が Hayatty を前面に出し、`activate` の前後でワークスペースの ID 一覧が一致することを確かめます。続けてワークスペースとタブを作り、再度前面に出した後の選択状態、切り替え、作業フォルダ、コマンド出力を確認します。`/tmp` を `/private/tmp` として開き直し、`open workspace` が返す ID と実際に選択されたタブを照合します。シングルウィンドウモードと先頭タブのフォルダ照合を両方オンにしたときはコマンドの末尾に `tab` を、どちらかをオフにしたときは `workspace` を付けると、設定どおりに開くかも確認できます。確認用のワークスペースが 1～2 個残ります。

### Microsoft Store 用の MSIX

Windows 11 x64 と Windows SDK を使います。`make store-check` はテスト用の識別情報で MSIX を作り、展開して、必要とする DLL、ConPTY、端末コアを検査した後、テスト用パッケージを削除します。アプリのインストールや証明書の登録は行いません。

展開した Explorer 拡張の起動と初期状態を検査し、一時フォルダでショートカットの作成・解除、編集や差し替え後の表示と解除、リンク先が違う同名ファイルの保護を確認します。署名済みの版では、通常版と併用して両方のスイッチを個別に切り替えます。日本語と空白を含むフォルダ本体と空白部分から Store 版が開くことを、再起動後と更新後にも確認してください。

`make store-check` は展開したマニフェストの `ja-jp` と `en-us` も確認します。

パッケージのアイコンは `assets/icons/app_512.png` から作ります。タスクバーなどが背景に色を敷かないよう、16〜256 px のサイズ別に背景なしの画像（`altform-unplated` とライトテーマ用の `altform-lightunplated`）を加え、Windows SDK の MakePri で `resources.pri` に登録します。検査では、展開した全画像の四隅が透明で、サイズと用途が正しく登録されていることを確かめます。更新後の版では、ピン留めと起動中のタスクバー、スタートメニュー、`Alt` + `Tab` の表示を、ライトとダークの両方で確認してください。

提出する前に、再起動後の選択とエクスプローラーの表示が一致すること、未対応言語だけで「自動判定」を選ぶと英語になることを確認します。

#### 掲載文と画像

説明、短い説明、機能の一覧は [listings.toml](../packaging/store/listings.toml) で管理します。機能を変えたら、同じ変更の中で日本語と英語の両方を直してください。Release がこの文を Store に反映します。

画像、キーワード、価格、プライバシーポリシーの URL は Partner Center で管理します。画面が大きく変わったら、画像を撮り直します。

1. 提出するビルドで「日本語」と「English」を順に選び、同じウィンドウサイズと倍率で、作業画面、絵文字の選択、外観の設定、MCP の設定を撮影します。サンプルの名前と合成した出力だけを使い、実際のパス、アカウント、接続情報や通知が写っていないことを確認します。作業画面は README の画像にも使います。ほかの画像はリポジトリの外で言語別に保存します。
2. Partner Center で更新の下書きを作り、言語ごとに画像を差し替えます。ラベルの欠けがないことを確かめ、MSIX も差し替えて提出します。この版の Release では `store` をオフにします。

#### Release からの提出

Release を本番で実行すると、GitHub Releases に公開した後、`store` ジョブが Store に更新を提出します。公開中の申請を複製し、MSIX と掲載文、「このバージョンの最新情報」だけを入れ替えます。最新情報は、その版の GitHub Releases へのリンクになります。ジョブは審査に渡した時点で終わります。今の公開オプションでは、審査を通るとすぐに公開されます。Store に出さない版では、実行時に `store` をオフにしてください。

次のときは何も提出せずに失敗します。GitHub Releases の公開には影響しません。

- **前の申請が審査中**　公開されるのを待ち、失敗したジョブだけを再実行します。
- **Partner Center に下書きがある**　その下書きを提出するか削除してから再実行します。
- **価格が無料でない、またはパッケージが x64 の 1 つだけでない**　Partner Center で提出します。
- **同じ版か新しい版が公開済み**　提出は不要です。

下書きの作成時に応答が届かないと、ジョブは申請の有無を読み直し、実行結果に Partner Center へのリンクを表示します。同時に別の人が作った可能性があるため、自動では削除しません。申請番号と内容を確かめ、この実行で残った不要な下書きだけを削除してから、失敗したジョブを再実行します。

`CommitFailed` になった申請は、理由を調べられるよう残します。Partner Center で原因を確かめ、申請を削除してから再実行してください。ジョブが作った申請を画面で編集すると、[API から確定できなくなります](https://learn.microsoft.com/en-us/windows/uwp/monetize/create-and-manage-submissions-using-windows-store-services)。

認証情報は GitHub の Environment `Microsoft Store` に置き、main で実行した Release だけが使います。提出スクリプトは `make test-store-submit` で検査できます。模擬のサーバーを使うので、Store には接続しません。

#### 手元での作成

手動で提出する場合は、Partner Center で Hayatty の「製品 ID」を開きます。次の 3 項目を[パッケージ作成スクリプト](../packaging/store/package.ps1)の対応する環境変数に設定し、リリース対象のコミットで `make store` を実行します。

- パッケージ名（`Package/Identity/Name`）
- 発行元（`Package/Identity/Publisher`、先頭の `CN=` を含む）
- 発行元の表示名（`Package/Properties/PublisherDisplayName`）

`dist/store/` に出力した署名前の MSIX は Partner Center への提出用です。Release の本番実行でも、同名の GitHub Actions 変数を使って同じファイルを作り、`store-msix` 成果物に保存します。変数がすべて未設定の場合と `dry_run` では検査だけを行います。GitHub Releases には従来のインストーラーとポータブル版を掲載します。

## アプリアイコン

原本は [assets/icons/](../assets/icons/) の `app_128.png` と `app_512.png` です。差し替えたら `make icons` を実行します。[README 用の画像](images/app.png)、[app.ico](../assets/icons/app.ico)、[app.icns](../assets/icons/app.icns) をまとめて書き出せます。

Windows では `hayatty.exe` にアイコンを埋め込み、Mac では `Hayatty.app` に `app.icns` を入れます。

タイトルバーには [背景が透明なアイコン](../assets/icons/app_transparent.png) を使います。`make icons` でこの 512 × 512 の PNG から Windows 用の `titlebar.ico` と Mac 用の `titlebar.png` を生成します。

`make icons` で[ステータスバー用の SVG](../assets/icons/octicons/) もアプリ用の画像に変換できます。原本は GitHub の [Octicons](https://github.com/primer/octicons/tree/29e4a4b83fd280f6bb05ac903e5ea36aa80001b7/icons) の `repo` と `git-branch` です。

## 端末コアの仕組み

[hayatty-vt](../spike/crates/hayatty-vt/) の VT パーサ、画面、履歴、テキストの取り出しは Rust で自作しています。文字幅の判定には `unicode-width`、履歴の圧縮には `lz4_flex` を使います。

記録ツールは既定で `alacritty_terminal` を使って端末への問い合わせに答えます。差分テストでは Hayatty と Alacritty の動作を比べます。比較には libghostty-vt も加えられます。

| ソース | 処理 |
|---|---|
| [parser.rs](../spike/crates/hayatty-vt/src/parser.rs) | 受け取ったバイト列を端末の操作に変換する |
| [term.rs](../spike/crates/hayatty-vt/src/term.rs) | 画面を更新し、指定した範囲の文字列を取り出す |
| [history.rs](../spike/crates/hayatty-vt/src/history.rs) | 画面から出た行を圧縮して履歴に残す |
| [wrap.rs](../spike/crates/hayatty-vt/src/wrap.rs) | 指定した幅に合わせて折り返す位置を決める |

## デスクトップアプリの目標

- 端末や履歴が増えても、起動時間、メモリ使用量、入力の遅延、待機時の負荷で Ghostty を下回る。
- 日本語 IME、フォントのフォールバック、JIS キーボード、Windows のコードページを手作業で設定せずに使えるようにする。

ペイン分割と通知は両 OS で使えます。操作方法は[操作ガイド](usage.ja.md)、実装の理由は[設計上の決定](adr/12-decisions.md)を参照してください。[ロードマップ](adr/13-roadmap.md)は開発開始時の計画です。

## 関連文書

- [設計文書の一覧](adr/README.md)に要件、構成、未決の項目をまとめています。
- [技術検証の手引き](../spike/README.md)で各クレートの役割、記録の形式、コマンドを説明しています。
- [端末コアの検証結果](../spike/RESULTS.md)には解析、メモリ使用量、幅の変更を扱った試験の結果があります。
- [Windows の検証結果](../spike/RESULTS-pty.md)には ConPTY の挙動と、記録した出力を使った比較があります。

## フォントとデータの出典

Hayatty のコードには [MIT ライセンス](../LICENSE)を適用します。UI の初期書体は Windows が Yu Gothic UI、Mac がシステム標準です。Windows の端末では英数字に Cascadia Mono（未導入時は Consolas）、日本語に BIZ UDゴシック（未導入時は游ゴシック）を使います。等幅フォントにない記号は Segoe UI Symbol で補います。Mac 版には Fira Code の通常体と太字、Symbols Nerd Font Mono を同梱します。インストール済みの書体が優先です。アプリの外で実行ファイルだけを使う場合は同梱書体を読みません。Fira Code を使えない場合は Menlo に戻ります。

[フォントの取得元とライセンス](../assets/fonts/NOTICES.txt)と [SHA-256](../assets/fonts/SHA256SUMS) はアプリ内の `Contents/Resources/fonts` にも入ります。パッケージ作成時に 3 ファイルのハッシュを照合します。

絵文字は Windows の Segoe UI Emoji、Mac の Apple Color Emoji で描画します。検索には [Unicode CLDR](https://github.com/unicode-org/cldr-json)、[Emojibase](https://github.com/milesj/emojibase)、[emoji-ja](https://github.com/yagays/emoji-ja)、[emojilib](https://github.com/muan/emojilib)、[Mozc](https://github.com/google/mozc) のデータを使っています。各辞書の利用条件は [LICENSE](../LICENSE) を参照してください。

GitHub は Octicons を [MIT ライセンス](https://github.com/primer/octicons/blob/29e4a4b83fd280f6bb05ac903e5ea36aa80001b7/LICENSE)で配布しています。`hayatty --license` で著作権表示と利用条件を確認できます。
