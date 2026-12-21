<p align="center">
  <img src="docs/images/app.png" width="128" alt="Hayatty (疾風)">
</p>

<h1 align="center">Hayatty (疾風)</h1>

<p align="center">
  A terminal for Windows and macOS designed for speed and low memory use, with a custom Rust core and workspaces for coding agents
</p>

<h3 align="center">Supported Platforms</h3>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-000000?logo=apple&amp;logoColor=white" alt="macOS">
  <img src="https://img.shields.io/badge/Windows-0078D6" alt="Windows">
</p>

<p align="center">
  <a href="README.en.md">English</a> |
  <a href="README.md">日本語</a>
</p>

---

Hayatty combines **hayate** (疾風, a swift wind) with **tty**, a term for a terminal. The goal is to keep typing and switching tabs fast even when several shells are streaming logs.

<p align="center">
  <img src="docs/images/screenshot-windows.png" width="800" alt="Hayatty on Windows with a PowerShell tab open and the status bar showing the hayatty repository on github.com and its main branch">
</p>

## Features

| Feature | How it works |
|---|---|
| Workspaces | Group tabs by project. Give each workspace a name and an emoji. |
| Window size | Click the columns × rows display in the status bar to resize the window. Save frequently used sizes as presets. |
| Copy and filter | Select commands or output. The controls stay at the top while you scroll through long output. Open **⋮** to preview the visible part of a command’s output before sharing it over MCP. Copying a wrapped line preserves the original text. |
| Git status | The active tab’s repository and branch appear at the bottom and the number of added and deleted lines at the top. If Git fetches from `github.com` or `gitlab.com`, the host appears beside the repository name. |
| [MCP sharing](docs/usage.md#share-a-tab-over-mcp) | Share a tab’s current screen or a fixed selection with an AI client. Copy the Codex or Claude Code configuration from **Settings → MCP**. Right-click a tab and choose **MCP接続…** to grant read access and optionally allow command input or `Enter` for that connection. |

## Requirements

- Windows 11 (x64)
- macOS 14 or later on a Mac with Apple silicon

## Installation

Download the installer for your system from **Assets** on the [latest GitHub release](https://github.com/owayo/hayatty/releases/latest).

| OS | File | Install and launch |
|---|---|---|
| Windows | `hayatty-<version>-windows-x64-setup.exe` | Run the installer, then open Hayatty from the Start menu. |
| macOS (recommended) | `hayatty-<version>-macos-arm64.dmg` | Open the DMG and drag Hayatty to Applications. |
| macOS | `hayatty-<version>-macos-arm64.pkg` | Open the package and follow the prompts, then launch Hayatty from Applications. |

`<version>` is the release number without the leading `v`. Each release also includes portable ZIP (Windows) and tar.gz (macOS) archives and SHA-256 checksums in `SHA256SUMS-<version>.txt`.

When updating on Mac, save your work and quit Hayatty before replacing the app.

On Windows, [updating from source](docs/development.md) with `install.bat` stops Hayatty and its MCP bridges at the destination. Save your work first and run the script from another terminal.

### Recommended font for Mac

We recommend installing [Fira Code](https://github.com/tonsky/FiraCode/releases/latest) on Mac. By default, Hayatty uses Fira Code Regular for Latin letters and digits in the terminal. If Fira Code is unavailable, Hayatty uses Menlo.

If you use Homebrew, run `brew install --cask font-fira-code`. If Hayatty is running, quit and reopen it after installation.

### macOS permissions

Open **System Settings** → [**Privacy & Security**](https://support.apple.com/en-us/guide/mac-help/mchl211c911f/mac) → **Full Disk Access** and turn on Hayatty.

## Usage

Choose **新規ワークスペース** in the sidebar, then use **＋** to add a shell. New tabs open in the selected tab’s working directory. Double-click a workspace or tab name to rename it. You can also give a workspace an emoji. Try searching for `うれしなき`, `いいね` or `deploy`.

Drag to select text and release to copy it. In PowerShell and zsh, right-click a result to copy the command, its output or both.

When an app such as Vim captures the mouse, hold `Shift` and drag to copy text. Click **マウス送信中** in the bottom right to pause mouse reporting for that tab.

When PowerShell or zsh suggests `git status --short` after you type `git st`, press `Tab` to fill in the whole command. Press `→` once for `git status` and again to add `--short`. Press `Enter` to run it.

### Keyboard shortcuts

| Action | Windows | macOS |
|---|---|---|
| Accept the whole suggestion | `Tab` | `Tab` |
| Accept the next word or path segment | `→` | `→` |
| New workspace | `Ctrl` + `Shift` + `N` | `⌘` + `N` |
| New window (workspace in single-window mode) | — | `⇧` + `⌘` + `N` |
| Select workspace | `Ctrl` + `Alt` + `1`…`9` | `⌘` + `1`…`9` |
| Previous or next workspace | `Ctrl` + `Alt` + `[` / `Ctrl` + `Alt` + `]` | `⌃` + `⌘` + `[` / `⌃` + `⌘` + `]` |
| Close workspace | `Ctrl` + `Shift` + `Alt` + `W` | `⇧` + `⌘` + `W` |
| New or close tab | `Ctrl` + `Shift` + `T` / `Ctrl` + `Shift` + `W` | `⌘` + `T` / `⌘` + `W` |
| Select tab | `Ctrl` + `1`…`9` | `⌃` + `1`…`9` |
| Next or previous tab | `Ctrl` + `Tab` / `Ctrl` + `Shift` + `Tab` | `⌃` + `Tab` / `⌃` + `⇧` + `Tab` |
| Toggle sidebar | `Ctrl` + `Shift` + `B` | `⌘` + `B` |
| Settings | `Ctrl` + `Shift` + `,` | `⌘` + `,` |
| Copy or paste | `Ctrl` + `Shift` + `C` / `Ctrl` + `Shift` + `V` | `⌘` + `C` / `⌘` + `V` |
| Copy output | `Ctrl` + `Alt` + `Shift` + `C` | `⌥` + `⇧` + `⌘` + `C` |
| Filter output | `Alt` + `Shift` + `F` | `⌥` + `⇧` + `F` |
| Previous or next command | `Ctrl` + `Shift` + `↑` / `Ctrl` + `Shift` + `↓` | `⌘` + `↑` / `⌘` + `↓` |

Click the app icon on the left of the title bar to check which version of Hayatty is running. The same version appears at the top of Settings (設定).

Open **設定** to change themes, fonts, automatic copying and session restoration. The [user guide](docs/usage.md) covers shortcuts, Windows Explorer integration and AppleScript on Mac.

On Windows, turn on single-window mode to open folders from File Explorer in the existing Hayatty window that uses the same settings. After updating, close all Hayatty windows and start the app again.

For faster processing of large amounts of output, try **同梱版の ConPTY を使う（試験中）** under **設定 → Windows 連携**. The setting applies to new shells.

You can try the experimental bundled ConPTY under **設定 → Windows 連携**. Hayatty uses the system version by default.

## License

Hayatty is available under the [MIT License](LICENSE). The same file includes the terms for the icons and emoji dictionaries.
