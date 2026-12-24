# 調査結果と出典

設計の根拠にした事実と、その出典をまとめる。調査は 2026-12-18 時点のものである。各文書では Issue の番号だけを書き、URL はここに置いた。

## 読むときの注意

| 注意すること | 内容 |
|---|---|
| 調査の方法 | Web の一次資料（公式の文書、リリースノート、ソース、Issue）を調査用のエージェントに読ませ、要点を報告させた。cmux と Ghostty の一部の Issue、Claude Code の文書は直接確かめた |
| 第三者の計測 | 測った人、機械、条件がそろっていない。数字は目安として扱い、合格の判定には自分で測った値を使う（[11-performance.md](11-performance.md)） |
| リンクの寿命 | Ghostty は GitHub から移る意向を表明している。Ghostty の Issue と Discussion の URL は、今後変わる可能性がある |
| 未確認の点 | 最後の章にまとめた。設計の文書で「未確認」「検証待ち」と書いた箇所に対応する |

## 1. cmux

### classic と NEXT

- cmux classic は、Swift/AppKit と libghostty で作った macOS のアプリである。版は 0.x 系で、最新は v0.65.2.2（2026-10-27）。https://github.com/manaflow-ai/cmux/releases/latest
- cmux NEXT は、Rust のコアの上に Swift のアプリを載せた書き直しで、2.0 系にあたる。全部のシェルを常駐プロセスが持ち、アプリを終了してもセッションが残る。エージェント用の常駐プロセス、Web の画面、Chromium のブラウザ、アシスタントを含む。対象は Apple silicon の macOS 14 以降で、Windows の記載は無い。https://cmux.com/docs/nightly/next.md 、https://cmux.com/docs/nightly/next/architecture.md
- 2026-12-11 に、cmux.com のトップが NEXT に切り替わり、classic は /classic に移った。https://github.com/manaflow-ai/cmux/pull/79151
- ライセンスは GPL-3.0-or-later。サーバー側の一部は BUSL-1.1。https://raw.githubusercontent.com/manaflow-ai/cmux/main/LICENSE

### classic の機能

| 機能 | 内容 | URL |
|---|---|---|
| 構成 | Window、Workspace、Pane、Surface の階層。Surface はペインの中のタブで、端末かブラウザが入る | https://cmux.com/docs/concepts.md |
| サイドバー | 初期は git のブランチ、作業ディレクトリ、待ち受けポート、最新の通知の文。後から進み具合と状態の表示（0.32.0）、プルリクエストの行（0.61.0）が加わった | https://raw.githubusercontent.com/manaflow-ai/cmux/main/CHANGELOG.md |
| 通知 | OSC 9、99、777 と `cmux notify`。ペインの青いリング、通知の一覧、最新の未読へ飛ぶ操作 | https://cmux.com/docs/notifications.md |
| CLI とソケット | 既定は `/tmp/cmux.sock`。1 行 1 要求の JSON。既定では、cmux の中で起動したプロセスだけが接続できる | https://cmux.com/docs/api.md |
| キー割り当て | 現行の一覧 | https://cmux.com/docs/keyboard-shortcuts.md |
| セッションの復元 | 配置、作業ディレクトリ、履歴（できる範囲で）、ブラウザの URL を戻す。実行中のプロセスは戻さない | https://cmux.com/docs/session-restore.md |
| 設定 | 初期は Ghostty の設定を読むだけだった。現行は独自の JSON を使う | https://cmux.com/docs/configuration.md |
| 利用状況の送信 | 既定で有効。設定で止められる | https://github.com/manaflow-ai/cmux/pull/610 |
| 初期の README（2026-02-21） | 既定のキー割り当ての出典 | https://raw.githubusercontent.com/manaflow-ai/cmux/9a8005a57f87fa7b99e3b1f4439ae061079be8c9/README.md |

### 機能の追加の流れ

出典は変更履歴である。https://cmux.com/docs/changelog

| 版（2026 年） | 加わったもの |
|---|---|
| 0.62.0（3 月） | Markdown の表示、エージェントの組 |
| 0.63.0（3 月） | SSH、カスタムコマンド |
| 0.64.0（5 月） | エージェントの再開、ファイルの一覧、タスクマネージャ |
| 0.64.13〜0.64.14（6 月） | カスタムのサイドバー、iPhone のアプリ、サインイン |
| 0.64.16〜0.64.21（6〜8 月） | AI による自動の命名、キャンバス、リモートの tmux、シミュレータのペイン |
| 0.64.23（9 月） | 秘密情報の保管、自動化、クラウドの仮想マシン |
| 0.65.x（10 月） | クラウドの一般公開、OSC 7501 |

### 重さの記録

| 版 | 起きたこと | URL |
|---|---|---|
| 0.64.8 | Git の管理下でないワークスペースで、メモリが数分で約 450 MB から 8 GB に増えた。親のディレクトリをたどる処理がルートで止まらなかった | https://cmux.com/docs/changelog/0.64.9.md |
| 0.64.13 | メモリのリークで、約 23 時間後に 4.4 GB | https://raw.githubusercontent.com/manaflow-ai/cmux/main/CHANGELOG.md |
| 0.64.14〜0.64.17 | CPU が約 100% になり、最長 371 秒応答しなかった。原因はサイドバーの行の題名の更新（Issue 5570） | https://github.com/manaflow-ai/cmux/issues/5570 |
| 0.64.21 | 待機中の CPU が約 90% | https://raw.githubusercontent.com/manaflow-ai/cmux/main/CHANGELOG.md |
| 0.64.22 | 深い分割で、メモリが最大 16 GB（Issue 16393） | https://github.com/manaflow-ai/cmux/issues/16393 |
| 0.65.2 | 記録のファイルが 6.59 GB に増え、起動時に 9.4 GB を使う（Issue 21352、未解決） | https://github.com/manaflow-ai/cmux/issues/21352 |

作者は、218 個の端末で約 5.7 GB を使うと述べている。https://news.ycombinator.com/item?id=49207950

### 似た製品

| 製品 | 構成 | URL |
|---|---|---|
| herdr | Rust 製の TUI。デスクトップ版は GPUI と libghostty を使い、Windows でも動く | https://github.com/herdrdev/herdr |
| Rex | libghostty を使う。ソースは非公開。Windows 版がある | https://flaviocopes.com/rex/ |
| wmux | Electron | https://github.com/openwong2kim/wmux |

### 選択とコピーの Issue（直接確認）

