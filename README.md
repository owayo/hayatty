<p align="center">
  <img src="docs/images/app.png" width="128" alt="Hayatty">
</p>

<h1 align="center">Hayatty (疾風)</h1>

<p align="center">
  軽さと速さを追求する Windows・macOS 向けターミナル。Rust で自作した端末コアと、複数のコーディングエージェントを使い分けるワークスペースを搭載
</p>

<!-- standard:badges:start -->
<h3 align="center">対応プラットフォーム</h3>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-000000?logo=apple&amp;logoColor=white" alt="macOS">
  <img src="https://img.shields.io/badge/Windows-0078D6" alt="Windows">
</p>

<p align="center">
  <a href="README.en.md">English</a> |
  <a href="README.md">日本語</a>
</p>
<!-- standard:badges:end -->

---

Hayattyの名前は、**疾風（はやて）** と端末を表す **tty** に由来します。複数のシェルで大量のログを扱っていても、文字入力やタブの切り替えが軽快なターミナルを目指しています。

## 機能

- **ワークスペース**でプロジェクトごとにタブをまとめ、名前や絵文字で見分けられます。
- **ウィンドウサイズ**は、ステータスバーの「列数 × 行数」をクリックして指定できます。よく使うサイズは一覧に保存できます。
- **コピーとフィルタ**で、実行したコマンドや必要な出力だけを取り出せます。長い出力では操作ボタンが上部に固定されます。「⋮」から画面内の出力を MCP で共有する前に確認できます。画面の折り返しはコピー時に改行になりません。
- **Git の状態**をタブごとに確認できます。下部にリポジトリとブランチ、上部に追加・削除行数が表示されます。
- **[MCP 連携](docs/usage.md#mcp-で選択範囲を共有する)** で、選択した出力を AI に共有し、コマンド案を 1 件ずつ確認してコピーできます。タブ列の「MCP」から Codex や Claude Code の設定と、会話に貼る宛先をコピーできます。「共有一覧」から別のワークスペースのタブに移動し、共有内容を確認できます。

## 動作環境

- Windows 11（x64）
- macOS 14 以降（Apple Silicon 搭載 Mac）

## インストール

[GitHub Releases](https://github.com/owayo/hayatty/releases/latest) の **Assets** から、お使いの OS に合うインストーラーをダウンロードします。

| OS | ファイル | インストールと起動 |
|---|---|---|
| Windows | `hayatty-<version>-windows-x64-setup.exe` | インストーラーを実行し、スタートメニューから「Hayatty」を開きます。 |
| macOS（推奨） | `hayatty-<version>-macos-arm64.dmg` | DMG を開き、Hayatty を「アプリケーション」へドラッグします。 |
| macOS | `hayatty-<version>-macos-arm64.pkg` | パッケージを開いて画面の案内に従い、「アプリケーション」から「Hayatty」を開きます。 |

`<version>` は先頭の `v` を除いたリリース番号です。ポータブル版の ZIP（Windows）と tar.gz（macOS）も配布しています。各ファイルの SHA-256 は `SHA256SUMS-<version>.txt` で確認できます。

Mac で更新するときは、作業を保存して Hayatty を終了してからアプリを入れ替えてください。

### macOS のアクセス権

「システム設定」→[「プライバシーとセキュリティ」](https://support.apple.com/ja-jp/guide/mac-help/mchl211c911f/mac)で、作業に必要な権限だけを許可してください。

- 「デスクトップ」「書類」「ダウンロード」を使う場合は、**ファイルとフォルダ** で Hayatty の項目を開き、使うフォルダをオンにします。
- コマンドやコーディングエージェントが「メール」などの保護されたデータにアクセスするには、**フルディスクアクセス** が必要になることがあります。許可するには、一覧で Hayatty をオンにしてから Hayatty を再起動します。一覧にない場合は「＋」から `/Applications/Hayatty.app` を追加します。
- AppleScript で Hayatty を操作する場合は、**オートメーション** でスクリプトを実行するアプリの項目を開き、Hayatty をオンにします。

## 使い方

左の「新規ワークスペース」で作業場所を作り、タブ列の「＋」でシェルを追加します。名前をダブルクリックすると、名前やワークスペースの絵文字を変更できます。絵文字は「うれしなき」「いいね」「deploy」などで検索できます。

端末の文字をドラッグすると、マウスを離したときにコピーされます。PowerShell と zsh では、実行結果を右クリックしてコマンドだけ、出力だけ、またはその両方をコピーできます。

Vim などがマウス操作を受け取っている間も、`Shift` を押しながらドラッグすると文字をコピーできます。右下の「マウス送信中」を押すと、そのタブだけ送信を止められます。

PowerShell や zsh で `git st` と入力し、`git status --short` が候補に出たら、`Tab` で残りをすべて入力できます。`→` なら1回目で `git status` まで、2回目で `--short` まで入ります。実行するには `Enter` を押します。

### ショートカットキー

| 操作 | Windows | macOS |
|---|---|---|
| 補完候補をすべて受け入れる | `Tab` | `Tab` |
| 次の単語またはパスの一区切りを受け入れる | `→` | `→` |
| ワークスペースを追加 | `Ctrl+Shift+N` | `⌘N` |
| 新しいウィンドウ（シングルウィンドウモードではワークスペース） | — | `⇧⌘N` |
| ワークスペースを選択 | `Ctrl+Alt+1…9` | `⌘1…9` |
| 前後のワークスペース | `Ctrl+Alt+[` / `Ctrl+Alt+]` | `⌃⌘[` / `⌃⌘]` |
| ワークスペースを閉じる | `Ctrl+Shift+Alt+W` | `⇧⌘W` |
| タブを追加、閉じる | `Ctrl+Shift+T` / `Ctrl+Shift+W` | `⌘T` / `⌘W` |
| タブを選択 | `Ctrl+1…9` | `⌃1…9` |
| 次、前のタブ | `Ctrl+Tab` / `Ctrl+Shift+Tab` | `⌃Tab` / `⌃⇧Tab` |
| サイドバーを切り替え | `Ctrl+Shift+B` | `⌘B` |
| 設定 | `Ctrl+Shift+,` | `⌘,` |
| コピー、貼り付け | `Ctrl+Shift+C` / `Ctrl+Shift+V` | `⌘C` / `⌘V` |
| 出力をコピー | `Ctrl+Alt+Shift+C` | `⌥⇧⌘C` |
| 出力をフィルタ | `Alt+Shift+F` | `⌥⇧F` |
| 前後のコマンド | `Ctrl+Shift+↑` / `Ctrl+Shift+↓` | `⌘↑` / `⌘↓` |

タイトルバー左側の「設定」でテーマ、フォント、自動コピー、起動時の復元を変更できます。詳しい操作や Windows の右クリックメニュー、Mac の AppleScript については[操作ガイド](docs/usage.md)をご覧ください。

## ライセンス

[MIT ライセンス](LICENSE)で配布しています。アイコンと絵文字辞書の利用条件も同じファイルに記載しています。
