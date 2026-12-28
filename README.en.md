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
  <a href="https://apps.microsoft.com/detail/9n071wjwh4v2"><img src="https://get.microsoft.com/images/en-us%20dark.svg" alt="Download from the Microsoft Store"></a>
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

## Requirements

- Windows 11 (x64)
- macOS 14 or later on a Mac with Apple silicon

## Installation

On Windows, install Hayatty from the [Microsoft Store](https://apps.microsoft.com/detail/9n071wjwh4v2).

On Apple silicon Macs, you can also install Hayatty with [Homebrew](https://github.com/owayo/homebrew-hayatty).

```sh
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

On Windows, [updating from source](docs/development.md) with `install.bat` stops Hayatty and its MCP bridges at the destination. Save your work first and run the script from another terminal.

### Fonts on Mac

The Mac app includes [Fira Code](https://github.com/tonsky/FiraCode/releases/latest) Regular and Bold for Latin text and [Symbols Nerd Font Mono](https://github.com/ryanoasis/nerd-fonts/tree/master/patched-fonts/NerdFontsSymbolsOnly) for prompt icons. Both work without a separate installation.

If the same fonts are installed on your Mac, Hayatty uses the installed copies first. Turn on **Prefer bundled** in **Settings** → **Fonts** to switch to the bundled copies. The default for Latin text is Fira Code. You can select Menlo or another font on the same page.

### macOS permissions

Open **System Settings** → [**Privacy & Security**](https://support.apple.com/en-us/guide/mac-help/mchl211c911f/mac) → **Full Disk Access** and turn on Hayatty.

## Features

| Feature | How it works |
|---|---|
| Workspaces | Group tabs by project. Give each workspace a name and an emoji. |
| Working directory | New tabs inherit the selected tab’s working directory. Hayatty also supports shells that send OSC 9;9 on Windows or OSC 7 on Mac. |
| Line drawing | Table borders drawn with DEC Special Graphics stay intact when you copy them. |
| Cursor | Blinks while waiting and lights up as soon as you press a key or output arrives. Editors can select a block, underline or bar, blinking or steady, with DECSCUSR. |
| [Image previews](docs/usage.md#see-images-you-paste-into-claude-code) | Click an image thumbnail in Claude Code to view it at native size. Windows requires bundled ConPTY, the default. |
| Reverse video | `CSI ?5h` swaps the default text and background colors in the current tab. `CSI ?5l` restores them. |
| Tab titles | Tabs show the title set by the app with OSC 0 or 2. A name you set takes precedence. |
| Tab progress | See the progress of tools that send OSC 9;4 next to the tab name. |
| Agent status | See when a tool that sends OSC 7501 needs approval or finishes. Click its notification to open the tab. |
| Window size | Click the columns × rows display in the status bar to resize the window. Save frequently used sizes as presets. |
| Copy and filter | Select commands or output. The controls stay at the top while you scroll through long output. Open **⋮** to preview the visible part of a command’s output before sharing it over MCP. Copying a wrapped line preserves the original text. |
| Git status | The active tab’s repository and branch appear at the bottom and the number of added and deleted lines at the top. The host Git fetches from, such as `github.com`, appears beside the repository name. |
| [MCP sharing](docs/usage.md#share-a-tab-over-mcp) | Share a tab’s current screen or a fixed selection with an AI client. Copy the Codex or Claude Code configuration from **Settings → MCP**. Right-click a tab and choose **MCP connection…** to grant read access and optionally allow command input or `Enter` for that connection. |
| [LAN agent chat](docs/usage.md#connect-agents-over-a-lan) | Let Codex CLI and Claude Code on different PCs in the same LAN exchange direct or group messages. Approve each peer and share messages only. |

## Performance compared with Ghostty on macOS

On December 24, 2026, we compared a release build of Hayatty 26.12.109 with Ghostty 1.4.0 on an Apple M2 (24 GiB, macOS 27.3, AC power). Both used one window and one tab, 120 columns × 40 rows, Menlo 13 pt and a 16 MiB scrollback limit. The tables show medians in bold with the minimum and maximum in parentheses.

### Log throughput

We timed six runs per synthetic log (about 150 MB) from the start of `cat` until the terminal reported the final cursor position. We did not measure time to the final frame or keystroke latency. The last column shows Hayatty’s throughput as a percentage of Ghostty’s.

| Log (MB/s) | Hayatty | Ghostty | Hayatty / Ghostty |
|---|---:|---:|---:|
| ASCII | **323.0**<br>(314.2–327.0) | **374.4**<br>(372.3–379.6) | 86% |
| Japanese | **308.7**<br>(294.4–315.7) | **372.1**<br>(327.2–374.6) | 83% |
| ANSI colors (SGR) | **309.1**<br>(211.9–318.9) | **233.7**<br>(220.1–239.2) | 132% |
| Progress bars (`█` and `░`) | **299.0**<br>(295.0–314.4) | **281.5**<br>(244.5–283.7) | 106% |

### CPU usage

With the cursor hidden, we measured four runs at idle (about five seconds) and while streaming all four logs three times (about 1.8 GB). CPU and memory figures cover the terminal process alone. CPU usage counts one fully occupied core as 100%.

| Metric | Hayatty | Ghostty |
|---|---:|---:|
| Idle CPU usage (%) | **0.06**<br>(0.05–0.06) | **0.61**<br>(0.41–0.66) |
| Idle interrupt wakeups/s | **1.4**<br>(1.4–1.4) | **15.6**<br>(15.1–17.7) |
| CPU usage while streaming (%) | **210.9**<br>(207.9–211.0) | **252.3**<br>(247.9–253.3) |
| CPU time while streaming (s) | **12.00**<br>(11.95–12.37) | **14.66**<br>(14.37–14.76) |
| Elapsed time while streaming (s) | **5.69**<br>(5.66–5.95) | **5.81**<br>(5.80–5.83) |

While streaming, Hayatty used a smaller share of the CPU and less total CPU time. Both terminals took about the same time to finish.

### Memory usage

We measured the terminal’s physical footprint at the end of the idle interval and about two seconds after each output stage.

| Stage (MiB) | Hayatty | Ghostty |
|---|---:|---:|
| Idle | **46.9**<br>(46.8–46.9) | **73.5**<br>(73.3–73.9) |
| After 100,000 ASCII lines | **51.4**<br>(51.2–51.5) | **77.8**<br>(77.5–78.1) |
| After streaming | **98.8**<br>(98.6–100.0) | **81.9**<br>(81.0–82.2) |

Hayatty used about 36% less memory than Ghostty at idle and about 21% more after streaming.

[Throughput method](docs/development.md#compare-throughput-with-ghostty) · [Throughput samples (`d1f7d16`)](docs/benchmarks/throughput-2026-12-24.json) · [CPU and memory method](docs/development.md#compare-memory-and-cpu-use-with-ghostty) · [CPU and memory samples (`d1f7d16`)](docs/benchmarks/resources-2026-12-24.json) · [Benchmark script](scripts/compare-ghostty.py)

## Performance compared with Command Prompt on Windows

On December 24, 2026, we compared Hayatty 26.12.109 using inbox ConPTY and bundled ConPTY 1.25.261109001 with classic Command Prompt on Windows 11 x64 (build 26300, Ryzen 7 5700X). That release used inbox ConPTY by default and offered bundled ConPTY as an experiment. Bundled ConPTY is now the default. Each configuration ran at 120 columns × 40 rows for five foreground rounds with rotating launch order. The tables show medians in bold with the minimum and maximum in parentheses.

### Log throughput

We timed output from `cmd.exe` until the final synchronous write returned. The macOS test ends when the terminal replies with the cursor position, so compare rates within each OS.

Each synthetic log was about 20 MB. The mixed stream ran all four logs once (about 80 MB). The last column compares bundled ConPTY with inbox ConPTY.

| Log (MB/s) | Hayatty (inbox) | Hayatty (bundled) | Command Prompt | Bundled / inbox |
|---|---:|---:|---:|---:|
| ASCII | **12.14**<br>(11.58–12.58) | **209.66**<br>(196.91–211.36) | **13.01**<br>(12.88–13.25) | 17.3× |
| Japanese | **14.05**<br>(13.92–14.22) | **160.57**<br>(142.98–166.12) | **17.27**<br>(16.28–17.48) | 11.4× |
| ANSI colors (SGR) | **16.85**<br>(16.50–16.99) | **89.17**<br>(87.61–89.66) | **6.18**<br>(6.12–6.22) | 5.3× |
| Progress bars (`█` and `░`) | **13.96**<br>(13.87–14.31) | **115.98**<br>(111.28–118.50) | **8.20**<br>(8.11–8.28) | 8.3× |
| Mixed logs | **14.06**<br>(13.89–14.14) | **131.19**<br>(128.47–133.40) | **9.44**<br>(9.21–9.53) | 9.3× |

### CPU usage

We measured about five seconds at idle and one pass through the mixed stream. CPU and memory figures cover Hayatty plus its host (`conhost.exe` for inbox, `OpenConsole.exe` for bundled) and `conhost.exe` alone for Command Prompt. CPU usage counts one fully occupied core as 100%.

| Metric | Hayatty (inbox) | Hayatty (bundled) | Command Prompt |
|---|---:|---:|---:|
| Idle CPU usage (%) | **0.00**<br>(0.00–0.00) | **0.00**<br>(0.00–0.00) | **0.00**<br>(0.00–0.00) |
| CPU usage while streaming (%) | **113.67**<br>(108.55–114.21) | **151.17**<br>(132.99–168.70) | **97.92**<br>(97.72–99.75) |
| CPU time while streaming (s) | **6.50**<br>(6.14–6.55) | **0.92**<br>(0.83–1.03) | **8.38**<br>(8.25–8.62) |
| Elapsed time while streaming (s) | **5.69**<br>(5.66–5.76) | **0.61**<br>(0.60–0.62) | **8.47**<br>(8.40–8.69) |

Bundled ConPTY delivered **9.3 times** the mixed throughput of inbox ConPTY. CPU usage rose, but total CPU time fell from 6.50 to 0.92 seconds.

### Memory usage

We measured working sets at idle and about two seconds after each output stage. Both Hayatty configurations used a 16 MiB scrollback limit. Command Prompt had a 40-row screen buffer. Summed working sets can count shared pages twice.

| Stage (MiB) | Hayatty (inbox) | Hayatty (bundled) | Command Prompt |
|---|---:|---:|---:|
| Idle | **26.52**<br>(26.44–30.09) | **29.04**<br>(28.95–29.25) | **16.03**<br>(16.02–16.05) |
| After 100,000 ASCII lines | **30.27**<br>(30.14–33.74) | **32.71**<br>(32.63–32.90) | **16.23**<br>(16.22–16.24) |
| After streaming | **45.86**<br>(45.27–48.98) | **48.61**<br>(48.34–48.98) | **16.51**<br>(16.50–16.53) |

Hayatty with bundled ConPTY used 2.52 MiB more memory at idle and 2.75 MiB more after streaming than with inbox ConPTY.

[Three-way comparison method](docs/development.md#compare-windows-command-prompt) · [Samples (`d1f7d16`)](docs/benchmarks/cmd-conpty-2026-12-24.json) · [Benchmark script](scripts/compare-cmd.ps1)

## Input latency during Braille graph updates

Run `HAYATTY_MEASURE_ECHO_FRAMES=braille make measure-ui` to measure how long typed characters take to appear while a Braille graph shifts every 33 ms. [Run the benchmark and read the results](docs/development.md#compare-startup-input-redraws-and-idle-load)

## Usage

Choose **New workspace** in the sidebar, then use **＋** to add a shell. New tabs open in the selected tab’s working directory. Drag workspaces up or down and tabs left or right to reorder them. Use the right-click menu to move an item without switching to it. Double-click a workspace or tab name to rename it. You can also give a workspace an emoji. Try searching for `うれしなき`, `いいね` or `deploy`.

Hayatty remembers the emoji you save for the first tab’s working directory. Open a new workspace in that directory to see the emoji again, even after restarting Hayatty. If the workspace has no emoji, changing to that directory in the first tab also applies it. Choose **None** and save to forget the emoji for that directory.

Drag to select text and release to copy it. On the primary screen, drag past the top or bottom of the terminal to scroll and extend the selection beyond the visible rows. Right-click in the terminal to paste at the cursor. In PowerShell and zsh, hold `Shift` and right-click a result to copy the command, its output or both.

On the primary screen with shell integration enabled, you can scroll back to read previous output after pressing `Ctrl+L` at a prompt. This works when there’s no output below the prompt and the shell leaves scrollback intact.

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

```sh
/Applications/Hayatty.app/Contents/MacOS/hayatty --log cargo build --color always
```

Standard input returns EOF. Hayatty reads standard output and standard error from one pipe and displays UTF-8 in arrival order. Buffering in the command can affect that order. ANSI colors work, though some programs omit colors or progress updates when writing to a pipe.

Press `Ctrl+C` or close the tab to cancel. The tab keeps the final output and shows the command’s exit code, such as `Exit 0`. Use a regular tab for interactive programs or commands that require console APIs. Windows `--batch` continues to use ConPTY.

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
| Open the latest notification | `Ctrl` + `Shift` + `U` | `⇧` + `⌘` + `U` |
| Split right or down | `Ctrl` + `Alt` + `D` / `Ctrl` + `Alt` + `Shift` + `D` | `⌘` + `D` / `⇧` + `⌘` + `D` |
| Focus a neighboring pane | `Ctrl` + `Alt` + arrow | `⌥` + `⌘` + arrow |
| Toggle pane zoom | `Ctrl` + `Alt` + `Z` | `⌥` + `⌘` + `Z` |
| Equalize widths of side-by-side panes and heights of stacked panes | `Ctrl` + `Alt` + `E` | `⌥` + `⌘` + `E` |
| Next or previous tab | `Ctrl` + `Tab` / `Ctrl` + `Shift` + `Tab` | `⌃` + `Tab` / `⌃` + `⇧` + `Tab` |
| Toggle sidebar | `Ctrl` + `Shift` + `B` | `⌘` + `B` |
| Settings | `Ctrl` + `Shift` + `,` | `⌘` + `,` |
| Copy or paste | `Ctrl` + `Shift` + `C` / `Ctrl` + `V` or `Ctrl` + `Shift` + `V` | `⌘` + `C` / `⌘` + `V` |
| Paste text from clipboard history | Press `Win` + `V` and choose an item | — |
| Copy output | `Ctrl` + `Alt` + `Shift` + `C` | `⌥` + `⇧` + `⌘` + `C` |
| Find in tab history | `Ctrl` + `Shift` + `F` | `⌘` + `F` |
| Filter output | `Alt` + `Shift` + `F` | `⌥` + `⇧` + `F` |
| Previous or next command | `Ctrl` + `Shift` + `↑` / `Ctrl` + `Shift` + `↓` | `⌘` + `↑` / `⌘` + `↓` |

Click the app icon on the left of the title bar to check which version of Hayatty is running. The same version appears at the top of Settings.

Switch between Japanese and English in **Settings → General → Display language**. The default, **Auto**, follows OS preferences and falls back to English.

Enable session restoration to reopen the layout of each window you closed. Single-window mode combines all saved workspaces in one window.

Open **Settings** to change themes, the cursor color, fonts, automatic copying and session restoration. The [user guide](docs/usage.md) covers shortcuts, Windows Explorer integration and AppleScript on Mac.

In the Microsoft Store edition, open **Settings → Windows** to enable the desktop shortcut and Explorer menu independently. Both start off.

On Windows, turn on single-window mode to open folders from File Explorer in the existing Hayatty window that uses the same settings. After updating, close all Hayatty windows and start the app again.

On Windows, Hayatty runs shells through its own copy of ConPTY. To use inbox ConPTY instead, turn off **Use bundled ConPTY** under **Settings → Windows**. The setting applies to new shells.

## Privacy

See the [privacy policy](docs/privacy.md#hayatty-privacy-policy) for local settings, scrollback and data shared over MCP.

## License

Hayatty is available under the [MIT License](LICENSE). The same file includes the terms for the icons, emoji dictionaries and X11 color names.
