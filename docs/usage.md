# Hayatty 操作ガイド

[README](../README.md) · [English](usage.en.md)

## ワークスペースとタブ

Windows ではスタートメニューの「Hayatty」、Mac では `Hayatty.app` を開きます。左の「新規ワークスペース」で作業を分け、タブ列の「＋」でシェルを追加します。切り替えても各ワークスペースで選んだタブは変わりません。最後のタブやワークスペースを閉じる前に確認が出ます。

名前を変えるには、ワークスペース名やタブ名をダブルクリックします。ワークスペースの「絵文字を選択」を押すと、絵文字だけの一覧が開きます。アイコンをクリックするか Tab でカテゴリを切り替えます。「うれしなき」「いいね」「deploy」「`:+1:`」のように、かな読み、通称、英語、ショートコードで検索できます。スペースで区切って「ねこ 顔」のように絞り込むこともできます。矢印キーと Enter で選んでから「保存」を押します。絵文字欄への貼り付けも可能です。「なし」で元のアイコンに戻せます。

ウィンドウの端や角をドラッグして大きさを変えると、次回もそのサイズで開きます。タイトルバー左側にはアプリアイコン、サイドバーの開閉ボタン、「設定」が並びます。

「一般」の「シングルウィンドウモード」は初期状態でオンです。Windows で再起動したときや、Mac で実行ファイルをもう一度起動したときは、最後に使ったウィンドウにワークスペースが増えます。Mac でシェルからフォルダを開くには `~/Applications/Hayatty.app/Contents/MacOS/hayatty --directory "$PWD"` を実行します。設定がオフなら別ウィンドウが開きます。Mac で Dock のアイコンをクリックすると、選択中のタブがあるウィンドウに戻ります。「先頭タブと同じフォルダならタブで開く」をオンにすると、条件に合うワークスペースにタブが加わります。複数ある場合は選択中のワークスペースが優先です。

「起動時に前回のワークスペースを復元」をオンにすると、ワークスペースとタブの名前や並び順が元に戻ります。絵文字、作業フォルダ、どのタブを選んでいたかも引き継ぎます。初期状態はオフです。復元したタブではシェルを新しく起動します。コマンドや出力は保存しません。バッチファイルは別のウィンドウで開きます。

「外観」ではテーマやサイドバーを、「操作」ではコピーやフィルタを設定できます。「Windows 連携」は Windows でのみ表示します。

## フォント

「設定」→「フォント」で、UI の書体とサイズ（初期値 14）、端末の日本語と英数字の書体、端末のサイズ（初期値 13）を変更できます。書体名を入力して候補を絞り込み、クリックまたは上下キーと Enter で選びます。画面下の見本と端末にすぐ反映されます。

Windows では日本語に BIZ UDゴシック、英数字に Cascadia Mono を優先します。見つからない場合はそれぞれ游ゴシック、Consolas を使います。Mac では日本語にシステム標準、英数字に Fira Code Regular を使います。Fira Code が未インストールの場合は Menlo を使います。

「既定に戻す」を押すと、端末の両方の書体とサイズが初期値に戻ります。UI の設定は維持されます。片方の書体だけ戻す場合は、候補の先頭にある「既定」を選んでください。

## 設定ファイル

設定は両 OS とも `~/.config/hayatty/config.toml` に保存し、初回に旧版の設定を引き継ぎます。`XDG_CONFIG_HOME` に絶対パスを指定すると、そこが `~/.config` の代わりになります。同じフォルダに `window-size.json` と、復元を有効にした場合は `workspaces.json` が入ります。エクスプローラーとの連携には Windows のレジストリを使います。

```toml
ui-font-size = 14
terminal-font-size = 13
# 書体を固定する場合の例。省略すると OS ごとの既定を使います。
# terminal-font-japanese = "BIZ UDGothic"
# terminal-font-latin = "Cascadia Mono"
single-window = true
match-first-tab-folder = false
restore-workspaces = false
copy-on-select = true
```

Mac では、プロンプトの Apple やフォルダのアイコンなど、英数字の書体にない私用領域の記号を `terminal-symbol-fonts` に並べた順に探します。既定ではインストール済みの Symbols Nerd Font Mono、MesloLGS NF を使います。特定の文字を専用の書体で描く場合は、次のように単一のコードポイントまたは両端を含む範囲を指定します。書体名はこの Mac にインストールしたものに合わせ、編集後にアプリを開き直してください。

```toml
terminal-symbol-fonts = ["MesloLGS NF", "Symbols Nerd Font Mono"]
terminal-font-codepoint-map = { "U+100000-U+100004" = "My Symbol Font" }
```

## 外観

**テーマ**はダーク、ブルー、プラム、ライトから選べます。**カスタム**では、背景色・文字色・アクセントをパレット、RGB スライダー、`#63E6CB` のような6桁のカラーコードで指定できます。色を選ぶとすぐにウィンドウ全体で確認できます。「適用」で保存し、Esc で編集前の配色に戻ります。ほかのテーマに切り替えても、保存したカスタム配色は残ります。

テーマを変えると、UI と端末の背景色・標準文字色が変わります。コマンドが指定した色はそのまま表示されます。

タイトルバー右側の追加・削除行数は選択中のタブの作業フォルダにある Git リポジトリ全体の差分です。`HEAD` と比較し、ステージ済みの変更を含めます。未追跡ファイルは数えません。