| 番号 | 内容 | 状態 | URL |
|---|---|---|---|
| Issue 3096 | 折り返された長いコマンドをコピーすると、折り返しの位置に改行が入る。報告は 2026-04-22 | 2026-09-30 に閉じた | https://github.com/manaflow-ai/cmux/issues/3096 |
| PR 6923 | 端末が折り返した行を、コピーのときにつなぐ。推定でつなぐ機能は `terminal.reflowHardWrapOnCopy` の設定で、既定は無効。選択時のコピーは対象外 | 取り込み済み | https://github.com/manaflow-ai/cmux/pull/6923 |
| PR 4138 | 字下げと行頭の記号を取り除き、アプリが折り返した段落と URL をつなぐ「クリーンコピー」を既定にする | 未取り込み | https://github.com/manaflow-ai/cmux/pull/4138 |
| Issue 2203 | 選択とコピーの挙動が iTerm2 や標準の端末と違う点をまとめた Issue | 開いたまま | https://github.com/manaflow-ai/cmux/issues/2203 |

## 2. Ghostty と libghostty-vt

### 版と方針

- 最新の安定版は 1.4.0（2026-10-27）。I/O が 25〜55% 速くなり、履歴の常駐メモリが 70〜90% 減った。既定の履歴の上限は 50 MB になった。https://ghostty.org/docs/install/release-notes/1-4-0
- 公式の Windows 版は計画を取り下げた。Windows は libghostty を使う他のプロジェクトに任せる方針。第三者は名前やブランドに「Ghostty」を使えない。https://github.com/ghostty-org/ghostty/discussions/12371
- libghostty-vt は 1.0.0（2026-11-06）で C の ABI が安定した。最新は 1.1.0（2026-12-10）。描画、フォント、PTY は含まない。https://mitchellh.com/writing/libghostty-1-0 、https://lib.ghostty.org/vt/1.1.0/stability.html
- libghostty-vt のビルドには Zig 0.17 系が要る。Windows 版は GNU の ABI で、MSVC からは DLL をリンクする。https://lib.ghostty.org/vt/1.1.0/installing.html
- GitHub から移る意向の表明。https://mitchellh.com/writing/ghostty-leaving-github

### 構造

- ペイン（surface）ごとに、描画、I/O、PTY の読み取り 2 本（吸い出しと解析）のスレッドを持つ。macOS と Linux では常時 4 本。https://github.com/ghostty-org/ghostty/blob/v1.4.0/src/Surface.zig 、https://github.com/ghostty-org/ghostty/blob/v1.4.0/src/termio/Exec.zig
- macOS のカーネルは、PTY の read 1 回を約 1 KiB に制限する。読み取りと解析を分けたのはこのため。https://ghostty.org/docs/install/release-notes/1-4-0
- セルと行はどちらも 8 バイト。標準のページは 215×215 セル。https://github.com/ghostty-org/ghostty/blob/v1.4.0/src/terminal/page.zig
- 同期出力は 1000 ms で自動的に解除する。https://github.com/ghostty-org/ghostty/blob/v1.4.0/src/renderer/generic.zig
- 書記素クラスタ（mode 2027）は既定で有効。https://github.com/ghostty-org/ghostty/blob/v1.4.0/src/config/Config.zig

### 性能の数字

- 起動（macOS、Apple silicon）: ウィンドウの表示まで約 193→165 ms、初フレームの描画完了まで約 126→92 ms。最初のフォント問い合わせとキーボード配列の初期化に、それぞれ約 7 ms。https://github.com/ghostty-org/ghostty/pull/13722
- 解析: ASCII で 128→725 MB/s。150 MB の `cat` が 1.5 s→566 ms。https://ghostty.org/docs/install/release-notes/1-4-0
- 非表示のタブの GPU 資源を解放。表示 1 + 非表示 20 タブで 384.6→18.3 MiB。https://github.com/ghostty-org/ghostty/pull/14017
- 入力の遅延は「信頼できる形で測ったことも、最適化したこともない」（作者、2026-01）。https://github.com/ghostty-org/ghostty/discussions/4837
- 第三者（競合製品の開発元、M5 の MacBook Air、2026-11）: typometer の中央値 20.9 ms、待機中の起床が毎秒 337〜395 回、10 万行の出力後のメモリ 133 MB、起動 2 回目以降のウィンドウ表示まで 299〜314 ms。https://github.com/noah-qin/Corta/pull/628
- SIMD 化の効果は、パーサ単体で ASCII 7.3 倍、実際の `cat` では約 2 倍、日本語で約 20%。https://mitchellh.com/writing/ghostty-devlog-006

### 日本語まわりの未解決点

| 内容 | URL |
|---|---|
| 変換中の文字列が 1 行を超えると切れる（#2502） | https://github.com/ghostty-org/ghostty/issues/2502 |
| 変換中の文節を区別しない（#14737） | https://github.com/ghostty-org/ghostty/discussions/14737 |
| IME が確定に使ったキーの再送の修正（PR #12547） | https://github.com/ghostty-org/ghostty/pull/12547 |
| 全角文字の直前での組み立てで描画が異常終了（#15622） | https://github.com/ghostty-org/ghostty/discussions/15622 |
| 曖昧幅の設定が無い（幅の規則） | https://github.com/ghostty-org/ghostty/blob/vt-1.1.0/include/ghostty/vt/unicode.h |
| 言語を見るフォント選択が漢字だけ（#14674、#1637） | https://github.com/ghostty-org/ghostty/discussions/14674 、https://github.com/ghostty-org/ghostty/issues/1637 |
| 主フォントに「水」が無いと寸法がずれる（#15264） | https://github.com/ghostty-org/ghostty/discussions/15264 |
| 全角の字形が左に寄る（#15583） | https://github.com/ghostty-org/ghostty/discussions/15583 |
| BIZ UDGothic の「ます」が「〼」になる（#5372） | https://github.com/ghostty-org/ghostty/issues/5372 |
| 分解された文字が別のフォントで描かれる（#15552） | https://github.com/ghostty-org/ghostty/issues/15552 |
| 長時間の CJK 出力やスリープ復帰の後に字形が化ける（#15018） | https://github.com/ghostty-org/ghostty/discussions/15018 |
| 折り返しのコピーに改行が入るという報告。自動で閉じられ未検証（#11293） | https://github.com/ghostty-org/ghostty/issues/11293 |

## 3. 性能と OS の基盤

### 計測

- vtebench は遅延とフレームレートを対象外と明記している。https://github.com/alacritty/vtebench
- typometer はキーを送って画面を読み返す。Windows では合成の都合で 1 フレーム以上が加わる。https://github.com/pavelfatin/typometer
- 光センサでの計測では、入力の間隔を乱数にしないと結果が更新の周期にそろう。https://thume.ca/2020/05/20/making-a-latency-tester/
- kitty の文書の比較表（Linux、ASCII / 平均、MB/s）: kitty 570.1 / 419.1、Ghostty 1.4.0 524.8 / 375.2、foot 306.6 / 259.6、Alacritty 161.9 / 204.5、WezTerm 32.5 / 80.9。https://github.com/kovidgoyal/kitty/blob/master/docs/performance.rst
- Windows の遅延（2024-02、240 コマのカメラ、120 Hz）: conhost 33.3 ms、WezTerm と Alacritty 62.5 ms、Windows Terminal 1.18 66.7 ms。https://chadaustin.me/2024/02/windows-terminal-latency/
- macOS のメモリの見方（footprint と RSS の違い）。https://developer.apple.com/videos/play/wwdc2022/10106/
- 空の Cocoa アプリが約 25 MB、空の Ghostty のウィンドウが 45 MB（2024-06）。https://github.com/ghostty-org/ghostty/issues/254

