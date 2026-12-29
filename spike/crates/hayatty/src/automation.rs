//! AppleScript operations on the UI thread. IDs remain stable when tabs are closed.
use crate::{
    app::App,
    blocks::{self, Part},
    shell::{Input, Launch, PtyBytes},
};

#[derive(Default)]
pub struct Arguments {
    pub workspace: Option<usize>,
    pub tab: Option<usize>,
    pub path: Option<String>,
    pub script: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Reply {
    /// A workspace or tab was explicitly opened or selected. Bring its window forward.
    Selected(usize),
    Id(usize),
    Ids(Vec<usize>),
    Text(String),
}

fn launch(path: String) -> Result<Launch, &'static str> {
    if !std::path::Path::new(&path).is_absolute() {
        return Err(tr!(
            "作業フォルダは絶対パスで指定してください。",
            "Specify an absolute working directory."
        ));
    }
    Launch::directory(path.into()).map_err(|_| {
        tr!(
            "作業フォルダを開けません。",
            "Cannot open the working directory."
        )
    })
}

pub fn execute(app: &mut App, event: &[u8; 4], args: Arguments) -> Result<Reply, &'static str> {
    // reopen synchronizes shell output before matching the first tab's directory.
    if event == b"OpnW" {
        let path = args.path.ok_or(tr!(
            "作業フォルダを指定してください。",
            "Specify a working directory."
        ))?;
        app.reopen(launch(path)?);
        return Ok(Reply::Selected(app.workspace().id));
    }
    app.sync_output();
    let ws = match args.workspace {
        None => app.current,
        Some(id) => app
            .spaces
            .iter()
            .position(|w| w.id == id)
            .ok_or(tr!("ワークスペースがありません。", "Workspace not found."))?,
    };
    let space = &app.spaces[ws];
    let tab = match args.tab {
        None => space.active,
        Some(id) => space
            .tabs
            .iter()
            .position(|t| t.id == id)
            .ok_or(tr!("タブがありません。", "Tab not found."))?,
    };
    match event {
        b"LstW" => Ok(Reply::Ids(app.spaces.iter().map(|w| w.id).collect())),
        b"LstT" => Ok(Reply::Ids(space.tabs.iter().map(|t| t.id).collect())),
        b"CurW" => Ok(Reply::Id(app.workspace().id)),
        b"CurT" => Ok(Reply::Id(space.tab().id)),
        b"Path" => Ok(Reply::Text(
            space.tabs[tab].dir.to_string_lossy().into_owned(),
        )),
        b"NewW" => {
            app.new_space(match args.path {
                Some(path) => launch(path)?,
                None => Launch::shell(),
            });
            Ok(Reply::Selected(app.workspace().id))
        }
        b"NewT" => {
            let shell = match args.path {
                Some(path) => launch(path)?,
                None => space.tab().shell_launch(),
            };
            app.current = ws;
            app.open(shell);
            Ok(Reply::Selected(app.tab().id))
        }
        b"SelW" => {
            args.workspace.ok_or(tr!(
                "ワークスペースの ID を指定してください。",
                "Specify a workspace ID."
            ))?;
            app.select(ws);
            Ok(Reply::Selected(app.workspace().id))
        }
        b"SelT" => {
            args.tab
                .ok_or(tr!("タブの ID を指定してください。", "Specify a tab ID."))?;
            // 指定したワークスペースの直前のタブにはフォーカスを移さない。
            app.spaces[ws].active = tab;
            app.select(ws);
            Ok(Reply::Selected(app.tab().id))
        }
        b"Exec" => {
            let command = args
                .script
                .ok_or(tr!("コマンドを指定してください。", "Specify a command."))?;
            if command.is_empty() || command.contains(['\0', '\x1b']) {
                return Err(tr!(
                    "空のコマンドや制御シーケンスは送信できません。",
                    "Cannot send empty commands or control sequences."
                ));
            }
            app.start_restored_shell(ws, tab);
            app.sync_tab_size(ws, tab);
            let space = &app.spaces[ws];
            let target = &space.tabs[tab];
            let shell = target
                .shell
                .as_ref()
                .ok_or(tr!("シェルは終了しています。", "The shell has exited."))?;
            let mut text = command.replace("\r\n", "\r").replace('\n', "\r");
            if !text.ends_with('\r') {
                text.push('\r');
            }
            if ws == app.current
                && tab == space.active
                && let Some(panel) = &mut app.mcp_panel
            {
                panel.end_review();
            }
            shell
                .send(Input::Write(PtyBytes::Owned(text.into_bytes())))
                .map_err(|_| tr!("コマンドを送信できません。", "Could not send the command."))?;
            Ok(Reply::Id(target.id))
        }
        b"Read" => {
            app.sync_tab_size(ws, tab);
            let term = &mut app.spaces[ws].tabs[tab].term;
            let text = term
                .commands()
                .back()
                .cloned()
                .map(|block| blocks::extract(term, &block, Part::Output))
                .unwrap_or_default();
            Ok(Reply::Text(text))
        }
        _ => Err(tr!(
            "未対応の Apple イベントです。",
            "Unsupported Apple event."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn dictionary_and_dispatch_cover_the_same_codes() {
        let xml = include_str!("../../../../packaging/Hayatty.sdef");
        let codes = [
            "OpnW", "NewW", "NewT", "SelW", "SelT", "LstW", "LstT", "CurW", "CurT", "Exec", "Read",
            "Path",
        ];
        let commands: Vec<_> = xml.split("<command ").skip(1).collect();
        assert_eq!(commands.len(), codes.len());
        for code in codes {
            let command = commands
                .iter()
                .find(|c| c.contains(&format!("code=\"Hyty{code}\"")))
                .unwrap();
            assert!(
                command.contains("<cocoa class=\"HayattyScriptCommand\"/>"),
                "{code}"
            );
        }
    }

    #[test]
    fn open_workspace_requires_an_absolute_directory() {
        let mut app = crate::app::tests::app();
        let file = std::env::current_exe().unwrap();
        for path in [
            None,
            Some(String::new()),
            Some("relative".into()),
            Some(file.to_string_lossy().into_owned()),
        ] {
            let args = Arguments {
                path,
                ..Default::default()
            };
            assert!(execute(&mut app, b"OpnW", args).is_err());
        }
        assert_eq!(app.spaces.len(), 2);
        assert_eq!(app.workspace().id, 1);
        assert_eq!(app.workspace().tabs.len(), 2);
    }

    #[test]
    fn open_reveals_the_new_tab_and_create_always_adds_a_workspace() {
        let mut app = crate::app::tests::app();
        let dir = std::env::temp_dir();
        let folder = || Arguments {
            path: Some(dir.to_string_lossy().into_owned()),
            ..Default::default()
        };
        app.open_settings();
        let Ok(Reply::Selected(id)) = execute(&mut app, b"OpnW", folder()) else {
            panic!("open workspace did not select a workspace");
        };
        assert!(!app.settings);
        assert_eq!(app.spaces.len(), 3);
        assert_eq!(app.workspace().id, id);
        assert_eq!(app.tab().dir, dir);
        let target = Arguments {
            workspace: Some(id),
            ..Default::default()
        };
        assert_eq!(execute(&mut app, b"CurT", target), Ok(Reply::Id(1)));
        assert_eq!(execute(&mut app, b"NewW", folder()), Ok(Reply::Selected(4)));
        assert_eq!(app.spaces.len(), 4);
    }

    #[test]
    fn sends_commands_and_reads_only_the_addressed_tabs_output() {
        use crate::shell::{Output, Shell};
        use std::sync::mpsc;
        let mut app = crate::app::tests::app();
        let (input, commands) = mpsc::channel();
        let (events, output) = mpsc::channel();
        app.spaces[0].tabs[0].shell = Some(Shell::mock(input, output));
        let target = || Arguments {
            tab: Some(1),
            workspace: Some(1),
            ..Default::default()
        };
        assert_eq!(
            execute(
                &mut app,
                b"Exec",
                Arguments {
                    script: Some("echo 日本語".into()),
                    ..target()
                }
            ),
            Ok(Reply::Id(1))
        );
        assert!(
            matches!(commands.try_recv(), Ok(Input::Write(bytes)) if bytes.as_slice() == "echo 日本語\r".as_bytes())
        );
        events.send(Output::from_bytes(
            "\x1b]133;A\x07$ \x1b]133;B\x07echo 日本語\r\n\x1b]133;C\x07日本語\r\n\x1b[?1049h\x1b[Hother".as_bytes()
        )).unwrap();
        assert_eq!(
            execute(&mut app, b"Read", target()),
            Ok(Reply::Text("日本語".into()))
        );
        assert!(app.spaces[0].tabs[0].term.alternate_screen());
        events
            .send(Output::from_bytes(b"\x1b[?1049l\x1b]133;D;0\x07"))
            .unwrap();
        assert_eq!(
            execute(&mut app, b"Read", target()),
            Ok(Reply::Text("日本語".into()))
        );
        assert_eq!(app.tab().id, 2);
    }

    #[test]
    fn new_tab_uses_target_workspace_unless_a_folder_is_given() {
        let mut app = crate::app::tests::app();
        let dir = std::env::temp_dir();
        app.spaces[1].tabs[0].dir = dir.clone();
        let target = || Arguments {
            workspace: Some(2),
            ..Default::default()
        };
        assert_eq!(execute(&mut app, b"NewT", target()), Ok(Reply::Selected(2)));
        assert_eq!(app.tab().dir, dir);
        let other = dir.parent().unwrap();
        let explicit = Arguments {
            path: Some(other.to_string_lossy().into_owned()),
            ..target()
        };
        assert_eq!(execute(&mut app, b"NewT", explicit), Ok(Reply::Selected(3)));
        assert_eq!(app.tab().dir, other);
    }

    #[test]
    fn automation_selects_stable_ids_and_rejects_missing_targets() {
        let mut app = App::new(
            640,
            480,
            Arc::new(|| {}),
            Launch::shell(),
            crate::preferences::StartupConfig::load(),
        );
        let args = Arguments::default;
        let root = std::env::temp_dir();
        let folder = || Arguments {
            path: Some(root.to_string_lossy().into_owned()),
            ..args()
        };
        assert_eq!(execute(&mut app, b"NewW", folder()), Ok(Reply::Selected(2)));
        assert_eq!(execute(&mut app, b"NewT", folder()), Ok(Reply::Selected(2)));
        assert_eq!(
            execute(&mut app, b"LstW", args()),
            Ok(Reply::Ids(vec![1, 2]))
        );
        assert_eq!(
            execute(&mut app, b"LstT", args()),
            Ok(Reply::Ids(vec![1, 2]))
        );
        assert!(
            execute(
                &mut app,
                b"NewT",
                Arguments {
                    path: Some("relative".into()),
                    ..args()
                }
            )
            .is_err()
        );
        app.close(1);
        assert_eq!(execute(&mut app, b"NewT", folder()), Ok(Reply::Selected(3)));
        let target = |id| Arguments {
            workspace: Some(2),
            tab: Some(id),
            ..args()
        };
        assert!(execute(&mut app, b"SelT", target(2)).is_err());
        assert_eq!(execute(&mut app, b"CurT", args()), Ok(Reply::Id(3)));
        assert_eq!(
            execute(
                &mut app,
                b"SelW",
                Arguments {
                    workspace: Some(1),
                    ..args()
                }
            ),
            Ok(Reply::Selected(1))
        );
        assert_eq!(
            execute(&mut app, b"SelT", target(1)),
            Ok(Reply::Selected(1))
        );
        assert_eq!(execute(&mut app, b"CurW", args()), Ok(Reply::Id(2)));
        // Re-selecting the current tab should also restore a minimized window.
        assert_eq!(
            execute(&mut app, b"SelT", target(1)),
            Ok(Reply::Selected(1))
        );
        assert!(matches!(
            execute(&mut app, b"Path", target(1)),
            Ok(Reply::Text(_))
        ));
        assert!(
            execute(
                &mut app,
                b"Exec",
                Arguments {
                    script: Some("echo test".into()),
                    ..target(99)
                }
            )
            .is_err()
        );
    }
}