ステータスバーには、選択中のタブのリポジトリ名とブランチ名が表示されます。差分の行数を非表示にしても確認できます。ブランチを離れて特定のコミットを開いたときは、短いコミット ID が表示されます。Git 管理外のフォルダではアイコンも名前も表示されません。

ステータスバーの文字サイズは UI の設定に合わせます。Windows の初期書体はステータスバーが Segoe UI、ほかの UI が Yu Gothic UI です。別の書体を選ぶとステータスバーにも反映されます。

## 入力補完

PowerShell や zsh で `git st` と入力し、`git status --short` が候補に出たら、`Tab` で残りをすべて入力できます。`→` なら1回目で `git status` まで、2回目で `--short` まで入ります。実行するには `Enter` を押します。

パスはフォルダごとに補完できます。たとえば `cd proj` に対して `cd projects/demo` が候補に出たとき、最初の `→` で `cd projects/` まで入ります。引用符の中の空白では区切りません。候補がないときや行の途中では、`Tab` は通常の補完、`→` はカーソル移動に使えます。

Windows では PSReadLine のインライン予測を使います。予測に対応していない旧版では元のキー操作が残ります。Mac の zsh では、読み込み済みの zsh-turbo や zsh-autosuggestions を利用します。どちらもない場合は直近200件の履歴から候補を探します。このキー操作は Hayatty 内のシェルの入力行だけに適用されます。

## ショートカットキー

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

ワークスペースとタブのキーは [cmux](https://cmux.com/docs/keyboard-shortcuts) に、出力の操作は [Warp](https://docs.warp.dev/terminal/blocks/block-actions/) に合わせています。

## コマンドをコピーする、出力を絞り込む

端末の文字をドラッグで選択すると、マウスを離した時点で選択範囲をコピーします。自動コピーを止めるには「設定」→「操作」→「選択した文字を自動でコピー」をオフにしてください。手動コピーには Windows で `Ctrl+Shift+C`、Mac で `⌘C` を使えます。

PowerShell と zsh では、実行したコマンドや出力を右クリックするか、右端の「⋮」を押します。コマンドと出力を別々にコピーすることも、まとめてコピーすることもできます。プロンプトや作業フォルダだけをコピーする操作もあります。

「コマンドをコピー」と「コマンドと出力をコピー」では、プロンプト末尾の記号（`>`、`$`、`%`、`#`）をコマンドの先頭に一度だけ付けます。例えば `PS C:\work> git status` は `> git status` になります。記号を判定できない場合は PowerShell で `>`、Unix 系シェルで `$` を使います。貼り付けて実行したい場合は、設定の「コマンドのコピー時にプロンプト記号を付ける」をオフにしてください。出力のみのコピーや範囲選択には記号を付けません。

下部の操作は選択中か直近のコマンドに適用します。「フィルタ」に文字を入れると一致する行が残ります。「Aa」で大文字と小文字を区別し、「除外」で一致しない行を残せます。「結果をコピー」で表示対象の行をまとめてコピーし、Esc で元の画面に戻ります。ユーザーのシェル設定ファイルは書き換えません。

## macOS の AppleScript

Hayatty.app をインストールして一度開きます。使えるコマンドは [AppleScript の辞書](../packaging/Hayatty.sdef) にあります。`list workspaces` と `list tabs workspace ID w` で ID を取得し、`select workspace w` と `select tab t workspace ID w` で切り替えます。タブの ID はワークスペースごとに割り当てます。`do script` は実行の完了を待たずに戻ります。zsh 連携時は `read output` で直近のコマンドの出力を実行中でも取得できます。

```applescript
tell application id "dev.owayo.hayatty"
    set w to create workspace working folder "/tmp"
    set t to create tab workspace ID w working folder "/tmp"
    do script "pwd" workspace ID w tab ID t
    repeat 100 times
        delay 0.1
        set outputText to read output workspace ID w tab ID t
        if outputText is not "" then return outputText
    end repeat
end tell
```

## Windows のエクスプローラーから開く

フォルダ本体かフォルダ内の空白部分を右クリックし、**Hayatty で開く** を選ぶと、その場所で PowerShell が起動します。Windows 11 では最初のメニューに表示する拡張機能をインストーラーが登録します。[未署名の開発用パッケージ](https://learn.microsoft.com/en-us/windows/msix/package/unsigned-package) の登録には管理者の承認が必要です。登録できなかった場合は [その他のオプションを確認](https://blogs.windows.com/blog/2021/07/19/extending-the-context-menu-and-share-dialog-in-windows-11/) から開けます。コマンドラインでは `hayatty.exe --directory <フォルダ>` で同じ場所を指定できます。

インストーラーの **右クリックに「Hayatty で開く」を追加** は初回はオンです。インストール後も「設定」で変更でき、更新時にはその選択を引き継ぎます。

「設定」の「.bat と .cmd を Hayatty で開く」を有効にすると、エクスプローラーのダブルクリックでそのファイルのある場所から実行し、終了コードと出力を残します。信頼できるファイルだけを開いてください。初期状態はオフです。同じ設定から解除できます。対象は現在のユーザーのファイル操作に限り、Windows の既定のコンソールホストには影響しません。