### Windows Terminal の計測

- レンダラ 1 個（1 ペイン）あたり、コミット約 30 MB、34 スレッド、GPU メモリ約 100 MB。主因は Direct3D 11 のデバイス（2023-04）。https://github.com/microsoft/terminal/issues/15186
- 起動約 320 ms のうち、約 240 ms が UI フレームワーク（2023-04）。https://github.com/microsoft/terminal/issues/5907

### ConPTY

- 書き換え（PR #17510、2024-08）。アプリの VT を作り直さずに通す。古い API の折り返しは改行として送られ、「折り返しを壊す」と PR に書かれている。https://github.com/microsoft/terminal/pull/17510
- 公称は平文で最大 16 倍。https://devblogs.microsoft.com/commandline/windows-terminal-preview-1-22-release/
- 再配布用のパッケージ（MIT）。安定版は 1.25.261109001（2026-11-11）。https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY
- 新しい ConPTY は、端末への問い合わせに自分で答えない。https://github.com/microsoft/terminal/pull/17741
- 1.25 は、始まりに DA1 を送るが、応答を待たない。応答を 500 ms 遅らせても、返さなくても、子の出力が届く時刻は変わらなかった。返さないと、アプリが次に尋ねた DA1 の応答を ConPTY が受け取る（2026-12-24 に実測）。https://github.com/microsoft/terminal/blob/release-1.25/src/host/VtIo.cpp
- 1.25 の OpenConsole は、流した出力の量に応じてメモリが増え、やがてほぼ横ばいになる。1 個の端末に行・色・タイトル・代替画面などを混ぜて流すと、4 GB までに 3.2 MiB から 5.9 MiB に増え、14 GB で 6.3 MiB だった。行の出力、タイトル、代替画面、カーソル位置の問い合わせ、大きさの変更、プロセスの出入りを 1 種類ずつ 1,500〜250 万回繰り返しても、始めの 1 割を過ぎた後の増加は 0.2 MiB 以内だった（2026-12-24 に実測）。
- カーソル位置の問い合わせはリサイズの後にも届く。https://github.com/microsoft/terminal/pull/19535 。1.25 では、大きさを変えた後、アプリがコンソールの API でカーソル位置を初めて読むときに送る。答えないと、その呼び出しは 500 ms ほど待つ（2026-12-24 に実測）。
- パイプは同期 I/O だけ。https://learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session
- ConPTY に渡すハンドルは、いまのところ同期 I/O に限られる。作るときの指定として文書にあるのは、0 と、カーソル位置の引き継ぎだけである。https://learn.microsoft.com/en-us/windows/console/createpseudoconsole
- ConPTY を手放す呼び出し（`ReleasePseudoConsole`）は、Windows 11 24H2（ビルド 26100）以降にある。呼んだ後は、つながっているプロセスが全部いなくなると ConPTY が自分で終わる。閉じる呼び出しは、別に要る。https://learn.microsoft.com/en-us/windows/console/releasepseudoconsole
- 閉じる呼び出し（`ClosePseudoConsole`）は、24H2 より前では ConPTY が終わるまで戻らない。読み取りを続けるか、別のスレッドで閉じる必要がある。24H2 以降は、すぐ戻る。https://learn.microsoft.com/en-us/windows/console/closepseudoconsole
- 端末と ConPTY の間のやりとりは、常に UTF-8 である。https://learn.microsoft.com/en-us/windows/console/pseudoconsoles
- 匿名パイプを作るときの大きさの指定は、目安として扱われる。https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-createpipe
- 既定のコードページは OEM コードページ。https://github.com/microsoft/terminal/blob/main/src/host/settings.cpp
- UTF-8 で始める設定は無い（#1802）。https://github.com/microsoft/terminal/issues/1802
- 端末と ConPTY は別々に折り返し直し、一致は保証されない。https://github.com/microsoft/terminal/blob/main/doc/specs/%2313000%20-%20In-process%20ConPTY.md
- Zed で、同梱版より OS 標準のほうが約 40 倍速く、同梱版がデッドロックしたという報告（1 人の計測）。https://github.com/zed-industries/zed/issues/61819
- Rio が同梱に切り替えた PR。https://github.com/raphamorim/rio/pull/1767
- WezTerm は、ConPTY の下では、折り返しの印を付けるかを直前の文字から決める設定（`enable_conpty_quirks`）を持つ。接続の種類で扱いを変える先例である（codex がソースを読んだ結果）。https://github.com/wezterm/wezterm/blob/main/term/src/terminalstate/performer.rs

技術検証（2026-12-18）で、手元の Windows 11（ビルド 26300）の 2 つの版を、直接調べた。OS 標準は `conhost.exe` 10.0.26100.10248、同梱版は `OpenConsole.exe` 1.25.2611.9001 である。結果は `spike/RESULTS-pty.md` にあり、設計への反映は [05-terminal-core.md](05-terminal-core.md) の 8 章に書いた。

- OS 標準の版は、上の「書き換え」の後の ConPTY ではなかった。出力を自分の画面に描いてから送り、問い合わせの多くに自分で答える。
- 同梱版は、試した 28 種類の問い合わせの全部を端末へ通し、自分では答えなかった。上の PR 17741 の説明と合う。
- 作るときの指定のうち、幅に関わるもの（`0x08`、`0x10`、`0x18`、`0x20`）は、Microsoft の文書に載っていない。同梱版では効き、OS 標準では効かなかった。
- 調べる道具は実装役が作り、こちらで実行し直して、同じ結果になることを確かめた。codex も、別に作った道具で OS 標準の版を調べ、主な点（問い合わせへの代理の応答、応答の順の入れ替わり、同期出力の順の崩れ、コードページ 932）は一致した。

速さも測った（2026-12-19）。結果は `spike/RESULTS-pty.md` にあり、設計への反映は [11-performance.md](11-performance.md) の 6 章に書いた。

