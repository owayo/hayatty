# Using Hayatty

[README](../README.en.md) · [日本語](usage.ja.md)

## Display language

Choose **Settings → General → Display language** (設定 → 一般 → 表示言語) and select **Auto**, **日本語** or **English**. Only this window switches languages immediately. Hayatty remembers your choice after a restart. Reopen the Explorer menu to see its new title.

**Auto** checks the OS language list in order at startup or when you select it again. Hayatty uses the first Japanese or English entry, falling back to English if neither is present. New installations and older configurations without this setting use Auto. In `config.toml`, set `display-language` to `"auto"`, `"ja"` or `"en"`. Restart after manual edits. This setting leaves shell locale, terminal output, IME, cell widths and shortcuts unchanged.

## Workspaces and tabs

Choose **Hayatty** from the Windows Start menu or open `Hayatty.app` on Mac. Use New workspace in the sidebar to group sessions and **+** in the tab strip to add a shell. Each workspace remembers its selected tab.

Drag the right edge of the sidebar to resize it. When you release the mouse button, Hayatty saves the width under `sidebar-width` in `config.toml` for the next launch. The default width is `228` logical pixels. A value below `160` falls back to the default. If you narrow the window, the sidebar takes up at most half of it. Widen the window to restore the saved width.

To keep a log in view while you type, click the pane you want to split. A line on its left edge marks the input destination. Choose **Split Right** or **Split Down** at the right end of the tab bar or in the **File** menu.

Hover over a button to highlight the space the new pane will occupy. The title bar shows the action and its shortcut, if assigned. Hover over a dimmed button for a hint, such as widening the pane. The buttons are hidden while the search field is open or the tab bar is too narrow.

Move the pointer over a divider to see which way it moves. Drag anywhere along it to change the width or height. If the window is too small to fit all panes, only the focused pane is shown until the window grows again.

The tab strip lists all tabs in the workspace. `Ctrl` + `Tab` cycles through the focused pane’s tabs. Click **×** in the upper-right corner of a pane to see its visible tab’s name and how many tabs will close. You can also choose **File → Close Pane…** for the focused pane.

Choose **Close** to close all tabs in that pane and end their running processes. The adjacent pane expands to fill the space. **Cancel** keeps the layout and focus unchanged. Hayatty asks for confirmation even if workspace close confirmation is off. This also applies when you close the last tab in a pane.

New tabs open in the working directory of the selected tab in that workspace. After `cd`, Hayatty uses the latest directory reported by PowerShell or zsh. If the directory has been deleted, the new shell starts in its default directory. On Windows, this also applies to shared folders (`\\server\share`) and to paths longer than 258 characters.

On Windows, Hayatty opens PowerShell 7 if it is installed, or the built-in Windows PowerShell 5.1 otherwise. It looks for the MSI package first and then for the MSIX package that winget and Microsoft Store install.

On Windows, the sidebar also shows the folder name when a shell sends only OSC 9;9. When you open a tab, Hayatty checks that the folder exists on a local disk. It keeps the previous starting directory if the check fails, including for network drives, paths through links and deleted folders.

On Mac, the sidebar can also show the folder name from shells that send only OSC 7. When you open a tab, Hayatty checks that the directory exists on this Mac. A different host, a network share or a deleted directory sends the new shell to your home directory. Hayatty keeps the reported path out of Git lookups. An explicit folder in AppleScript takes precedence.

In OSC 7 reports, `file://` treats `%20` as a space. With `kitty-shell-cwd://`, the three characters `%20` are part of the folder name. An empty directory report clears the previous one.

Drag a workspace up or down, or drag a tab within its workspace. Pressing selects the item. Release it at the insertion line to move it. Hold it near the edge to scroll through hidden items. Press `Esc`, release far outside the strip, or switch to another app to cancel.

To move an item without switching to it, right-click it and choose **Move up**, **Move down**, **Move left**, or **Move right**. Moves stop at the ends. Number shortcuts follow the new order. Workspace and tab IDs stay the same for the current session. If the first tab changes, its folder determines future folder matches. A workspace keeps its emoji. If it has none, it can pick up the new first folder’s saved emoji.

On Windows, `Ctrl` + `Shift` + `[` / `]` switch tabs and `Ctrl` + `Shift` + `PageUp` / `PageDown` reorder them by default. To send these keys to an app running in the terminal, change or clear their bindings under **Settings → Keys**.

Right-click a workspace or its × in the sidebar to edit its name and emoji or close it. Opening the menu keeps the current workspace in view. **Close workspaces below** closes every row below the one you clicked. **Close other workspaces** keeps only the row you clicked. Both actions include rows outside the visible area.

Choose **Settings → Theme → Workspace name** to set how Hayatty names workspaces automatically. For example, if the first tab is in the `src` folder of a Git repository named `sample`, the options give these results.

| Option | Example | `workspace-name` in `config.toml` |
|---|---|---|
| Repository (default) | `sample`, or the working folder name outside Git | `"repository"` |
| Folder | `src` | `"directory"` |
| Number | Workspace 1 | `"number"` |

Switching tabs keeps the same name. Changing the first tab’s folder or moving a different tab to the first position updates the automatic name. A name you set takes priority, even after you change the setting or restore a session. To return to automatic naming, right-click the workspace and choose **Reset workspace name**, or clear the name and save. The workspace emoji and tab names stay intact.

Hover over any tab to read its full title without switching tabs.

**Settings → Theme → Auto-adjust tab width** is on by default. Tabs divide the available space equally, regardless of title length. Turn it off to limit each tab to 190 logical pixels. You can still hover to read the full title.

