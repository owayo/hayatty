# Hayatty プライバシーポリシー

2026 年 12 月 29 日更新 · [English](#hayatty-privacy-policy)

Hayatty の開発者は、アプリから端末の入出力、利用統計、個人情報を収集しません。アプリの利用にアカウントは不要です。

## この端末で扱う情報

- Hayatty は入力をシェルや実行中のプログラムに渡し、出力とスクロール履歴をメモリに保持します。端末の出力をワークスペースの復元用ファイルには保存しません。シェルやコマンドが独自に履歴を保存する場合があります。
- Git の状態を表示するために、作業フォルダのリポジトリ、ブランチ、リモートのホスト名、変更行数を調べます。コピーや貼り付けには OS のクリップボードを使います。選択時の自動コピーは設定でオフにできます。
- 設定とウィンドウサイズは `~/.config/hayatty` に保存します。`XDG_CONFIG_HOME` が絶対パスの場合はその下の `hayatty` を使います。復元を有効にすると、ワークスペースやタブの名前、作業フォルダなども保存します。設定画面で復元をオフにすると保存した配置を削除します。設定ファイルを直接編集してオフにした場合は、設定画面で再びオンにするときに、使用中のウィンドウがなければ古い配置を削除します。設定も消すにはアプリを終了してこのフォルダを削除してください。

- ワークスペースに絵文字を付けると、先頭タブの作業フォルダの絶対パスと絵文字を、同じ設定フォルダの `workspace-emojis.json` に保存します。復元をオフにしても残ります。そのフォルダの記録を消すには、絵文字の「なし」を選んで「保存」を押してください。
- 複数のウィンドウを復元するため、`workspaces.lock` にプロセスとウィンドウの ID、閉じた時刻を記録します。次に復元を有効にして起動したときに、この記録をリセットします。

## 他のプログラムと共有する情報

MCP 連携は任意です。接続を受け付けると、同じ端末上の MCP クライアントが接続先の情報を取得できます。許可したクライアントは共有した画面や選択範囲を読み取れます。追加で許可すると、コマンドの入力や実行もできます。許可は接続ごとに 15 分間有効で、タブの MCP アイコンから一時停止や切断ができます。

「LAN で AI 会話」を選ぶと、承認した相手と表示名、参加者 ID、接続先、配送状態、送信した文章を共有します。通信は LAN 内で暗号化します。個別の本文は宛先にだけ送ります。画面や入力は共有しません。Hayatty は会話をメモリで扱い、終了時に破棄します。相手に届いた文章は取り消せません。

シェルで実行したコマンドや、連携先の AI クライアントが外部サービスに情報を送る場合があります。保存期間や削除方法は各サービスの規約をご確認ください。パスワードや秘密鍵を含む画面は共有しないでください。

脆弱性については、[報告方法](../SECURITY.md)をご確認のうえ、[非公開のフォーム](https://github.com/owayo/hayatty/security/advisories/new)からお知らせください。

一般のお問い合わせは [GitHub Issues](https://github.com/owayo/hayatty/issues) で受け付けます。投稿は公開されます。個人情報や端末のログは添付しないでください。

# Hayatty privacy policy

Updated December 29, 2026

The developer does not collect terminal input, output, usage analytics or personal information through Hayatty. You can use the app without an account.

## Local data

Hayatty passes input to the shell or running program and keeps terminal output and scrollback in memory. Restoring a workspace does not restore its output. Shells and commands may keep their own history. Hayatty reads local Git information to show the repository, branch, remote host and line counts. Copy and paste use the system clipboard. You can turn off automatic copying on selection.

Settings and window size are stored in `~/.config/hayatty`, or in `hayatty` under an absolute `XDG_CONFIG_HOME`. Optional session restore saves workspace and tab names, working directories and layout. Turning off restore in Settings deletes the saved layout. If you disable it by editing the file, the layout stays until you turn restore back on in Settings with no window using it. To remove settings, quit Hayatty and delete this folder.

When you set a workspace emoji, Hayatty saves the emoji and the absolute path of the first tab’s working directory in `workspace-emojis.json` in the same settings folder. This entry remains even if you turn off restore. To remove it, select **None** for the emoji and click **Save**.

To restore multiple windows, Hayatty records process and window IDs and window closing times in `workspaces.lock`. Hayatty resets these records the next time it starts with restore enabled.

## Sharing with other programs

MCP is optional. When you invite a connection, local MCP clients can discover the pending connection. An approved client can read the shared screen or selection. You can separately allow command input and execution. Access lasts 15 minutes per connection. Use the MCP icon on the tab to pause or disconnect.

LAN agent chat shares display names, peer IDs, connection addresses, delivery status and messages with approved peers over encrypted LAN connections. Direct messages go only to their recipient. Chat grants no screen or input access. Hayatty keeps chat data in memory and discards it when the session ends. It cannot recall messages already delivered.

Commands you run and AI clients you connect may send data to external services. Review those services' policies for retention and deletion. Avoid sharing passwords or private keys.

For suspected vulnerabilities, read the [reporting guidelines](../SECURITY.md#report-a-vulnerability) and use the [private reporting form](https://github.com/owayo/hayatty/security/advisories/new).

For general questions, contact the developer through [GitHub Issues](https://github.com/owayo/hayatty/issues). Posts are public. Please leave out personal data and terminal logs.