- 同梱版は、OS 標準の 5.5〜26 倍の速さだった。64 KiB ずつ書く書き手の出力を、読んで捨てたときの値で、ASCII のログが 201〜211 MB/s と 11.7〜11.8 MB/s である。公称の「平文で最大 16 倍」と、桁が合う。
- Zed の報告（同梱版のほうが約 40 倍遅い、デッドロックする）は、再現しなかった。同梱版に 64 MiB を書く実行を 820 回行い、止まった回は無かった。報告の条件は、確かめていない。この機械の、この 2 つの版での結果である。
- どちらの版でも、ConPTY の実体のプロセスが、CPU を 1 つ使い切っていた。流れる速さを決めるのは、ConPTY である。試作のコアを経路に入れても、読んで捨てる場合の 0.93〜1.02 倍だった。
- 同梱版は、書き手の書き込み 1 回を、1 回の読み取りとして届ける。64〜512 バイトずつ書くと、20.6 MB/s まで下がる。

### 描画

- Windows Terminal の描画エンジンの構成（背景をセルごと 1 画素のテクスチャで描く、ClearType の合成）。https://github.com/microsoft/terminal/blob/main/src/renderer/atlas/BackendD3D.cpp
- 提出の方法（待ち合わせ、変更した矩形の受け渡し）。https://github.com/microsoft/terminal/blob/main/src/renderer/atlas/AtlasEngine.r.cpp
- 命令が溜まる不具合と、画面が消えている間のキューの伸び（#20723）。https://github.com/microsoft/terminal/pull/20723
- フリップ方式と直接の表示。https://devblogs.microsoft.com/directx/dxgi-flip-model/
- ClearType は透過の描画先では使えない。https://learn.microsoft.com/en-us/windows/win32/direct2d/supported-pixel-formats-and-alpha-modes
- macOS の垂直同期を切る設定（表示が乱れ得る）。https://developer.apple.com/documentation/quartzcore/cametallayer/displaysyncenabled
- Zed の 120 Hz 対応と、垂直同期を切る変更の撤回。https://zed.dev/blog/120fps 、https://github.com/zed-industries/zed/pull/45369
- Ghostty が描画先の持ち方を変えた変更（メモリ 247.9→224.2 MB）。https://github.com/ghostty-org/ghostty/pull/7620

### スレッドの優先度と置き場所

- Windows のスレッドのアフィニティは、スケジューラの選択を狭めるので、一般に避けるよう書かれている。希望する論理 CPU（ideal processor）は、保証ではなく手掛かりとして扱われる。https://learn.microsoft.com/en-us/windows/win32/procthread/multiple-processors
- CPU Sets は、電源管理と両立する「ソフト」なアフィニティとして説明されている。スレッド単位の指定と、構成を尋ねる API がある。https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets
- CPU の構成の情報には、グループ、論理 CPU の番号、コアの番号、効率の区分、休止中の印がある。https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_cpu_set_information
- 高い優先度のクラスは、ほかのスレッドが CPU の時間を得られなくなるので、注意して使うよう書かれている。https://learn.microsoft.com/en-us/windows/win32/procthread/scheduling-priorities
- 省電力の指定（EcoQoS）は、効率のよい周波数とコアを選ぶ。https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service 。スレッドごとの指定のしかた。https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setthreadinformation
- Windows の計測ツールで、どのスレッドがどの CPU でいつ動いたかを、コンテキストスイッチの記録から調べる方法。https://learn.microsoft.com/en-us/windows-hardware/test/wpt/cpu-analysis
- Apple silicon での仕事の優先度の付け方と、優先度の逆転。https://developer.apple.com/videos/play/tech-talks/110147/

### 履歴の持ち方

- Ghostty の圧縮（LZ4）。https://github.com/ghostty-org/ghostty/tree/main/src/terminal/compress
- VTE（64 KiB のブロックを圧縮し、暗号化して一時ファイルへ）。https://gitlab.gnome.org/GNOME/vte/-/blob/master/src/vtestream-file.h
- WezTerm（履歴に移る行を文字列と属性の区間に変える）。https://github.com/wezterm/wezterm/blob/main/wezterm-surface/src/line/line.rs
- vte クレート（表示文字は 1 文字ずつ渡す）。https://github.com/alacritty/vte/blob/d1734759ab57493d4de707c4ec20523e386e746d/src/lib.rs

## 4. Rust の基盤

| 対象 | 版（日付） | 要点 | URL |
|---|---|---|---|
| alacritty_terminal | 0.26.0（2026-04-06） | 1 セル 24 バイト以下。OSC 133、mode 2027、画像、キーの符号化を持たない | https://crates.io/crates/alacritty_terminal |
| libghostty-vt の Rust バインディング | 0.2.2（2026-09-28） | コミュニティ製。安定性の表明は無い | https://github.com/uzaaft/libghostty-rs |
| windows / windows-sys | 0.101.0（2026-11-30） | Direct3D 11、DirectWrite、TSF の機能がそろう。実装用のマクロは `Send + Sync` が必須 | https://github.com/microsoft/windows-rs/releases/tag/101 |
| objc2 | 0.6.5（2026-10-05） | NSTextInputClient の実装例が winit にある | https://github.com/rust-windowing/winit/blob/master/winit-appkit/src/view.rs |
| winit | 0.30.13（2026-03-02） | Windows の IME は IMM32。TSF は要望の段階（#4843） | https://github.com/rust-windowing/winit/issues/4843 |
| wgpu | 31.0.1（2026-12-05） | Direct3D 11 のバックエンドが無い | https://github.com/gfx-rs/wgpu |
| gpui | 0.3.0（2026-12-09） | 1.0 より前。Windows は Direct3D 11 と DirectWrite、IME は IMM32 | https://github.com/zed-industries/gpui |
| gpui-pre | 0.3.16（2026-12-07） | gpui-component の作者が出している、Zed の毎週のスナップショット | https://crates.io/crates/gpui-pre |
| gpui-component | 1.0.0（2026-12-14） | GPUI 向けの部品集 | https://crates.io/crates/gpui-component |
| harfrust | 0.16.2（2026-11-27） | HarfBuzz 15.2.0 相当。rustybuzz は保守を終了 | https://github.com/harfbuzz/harfrust |
| unicode-width | 0.2.3（2026-10-28） | 曖昧幅を 2 桁で数える関数を持つ。Unicode 18.0.0 | https://github.com/unicode-rs/unicode-width |
| fontdb | 0.24.0（2026-07-29） | 起動時に全フォントを走査する。Linux で 1.3 秒の報告 | https://github.com/pop-os/cosmic-text/issues/505 |

Windows の IME を IMM32 で実装しているソース:

- winit: https://github.com/rust-windowing/winit/blob/master/winit-win32/src/ime.rs
- GPUI: https://github.com/zed-industries/gpui/blob/main/crates/gpui_platform_windows/src/window/events.rs
- Rio: https://github.com/raphamorim/rio/blob/main/rio-window/src/platform_impl/windows/ime.rs

## 5. 日本語環境

### IME