Right-click a tab to rename or close it. Choose MCP connection… to switch to that tab and open the [MCP panel](#share-a-tab-over-mcp). Sharing requires approval in the panel.

While you compose text with an input method (IME), right-clicking leaves the menu closed so you can keep typing. Commit or cancel the composition, then right-click again to open the menu.

Until you name a tab, it shows the title the app sends with OSC 0 or 2. An empty title or a shell exit restores the original label. An app can use `CSI 22 t` and `CSI 23 t` to save and restore up to 10 temporary titles in reverse order. Only names you set yourself are saved for the next launch.

| Menu item | What closes |
|---|---|
| Close tabs to the right | All tabs to the right of the tab you clicked |
| Close other tabs | All other tabs in the same workspace |
| Close all tabs | The workspace and all its tabs. Closing the last workspace also closes the window. |

By default, Hayatty asks for confirmation before closing a group of tabs, the last tab, a workspace, or a window. To change this, open Settings → General → Confirm before closing a workspace.

On Windows, the text beside the Hayatty icon tells you what will close and which running processes will stop. The confirmation dialog shows **Cancel** on the left and **Close** on the right. Close has focus by default. Press Enter to close or Esc to cancel.

If you sign out, restart, or shut down while Hayatty is open, your computer waits for you to choose whether to continue. On Windows, the Windows shutdown screen lists Hayatty. On Mac, Hayatty shows its own confirmation dialog. Cancel to keep your tabs and running commands. If you continue, Hayatty saves the window size before it ends. It also saves your workspaces if **Restore workspaces on startup** is on.

On Mac, the dialog can appear while you are typing, so Enter does nothing in it. Click **Continue** to go on, or press Esc to cancel. If you do not answer, macOS cancels the shutdown after a while.

To end Hayatty without asking, turn off **Confirm before closing a workspace**. Hayatty cannot stop a forced shutdown such as `shutdown /f`. On Mac, **Quit** in the Dock menu ends Hayatty without asking.

When a shell ends, for example after `exit`, its tab stays open. A line below the last output says that the shell has exited and which keys close the tab. If the exit code is not 0, the line shows it too. The left side of the status bar also shows how the shell ended, such as **Exit 1**. Copying or filtering a command’s output leaves this line out. Selecting the tab again does not restart the shell, so open a new tab to keep working. On Mac, the exit code of a shell ended by a signal is 128 plus the signal number.

Double-click a workspace or tab name to rename it. In the workspace dialog, **Select emoji** opens an emoji-only grid. Click a category icon or press Tab to switch categories. Search by Japanese reading (`うれしなき`), synonym (`いいね`), English keyword (`deploy`) or shortcode (`:+1:`). Separate terms with spaces to narrow the results, as in `ねこ 顔`. Use the arrow keys to move and Enter to choose an emoji. On Windows, the grid and the search results leave out emoji that the emoji font on the PC does not have. You can also paste one directly. Choose **None** to return to the default icon. Click **Save**.

Drag an edge or corner to resize the window, or click the dimensions in the status bar (for example, **73 × 14**). Choose a preset or enter the number of columns and rows. Press Tab to switch fields, Enter or **Apply** to apply, or Esc to close without resizing. Hayatty remembers the window size on exit.

In a split view, the dimensions apply to the active pane. The window stays the same size if you apply the current values or if the requested size cannot fit on screen with the panes split.

To save a preset, enter both numbers and click **Add**. Select a preset and edit the numbers to **Update** it, or click **Delete** to remove it. Changes to the list are saved immediately under `window-sizes` in `config.toml`. You can save up to 100 presets. Use **‹** and **›** to browse five at a time.

If the requested size is below the window minimum or exceeds the available screen area, Hayatty explains why and leaves the window unchanged. On Mac, exit full screen before applying a size.

The title bar shows the app name and running version together, for example `Hayatty v26.12.112`. The title hides when the pinned command or Git counts leave too little room. You can also check the version by clicking the app icon on the left, looking at the top of Settings or running `hayatty --version`.

On macOS, use the menu bar at the top of the screen. The **Hayatty** menu also opens Settings and About Hayatty. On Windows, look to the right of **Settings** in the title bar. If the window is narrow, click the button with three lines.

| Menu | Common actions |
| --- | --- |
| File | Create a workspace or tab, split right or down, close a tab, pane or workspace |
| Edit | Copy a selection or command output, paste, search history |
| View | Change the terminal font size, toggle the sidebar, zoom or equalize panes |
| Window | Go to the previous or next tab, minimize, zoom or toggle full screen on macOS, maximize or restore on Windows |

**View** → **Reset Font Size** keeps your chosen font families.

In **General**, single-window mode is on by default. On Windows, launching Hayatty again or choosing **Open with Hayatty** in Explorer adds a workspace to a window using the same settings directory. On Mac, launching the executable again adds a workspace to the last active window. On Mac, run `/Applications/Hayatty.app/Contents/MacOS/hayatty --directory "$PWD"` to open the current directory in the last active Hayatty window. Turning single-window mode off opens a separate window. On Mac, clicking the Dock icon brings the window with the selected tab to the front. Enable **Open as tab if first tab’s folder matches** to add a tab when the requested directory matches a workspace’s first tab. The active workspace takes priority. On Mac, AppleScript’s `open workspace` also follows these two settings.

Enable **Restore workspaces on startup** to restore workspace and tab names, order, emoji, directories and selections. Hayatty also restores the layout and relative sizes of split panes and the tab displayed in each pane. This setting is off by default.

Each visible tab starts a fresh shell at launch. Other tabs start a shell when you first display them or send them a command via AppleScript. Hayatty saves neither commands nor output. A batch file opens separately.

Hayatty restores the last window you closed and any windows you closed in the preceding 10 seconds. If you explicitly close the last workspace in a window, Hayatty leaves that window out. On the next launch, single-window mode brings all saved workspaces together in one window. Turn it off to restore separate windows.

Hayatty can save and restore up to 256 tabs across all workspaces in a layout file of up to 1 MiB. If you exceed either limit, Hayatty warns you on exit and keeps the last saved layout. If it cannot read a layout at startup, it displays the reason in **General** and pauses automatic saves to protect the file. Turning off restore in Settings deletes the saved layout. Setting `restore-workspaces = false` in `config.toml` leaves it in place. When you turn restore back on in Settings, Hayatty deletes the old layout if no window is using it.

**Theme** covers themes, the cursor color and the sidebar. **Input** covers copying and filtering. **Windows** only appears on Windows.

When you turn on a Windows contrast theme, Hayatty uses system colors for windows and selected items. Turn it off to restore your saved theme.

Assistive tools that use Windows UI Automation can read the active tab name and the visible terminal lines in the selected pane. This excludes off-screen history.

## View licenses

Run `hayatty --license` to read the app license and locate the copyright notices and licenses for its Rust libraries. Packaged builds include `THIRD-PARTY-NOTICES.txt` next to the executable on Windows and in `Contents/Resources` inside the app on macOS.

## Log windows

`hayatty --log <program> [args...]` opens a separate window even in single-window mode. Arguments go directly to the program. Hayatty does not interpret shell syntax such as pipelines or redirections. See the [Windows and Mac examples](../README.en.md#view-build-logs-directly).

The log tab is read-only. Standard input returns EOF. Standard output and standard error appear as UTF-8 in arrival order. Press `Ctrl` + `C` to stop the command and see `Cancelled`. When the command exits normally, the tab shows `Exit` and the exit code. Closing the tab also stops the command. New tabs open regular shells. Hayatty skips the entire log window, including any tabs added to it, when restoring workspaces.

## Fonts

Open **Settings → Fonts** to choose a UI font and size (default 14), separate Japanese and Latin terminal fonts, and a shared terminal size (default 13). Type part of a font name and click a result or use the arrow keys and Enter. The preview and the terminal update immediately.

The Mac app includes Fira Code and Symbols Nerd Font Mono. If the same fonts are also installed on your Mac, Hayatty uses the installed copies first. Turn on **Prefer bundled** below the preview to switch to the bundled copies without reopening the app. The Latin font name shows **(bundled)** while the bundled copy is in use.

To use a newer release than the bundled one, turn off **Prefer bundled** and click an underlined font name to open its download page. Reopen Hayatty after installing the font.

Windows prefers BIZ UDGothic for Japanese and Cascadia Mono for Latin letters and digits. The respective fallbacks are Yu Gothic and Consolas. On Mac, Japanese uses the system fallback. Latin text uses Fira Code, with Menlo as a fallback when neither the installed nor the bundled copy is available.

When an editor requests italics (SGR 3), characters keep their cell widths. Italics can be combined with bold. SGR 23 turns off italics, SGR 22 clears bold and dim, and SGR 0 resets all formatting.

**Reset** resets both terminal fonts and the terminal size while preserving the UI settings. On Mac, it also turns off **Prefer bundled**. To reset a single font, choose the first entry marked **Default** in its list.

Emoji sequences such as 👩‍💻 occupy two cells by default. Terminal applications can send `CSI ? 2027 l` to count individual character widths and `CSI ? 2027 h` to restore grapheme mode. On Windows, switching to the system version of ConPTY may reposition text or intercept queries for mode and cursor position.

## Configuration file

Hayatty imports older settings on first use and writes `~/.config/hayatty/config.toml` on both systems. An absolute `XDG_CONFIG_HOME` overrides `~/.config`. The same folder holds `window-size.json` and, when enabled, `workspaces.json`. The standalone edition stores Explorer associations in the Windows registry.

If Hayatty cannot read the settings at startup, it shows the reason in General and uses the defaults. It skips saving the layout for that session to protect the previous layout. Check the file syntax and UTF-8 encoding, then restart Hayatty.

This example shows the main settings. Hayatty also saves options such as `theme`, `ui-font` and `mouse-reporting` to `config.toml` when you change them in Settings.

```toml
ui-font-size = 14
terminal-font-size = 13
# Optional overrides. Omit these to use the defaults for each OS.
# terminal-font-japanese = "BIZ UDGothic"
# terminal-font-latin = "Cascadia Mono"
prefer-bundled-fonts = false # Mac
single-window = true
match-first-tab-folder = false
restore-workspaces = false
bundled-conpty = true # Windows
copy-on-select = true
paste-with-ctrl-v = true # Windows
clipboard-write = true
auto-tab-width = true
cursor-blink = true
```

On Mac, Hayatty looks up missing private-use symbols, such as the Apple and folder icons in shell prompts, in the order set by `terminal-symbol-fonts`. The defaults are Symbols Nerd Font Mono and MesloLGS NF when installed. Hayatty loads the bundled Symbols Nerd Font Mono only for missing symbols. With **Prefer bundled** (`prefer-bundled-fonts = true`), it checks the bundled copy first wherever Symbols Nerd Font Mono appears in that order. To draw specific characters with a dedicated font, map a single code point or an inclusive range as shown below. Use fonts installed on your Mac and reopen the app after editing.

```toml
terminal-symbol-fonts = ["MesloLGS NF", "Symbols Nerd Font Mono"]
terminal-font-codepoint-map = { "U+100000-U+100004" = "My Symbol Font" }
```

## Appearance

Under **Theme**, choose Dark, Blue, Plum or Light. **Custom** lets you set the background, text and accent colors using swatches, RGB sliders or a six-digit hex value such as `#63E6CB`. The window previews changes immediately. Choose **Apply (Apply)** to save, or press Esc to discard the preview. Switching to a preset keeps your custom colors for later.

Themes change the interface and the terminal’s default background and text. Colors set explicitly by commands stay the same.

**Cursor color** matches the theme’s accent color by default. Choose **Custom** to change the terminal cursor and leave the rest of the theme alone. The editor shows bar, underline and block cursors on your theme’s background as you pick a color. Click **Apply** to save. The color stays when you switch themes. Click **Match accent color** to return to the default.

A program can override the color with `OSC 12`. `OSC 112` brings back the one in your settings. To set the color in the configuration file, add a line such as `cursor-color = "#FF8000"` and reopen the app.

When an editor queries the terminal, Hayatty reports the current text, background and cursor colors and whether the theme is light or dark. Previewing changes keeps the previous replies. If your editor misses the colors on Windows, check that **Use bundled ConPTY** is on under **Windows** and start a new shell. The system version of ConPTY can intercept color queries.

The terminal cursor blinks while it waits for input. Pressing a key or receiving output lights it up right away. After a while with neither, it stops blinking and stays lit. To keep it lit all the time, turn off **Settings → Theme → Blink the cursor**.

On Mac, the cursor changes every 0.6 seconds and stops after about 15 seconds. It stays lit if you choose **Prefer non-blinking cursor** in the system’s accessibility settings. On Windows, the blink rate and the time before it stops follow the system settings. Hayatty picks up changes when you switch back to its window.

Terminal apps can select a steady cursor with sequences such as `CSI 2 SP q`, where SP is a single space. `CSI 0 SP q` returns to your setting. With the setting off, the cursor stays lit even if an app asks it to blink.

The right side shows added and deleted lines for the repository in the active tab’s working directory. Counts compare tracked files with `HEAD`, including staged edits and excluding untracked files.

The status bar shows the repository name and current branch for the active tab, even when Git line counts are off. With a detached `HEAD`, it shows the short commit ID. Both icons disappear outside a Git working tree. The status bar follows the UI font size. On Windows, it uses Segoe UI with the default settings and respects a custom UI font.

The host of Git’s default fetch remote, such as `github.com` or `gitlab.example.org`, appears to the right of the repository name. Hayatty reads it from the local Git configuration without contacting the server. SSH aliases appear as written. User names, passwords and port numbers in the URL are never shown. `github.com` is purple, names containing `gitlab` are orange and other hosts use a color from the theme. Hayatty omits the host when the remote is a local path or when all three labels would not fit.

Hayatty refreshes Git status when you switch tabs or directories, return to the prompt or refocus the window. The first time you open a directory, the repository and branch appear first, then the line counts and the host. On filesystems with change notifications, edits made in other apps appear within a few seconds. Minimizing the window pauses Git monitoring. Commands keep running and the terminal continues to receive output.

## Inline suggestions

When PowerShell or zsh suggests `git status --short` after you type `git st`, press `Tab` to fill in the whole command. Press `→` once for `git status` and again to add `--short`. Press `Enter` to run it.

At the end of a line, `→` also accepts one directory at a time. For example, with `cd proj` typed and `cd projects/demo` suggested, the first press fills in `cd projects/`. Spaces inside quotes stay in the same word. Without a suggestion or in the middle of a line, `Tab` and `→` keep their usual completion and navigation functions.

Windows uses PSReadLine with inline predictions. Older versions without prediction support keep their usual keys. If `$PROFILE` binds `Tab` or `→` to another function, that function runs when there is no suggestion. Keys bound to a script block stay as they are, and predictions stay off if `PredictionSource` is `None`. On Mac, zsh uses zsh-turbo or zsh-autosuggestions if loaded. Otherwise, Hayatty suggests a matching command from the last 200 history entries. These bindings apply only to shell prompts in Hayatty.

## Tab progress

When a tool reports progress via OSC 9;4, the tab shows a percentage such as `42%` next to its name. The symbols `!`, `Ⅱ` and `…` indicate an error, a pause and an unknown percentage. Each tab keeps its own latest value when you switch tabs.

The indicator disappears when the tool clears it, shell integration reports the end of the command or the next prompt, or the shell exits.

## Notifications from background tabs

For tools that send OSC 7501, the sidebar shows one status per workspace. Requests for input (approval, an answer or sign-in) take priority, followed by failures, completed tasks, running tasks and idle tasks. Unread notifications take precedence over running and idle tasks until you read them. Tabs show a status symbol or percentage. After the first report, that terminal ignores OSC 9;4 progress until a full reset.

A background tab sends a notification when it needs input, fails or finishes. Click the notification in the status bar to open the tab. Typing in it clears completion and failure indicators.

When a tool in a background shell sends an OSC 9 message or an OSC 777 `notify` title and message, the sidebar shows the notification. Click the notification in the status bar to open the tab that sent it. If the window is in the background, the app can also draw attention to its taskbar or Dock icon.

Hayatty ignores OSC 9 messages whose first field is a ConEmu control number (1 through 12). It keeps up to 128 bytes of the title and 512 bytes of the body without splitting a grapheme, such as an emoji sequence.

Hayatty also accepts plain-text OSC 99 notifications, including titles without a body. It ignores icons and buttons. For messages sent in parts, it combines fragments with the same identifier from the same tab and displays the result when complete.

Hayatty keeps the latest notification per tab, up to 32 per window. Closing a tab removes its notification. The title and message come from the program running in the terminal.

## Keyboard shortcuts

Press `Ctrl` + `T` on Windows or `⌘` + `T` on macOS to open a tab. If you use `Ctrl` + `T` for the Claude Code checklist or the fzf file picker on Windows, open **Settings → Keys**, click **New Tab** and press the previous shortcut, `Ctrl` + `Shift` + `T`.

Click an action or use the arrow keys and press Enter. Hold Ctrl, Alt (Option on Mac) or Command and press a letter, digit, arrow or Tab. You can also hold Shift. Changes take effect immediately and persist across restarts. Press Esc to cancel. If a shortcut is already in use, change its existing assignment first.

**Clear** removes a binding. **Reset** restores the default for that action. Configure `Ctrl` + `V` separately under **Input** on Windows. This list does not change OS shortcuts or the key bindings of programs running in the terminal. The table shows the defaults.

| Action | Windows | macOS |
|---|---|---|
| Accept the whole suggestion | `Tab` | `Tab` |
| Accept the next word or path segment | `→` | `→` |
| New workspace | `Ctrl` + `Shift` + `N` | `⌘` + `N` |
| New window (workspace in single-window mode) | — | `⇧` + `⌘` + `N` |
| Select workspace | `Ctrl` + `Alt` + `1`…`9` | `⌘` + `1`…`9` |
| Previous or next workspace | `Ctrl` + `Alt` + `[` / `Ctrl` + `Alt` + `]` | `⌃` + `⌘` + `[` / `⌃` + `⌘` + `]` |
| Move workspace up or down | `Ctrl` + `Alt` + `Shift` + `[` / `]` | `⌃` + `⌥` + `⌘` + `[` / `]` |
| Close workspace | `Ctrl` + `Shift` + `Alt` + `W` | `⇧` + `⌘` + `W` |
| New or close tab | `Ctrl` + `T` / `Ctrl` + `Shift` + `W` | `⌘` + `T` / `⌘` + `W` |
| Move tab left or right | `Ctrl` + `Shift` + `PageUp` / `PageDown` | `⌥` + `⇧` + `⌘` + `[` / `]` |
| Select tab | `Ctrl` + `1`…`9` | `⌃` + `1`…`9` |
| Open the latest notification | `Ctrl` + `Shift` + `U` | `⇧` + `⌘` + `U` |
| Split right or down | `Ctrl` + `Alt` + `D` / `Ctrl` + `Alt` + `Shift` + `D` | `⌘` + `D` / `⇧` + `⌘` + `D` |
| Focus a neighboring pane | `Ctrl` + `Alt` + arrow | `⌥` + `⌘` + arrow |
| Toggle pane zoom | `Ctrl` + `Alt` + `Z` | `⌥` + `⌘` + `Z` |
| Equalize widths of side-by-side panes and heights of stacked panes | `Ctrl` + `Alt` + `E` | `⌥` + `⌘` + `E` |
| Previous tab | `Ctrl` + `Shift` + `Tab` or `Ctrl` + `Shift` + `[` | `⇧` + `⌘` + `[` or `⌃` + `⇧` + `Tab` |
| Next tab | `Ctrl` + `Tab` or `Ctrl` + `Shift` + `]` | `⇧` + `⌘` + `]` or `⌃` + `Tab` |
| Toggle sidebar | `Ctrl` + `Shift` + `B` | `⌘` + `B` |
| Title bar menu | `Ctrl` + `Shift` + `P` | — |
| Increase, decrease or reset the terminal font size | — | `⌘` + `+` / `⌘` + `-` / `⌘` + `0` |
| Settings | `Ctrl` + `Shift` + `,` | `⌘` + `,` |
| Copy or paste | `Ctrl` + `Shift` + `C` / `Ctrl` + `V` or `Ctrl` + `Shift` + `V` | `⌘` + `C` / `⌘` + `V` |
| Paste text from clipboard history | Press `Win` + `V` and choose an item | — |
| Copy output | `Ctrl` + `Alt` + `Shift` + `C` | `⌥` + `⇧` + `⌘` + `C` |
| Open the command menu | `Ctrl` + `Shift` + `O` | `⇧` + `⌘` + `O` |
| Open the MCP panel | `Ctrl` + `Shift` + `M` | `⇧` + `⌘` + `M` |
| Scroll up or down one page in the history | `Shift` + `PageUp` / `Shift` + `PageDown` | `⇧` + `PageUp` / `⇧` + `PageDown` |
| Find in tab history | `Ctrl` + `Shift` + `F` | `⌘` + `F` |
| Filter output | `Alt` + `Shift` + `F` | `⌥` + `⇧` + `F` |
| Previous or next command | `Ctrl` + `Shift` + `↑` / `Ctrl` + `Shift` + `↓` | `⌘` + `↑` / `⌘` + `↓` |

Workspace and tab shortcuts follow [cmux](https://cmux.com/docs/keyboard-shortcuts). Block actions follow [Warp](https://docs.warp.dev/terminal/blocks/block-actions/).

### Use the keyboard on Windows

Press `Ctrl` + `Shift` + `P` to open the title bar menu. Use the arrow keys to navigate and Enter to choose a command. F10 still goes to the terminal. If you already assigned this shortcut to another action, Hayatty keeps that assignment. You can set a different shortcut for **Title bar menu** in **Settings → Keys**.

- Choose **Window → Rename Tab** or **Rename Workspace** to edit the name. When editing a workspace name, press Tab to reach the emoji field and Space to open the picker.
- In Settings, press `Ctrl` + `Tab` to change pages and `Tab` to move between controls. Add `Shift` to go back. Press `Enter` or `Space` to activate the outlined control. Press `Esc` to go back.
- In the color editor, press `Ctrl` + `Tab` to change which color you edit. Use the arrow keys and `Enter` to choose a swatch. Use the left and right arrows to adjust the RGB values.

## Send keys and paste text in terminal apps

When Codex CLI shows `⇧← to answer`, press `Shift` + `←` to open the answer field and `Shift` + `→` to return to the prompt. Apps that enable extended keyboard input can distinguish `Shift` + `Enter` from `Enter`. By default, both send Enter.

On a Japanese JIS keyboard on macOS, press `¥` for a backslash (`\`) and `Option` + `¥` for a yen sign.

Right-click in the terminal to paste at the cursor in the active tab. When Hayatty is sending mouse events to an app such as Vim or tmux, the app receives the right-click instead.

On Windows, `Ctrl` + `V` pastes just like `Ctrl` + `Shift` + `V`. If you need `Ctrl` + `V` in a terminal app, for example as `quoted-insert` in bash, turn off **Settings → Input → Paste with `Ctrl` + `V`**. Vim also starts a block selection with `Ctrl` + `Q`. With nothing to paste, the app receives the key even while the setting is on.

Items chosen from clipboard history with `Win` + `V` are pasted even with the setting off. Hayatty identifies clipboard history by a zero scan code for `V`. Remote control tools that send the same code can also trigger a paste.

When the receiving app has bracketed paste turned off, a pasted newline can run a command. Hayatty removes the trailing newline from a single line and asks for confirmation before pasting multiple lines. On Windows, Hayatty takes the same precautions when VT input is off or its status is unknown.

On Windows you can use another tab while Hayatty checks the input mode. Keys typed in the original tab wait for the paste decision. If a different tab or input field is active when the check finishes, Hayatty cancels the paste.

## See images you paste into Claude Code

In Claude Code 2.1.346 or later with [fullscreen rendering](https://code.claude.com/docs/en/fullscreen), thumbnails of pasted images scroll with the conversation.

- On Mac, start `claude` from zsh.
- On Windows, run `claude` directly in PowerShell. If **Use bundled ConPTY** is off under **Settings → Windows**, turn it on and open a new tab. The system version of ConPTY drops the image data.

Click a thumbnail to request the larger image from Claude Code. Hayatty shows each pixel it receives as one physical screen pixel. If the image exceeds its frame, Hayatty shrinks it proportionally. Claude Code may downsize a large image before sending it. Click again to return to the thumbnail.

With only an image on the clipboard, press `⌘` + `V` on Mac or `Ctrl` + `V` on Windows to paste it into Claude Code. Claude Code reads the image from the clipboard itself, so this does not work when Claude Code runs on a remote host over SSH.

Claude Code on Windows reads images when you press `Alt` + `V`. When you paste an image, Hayatty sends `Alt` + `V` if `claude.exe` is running in the tab and `Ctrl` + `V` otherwise. If you start Claude Code without `claude.exe` and the image does not appear, press `Alt` + `V` yourself.

Images do not appear automatically when you start Claude Code in these ways:

- From other shells or on a remote host over SSH
- Through another command or script

In those cases, set the image options when you start Claude Code. The following example uses a POSIX shell.

```bash
CLAUDE_CODE_FORCE_TERMINAL_IMAGES=1 CLAUDE_CODE_IMAGE_THUMBNAILS=1 claude
```

Leave these variables out inside tmux or GNU screen, where you may see empty boxes instead of images. To hide the images, set `CLAUDE_CODE_IMAGE_THUMBNAILS=0`.

Hayatty shows still images (PNG, RGB and RGBA) that apps place with the Unicode placeholders of the [Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders). It does not support images placed at arbitrary positions or Sixel.

## Use the mouse in terminal apps

When you enable mouse support in Vim or tmux, **Mouse on** appears in the bottom right. Hayatty sends clicks, vertical and horizontal wheel events and drags as requested by the app. Scrolling left reports button 66 and scrolling right reports button 67. Hold `Shift` before dragging to select text in Hayatty or hold `Shift` and right-click a command to open its menu. Hayatty keeps pointer positions local while you browse scrollback or filter output.

Click **Mouse on** to pause reporting for the current tab and **Mouse off** to resume. To disable it across tabs, turn off **Send mouse events to terminal apps** in **Settings → Input**.

If an app enables mode 1007 on the alternate screen, vertical scrolling sends up and down arrow keys while mouse tracking is off. The mode is off by default. Hayatty suppresses these keys when reporting is paused, while you hold `Shift`, or during IME composition.

On Windows, bundled ConPTY, the default, passes mode 1007 commands and queries through. The system version filtered out both in our tests.

By default, moving the pointer without pressing a button sends nothing. If an app responds when you hover over an item, enable **Send pointer motion without clicks** in **Input**. This also requires **Send mouse events to terminal apps** to be on.

When an app requests pointer movement, the indicator changes to **All motion**. Hayatty normally sends the row and column when the pointer enters a different cell. Apps that request pixel coordinates (mode 1016) also receive movement within a cell. Over SSH, the remote host receives this information too. Click the indicator to pause all mouse reporting for the tab.

The original mouse protocol can only report clicks in the first 223 rows and columns. Apps that select UTF-8 (mode 1005), urxvt (1015) or SGR (1006) can receive clicks beyond that range. UTF-8 supports rows and columns up to 2015.

When an app requests X10 tracking (mode 9), Hayatty reports only left, middle and right button presses. It does not report releases, pointer motion or wheel events.

## Find text in a tab

Press `Ctrl` + `Shift` + `F` on Windows or `⌘` + `F` on Mac. On the primary screen, Hayatty searches the current tab from the newest output back through scrollback. Even with a command selected, you can find earlier output and logs without prompt markers.

Press `↑` or `Shift` + `Enter` for the previous match, or `↓` or `Enter` for the next one. Copy preserves the original text of the highlighted match. Press `Esc` to close the search.

Search works across soft wraps and ignores differences in case, full-width and half-width forms, and composed and decomposed characters. Click **Kana ≠** to switch to **Kana =** and match both hiragana and katakana. Queries can contain up to 512 UTF-8 bytes.

## Copy commands and filter output

An app in the focused tab can copy text to your clipboard using OSC 52. Screen wrapping adds no line breaks. Programs running over SSH can also overwrite the clipboard. To block writes, turn off **Allow terminal clipboard writes** under **Settings → General**. Writes are on by default and limited to 1 MiB of UTF-8 text. Hayatty never answers clipboard read requests.

When Neovim on an SSH host detects OSC 52, select text in Visual mode and press `"+y` to copy it to your local clipboard without extra setup. Other clipboard tools or custom settings may take precedence. Restart Neovim after changing the write permission.

To paste local text in Insert mode, press `⌘` + `V` on Mac or `Ctrl` + `Shift` + `V` on Windows. When Neovim uses OSC 52, `"+p` waits up to 10 seconds for a clipboard read response. Press `Ctrl` + `C` to cancel the wait.

Drag to select a range, double-click to select a word, or triple-click to select the entire line, including wrapped text. For Japanese, a change of script between kanji, hiragana, and katakana marks a word boundary. Hold `Shift` while selecting if an app such as Vim handles the mouse.

To copy columns, hold `Alt` on Windows or `Option` on Mac when you start dragging. Also hold `Shift` if a terminal app captures the mouse. The rectangle includes only the selected columns, with a line break for each displayed row, including soft wraps. Selecting either half of a wide character copies the whole character.

On the primary screen, keep dragging past the top or bottom of the terminal to scroll. Move farther past the edge to speed up or back inside to stop. You can also turn the wheel while holding the button to keep the starting point fixed. If scrollback drops either endpoint, Hayatty cancels the selection to avoid copying a different range.

Releasing the mouse copies the selection by default. Turn off **Copy on selection** in **Settings → Input** to disable automatic copying. Manual copy is always available with `Ctrl` + `Shift` + `C` on Windows or `⌘` + `C` on Mac.

In PowerShell and zsh, hold `Shift` and right-click a command or its output, or use **⋮** on the right. Copy the command, output, both, prompt or working directory.

If app control (App Control for Business or AppLocker) restricts PowerShell, for example on a work PC, Hayatty cannot record commands, pass on the working directory or accept suggestions with these keys. Your usual prompt still appears.

Hold `Shift` and right-click a labeled link (OSC 8), then choose **Copy link address** to copy its `http`, `https` or `mailto` address without opening it. Selecting and copying the text still copies the label.

When the prompt scrolls above the window during long output, **Copy output**, **Filter** and **⋮** stay at the top. These controls act on the entire command output visible at the top of the terminal, even when you scroll back to an earlier command. Narrow windows use shorter labels (**Output** and **Find**). Open **⋮** for actions that do not fit.

Press `Ctrl` + `Shift` + `O` on Windows or `⇧` + `⌘` + `O` on Mac to open the pinned command’s menu. If nothing is pinned, the menu targets the last command visible on screen. Use `↑` and `↓` or `Tab` and `Shift` + `Tab` to move, `Enter` to choose and `Esc` to close. If a new prompt disables the menu, reopen it.

Choose **Share visible output via MCP…** to preview only the part of that command’s output that was on screen when you opened the menu. To share it, [approve the connection](#share-a-tab-over-mcp). If you are sharing a fixed selection, the client keeps seeing that selection until you approve the update.

New output leaves your reading position in the history intact. Use `Shift` + `Page Up` and `Shift` + `Page Down` to move by page and **Latest** at the bottom to jump to the latest output.

Scrollback defaults to 16 MiB per tab and 256 MiB across all tabs in a window. When the total exceeds the limit, Hayatty discards the oldest block from the tab using the most memory. To change the limits, add these settings to `config.toml` with positive integers followed by `MiB`, then restart Hayatty.

```toml
[scrollback]
limit-per-terminal = "16MiB"
limit-total = "256MiB"
```

If you resize the window while reading a long line in history or filtered output, Hayatty keeps the part you were reading in view. Your text selection stays in place as long as the terminal keeps the same number of rows and columns.

By default, copying a command with or without its output adds the last prompt symbol (`>`, `$`, `%` or `#`) once before the command. For example, `PS C:\work> git status` becomes `> git status`. If the symbol is unclear, Hayatty uses `>` for PowerShell and `$` for Unix shells. Right-side prompts, such as `RPROMPT` in zsh, and the `for> ` or `>> ` shown on continuation lines are left out. A line that uses `!!` or `!$` in zsh is copied as the command it expands to. Turn off **Include prompt when copying commands** in Settings to copy commands for execution. Copying output or a text selection preserves the original text.

The bottom bar acts on the selected or latest block. Type in Filter to keep matching lines. **Aa** toggles case sensitivity and Omit excludes matches. Use Copy results to copy all matching lines and Esc to restore the terminal. Shell integration leaves your startup files intact.

For long output, Filter shows the first matches while it scans the remaining lines. If you choose **Copy results** during the scan, Hayatty checks the rest of the output and copies all matches. This can take time for large results.

## Share a tab over MCP

Open **Settings → MCP** and click **Copy settings** for [Codex config.toml](https://developers.openai.com/codex/mcp/) or [Claude Code .mcp.json](https://code.claude.com/docs/en/mcp). Add the Hayatty entry to your existing configuration. Copy it again if you move the app, as it includes the executable path.

1. Right-click the tab and choose **MCP connection…**. You can leave the terminal text unselected.
2. Choose permissions and click **Accept connections**. The default is **Read only**.
3. Ask the AI to find the waiting tab, for example “Connect to Hayatty workspace 1, tab 2 and show me the code.” The client uses `list_pending_tabs` and `connect_tab`. Use **Copy address (optional)** only if you want to share the target manually.
4. **Within five minutes of starting the invitation**, compare the six digits returned by the AI with the code in Hayatty. Check the permissions, then click **Codes match, allow** if the codes match. Click **Stop sharing tab** if the connection is unexpected or the codes differ.

Approval lasts 15 minutes for that connection. Click the MCP icon on the tab to pause, resume or stop. Stop and reconnect to change permissions.

You can share up to 8 tabs at a time across all workspaces in one window. Paused tabs and tabs waiting for a connection count toward the limit. To free a slot, open the panel on a tab you no longer need to share and click **Stop sharing tab**.

Closing the last window also stops MCP bridges started from the same installation. If you cannot reconnect after reopening Hayatty, restart its MCP server in your AI client.

### Read and command permissions

With any of the three permissions below, each `read_output` call returns the text visible in that tab at the time of the request. This includes new output and any history you scroll into view. Pause before displaying sensitive information. Reads are unavailable during filtering or when the screen exceeds 200 lines or 32 KiB.

To share specific lines, select them in the regular terminal before opening the panel. The preview stays fixed even as new output arrives. Choose **Review content** to review it before approval or during a pause.

| Permission | What the client can do |
|---|---|
| Read only (default) | Read shared output. The AI cannot type or send Enter. |
| Allow typing | Read shared output and type a single line using `send_command`. You press Enter yourself. |
| Allow execution | Read shared output and type a command. The AI can use `enter: true` to execute it. |

Input goes to the program currently running in that tab and appends to any existing input. If SSH disconnects, text may reach the local shell.

Both `send_command` and `propose_command` accept a single nonempty line of up to 120 terminal cells. Use printable ASCII, hiragana (ぁ–ゖ), katakana (ァ–ヺ), ー, 々 or basic kanji (一–鿿). Omit leading and trailing spaces. Japanese punctuation such as 。 and 、 is outside these ranges. If the command contains an unsupported character, the error identifies the first one by its Unicode code point.

A `queued` response confirms that Hayatty accepted the input. It does not report execution status. If you pause sharing after Hayatty accepts the input, the response still includes `queued`.

### Managing shares and keyboard shortcuts

To find a tab in another workspace, open **Shared tabs** at the top right of the panel. Choose a row by workspace number, tab number and connection status to open that tab's panel in the same window. Choose **Stop all** to stop all shares. Closing the panel leaves approved sharing active. Stopping cannot retract data already sent.

Open the panel with `Cmd` + `Shift` + `M` on macOS or `Ctrl` + `Shift` + `M` on Windows. Move between buttons with `Tab` or `Shift` + `Tab` and press `Enter` or `Space` to activate one. Use `↑` and `↓` to move through the list or scroll the preview. The preview also supports `Page Up`, `Page Down`, `Home` and `End`. `Esc` returns from the list or shared output to the main panel. Press `Esc` again to close it.

Sharing is off by default. If your AI client starts the bridge automatically, disable Hayatty in the client while you are not using it.

### Review a command suggestion and share the result

On a connected tab, click **Request a command** to copy a request. Keep the panel open and paste the request into your chat. Tell the AI the host and what you want to do, for example “Check free disk space on host.example.com.” The invitation accepts one suggestion and lasts up to two minutes. Press Esc to cancel it.

The panel shows the host the AI has in mind and the full command. **Copy command** copies it without a trailing newline. Hayatty cannot verify the SSH destination. Before pasting, check that the session is still on the intended host and that you want to run the command.

When sharing the current screen, ask the client to read it again after execution. For a fixed selection, select the new output on the same tab and click its MCP icon. Check the match code and preview. **Share this selection** replaces the selection. **Keep current** keeps the original selection. Updating the selection leaves the original expiry time in place.

## Connect agents over a LAN

Use Codex CLI, Claude Code or a mix of both on PCs in the same LAN. [Configure MCP](#share-a-tab-over-mcp) and start the agent on each PC. Hayatty connects the PCs directly. **Cloud agents may send messages to their model providers.** Fully offline operation requires agents and models that work without external connections on every PC.

1. On each PC, clear any text selection, right-click the agent’s tab and choose **MCP connection… → LAN agent chat → Accept connections**. This grants no screen or input access. Close the panel with `Esc` and reopen it from the tab’s MCP icon.
2. Ask each agent to connect to its local tab and show the six-digit code. Specify the workspace and tab numbers shown in the panel. Check the code and **Agent chat only** before allowing the connection. Approval lasts 15 minutes.
3. On the first PC, ask the agent to create a room with `room_open` and the name `Mac`. Check your LAN address and click **Allow LAN**. Give the displayed address and port to the other participants.
4. On a second PC, ask the agent to call `room_open` with name `Win` and `join` set to the address from step 3, for example `192.168.1.10:51000`. Check both addresses before allowing LAN access. **Compare both lines of the fingerprint on both PCs.** Click **Codes match, allow** on both computers only if every group matches.
5. Repeat step 4 for each additional PC. Check the address of each suggested peer and compare the codes for each connection. Once everyone appears in each PC’s participant list, the remaining members can keep talking if the creator leaves.

For example, ask a recipient to “Use room_wait to wait for questions, confirm each message with room_ack and reply privately to the sender for up to three rounds.” Ask the sender to “Ask everyone about Windows compatibility and summarize the replies.” If an agent stops waiting, the panel shows the unread count. Ask the agent to receive the next message. Use peer IDs to distinguish identical names.

If a wait is interrupted, ask the agent to call `room_wait` again. It returns the same message until the agent confirms it with `room_ack`. Delivered messages remain available even if the sender leaves, until your session ends.

A **?** on the tab means approval is pending. A **!** means a connection needs attention. The indicator changes color for unread messages. If a peer stops responding or the connection fails, the panel keeps the peer’s name and the reason. Stop sharing and join again to reconnect. If joining fails, check the address and ask the agent to retry `room_open`. If two participants fail to connect, click **Retry links** on the PC showing that button and verify the address and codes again. Retrying keeps the original expiry time.

Broadcasts reach only peers connected at send time. Check `not_connected` in `room_status` for known missing links. After reconnecting, send any missed messages directly to those peers.

Tabs on the same PC can join a room on another PC, but cannot connect directly to each other. Peers with the same IP address or no remaining slots appear as disconnected, without a retry button.

Each session allows up to eight participants, including yourself and anyone who has left. Rejoining takes another slot. When the room fills up, stop sharing and create a new room. If pairing stops, ask the other person whether they declined, the request timed out or the room was full. Each participant can send 64 messages, up to 4 KiB each, and have 32 unread messages. Connection prompts expire after two minutes. Click **Stop sharing tab** to leave. Rejoining requires fresh approval. Newcomers receive no earlier messages.

If the connection fails, check that both PCs can reach each other on the same private IPv4 subnet. Check macOS Local Network permissions or Windows Firewall. For multiple interfaces, specify the preferred local IPv4 address in `local_ip` when calling `room_open`.

## If you can’t connect to a LAN device on macOS

On macOS 15 and later, running `ssh` or `curl` in Hayatty to connect to a device on your LAN may prompt you to allow Hayatty to access your local network. LAN agent chat uses the same permission.

If you can’t connect, check Hayatty under **System Settings → Privacy & Security → Local Network**.

## AppleScript on macOS

If you omit `working folder` from `create tab`, the new tab inherits the working directory of the selected tab in the target workspace. An explicit path takes precedence.

Creating or selecting a workspace or tab brings its window to the front and activates Hayatty. This also restores a minimized window or unhides the app, even if you select the current tab again. Queries and `do script` leave focus with the current app when Hayatty is already running.

Install Hayatty.app and open it once. The [scripting dictionary](../packaging/Hayatty.sdef) lists the commands. Use `list workspaces` and `list tabs workspace ID w` to find IDs. Use `select workspace w` and `select tab t workspace ID w` to switch. Tab IDs are local to each workspace. `do script` returns immediately. With zsh integration, `read output` returns the latest command’s output as it arrives.

Use `open workspace` with an absolute `working folder` path to follow the same settings as `--directory`. With both options enabled and a matching first tab, Hayatty adds a tab to that workspace. Otherwise it creates a workspace. The command returns the selected workspace ID. Use `current tab ID` to find the new tab. `create workspace` always creates a separate workspace.

```applescript
tell application id "dev.owayo.hayatty"
    set w to open workspace working folder "/tmp"
    set t to current tab ID workspace ID w
    do script "pwd" workspace ID w tab ID t
    repeat 100 times
        delay 0.1
        set outputText to read output workspace ID w tab ID t
        if outputText is not "" then return outputText
    end repeat
end tell
```

## `netstat` and `arp` print nothing on macOS 27

On macOS 27, `netstat -an` lists no TCP or UDP connections when you run it in Hayatty, and `arp -an` prints nothing. Neither command reports an error, and both exit with status 0.

macOS 27 withholds this information from commands started by an app that is not signed with a certificate issued by Apple. Hayatty is ad hoc signed, so the restriction applies, and no setting changes it.

Use `lsof -nP -iTCP` to list the TCP connections of your own processes.

## Open Hayatty from Windows File Explorer

Hayatty runs shells through its own copy of ConPTY. It handles heavy output faster than the system version and passes color queries and images from apps straight to Hayatty. Turn off **Use bundled ConPTY** under **Windows** to use the system version for new shells.

Settings files created by 26.12.109 or earlier may contain `bundled-conpty = false`. Those copies stay on the system version after an update. Turn the setting on to use bundled ConPTY.

Keep the `ConPTY` folder next to `hayatty.exe` when extracting the ZIP. Hayatty also falls back to the system version if those files are missing, fail the SHA-256 check or are blocked from running.

**Open with Hayatty** brings the window that opens the folder to the front so you can start typing. In single-window mode, Hayatty restores the existing window if it was minimized.

### Microsoft Store edition

Use **Settings → Windows** to enable the **Hayatty** desktop shortcut and the **Open with Hayatty** menu independently. Both start off. Right-click a folder or its background and select **Open with Hayatty** to start the Store edition there. The standalone edition retains its own settings.

The desktop option shows as on whenever the **Hayatty** shortcut points to the Store edition. Turning it off deletes that shortcut, even if you changed its icon or reinstalled the app. If another file has the same name, such as a shortcut to the standalone edition, the Store edition leaves it untouched and cannot create its own shortcut.

### Standalone edition

Right-click a folder or the empty space inside it and select **Open with Hayatty** to start PowerShell there. The installer registers the Windows 11 primary menu extension. Registering an [unsigned development package](https://learn.microsoft.com/en-us/windows/msix/package/unsigned-package) requires administrator approval. If the extension is unavailable, look under [Show more options](https://blogs.windows.com/blog/2021/07/19/extending-the-context-menu-and-share-dialog-in-windows-11/). From the command line, use `hayatty.exe --directory <folder>`.

The installer selects **Add "Open with Hayatty" to Explorer** by default. To change it, choose **Settings → Windows → Add “Open with Hayatty” to folder menu**. Updates retain your choice.

In Settings, enable **Open .bat and .cmd in Hayatty** to run a file in its own folder by double-clicking it in Explorer. The window retains the output and exit code. Open only files you trust. This option starts off and can be disabled in the same place. It changes Explorer actions for the current user only. Your default Windows console host stays unchanged.
