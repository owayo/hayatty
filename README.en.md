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
| Working directory | New tabs inherit the selected tab’s working directory. Mac also supports shells that send OSC 7. |
| Line drawing | Table borders drawn with DEC Special Graphics stay intact when you copy them. |
| Cursor | Blinks while waiting and lights up as soon as you press a key or output arrives. Editors can select a block, underline or bar, blinking or steady, with DECSCUSR. |
| [Image previews](docs/usage.md#see-images-you-paste-into-claude-code) | Click an image thumbnail in Claude Code to view it at native size. Windows requires bundled ConPTY. |
| Tab titles | Tabs show the title set by the app with OSC 0 or 2. A name you set takes precedence. |
| Tab progress | See the progress of tools that send OSC 9;4 next to the tab name. |
| Window size | Click the columns × rows display in the status bar to resize the window. Save frequently used sizes as presets. |
| Copy and filter | Select commands or output. The controls stay at the top while you scroll through long output. Open **⋮** to preview the visible part of a command’s output before sharing it over MCP. Copying a wrapped line preserves the original text. |
| Git status | The active tab’s repository and branch appear at the bottom and the number of added and deleted lines at the top. The host Git fetches from, such as `github.com`, appears beside the repository name. |
| [MCP sharing](docs/usage.md#share-a-tab-over-mcp) | Share a tab’s current screen or a fixed selection with an AI client. Copy the Codex or Claude Code configuration from **Settings → MCP**. Right-click a tab and choose **MCP connection…** to grant read access and optionally allow command input or `Enter` for that connection. |
| [LAN agent chat](docs/usage.md#connect-agents-over-a-lan) | Let Codex CLI and Claude Code on different PCs in the same LAN exchange direct or group messages. Approve each peer and share messages only. |

## Performance compared with Ghostty on macOS

On December 21, 2026, we compared a release build of Hayatty 26.12.103 with Ghostty 1.4.0 on an Apple M2 (24 GiB, macOS 27.3, AC power). Both used one window and one tab, 120 columns × 40 rows, Menlo 13 pt and a 16 MiB scrollback limit. The tables show medians in bold with the minimum and maximum in parentheses.

### Log throughput

We timed six runs per synthetic log (about 150 MB) from the start of `cat` until the terminal reported the final cursor position. We did not measure time to the final frame or keystroke latency. The last column shows Hayatty’s throughput as a percentage of Ghostty’s.

| Log (MB/s) | Hayatty | Ghostty | Hayatty / Ghostty |
|---|---:|---:|---:|
| ASCII | **144.6**<br>(140.5–162.6) | **338.0**<br>(222.9–365.4) | 43% |
| Japanese | **155.9**<br>(144.6–183.9) | **350.0**<br>(210.1–355.0) | 45% |
| ANSI colors (SGR) | **159.6**<br>(131.9–164.5) | **232.5**<br>(181.4–244.1) | 69% |
| Progress bars (`█` and `░`) | **157.6**<br>(151.3–167.8) | **260.0**<br>(216.6–282.5) | 61% |

After tuning PTY reads, the development build reached 84% of Ghostty’s throughput for ASCII, 92% for Japanese, 143% for ANSI colors and 109% for gauges on the same M2. [Before-and-after measurements](spike/RESULTS-pty.md#macos-の読み取りと受け渡し49)

### CPU usage

With the cursor hidden, we measured four runs at idle (about five seconds) and while streaming all four logs three times (about 1.8 GB). CPU and memory figures cover the terminal process alone. CPU usage counts one fully occupied core as 100%.

| Metric | Hayatty | Ghostty |
|---|---:|---:|
| Idle CPU usage (%) | **0.04**<br>(0.04–0.05) | **0.39**<br>(0.35–0.41) |
| Idle interrupt wakeups/s | **1.6**<br>(1.4–1.6) | **15.5**<br>(15.2–21.3) |
| CPU usage while streaming (%) | **144.7**<br>(115.4–151.6) | **252.7**<br>(102.0–255.5) |
| CPU time while streaming (s) | **17.89**<br>(17.65–18.20) | **15.88**<br>(14.90–19.84) |
| Elapsed time while streaming (s) | **12.39**<br>(11.65–15.77) | **6.23**<br>(5.92–19.45) |

Hayatty used a smaller share of the CPU while streaming. Processing the same data took longer and consumed more total CPU time.

### Memory usage

We measured the terminal’s physical footprint at the end of the idle interval and about two seconds after each output stage.

| Stage (MiB) | Hayatty | Ghostty |
|---|---:|---:|
| Idle | **49.5**<br>(47.5–49.7) | **75.9**<br>(73.5–76.3) |
| After 100,000 ASCII lines | **53.5**<br>(51.3–53.7) | **80.2**<br>(77.8–80.4) |
| After streaming | **103.5**<br>(101.3–103.7) | **83.3**<br>(81.1–84.9) |

Hayatty used about 35% less memory than Ghostty at idle and about 24% more after streaming.

[Throughput method](docs/development.md#compare-throughput-with-ghostty) · [Throughput samples (`7c9b000`)](docs/benchmarks/throughput-2026-12-21.json) · [CPU and memory method](docs/development.md#compare-memory-and-cpu-use-with-ghostty) · [CPU and memory samples (`42b279a`)](docs/benchmarks/resources-2026-12-21.json) · [Benchmark script](scripts/compare-ghostty.py)

## Performance compared with Command Prompt on Windows

On December 21, 2026, we compared Hayatty 26.12.104 using the default inbox ConPTY and the experimental bundled ConPTY 1.25.261109001 with classic Command Prompt on Windows 11 x64 (build 26300, Ryzen 7 5700X). Each configuration ran at 120 columns × 40 rows for five foreground rounds with rotating launch order. The tables show medians in bold with the minimum and maximum in parentheses.

### Log throughput

We timed output from `cmd.exe` until the final synchronous write returned. The macOS test ends when the terminal replies with the cursor position, so compare rates within each OS.

Each synthetic log was about 20 MB. The mixed stream ran all four logs once (about 80 MB). The last column compares bundled ConPTY with inbox ConPTY.

| Log (MB/s) | Hayatty (inbox) | Hayatty (bundled) | Command Prompt | Bundled / inbox |
|---|---:|---:|---:|---:|
| ASCII | **12.13**<br>(12.02–12.51) | **205.26**<br>(201.63–208.61) | **15.04**<br>(14.60–15.13) | 16.9× |
| Japanese | **13.95**<br>(13.31–14.13) | **157.42**<br>(151.48–157.91) | **19.66**<br>(18.50–20.29) | 11.3× |
| ANSI colors (SGR) | **16.57**<br>(15.03–16.68) | **88.23**<br>(81.09–90.82) | **6.89**<br>(6.85–6.97) | 5.3× |
| Progress bars (`█` and `░`) | **14.00**<br>(13.06–14.08) | **113.58**<br>(112.84–114.56) | **9.14**<br>(8.84–9.20) | 8.1× |
| Mixed logs | **14.00**<br>(13.76–14.29) | **128.96**<br>(128.35–129.85) | **10.83**<br>(10.80–10.93) | 9.2× |

### CPU usage

We measured about five seconds at idle and one pass through the mixed stream. CPU and memory figures cover Hayatty plus its host (`conhost.exe` for inbox, `OpenConsole.exe` for bundled) and `conhost.exe` alone for Command Prompt. CPU usage counts one fully occupied core as 100%.

| Metric | Hayatty (inbox) | Hayatty (bundled) | Command Prompt |
|---|---:|---:|---:|
| Idle CPU usage (%) | **0.00**<br>(0.00–0.00) | **0.00**<br>(0.00–0.00) | **0.00**<br>(0.00–0.00) |
| CPU usage while streaming (%) | **115.25**<br>(114.64–115.92) | **153.64**<br>(144.26–170.46) | **98.78**<br>(97.83–99.39) |
| CPU time while streaming (s) | **6.61**<br>(6.45–6.69) | **0.95**<br>(0.89–1.06) | **7.28**<br>(7.23–7.34) |
| Elapsed time while streaming (s) | **5.72**<br>(5.60–5.82) | **0.62**<br>(0.62–0.62) | **7.39**<br>(7.32–7.41) |

Bundled ConPTY delivered **9.2 times** the mixed throughput of inbox ConPTY. CPU usage rose, but total CPU time fell from 6.61 to 0.95 seconds.

### Memory usage

We measured working sets at idle and about two seconds after each output stage. Both Hayatty configurations used a 16 MiB scrollback limit. Command Prompt had a 40-row screen buffer. Summed working sets can count shared pages twice.

| Stage (MiB) | Hayatty (inbox) | Hayatty (bundled) | Command Prompt |
|---|---:|---:|---:|
| Idle | **32.86**<br>(32.75–33.58) | **35.82**<br>(35.81–36.04) | **23.34**<br>(23.33–23.38) |
| After 100,000 ASCII lines | **36.61**<br>(36.39–37.37) | **39.49**<br>(39.39–39.71) | **23.39**<br>(23.38–23.52) |
| After streaming | **52.30**<br>(51.77–52.43) | **55.48**<br>(55.10–55.49) | **23.91**<br>(23.80–23.94) |

Hayatty with bundled ConPTY used 2.96 MiB more memory at idle and 3.18 MiB more after streaming than with inbox ConPTY.

[Three-way comparison method](docs/development.md#compare-windows-command-prompt) · [Samples (`e26b5d0`)](docs/benchmarks/cmd-conpty-2026-12-21.json) · [Benchmark script](scripts/compare-cmd.ps1)

## Usage

Choose **New workspace** in the sidebar, then use **＋** to add a shell. New tabs open in the selected tab’s working directory. Drag workspaces up or down and tabs left or right to reorder them. Use the right-click menu to move an item without switching to it. Double-click a workspace or tab name to rename it. You can also give a workspace an emoji. Try searching for `うれしなき`, `いいね` or `deploy`.

Hayatty remembers the emoji you save for the first tab’s working directory. Open a new workspace in that directory to see the emoji again, even after restarting Hayatty. If the workspace has no emoji, changing to that directory in the first tab also applies it. Choose **None** and save to forget the emoji for that directory.

Drag to select text and release to copy it. On the primary screen, drag past the top or bottom of the terminal to scroll and extend the selection beyond the visible rows. In PowerShell and zsh, right-click a result to copy the command, its output or both.

To copy just a column of a table, hold `Alt` on Windows or `Option` on Mac while dragging.

When an app such as Vim captures the mouse, hold `Shift` and drag to copy text. Click **Mouse on** in the bottom right to pause mouse reporting for that tab.

When a pager or another app enables mode 1007 on the alternate screen, the wheel sends up and down arrow keys while mouse tracking is off. On Windows, select the bundled ConPTY in Settings and open a new tab to use this mode.

Hover over a link in the terminal to see a hand pointer and the destination in the status bar. Hold `⌘` on macOS or `Ctrl` on Windows and click to open it in the default app. Hayatty recognizes labeled links from AI agents (OSC 8), web URLs and paths such as `./README.md`. Hayatty asks for confirmation before opening a local file.

Drop images, other files or folders from Finder or File Explorer onto the terminal to paste their absolute paths at the cursor. Hayatty pastes multiple paths together, separated by spaces. When working with an AI agent, add your instructions and press `Enter` to send them.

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

Open **Settings** to change themes, the cursor color, fonts, automatic copying and session restoration. The [user guide](docs/usage.md) covers shortcuts, Windows Explorer integration and AppleScript on Mac.

In the Microsoft Store edition, open **Settings → Windows** to enable the desktop shortcut and Explorer menu independently. Both start off.

On Windows, turn on single-window mode to open folders from File Explorer in the existing Hayatty window that uses the same settings. After updating, close all Hayatty windows and start the app again.

Hayatty uses inbox ConPTY by default. To try bundled ConPTY, turn on **Use bundled ConPTY (experimental)** under **Settings → Windows**. The setting applies to new shells.

## Privacy

See the [privacy policy](docs/privacy.md#hayatty-privacy-policy) for local settings, scrollback and data shared over MCP.

## License

Hayatty is available under the [MIT License](LICENSE). The same file includes the terms for the icons and emoji dictionaries.