| 番号 | 内容 | URL |
|---|---|---|
| terminal PR #17067 | Windows Terminal 1.21 の IME 連携の作り直し（TSF を直接使う） | https://github.com/microsoft/terminal/pull/17067 |
| terminal PR #20627 | 最大化時の候補ウィンドウの位置と、変換中の矢印キーの修正 | https://github.com/microsoft/terminal/pull/20627 |
| wezterm #7791 | テキストストアが無く、音声入力が入らない | https://github.com/wezterm/wezterm/issues/7791 |
| wezterm #7234 | `Ctrl` + `H` が確定済みの文字を消す | https://github.com/wezterm/wezterm/issues/7234 |
| wezterm #8489 | win32-input-mode で確定文字を誤った欄に入れ、PowerShell が落ちる | https://github.com/wezterm/wezterm/issues/8489 |
| wezterm #8275 | Kitty keyboard protocol で 1 文字の確定が届かない | https://github.com/wezterm/wezterm/issues/8275 |
| xterm.js #6112 | 同上 | https://github.com/xtermjs/xterm.js/issues/6112 |
| kitty #5232 | 英数/かなキーで入力ソースが切り替わらない | https://github.com/kovidgoyal/kitty/issues/5232 |
| kitty #10492 | カーソル周辺の文字列を IME に返す口が無かった | https://github.com/kovidgoyal/kitty/issues/10492 |
| alacritty #6942、#8079 | CJK の IME で入力できない、空白が 2 回入る | https://github.com/alacritty/alacritty/issues/6942 、https://github.com/alacritty/alacritty/issues/8079 |
| zed #56149、#61724 | 候補ウィンドウが上端に出る、変換中の文字幅が違う | https://github.com/zed-industries/zed/issues/56149 、https://github.com/zed-industries/zed/issues/61724 |
| claude-code #16372 | 実カーソルを入力位置へ移す修正 | https://github.com/anthropics/claude-code/issues/16372 |
| claude-code #40849 | IME 確定の Enter で改行と送信が同時に起きる | https://github.com/anthropics/claude-code/issues/40849 |

### IME の制御と状態の表示

- Tera Term の制御シーケンス一覧。https://teratermproject.github.io/manual/5/ja/about/ctrlseq.html
- Tera Term の vim の設定例。https://teratermproject.github.io/manual/4/en/usage/tips/vim.html
- RLogin の制御コード（DECSET 8441、8428、8459）。https://kmiya-culti.github.io/RLogin/ctrlcode.html
- mintty の制御シーケンス（IME の制御、曖昧幅の通知 `CSI ? 7700 h`）。https://github.com/mintty/mintty/wiki/CtrlSeqs
- mintty の設定（IMECursorColour、Charwidth）。https://mintty.github.io/mintty.1.html

### 文字幅

| 内容 | URL |
|---|---|
| WezTerm の曖昧幅の設定 | https://wezterm.org/config/lua/config/treat_east_asian_ambiguous_width_as_wide.html |
| Windows Terminal の曖昧幅の設定（PR #19864） | https://github.com/microsoft/terminal/pull/19864 |
| WezTerm の、はみ出して描く設定 | https://wezterm.org/config/lua/config/allow_square_glyphs_to_overflow_width.html |
| Codex CLI が広い設定で崩れる（codex #66776） | https://github.com/openai/codex/issues/66776 |
| Claude Code の起動表示の崩れ（claude-code #50602） | https://github.com/anthropics/claude-code/issues/50602 |
| Alacritty と ConPTY の幅の食い違い（alacritty #9104） | https://github.com/alacritty/alacritty/issues/9104 |
| 日本語フォントで罫線が消える（terminal #13527） | https://github.com/microsoft/terminal/issues/13527 |
| mode 2027 の仕様 | https://github.com/contour-terminal/terminal-unicode-core |
| 端末ごとの Unicode 対応の比較 | https://ucs-detect.readthedocs.io/results.html |

### フォントとキーボード、ロケール

| 内容 | URL |
|---|---|
| WezTerm が中国語の字形で描く（wezterm #7696） | https://github.com/wezterm/wezterm/issues/7696 |
| Windows Terminal で「」が左に寄る（terminal #16656） | https://github.com/microsoft/terminal/issues/16656 |
| 合成の太字で幅が半分になる（wezterm #8246） | https://github.com/wezterm/wezterm/issues/8246 |
| 濁点が二重に描かれる（wezterm #2032） | https://github.com/wezterm/wezterm/issues/2032 |
| Windows 11 のフォントの一覧 | https://learn.microsoft.com/en-us/typography/fonts/windows_11_font_list |
| DirectWrite のフォールバック（ロケールを使う） | https://learn.microsoft.com/en-us/windows/win32/api/dwrite_2/nf-dwrite_2-idwritefontfallback-mapcharacters |
| HackGen、UDEV Gothic、PlemolJP、Moralerspace | https://github.com/yuru7/HackGen 、https://github.com/yuru7/udev-gothic 、https://github.com/yuru7/PlemolJP 、https://github.com/yuru7/moralerspace |
| macOS の JIS 配列でバックスラッシュを打てない（alacritty #6769、wezterm #7208） | https://github.com/alacritty/alacritty/issues/6769 、https://github.com/wezterm/wezterm/issues/7208 |
| JIS 配列の `Ctrl` + `:` が ^Z になる（terminal #11700） | https://github.com/microsoft/terminal/issues/11700 |
| Ghostty が `LANG` を補う処理 | https://github.com/ghostty-org/ghostty/blob/main/src/os/locale.zig |
| Alacritty が `LC_ALL` を設定する処理 | https://github.com/alacritty/alacritty/blob/master/alacritty/src/macos/locale.rs |
| URL の検出の規則（UTS #58） | https://unicode.org/reports/tr58/ |
| URL の直後の日本語まで含めてしまう（claude-code #35602） | https://github.com/anthropics/claude-code/issues/35602 |

## 6. コピーの行結合

