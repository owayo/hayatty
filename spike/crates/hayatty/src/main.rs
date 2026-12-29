#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[macro_use]
mod language;
mod app;
#[cfg(windows)]
mod associations;
#[cfg(any(target_os = "macos", test))]
mod automation;
mod blocks;
mod changes;
#[cfg(any(windows, test))]
mod clipboard_text;
mod compression;
mod emoji;
mod images;
mod mcp;
#[cfg(feature = "measure-ui")]
mod measure;
#[cfg(any(feature = "measure-ui", test))]
mod measure_window;
#[cfg(any(target_os = "macos", test))]
mod output_frames;
mod paint;
mod palette;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
mod preferences;
mod rename;
mod session;
mod shell;
#[cfg(all(windows, feature = "store"))]
mod store;
#[cfg(target_os = "macos")]
mod symbol_fonts;
mod theme;
#[cfg(target_os = "macos")]
mod window_launch;

use std::process::ExitCode;

use hayatty_vt::{HistoryConfig, Terminal, TextPos};

fn version() -> &'static str {
    option_env!("HAYATTY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

fn window_title() -> &'static str {
    static TITLE: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| format!("Hayatty v{}", version()));
    &TITLE
}

fn version_label() -> String {
    tr_format!("バージョン {}", "Version {}", version())
}

fn notices_path(executable: &std::path::Path) -> Option<std::path::PathBuf> {
    let directory = executable.parent()?;
    #[cfg(target_os = "macos")]
    let directory = directory.parent()?.join("Resources");
    Some(directory.join("THIRD-PARTY-NOTICES.txt"))
}

fn notices_message(path: Option<&std::path::Path>) -> String {
    match path {
        Some(path) => tr_format!(
            "ライブラリの著作権表示とライセンスはこちらをご覧ください。\n{}",
            "Find library copyright notices and licenses in this file.\n{}",
            path.display()
        ),
        None => tr!(
            "ライブラリの著作権表示とライセンスは、ソースツリー直下の THIRD-PARTY-NOTICES.txt にあります。",
            "See THIRD-PARTY-NOTICES.txt at the root of the source tree for library copyright notices and licenses."
        )
        .to_owned(),
    }
}

fn japanese() -> bool {
    let mut term = Terminal::new(12, 2, HistoryConfig::default());
    // PTY の読み取り境界が UTF-8 の途中に来ても、1 字を 2 セルとして扱う。
    for byte in "A日本語B".as_bytes() {
        term.feed(&[*byte]);
    }
    term.row_text(0) == "A日本語B"
        && term.cell_text(0, 3) == "本"
        && term.cell_text(0, 7) == "B"
        && term.cursor() == (0, 8)
}

fn copy_line(term: &mut Terminal, line: u64) -> String {
    term.extract_text(
        TextPos { line, cell: 0 },
        TextPos {
            line,
            cell: u32::MAX,
        },
    )
}

fn wrapping() -> bool {
    let mut term = Terminal::new(8, 3, HistoryConfig::default());
    let text = "x日本語の行";
    term.feed(text.as_bytes());
    // 右端の 1 セルに「の」が収まらない。コピーにはその空きも改行も入らない。
    term.row_meta(0).is_wrapped()
        && term.row_meta(0).has_wide_pad()
        && term.row_text(0) == "x日本語"
        && term.row_text(1) == "の行"
        && copy_line(&mut term, 0) == text
}

fn scrollback() -> bool {
    // 小さいブロックを使い、短い入力でも圧縮と展開の両方を通す。
    let config = HistoryConfig {
        block_bytes: 128,
        keep_raw: 0,
        max_pending: usize::MAX,
        ..HistoryConfig::default()
    };
    let mut term = Terminal::new(8, 3, config);
    let text = "履歴に残す日本語の行";
    term.feed(text.as_bytes());
    for _ in 0..32 {
        term.feed(b"\r\nnext");
    }
    if term.history().line_count() == 0 || term.history_mut().compress_pending(0) == 0 {
        return false;
    }
    term.resize(13, 3);
    term.first_screen_line_id() > 0
        && copy_line(&mut term, 0) == text
        && copy_line(&mut term, 1) == "next"
}

