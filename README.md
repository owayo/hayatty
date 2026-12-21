<p align="center">
  <img src="docs/images/app.png" width="128" alt="Hayatty (疾風)">
</p>

<h1 align="center">Hayatty (疾風)</h1>

<p align="center">
  軽さと速さを追求する Windows・macOS 向けターミナル。Rust で自作した端末コアと、複数のコーディングエージェントを使い分けるワークスペースを搭載
</p>

<h3 align="center">対応プラットフォーム</h3>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-000000?logo=apple&amp;logoColor=white" alt="macOS">
  <img src="https://img.shields.io/badge/Windows-0078D6" alt="Windows">
</p>

<p align="center">
  <a href="README.en.md">English</a> |
  <a href="README.md">日本語</a>
</p>

---

Hayattyの名前は、**疾風（はやて）** と端末を表す **tty** に由来します。複数のシェルで大量のログを扱っていても、文字入力やタブの切り替えが軽快なターミナルを目指しています。

<p align="center">
  <img src="docs/images/screenshot-windows.png" width="800" alt="Windows 版 Hayatty で PowerShell を開き、ステータスバーにリポジトリ名 hayatty、取得元 github.com、ブランチ main を表示した画面">
</p>

## 機能

| 機能 | できること |
|---|---|
| ワークスペース | プロジェクトごとにタブをまとめ、名前や絵文字で見分けられます。 |
| ウィンドウサイズ | ステータスバーの「列数 × 行数」をクリックしてサイズを指定できます。よく使うサイズは一覧に保存できます。 |
| コピーとフィルタ | 実行したコマンドや必要な出力だけを取り出せます。長い出力では操作ボタンが上部に固定されます。「⋮」から MCP で共有する前に画面内の出力を確認できます。画面の折り返しはコピー時に改行になりません。 |
| Git の状態 | 選択中のタブのリポジトリ名とブランチ名は画面下部に、追加・削除行数は上部に表示されます。取得元が `github.com` または `gitlab.com` なら、リポジトリ名の横にホスト名も表示されます。 |
| [MCP 連携](docs/usage.ja.md#mcp-でタブを共有する) | AI にタブの現在の画面や選択範囲を共有できます。初回は「設定」→「MCP」から Codex または Claude Code 用の設定をコピーします。タブを右クリックして「MCP接続…」を選ぶと、読み取りに加えてコマンド送信や `Enter` を接続ごとに許可できます。 |

## 動作環境

- Windows 11（x64）
- macOS 14 以降（Apple Silicon 搭載 Mac）

## インストール

[GitHub Releases](https://github.com/owayo/hayatty/releases/latest) の **Assets** から、お使いの OS に合うインストーラーをダウンロードします。

| OS | ファイル | インストールと起動 |
|---|---|---|
| Windows | `hayatty-<バージョン>-windows-x64-setup.exe` | インストーラーを実行し、スタートメニューから「Hayatty」を開きます。 |
| macOS（推奨） | `hayatty-<バージョン>-macos-arm64.dmg` | DMG を開き、Hayatty を「アプリケーション」へドラッグします。 |
| macOS | `hayatty-<バージョン>-macos-arm64.pkg` | パッケージを開いて画面の案内に従い、「アプリケーション」から「Hayatty」を開きます。 |

`<バージョン>` は先頭の `v` を除いたリリース番号です。ポータブル版の ZIP（Windows）と tar.gz（macOS）も配布しています。各ファイルの SHA-256 は `SHA256SUMS-<バージョン>.txt` で確認できます。

Mac で更新するときは、作業を保存して Hayatty を終了してからアプリを入れ替えてください。

Windows で[ソースから更新](docs/development.ja.md)する場合、`install.bat` は更新先の Hayatty と MCP 中継を自動で終了します。先に作業を保存し、別のターミナルから実行してください。

### Mac の推奨フォント

Mac では [Fira Code](https://github.com/tonsky/FiraCode/releases/latest) のインストールをおすすめします。既定の設定では、端末の英数字に Fira Code Regular を使います。未インストールの場合は Menlo を使います。

Homebrew をお使いの場合は `brew install --cask font-fira-code` でインストールできます。Hayatty を起動中なら、インストール後に開き直してください。

### macOS のアクセス権

「システム設定」→[「プライバシーとセキュリティ」](https://support.apple.com/ja-jp/guide/mac-help/mchl211c911f/mac)→ **フルディスクアクセス** で Hayatty をオンにしてください。

## 使い方

左の「新規ワークスペース」で作業場所を作り、タブ列の「＋」でシェルを追加します。新しいタブは、選択中のタブと同じ作業フォルダで開きます。名前をダブルクリックすると、名前やワークスペースの絵文字を変更できます。絵文字は「うれしなき」「いいね」「deploy」などで検索できます。

端末の文字をドラッグすると、マウスを離したときにコピーされます。PowerShell と zsh では、実行結果を右クリックしてコマンドだけ、出力だけ、またはその両方をコピーできます。

Vim などがマウス操作を受け取っている間も、`Shift` を押しながらドラッグすると文字をコピーできます。右下の「マウス送信中」を押すと、そのタブだけ送信を止められます。

PowerShell や zsh で `git st` と入力し、`git status --short` が候補に出たら、`Tab` で残りをすべて入力できます。`→` なら1回目で `git status` まで、2回目で `--short` まで入ります。実行するには `Enter` を押します。

### ショートカットキー

| 操作 | Windows | macOS |
|---|---|---|
| 補完候補をすべて受け入れる | `Tab` | `Tab` |
| 次の単語またはパスの一区切りを受け入れる | `→` | `→` |
| ワークスペースを追加 | `Ctrl` + `Shift` + `N` | `⌘` + `N` |
| 新しいウィンドウ（シングルウィンドウモードではワークスペース） | — | `⇧` + `⌘` + `N` |
| ワークスペースを選択 | `Ctrl` + `Alt` + `1`…`9` | `⌘` + `1`…`9` |
| 前後のワークスペース | `Ctrl` + `Alt` + `[` / `Ctrl` + `Alt` + `]` | `⌃` + `⌘` + `[` / `⌃` + `⌘` + `]` |
| ワークスペースを閉じる | `Ctrl` + `Shift` + `Alt` + `W` | `⇧` + `⌘` + `W` |
| タブを追加、閉じる | `Ctrl` + `Shift` + `T` / `Ctrl` + `Shift` + `W` | `⌘` + `T` / `⌘` + `W` |
| タブを選択 | `Ctrl` + `1`…`9` | `⌃` + `1`…`9` |
| 次、前のタブ | `Ctrl` + `Tab` / `Ctrl` + `Shift` + `Tab` | `⌃` + `Tab` / `⌃` + `⇧` + `Tab` |
| サイドバーを切り替え | `Ctrl` + `Shift` + `B` | `⌘` + `B` |
| 設定 | `Ctrl` + `Shift` + `,` | `⌘` + `,` |
| コピー、貼り付け | `Ctrl` + `Shift` + `C` / `Ctrl` + `Shift` + `V` | `⌘` + `C` / `⌘` + `V` |
| 出力をコピー | `Ctrl` + `Alt` + `Shift` + `C` | `⌥` + `⇧` + `⌘` + `C` |
| 出力をフィルタ | `Alt` + `Shift` + `F` | `⌥` + `⇧` + `F` |
| 前後のコマンド | `Ctrl` + `Shift` + `↑` / `Ctrl` + `Shift` + `↓` | `⌘` + `↑` / `⌘` + `↓` |

タイトルバー左側のアプリアイコンをクリックすると、実行中のバージョンを確認できます。「設定」の上部にも同じバージョンが表示されます。

「設定」ではテーマ、フォント、自動コピー、起動時の復元を変更できます。詳しい操作や Windows の右クリックメニュー、Mac の AppleScript については[操作ガイド](docs/usage.ja.md)をご覧ください。

Windows で「シングルウィンドウモード」をオンにすると、エクスプローラーの「Hayatty で開く」で指定したフォルダは、同じ設定を使っている既存のウィンドウで開きます。更新後は開いている Hayatty を一度終了してから起動してください。

大量のログを扱うときは、「設定」→「Windows 連携」で「同梱版の ConPTY を使う（試験中）」をオンにすると、出力の処理が速くなることがあります。次に開くシェルから有効です。

「設定」→「Windows 連携」で同梱版の ConPTY を試せます。既定では OS 標準を使います。

## ライセンス

[MIT ライセンス](LICENSE)で配布しています。アイコンと絵文字辞書の利用条件も同じファイルに記載しています。