| 内容 | URL |
|---|---|
| Claude Code の折り返しと字下げの Issue（#15199） | https://github.com/anthropics/claude-code/issues/15199 |
| Claude Code の全画面の表示とコピー | https://code.claude.com/docs/en/fullscreen |
| Codex CLI の全画面の既定化 | https://github.com/openai/codex/discussions/49129 |
| Codex CLI の従来の表示での字下げと折り返しは仕様（#16431） | https://github.com/openai/codex/issues/16431 |
| Windows Terminal の、全角が右端に入らないときの改行（#11739） | https://github.com/microsoft/terminal/issues/11739 |
| xterm.js が幅の変更後に印を更新しない（#3482） | https://github.com/xtermjs/xterm.js/issues/3482 |
| Windows Terminal の「1 行にしてコピー」 | https://learn.microsoft.com/en-us/windows/terminal/customize-settings/actions |
| tmux が折り返しを外側の端末に任せる条件 | https://github.com/tmux/tmux/blob/master/tty.c |
| zellij は常にセルを埋めて改行する（#2853） | https://github.com/zellij-org/zellij/issues/2853 |
| 端末の外で推定してつなぐツール | https://github.com/es617/clip-unwrap 、https://pypi.org/project/unwrap-terminal-text/ |
| 「次の語が入り切らなかったか」で判定する規則の提案（利用者のコメント） | https://github.com/anthropics/claude-code/issues/15199#issuecomment-6413859724 |
| CSS の改行の規則（全角どうしは空白を入れない） | https://drafts.csswg.org/css-text-3/#line-break-transform |
| 折り返しを端末に伝える提案（採用されず） | https://github.com/kovidgoyal/kitty/discussions/9134 、https://github.com/microsoft/terminal/issues/20626 |
| OSC 133 の仕様 | https://gitlab.freedesktop.org/Per_Bothner/specifications/-/blob/master/proposals/semantic-prompts.md |
| Warp のブロックの操作（コマンドと出力のコピーなど） | https://docs.warp.dev/terminal/blocks/block-actions |
| Windows Terminal の、コマンドと出力を選ぶ操作（OSC 133 を使う） | https://learn.microsoft.com/en-us/windows/terminal/tutorials/shell-integration |
| VS Code の、直前のコマンドと出力をコピーする操作 | https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/terminalContrib/clipboard/browser/terminal.clipboard.contribution.ts |
| 貼り付けの中の制御文字で後ろのコマンドが実行された（wezterm #8455） | https://github.com/wezterm/wezterm/issues/8455 |

行が続く印を、右端のセルの上書きで消すかどうかは、端末で分かれる。codex が、それぞれのソースを読んで調べた（2026-12-18）。実機では確かめていない。alacritty だけは、こちらでも、最小の入力を流して確かめた。

| 端末 | 印の持ち方 | 右端の文字を上書きしたとき | 読んだ所 |
|---|---|---|---|
| xterm | 行 | 残る | https://github.com/ThomasDickey/xterm-snapshots/blob/master/charproc.c 、同じ場所の `screen.c`、`util.c` |
| VTE | 行 | 残る | https://github.com/GNOME/vte/blob/master/src/vte.cc |
| Ghostty | 行と、次の行 | 残る | https://github.com/ghostty-org/ghostty/blob/main/src/terminal/Terminal.zig |
| kitty | 右端のセル | 消える | https://github.com/kovidgoyal/kitty/blob/master/kitty/screen.c |
| WezTerm | 右端のセル | 消える | https://github.com/wezterm/wezterm/blob/main/term/src/terminalstate/performer.rs |
| alacritty_terminal 0.26.0 | 右端のセル | 消える | https://github.com/alacritty/alacritty/blob/94e7c8874e526b1e67b349d9ba30ddf81669119e/alacritty_terminal/src/term/mod.rs |

どの端末も、改行（LF）で次の行へ移っただけでは、印を消さない。readline は、折り返した行の中を下へ移るのに LF を使う（`display.c` の `_rl_move_vert`）。https://github.com/gnu-mirror-unofficial/readline/blob/master/display.c

## 7. エージェント CLI と端末の連携

Claude Code の文書「端末の設定」を直接確かめた。https://code.claude.com/docs/en/terminal-config

- 端末が OSC 7501（Program Status Protocol）を実装していれば、各セッションが「作業中」「利用者待ち」「完了」のどれかを表示できる。Claude Code 側の設定は要らない（v2.1.295 以降）。
- 通知は、Ghostty、Kitty、iTerm2 を検出したときにデスクトップ通知を出す。その他の端末では既定で何もしない。`preferredNotifChannel` を `terminal_bell` にするとベル文字を送る。フックは、組み込みの通知と並行して動く。
- `Shift` + `Enter` は、Kitty keyboard protocol に対応した端末では設定なしで動く（v2.1.269 以降）。
- 同期出力に対応した端末では、ちらつきを抑えられる。自動で検出されない端末向けに `CLAUDE_CODE_FORCE_SYNC_OUTPUT=1` がある。

### OSC 7501（Program Status Protocol）

- 仕様。現行の版は 0.4（2026-10-10）。https://www.superlogical.com/rex/docs/build/program-status
- 作者による紹介。https://mitchellh.com/writing/program-status-osc7501
- 2026-12-18 に、上の 2 つを読み直して、次の点を確かめた。対応の問い合わせは `OSC 7501 ; ? ST` で、応答は `?` に、受け付ける状態（`states`）と理由（`kinds`）を足せる。対応していない端末は、何も返さない。プログラムは、問い合わせなしで報告を送ってもよい。報告は端末ごとに持ち、完全な初期化（RIS）で消し、ソフトリセット（DECSTR）と代替画面への切り替えでは消さない。OSC 7501 の報告を受け取った後は、次の完全な初期化まで、OSC 9;4 を状態に使わないことを勧めている。
- 技術検証の記録で、Codex CLI 0.178.0 が、対話画面で `state=idle`、`working`、`done` と `app=codex` を出すことを確かめた。端末の側は、問い合わせに答えていなかった。
- Codex CLI が、端末の種類などから送るかどうかを決めていて、問い合わせへの応答を必須にしていない、という点は、codex がソースを読んだ結果である。https://github.com/openai/codex/blob/main/codex-rs/tui/src/terminal_program_status.rs
- iTerm2 の表示のしかた（最も急ぐ状態をタブに出す、色分け、通知）。https://iterm2.com/documentation-session-status.html
- kitty の対応。https://sw.kovidgoyal.net/kitty/misc-protocol/
- tmux は、リリース済みの版では OSC 7501 を捨てる。https://github.com/tmux/tmux/issues/5713
- 対応状況をまとめた非公式のページ。https://areweosc7501yet.com

### 実装で参照する仕様

codex のレビューで、設計の根拠として示された仕様である。

| 仕様 | URL |
|---|---|
| ConPTY を閉じる処理（Windows 11 24H2 の前後の違い） | https://learn.microsoft.com/en-us/windows/console/closepseudoconsole |
| 匿名のパイプは非同期の入出力ができない | https://learn.microsoft.com/en-us/windows/win32/ipc/anonymous-pipe-operations |
| TSF のロックの要求 | https://learn.microsoft.com/en-us/windows/win32/api/textstor/nf-textstor-itextstoreacp-requestlock |
| TSF の矩形の問い合わせ | https://learn.microsoft.com/en-us/windows/win32/api/textstor/nf-textstor-itextstoreacp-gettextext |
| TSF が持つ IME の状態 | https://learn.microsoft.com/en-us/windows/win32/tsf/predefined-compartments |
| macOS の矩形の問い合わせ | https://developer.apple.com/documentation/appkit/nstextinputclient/firstrect(forcharacterrange:actualrange:) |
| Kitty keyboard protocol | https://sw.kovidgoyal.net/kitty/keyboard-protocol/ |
| OSC 52 | https://invisible-island.net/xterm/ctlseqs/ctlseqs.html |
| OSC 9;4（進み具合） | https://learn.microsoft.com/en-us/windows/terminal/tutorials/progress-bar-sequences |
| 絵文字の並びと幅（UTS #51、UAX #11） | https://www.unicode.org/reports/tr51/ 、https://www.unicode.org/reports/tr11/ |
| git の作業ツリーと `.git` ファイル | https://git-scm.com/docs/gitrepository-layout |
| フリップ方式での部分的な更新 | https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/dxgi-1-2-presentation-improvements |