fn open_window(launch: shell::Launch) -> ExitCode {
    platform::run(launch, preferences::StartupConfig::load())
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        #[cfg(feature = "measure-ui")]
        [flag, target] if flag == "--measure-pty" => {
            #[cfg(windows)]
            platform::attach_console();
            return measure::pipeline::run(target.as_ref());
        }
        #[cfg(feature = "measure-ui")]
        [flag, stage] if flag == "--measure-pty-trial" => {
            return measure::pipeline::trial(stage.to_str().unwrap_or_default());
        }
        #[cfg(feature = "measure-ui")]
        [flag, target] if flag == "--measure-ui" => {
            #[cfg(windows)]
            platform::attach_console();
            return measure::run(target.as_ref());
        }
        #[cfg(feature = "measure-ui")]
        [flag] if flag == "--measure-ui-trial" => return measure::trial(),
        #[cfg(feature = "measure-ui")]
        [flag, role] if flag == "--measure-terminal" => {
            return measure::terminals::child(role.to_str().unwrap_or_default());
        }
        [] => return open_window(shell::Launch::shell()),
        [flag] if flag == session::CHILD_FLAG => {
            let config = preferences::StartupConfig::load();
            if !preferences::read_from(&config.doc, preferences::Setting::Restore)
                || config.single_window()
            {
                return ExitCode::SUCCESS;
            }
            return platform::run(shell::Launch::shell(), config);
        }
        [flag] if flag == "--mcp" => return mcp::run(),
        [flag, program, args @ ..] if flag == "--log" => {
            match shell::Launch::log(program.into(), args.to_vec()) {
                Ok(launch) => return open_window(launch),
                Err(err) => {
                    platform::error(&err.to_string());
                    return ExitCode::FAILURE;
                }
            }
        }
        #[cfg(windows)]
        [flag, pid] if let Some(question) = shell::paste_mode::Question::from_flag(flag) => {
            return shell::paste_mode::check(question, pid);
        }
        [flag, path] if flag == "--directory" => match shell::Launch::directory(path.into()) {
            Ok(launch) => return open_window(launch),
            Err(err) => {
                platform::error(&err.to_string());
                return ExitCode::FAILURE;
            }
        },
        #[cfg(all(windows, not(feature = "store")))]
        [flag, choice] if flag == "--folder-menu" && (choice == "on" || choice == "off") => {
            preferences::init_language();
            return if associations::set_folder_menu(choice == "on").is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        #[cfg(windows)]
        [flag, path] if flag == "--batch" => match shell::Launch::batch(path.into()) {
            Ok(launch) => return open_window(launch),
            Err(err) => {
                platform::error(&err.to_string());
                return ExitCode::FAILURE;
            }
        },
        #[cfg(all(windows, not(feature = "store")))]
        [flag] if flag == "--remove-batch-handler" => {
            return if associations::set(false).is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        _ => {}
    }
    #[cfg(windows)]
    platform::attach_console();
    match args.as_slice() {
        [flag] if flag == "--check" => preferences::init_language(),
        [flag] if flag == "--license" => {
            preferences::init_language();
            print!("{}", include_str!("../../../../LICENSE"));
            let path = std::env::current_exe()
                .ok()
                .as_deref()
                .and_then(notices_path)
                .filter(|path| path.is_file());
            println!("\n{}", notices_message(path.as_deref()));
            return ExitCode::SUCCESS;
        }
        [flag] if flag == "--help" || flag == "-h" => {
            preferences::init_language();
            println!(
                "{}",
                tr!(
                    "hayatty [--check | --help | --version | --license]\n引数なしでターミナルを開きます。--check で端末コアを検証します。",
                    "hayatty [--check | --help | --version | --license]\nOpen a terminal without arguments. Use --check to verify the terminal core."
                )
            );
            #[cfg(windows)]
            println!("hayatty --batch <file.bat | file.cmd>");
            println!("hayatty --directory <folder>");
            println!(
                "{}",
                tr!(
                    "hayatty --log <program> [args...]  非対話コマンドの標準出力と標準エラーを UTF-8 で表示します。Ctrl+C で中止します。",
                    "hayatty --log <program> [args...]  Show stdout and stderr of a non-interactive command in UTF-8. Press Ctrl+C to stop."
                )
            );
            println!(
                "{}",
                tr!(
                    "hayatty --mcp  タブを共有する MCP 中継を標準入出力で起動します。",
                    "hayatty --mcp  Start the MCP relay on standard input and output for tab sharing."
                )
            );
            return ExitCode::SUCCESS;
        }
        [flag] if flag == "--version" || flag == "-V" => {
            println!("hayatty {}", version());
            return ExitCode::SUCCESS;
        }
        _ => {
            preferences::init_language();
            eprintln!("{}", tr!("使い方: hayatty --help", "Usage: hayatty --help"));
            return ExitCode::from(2);
        }
    }

    let checks = [
        (
            tr!(
                "日本語  A日本語B は 8 セル",
                "Japanese text  Two Latin letters and three Japanese characters occupy 8 cells"
            ),
            japanese(),
        ),
        (
            tr!(
                "折り返し  x日本語の行 を空白や改行なしでコピー",
                "Wrapping  Copy wrapped text without extra spaces or line breaks"
            ),
            wrapping(),
        ),
        (
            tr!(
                "履歴  圧縮後に幅を 8 桁から 13 桁に変えて復元",
                "Scrollback  Restore compressed text after resizing from 8 to 13 columns"
            ),
            scrollback(),
        ),
    ];
    for (label, ok) in checks {
        println!("{:4}  {label}", if ok { "OK" } else { "FAIL" });
    }
    if checks.iter().all(|(_, ok)| *ok) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn license_points_to_the_bundled_notices_in_both_languages() {
        #[cfg(windows)]
        let (binary, expected) = (
            "App Folder/hayatty.exe",
            "App Folder/THIRD-PARTY-NOTICES.txt",
        );
        #[cfg(target_os = "macos")]
        let (binary, expected) = (
            "Hayatty.app/Contents/MacOS/hayatty",
            "Hayatty.app/Contents/Resources/THIRD-PARTY-NOTICES.txt",
        );
        let path = notices_path(Path::new(binary)).unwrap();
        assert_eq!(path, Path::new(expected));
        for (language, marker) in [
            (language::Choice::Japanese, "著作権"),
            (language::Choice::English, "copyright"),
        ] {
            language.apply();
            let message = notices_message(Some(&path));
            assert!(message.contains(marker));
            assert!(message.contains(&path.display().to_string()));
            assert!(notices_message(None).contains("THIRD-PARTY-NOTICES.txt"));
        }
    }
}
