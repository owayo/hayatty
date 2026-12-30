# Hayatty privacy policy

Updated December 29, 2026 · [日本語](privacy.ja.md)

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
