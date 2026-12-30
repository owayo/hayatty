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
  <a href="https://github.com/owayo/hayatty/actions/workflows/ci.yml"><img src="https://github.com/owayo/hayatty/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/owayo/hayatty/releases/latest"><img src="https://img.shields.io/github/v/release/owayo/hayatty" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License"></a>
</p>

<p align="center">
  <a href="README.md">日本語</a> |
  <a href="README.en.md">English</a>
</p>

---

Hayatty combines **hayate** (疾風, a swift wind) with **tty**, a term for a terminal. The goal is to keep typing and switching tabs fast even when several shells are streaming logs.

<p align="center">
  <img src="docs/images/screenshot-windows-en.png" width="800" alt="Hayatty on Windows with three workspaces in the sidebar. The PowerShell tab in the selected Library workspace shows five passing tests.">
</p>

## Features

| Feature | How it works |
|---|---|
| Workspaces | Group tabs by project. Give each workspace a name and an emoji. |
| Working directory | New tabs inherit the selected tab’s working directory. Hayatty also supports shells that send OSC 9;9 on Windows or OSC 7 on Mac. |
| Line drawing | Table borders drawn with DEC Special Graphics stay intact when you copy them. |
| Cursor | Blinks while waiting and lights up as soon as you press a key or output arrives. Editors can select a block, underline or bar, blinking or steady, with DECSCUSR. |
| [Image previews](docs/usage.md#see-images-you-paste-into-claude-code) | Click an image thumbnail in Claude Code to view it at native size. Windows requires bundled ConPTY, the default. |
| Reverse video | `CSI ?5h` swaps the default text and background colors in the current tab. `CSI ?5l` restores them. |
| Tab titles | Tabs show the title set by the app with OSC 0 or 2. A name you set takes precedence. Hover over a tab to read its full title. |
| Tab width | Tabs share the available space equally. You can toggle this in **Settings → Theme → Auto-adjust tab width**. |
| Tab progress | See the progress of tools that send OSC 9;4 next to the tab name. |
| Agent status | See when a tool that sends OSC 7501 needs approval or finishes. Click its notification to open the tab. |
| Window size | Click the columns × rows display in the status bar to resize the window. Save frequently used sizes as presets. |
| Copy and filter | Select commands or output. The controls stay at the top while you scroll through long output. Open **⋮** to preview the visible part of a command’s output before sharing it over MCP. Copying a wrapped line preserves the original text. |
| Git status | The active tab’s repository and branch appear at the bottom and the number of added and deleted lines at the top. The host Git fetches from, such as `github.com`, appears beside the repository name. |
| [MCP sharing](docs/usage.md#share-a-tab-over-mcp) | Share a tab’s current screen or a fixed selection with an AI client. Copy the Codex or Claude Code configuration from **Settings → MCP**. Right-click a tab and choose **MCP connection…** to grant read access and optionally allow command input or `Enter` for that connection. |
| [LAN agent chat](docs/usage.md#connect-agents-over-a-lan) | Let Codex CLI and Claude Code on different PCs in the same LAN exchange direct or group messages. Approve each peer and share messages only. |

## Requirements

- Windows 11 (x64)
- macOS 14 or later on a Mac with Apple silicon

## Installation

On Windows, install Hayatty from the [Microsoft Store](https://apps.microsoft.com/detail/9n071wjwh4v2).

<p align="center">
  <a href="https://apps.microsoft.com/detail/9n071wjwh4v2"><img src="https://get.microsoft.com/images/en-us%20dark.svg" alt="Download from the Microsoft Store"></a>
</p>

On Apple silicon Macs, you can also install Hayatty with [Homebrew](https://github.com/owayo/homebrew-hayatty).

```bash
brew install --cask owayo/hayatty/hayatty
```

Apple has not notarized the Mac build, so [macOS may show a warning](https://support.apple.com/102445) the first time you open it.

### Download from GitHub Releases

Download the installer for your system from **Assets** on the [latest GitHub release](https://github.com/owayo/hayatty/releases/latest).

| OS | File | Install and launch |
|---|---|---|
| Windows | `hayatty-<version>-windows-x64-setup.exe` | Run the installer, then open Hayatty from the Start menu. |
| macOS (recommended) | `hayatty-<version>-macos-arm64.dmg` | Open the DMG and drag Hayatty to Applications. |
| macOS | `hayatty-<version>-macos-arm64.pkg` | Open the package and follow the prompts, then launch Hayatty from Applications. |

`<version>` is the release number without the leading `v`. Each release also includes portable ZIP (Windows) and tar.gz (macOS) archives and SHA-256 checksums in `SHA256SUMS-<version>.txt`.

When updating on Mac, save your work and quit Hayatty before replacing the app.

If you update from source, see the [development guide](docs/development.md) for how the update affects running shells.

### Fonts on Mac

The Mac app includes [Fira Code](https://github.com/tonsky/FiraCode/releases/latest) Regular and Bold for Latin text and [Symbols Nerd Font Mono](https://github.com/ryanoasis/nerd-fonts/tree/master/patched-fonts/NerdFontsSymbolsOnly) for prompt icons. Both work without a separate installation.

If the same fonts are installed on your Mac, Hayatty uses the installed copies first. Turn on **Prefer bundled** in **Settings** → **Fonts** to switch to the bundled copies. The default for Latin text is Fira Code. You can select Menlo or another font on the same page.

### macOS permissions

Open **System Settings** → [**Privacy & Security**](https://support.apple.com/en-us/guide/mac-help/mchl211c911f/mac) → **Full Disk Access** and turn on Hayatty.

## Usage

Choose **New workspace** in the sidebar, then use **＋** to add a shell. New tabs open in the selected tab’s working directory. Drag workspaces up or down and tabs left or right to reorder them. Use the right-click menu to move an item without switching to it. Double-click a workspace or tab name to rename it. You can also give a workspace an emoji. Try searching for `うれしなき`, `いいね` or `deploy`.

By default, a workspace shows the name of the first tab’s Git repository, or its working folder outside Git. Choose **Settings → Theme → Workspace name** to switch to **Folder** or **Number**. A name you set takes priority, even after restoring a session. To return to automatic naming, right-click the workspace and choose **Reset workspace name**.

Drag the right edge of the sidebar to resize it. Hayatty remembers the width the next time you open it.

Hayatty remembers the emoji you save for the first tab’s working directory. Open a new workspace in that directory to see the emoji again, even after restarting Hayatty. If the workspace has no emoji, changing to that directory in the first tab also applies it. Choose **None** and save to forget the emoji for that directory.

Drag to select text and release to copy it. On the primary screen, drag past the top or bottom of the terminal to scroll and extend the selection beyond the visible rows. Right-click in the terminal to paste at the cursor. In PowerShell and zsh, hold `Shift` and right-click a result to copy the command, its output or both.

On the primary screen with shell integration enabled, you can scroll back to read previous output after pressing `Ctrl` + `L` at a prompt. This works when there’s no output below the prompt and the shell leaves scrollback intact.

To copy just a column of a table, hold `Alt` on Windows or `Option` on Mac while dragging.

When an app such as Vim captures the mouse, hold `Shift` and drag to copy text. Click **Mouse on** in the bottom right to pause mouse reporting for that tab.

When a pager or another app enables mode 1007 on the alternate screen, vertical scrolling sends up and down arrow keys while mouse tracking is off. On Windows, this works with bundled ConPTY, the default, but not with inbox ConPTY.

Hover over a link in the terminal to see a hand pointer and the destination in the status bar. Hold `⌘` on macOS or `Ctrl` on Windows and click to open it in the default app. Hayatty recognizes labeled links from AI agents (OSC 8), web URLs and paths such as `./README.md`. Hayatty asks for confirmation before opening a local file.

To copy the address without opening it, hold `Shift`, right-click a labeled web or email link and choose **Copy link address**.

Drop images, other files or folders from Finder or File Explorer onto the terminal to paste their absolute paths at the cursor in the target pane. Dropping files on a divider does nothing. Hayatty pastes multiple paths together, separated by spaces. When working with an AI agent, add your instructions and press `Enter` to send them.

When PowerShell or zsh suggests `git status --short` after you type `git st`, press `Tab` to fill in the whole command. Press `→` once for `git status` and again to add `--short`. Press `Enter` to run it.

### View build logs directly

Use `--log` on Windows or macOS for commands that need no input. Hayatty runs the executable with the supplied arguments in the current directory. The separate log window is excluded from workspace saving and restoration.

```powershell
& "$env:LOCALAPPDATA\Programs\Hayatty\hayatty.exe" --log cargo build --color always
```

```bash
/Applications/Hayatty.app/Contents/MacOS/hayatty --log cargo build --color always
```

Standard input returns EOF. Hayatty reads standard output and standard error from one pipe and displays UTF-8 in arrival order. Buffering in the command can affect that order. ANSI colors work, though some programs omit colors or progress updates when writing to a pipe.

Press `Ctrl` + `C` or close the tab to cancel. The tab keeps the final output and shows the command’s exit code, such as `Exit 0`. Use a regular tab for interactive programs or commands that require console APIs. Windows `--batch` continues to use ConPTY.

### Keyboard shortcuts

Press `Ctrl` + `T` on Windows or `⌘` + `T` on macOS to open a tab. If you use `Ctrl` + `T` for the Claude Code checklist or the fzf file picker on Windows, open **Settings → Keys**, click **New Tab** and press the previous shortcut, `Ctrl` + `Shift` + `T`.

| Action | Windows | macOS |
|---|---|---|
| Accept the whole suggestion | `Tab` | `Tab` |
| Accept the next word or path segment | `→` | `→` |
| New workspace | `Ctrl` + `Shift` + `N` | `⌘` + `N` |
| New window (workspace in single-window mode) | — | `⇧` + `⌘` + `N` |
| Select workspace | `Ctrl` + `Alt` + `1`…`9` | `⌘` + `1`…`9` |
| Previous or next workspace | `Ctrl` + `Alt` + `[` / `Ctrl` + `Alt` + `]` | `⌃` + `⌘` + `[` / `⌃` + `⌘` + `]` |
| Close workspace | `Ctrl` + `Shift` + `Alt` + `W` | `⇧` + `⌘` + `W` |
| New or close tab | `Ctrl` + `T` / `Ctrl` + `Shift` + `W` | `⌘` + `T` / `⌘` + `W` |
| Select tab | `Ctrl` + `1`…`9` | `⌃` + `1`…`9` |
| Open the latest notification | `Ctrl` + `Shift` + `U` | `⇧` + `⌘` + `U` |
| Split right or down | `Ctrl` + `Alt` + `D` / `Ctrl` + `Alt` + `Shift` + `D` | `⌘` + `D` / `⇧` + `⌘` + `D` |
| Focus a neighboring pane | `Ctrl` + `Alt` + arrow | `⌥` + `⌘` + arrow |
| Toggle pane zoom | `Ctrl` + `Alt` + `Z` | `⌥` + `⌘` + `Z` |
| Equalize widths of side-by-side panes and heights of stacked panes | `Ctrl` + `Alt` + `E` | `⌥` + `⌘` + `E` |
| Next or previous tab | `Ctrl` + `Tab` / `Ctrl` + `Shift` + `Tab` | `⌃` + `Tab` / `⌃` + `⇧` + `Tab` |
| Toggle sidebar | `Ctrl` + `Shift` + `B` | `⌘` + `B` |
| Title bar menu | `Ctrl` + `Shift` + `P` | — |
| Settings | `Ctrl` + `Shift` + `,` | `⌘` + `,` |
| Copy or paste | `Ctrl` + `Shift` + `C` / `Ctrl` + `V` or `Ctrl` + `Shift` + `V` | `⌘` + `C` / `⌘` + `V` |
| Paste text from clipboard history | Press `Win` + `V` and choose an item | — |
| Copy output | `Ctrl` + `Alt` + `Shift` + `C` | `⌥` + `⇧` + `⌘` + `C` |
| Find in tab history | `Ctrl` + `Shift` + `F` | `⌘` + `F` |
| Filter output | `Alt` + `Shift` + `F` | `⌥` + `⇧` + `F` |
| Previous or next command | `Ctrl` + `Shift` + `↑` / `Ctrl` + `Shift` + `↓` | `⌘` + `↑` / `⌘` + `↓` |

The title bar shows the running version next to Hayatty. If space is tight, click the app icon on the left or check the top of Settings to see the version.

Find **File**, **Edit**, **View** and **Window** in the macOS menu bar or to the right of **Settings** in the Windows title bar. On Windows, a single button with three lines opens all four menus when space is tight.

Click **Split Right** or **Split Down** at the right end of the tab bar to split the focused pane. The colored half of the icon shows where the new pane will open. Hover to preview its position and see the assigned shortcut. If a button is dimmed, hover to see how to enable it in the title bar. In narrow windows, use the **File** menu when the buttons are hidden.

Move the pointer over a divider until it becomes a double arrow, then drag to adjust the width or height. Click **×** in the upper-right corner of a pane to see how many tabs will close. Choose **Close** to close all tabs in that pane and end their running processes.

Switch between Japanese and English in **Settings → General → Display language**. The default, **Auto**, follows OS preferences and falls back to English.

Enable session restoration to reopen the layout of each window you closed. Single-window mode combines all saved workspaces in one window.

Open **Settings** to change themes, the cursor color, fonts, automatic copying and session restoration. The [user guide](docs/usage.md) covers shortcuts, Windows Explorer integration and AppleScript on Mac.

In the Microsoft Store edition, open **Settings → Windows** to enable the desktop shortcut and Explorer menu independently. Both start off.

On Windows, turn on single-window mode to open folders from File Explorer in the existing Hayatty window that uses the same settings. After updating, close all Hayatty windows and start the app again.

On Windows, Hayatty runs shells through its own copy of ConPTY. To use inbox ConPTY instead, turn off **Use bundled ConPTY** under **Settings → Windows**. The setting applies to new shells.

## Performance

Hayatty processed ANSI-colored logs about 5% faster than Windows Terminal on Windows 11 and about 38% faster than Ghostty on an Apple M2 Mac. On the Mac, the throughput ranges for ASCII and Japanese logs overlapped.

See the [benchmark results](docs/performance.md) for test conditions, throughput by log type, CPU and memory use, and individual runs.

## Privacy

See the [privacy policy](docs/privacy.md) for local settings, scrollback and data shared over MCP.

## License

Hayatty is available under the [MIT License](LICENSE). The same file includes the terms for the icons, emoji dictionaries and X11 color names. See [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) for copyright notices and licenses for the Rust libraries.
