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

## Performance compared with Ghostty on macOS

On December 21, 2026, we compared a release build of Hayatty 26.12.103 with Ghostty 1.4.0 on an Apple M2 (24 GiB, macOS 27.3, AC power). Both used one window and one tab, 120 columns × 40 rows, Menlo 13 pt and a 16 MiB scrollback limit. The tables show medians with the minimum and maximum in parentheses.

### Log throughput

We timed six runs per synthetic log (about 150 MB) from the start of `cat` until the terminal reported the final cursor position. This test does not measure when the last frame appears or how quickly keystrokes reach the screen.

| Log | Hayatty (MB/s) | Ghostty (MB/s) | Hayatty / Ghostty |
|---|---:|---:|---:|
| ASCII | 144.6 (140.5–162.6) | 338.0 (222.9–365.4) | 43% |
| Japanese | 155.9 (144.6–183.9) | 350.0 (210.1–355.0) | 45% |
| ANSI colors (SGR) | 159.6 (131.9–164.5) | 232.5 (181.4–244.1) | 69% |
| Progress bars (`█` and `░`) | 157.6 (151.3–167.8) | 260.0 (216.6–282.5) | 61% |

[Run `make compare-ghostty`](docs/development.md#compare-throughput-with-ghostty) · [Individual measurements (`7c9b000`)](docs/benchmarks/throughput-2026-12-21.json)

### Memory and CPU usage

We measured each terminal process alone across four runs with the cursor hidden. Each idle interval lasted about five seconds. The continuous stream consisted of three passes through all four logs, about 1.8 GB in total.

Memory is the physical footprint at the end of the idle interval and about two seconds after each output stage. CPU usage counts one fully occupied core as 100%.

| Metric | Hayatty | Ghostty |
|---|---:|---:|
| Idle memory (MiB) | 49.5 (47.5–49.7) | 75.9 (73.5–76.3) |
| Memory after 100,000 ASCII lines (MiB) | 53.5 (51.3–53.7) | 80.2 (77.8–80.4) |
| Memory after streaming (MiB) | 103.5 (101.3–103.7) | 83.3 (81.1–84.9) |
| Idle CPU usage (%) | 0.04 (0.04–0.05) | 0.39 (0.35–0.41) |
| Idle interrupt wakeups per second | 1.6 (1.4–1.6) | 15.5 (15.2–21.3) |
| CPU usage while streaming (%) | 144.7 (115.4–151.6) | 252.7 (102.0–255.5) |
| Total CPU time for the stream (s) | 17.89 (17.65–18.20) | 15.88 (14.90–19.84) |
| Elapsed time for the stream (s) | 12.39 (11.65–15.77) | 6.23 (5.92–19.45) |

Hayatty used about 35% less memory at idle and about 24% more after streaming. Its CPU usage was lower while streaming, but processing the same data took longer and consumed more total CPU time.

[Run `make compare-ghostty-resources`](docs/development.md#compare-memory-and-cpu-use-with-ghostty) · [Individual measurements (`42b279a`)](docs/benchmarks/resources-2026-12-21.json) · [Benchmark script](scripts/compare-ghostty.py)

## Performance compared with Command Prompt on Windows

On December 21, 2026, we ran Hayatty 26.12.104 and the classic console host on Windows 11 x64 (build 26300, Ryzen 7 5700X). Both ran cmd.exe at 120 × 40 with the same synthetic logs. Hayatty used the default inbox ConPTY and 16 MiB of scrollback. Command Prompt had a 40-row screen buffer, so it retained less history.

The table shows medians from five foreground pairs. Each throughput test timed synchronous writes of about 20 MB until the last write returned. The Mac test uses a different endpoint.

| Metric | Hayatty | Command Prompt |
|---|---:|---:|
| ASCII (MB/s) | 12.01 | 16.08 |
| Japanese (MB/s) | 13.94 | 20.76 |
| ANSI color (MB/s) | 16.45 | 7.15 |
| Gauges (MB/s) | 13.93 | 9.64 |
| Mixed logs (MB/s) | 14.00 | 11.31 |
| Idle working set (MiB) | 32.76 | 23.41 |
| After 100k ASCII lines (MiB) | 36.57 | 23.57 |
| After mixed logs (MiB) | 51.98 | 23.97 |
| Mixed logs CPU usage | 114.95% | 98.48% |
| Mixed logs CPU time (s) | 6.59 | 6.95 |
| Mixed logs elapsed time (s) | 5.71 | 7.07 |

The mixed load ran all four logs once (about 80 MB). CPU usage counts one core as 100%. Memory was sampled about two seconds after output stopped. The figures include Hayatty plus its console host versus the classic console host. Summed working sets can count shared pages twice.

[Repeat with `make compare-cmd`](docs/development.md#compare-windows-command-prompt) · [Samples (`27d19fd`)](docs/benchmarks/cmd-history-2026-12-21.json) · [Before shared compression (`f9a01ff`)](docs/benchmarks/cmd-2026-12-21.json) · [Benchmark script](scripts/compare-cmd.ps1)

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