## 8. 命名の衝突

名前は hayatty に決まった。2026-12-18 に、crates.io、npm、PyPI、Homebrew、winget、GitHub で同名のものが無いことを確かめた。

決める前に調べた候補 19 個の結果は、[02-naming.md](02-naming.md) に記録として残した。crates.io、npm、PyPI は各レジストリの API、Homebrew は全索引、winget は手元の検索、GitHub は API で調べた。商標とドメインは調べられていない。

## 9. codex との相談

codex（読み取り専用の設定）に 6 回相談した。1 回目は設計の方針、2 回目は書き上げた文書のレビュー、3 回目は端末コアの試作の結果を受けた相談である。4 回目は、記録の道具と PTY を含めた計測の作り方、5 回目は、Codex の記録で見つかった端末コアの決めごと、6 回目は、試作のコードのレビューである。

6 回目では、端末コアに足した部分、ConPTY の包み、記録の道具を読んでもらった。要点は次のとおり。

- 端末コアの回数と配列の境界は、守られていた。信頼できない入力から、異常終了、範囲外の読み書き、終わらないループに至る経路は、見た範囲では無かった。応答と OSC のバッファにも、上限があった。
- 記録の道具の見張りに、抜けがあった。現れてすぐ消えた文言を見逃す。見つけた後も、問い合わせへの応答は送る。出力が続く間は、時間の上限が効かない。画面を追う部品が、閉じていない同期出力の中身をためたままにする。4 つとも直した。採り終えた記録を流し直して、確認の問いかけの文言が一度も画面に出ていなかったことも確かめた。
- 端末コアと ConPTY の包みに、製品で守る決まりにつながる指摘があった。まだ直していない。主なものは次のとおり。
  - 代替画面を表示している間、文字の位置を扱う処理が、主画面の履歴の続きを混ぜる。
  - 引数が多すぎる CSI と、SGR のほかで使われた副引数（コロン）を、正しい指示として実行する。上下が逆のスクロール領域で、領域を画面の全体へ戻す。
  - 折り返しの保留が、改行、画面の消去、代替画面への切り替えの後に残る。xterm は解除する。alacritty は、改行では解除しない。どれに合わせるかを決める。
  - REP が、直前に書いた文字を覚えずに、カーソルのまわりのセルから推し量る。
  - `?1047` で代替画面へ入るときに、画面を消している。xterm は消さない。
  - Windows 11 24H2 より前では、異常のときの終了の処理が、いっぱいになった待ち行列と待ち合うおそれがある。受け取る側を先に切り離す。
  - `CreateProcessW` へは、構造体の全体から作ったポインタを渡す。先頭の欄への参照から作ると、読んでよい範囲が狭まるおそれがある。
- 速さが落ちた原因の見立ては、REP を足したことで、ASCII を書く処理が呼び出し元へ展開されなくなったことである。展開の指定を足した後で、測り直した。ASCII のログは、変える前より 0.5〜3.9% 速くなり、落ちたぶんは戻った。

5 回目の相談では、Codex の記録の内訳と、alacritty_terminal との突き合わせの結果を渡した。要点は次のとおり。

- 行が続く印は、右端のセルが書き換わったら消す（ADR-23）。印は行に持つ。改行で消す案は、カーソルを動かしただけで行が分かれるので採らない。消す決まりでも、右端だけを書き換える編集で行が分かれることがある。シェルの行編集で確かめる。
- OS 標準の ConPTY が、別々の行をつなげて送る問題は、端末の側では見分けられない。届くバイト列が同じだからである。同梱版を選べるようにした理由の 1 つである（ADR-10）。
- 同期出力は、画面へすぐ反映して、描画の側で保留する（ADR-24）。打ち切りの時間は、まず 150 ms にする。規格に決まった値は無い。https://contour-terminal.org/vt-extensions/synchronized-output/ 、alacritty が使う `vte` の上限（150 ms、2 MiB）は https://github.com/alacritty/vte/blob/3b3da71c34cc1256c7e20981cf03f8eb95e08ffc/src/ansi.rs
- 全角 1 文字ごとにカーソルの移動が付く出力は、Codex の描画の作りから来る。幅が 1 より大きいセルを書いた後は、次の描画でカーソルを置き直す。https://github.com/openai/codex/blob/main/codex-rs/tui/src/custom_terminal.rs
- この形を速くする案を、順に挙げた。カーソルの移動の専用の経路、同じ行への移動を軽くする、短い形を直接読む、直後の全角 1 文字を直接書く、の順である。どれも、測っていない見立てである。この形の記録を流すと、試作のコアは、案を入れる前でも、libghostty-vt の 2.0〜2.2 倍の速さだった。案は、急がない。
- タイトルの変更は、最新の値だけを持ち、画面への反映をまとめる。OSC 7501 は、対応の問い合わせに答える。
- 試作のコードについて、未実行の疑いを 1 つ挙げた。スクロール領域の中だけをスクロールしたとき、領域のすぐ上の行に、古い印が残るおそれがある。試すと再現したので、直した。領域の下端、行の挿入と削除でも、同じことが起きていた。

4 回目の相談では、記録の道具と計測の作り方を見てもらった。codex は、手元の OS 標準の ConPTY を、自分で作った道具で調べた。要点は次のとおり。

- OS 標準と同梱版は、別の種類の接続として扱う。速さだけで比べない。
- 記録のときに問い合わせへ答える端末は、試作のコアにしない。コアの抜けが、記録をゆがめるためである。alacritty_terminal を使った。
- 記録は、リポジトリの外に置く。画面に出た内容が、そのまま入るためである。文書には、件数と割合だけを書く。
- 記録の形式は自前にし、読み取りが戻った時刻と通し番号を持たせる。
- 記録の集計は、シーケンスを数えるだけにせず、コアがどう扱ったかと突き合わせる。
- PTY を含めた計測は、段階を分ける。ConPTY が届けたバイト列をコアに流す、読んで捨てる、読むスレッドから解析まで通す、の順に足す。
- 自分の端末の中で記録する形、届いた時刻どおりの再生、入力から表示までの時間は、後に回す。

3 回目の相談では、全角文字をまとめて直す経路の結果と、スレッドの置き場所で速さが変わるという結果を渡した。要点は次のとおり。

- スレッドを論理 CPU に固定することは、製品では行わない。固定は計測に限る。
- Windows では、プロセスの優先度を通常にして測り直す。その後、希望する論理 CPU の指定、CPU Sets の順に効果を確かめる。優先度を下げても、同じコアを分け合う競合は防げない。
- 圧縮は、出力と同時に進める。圧縮を待つ量をバイト数で数え、量に応じて圧縮の強さを変える。出力の速さで、残る履歴の長さが大きく変わらないことを優先する。
- 圧縮は端末のロックの外で行い、手の空いた解析ワーカーが手伝えるようにする。
- 直す処理を裏方のスレッドへ移す案は、見送る。
- 次に測るのは、実際のセッションの記録と、PTY を含めた計測である。
- 結果の書き方は、端末コアだけの比較と、製品の予算の判定を分ける。

試作のコードも読んでもらった。変換の正しさと、`unsafe` の 3 か所に問題は見つからなかった。指摘は、作業用の領域が確保量の集計に入っていなかった点と、説明の食い違いで、どちらも直した。製品で決めることとして、圧縮中のブロックを予算に数えることと、論理行をバイト数でも区切ることが挙がった。[05-terminal-core.md](05-terminal-core.md) の 4 章に書いた。

2 回目のレビューでは 30 件の指摘があり、文書に反映した。主なものは次のとおり。

- 端末の状態を持つ単位が、文書によってペインとタブに分かれていた。端末（タブ）に統一した。
- PTY への書き込みを複数のスレッドから行うと、順序が入れ替わる。端末ごとの 1 本の待ち行列に通す形にした。
- コピーの推定結合で、選択した行の長さから幅を推し量ると、短い行どうしを誤ってつなぐ。行が出力されたときの画面の幅を基準にした。
- CLI の権限の区分と、許す操作が対応していなかった。操作ごとに区分を決め直し、設定を 1 つにまとめた。
- 作業ディレクトリの通知を、手元のパスとして信用していた。手元の操作に使う条件を決めた。
- ConPTY の終了の手順、TSF のロック、IME の矩形の問い合わせ、Kitty keyboard protocol での確定文字の送り方を、仕様に合わせて書き直した。

1 回目の相談の要点は次のとおり。

- 構成は、Rust で OS の API を直接使う案を第一、GPUI を第二とした。
- 端末コアは自作を勧めた。履歴の持ち方、日本語の幅の規則、パーサと描画の統合が強みになるため。libghostty-vt は差分テストの照合相手にする。
- プロセスは単一で始め、PTY を持つ部分を後から切り出せるようにする。
- 「20 ペインのうち 19 が出力を続ける中で、残り 1 つに日本語を変換入力する」場面を、最初の節目にすることを勧めた。
- 落とし穴として、ConPTY のデッドロックと出力の変換、TSF の再入、候補ウィンドウの位置、文字幅の食い違い、JIS 配列、提出の停滞、DPI の違うモニタ、信頼できない出力を挙げた。

## 10. 未確認の点

設計に関わるものを挙げる。技術検証（[13-roadmap.md](13-roadmap.md)）で確かめる。

- 新しい ConPTY が、リテール版の Windows のどの版から入っているか。
- ConPTY をコードページ 65001 で始める方法。
- ConPTY の曖昧幅の指定を、動いている途中で変えられるか。範囲ごとの幅の上書きを ConPTY と合わせられるか。同梱版の指定では、罫線は広くならなかった。広い設定のときの罫線の幅を、どちらに合わせるか。
- 同梱版の ConPTY を、60 分より長く動かし続けられるか。スリープをまたいでも動くか。端末 20 個の 60 分は確かめた（[12-decisions.md](12-decisions.md) の ADR-10）。
- Zed の報告（同梱版が遅い、止まる）の条件。この機械では、再現しなかった。
- 比較相手（Windows Terminal、Alacritty）が、どの版の ConPTY を使っているか。スループットの比較は、ConPTY の版で決まる。
- macOS の PTY の速さ。端末コアより速いか。
- Windows 11 21H2〜23H2 の実機での、ConPTY の動き。手元には、その版の機械が無い。それより古い Windows Server 2022（ビルド 20348）は、CI で確かめる。
- OS 標準の ConPTY の下で、OSC 7501 の問い合わせと DA1 の応答の順が保たれるか。
- 折り返した長い入力の右端を、シェルの行編集（readline、zle、PSReadLine）がどう書き換えるか。行が続く印を消す決まり（ADR-23）で、コピーが分かれる操作があるか。
- 同期出力の枠が、開いてから閉じるまでの時間。記録では、枠の大きさだけを数えた。
- Codex が、入力を待つ間に飾りを動かし続ける条件。色の問い合わせへの応答が原因かどうか。
- Claude Code の出力の内訳。CLI のログインが切れていて、記録を採れていない。
- Kitty keyboard protocol と win32-input-mode が同時に有効なときの、ConPTY の挙動。
- cmux の CLI の正確な引数と、JSON のメソッドの名前。実装の前に cmux の文書と照らし合わせる。
- Direct3D 11 のデバイス生成、DirectWrite の初期化、CoreText の字形の描画にかかる時間。公表された値が無い。
- GPUI のアプリの起動時間と常駐メモリ。
- Windows 11 の日本語環境に、BIZ UDGothic が必ず入っているか。
- JIS 配列での `Ctrl` + `@`、`Ctrl` + `^`、`Ctrl` + `_`、`Ctrl` + `\` の、既存端末の挙動。
- 再変換、異体字セレクタ、分解された濁点の、既存端末での対応状況。
- Claude Code の最新版での、候補ウィンドウの位置の状況。修正されないまま閉じられた Issue が複数ある。
- Windows が、解析のスレッドと圧縮のスレッドを同じ物理コアに置いた理由。考えられるのは、直前に動いていた CPU を使い続ける動作、コアを休ませる電源管理、計測プログラムが上げていたプロセスの優先度である。2026-12-18 の実行は、どれも同じコアに置かれた。機械を起動し直した後の 2026-12-19 の実行は、優先度を上げても上げなくても、置かれなかった。2 つの日の違いのうち、どれが効いたのかは、確かめていない。
- libghostty-vt（10 MB）の速さが、負荷の小さい実行の間でも、大きく動く理由（ASCII のログで 621〜820 MB/s）。
- Windows の省電力の指定（EcoQoS）が、性能の違うコアを持つ CPU で、圧縮の置き場所と速さをどう変えるか。
- Apple の文書「Tuning your code's performance for Apple silicon」の中身。ページの本文を取得できなかった。https://developer.apple.com/documentation/apple-silicon/tuning-your-code-s-performance-for-apple-silicon
