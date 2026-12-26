//! Persist layout only. A restored tab always starts a fresh shell.
use crate::{
    app::App,
    preferences::{self, Setting},
    shell::Launch,
};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf};

#[derive(Serialize, Deserialize)]
struct Layout {
    current: usize,
    spaces: Vec<Space>,
}
#[derive(Serialize, Deserialize)]
struct Space {
    name: Option<String>,
    emoji: String,
    active: usize,
    tabs: Vec<Tab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    splits: Option<crate::app::panes::Splits>,
}
#[derive(Serialize, Deserialize)]
struct Tab {
    name: Option<String>,
    directory: PathBuf,
}

impl Layout {
    fn capture(app: &App) -> Self {
        Self {
            current: app.current,
            spaces: app
                .spaces
                .iter()
                .map(|space| Space {
                    name: space.custom_name.clone(),
                    emoji: space.emoji.clone(),
                    active: space.active,
                    splits: space.splits.as_ref().map(|s| s.saved(&space.tabs)),
                    tabs: space
                        .tabs
                        .iter()
                        .map(|t| Tab {
                            name: t.custom_name.clone(),
                            directory: t.dir.clone(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
    fn apply(self, app: &mut App, activate: bool) -> bool {
        if self.current >= self.spaces.len()
            || self.spaces.iter().any(|s| {
                s.active >= s.tabs.len()
                    || s.splits
                        .as_ref()
                        .is_some_and(|split| !split.valid(s.tabs.len(), s.active))
            })
            || self.spaces.iter().map(|s| s.tabs.len()).sum::<usize>() > 128
        {
            return false;
        }
        let shell = Launch::shell();
        app.directory_emojis.reload();
        for (i, space) in self.spaces.into_iter().enumerate() {
            app.append_space();
            for (j, tab) in space.tabs.into_iter().enumerate() {
                let mut launch = shell.clone();
                if tab.directory.is_absolute() {
                    launch.dir = tab.directory;
                }
                app.append_tab(launch, true);
                app.spaces[i].tabs[j].custom_name = tab.name;
            }
            let ws = &mut app.spaces[i];
            ws.custom_name = space.name;
            ws.emoji = space.emoji;
            app.directory_emojis.apply(&mut ws.emoji, &ws.tabs[0].dir);
            ws.active = space.active;
            ws.splits = space.splits.map(Box::new);
        }
        app.current = self.current;
        // An explicit directory will open a new tab immediately after restore.
        if activate {
            app.select(self.current);
        }
        true
    }
}

fn write(name: &str, data: &[u8]) -> io::Result<()> {
    let dir = preferences::settings_dir()?;
    fs::create_dir_all(&dir)?;
    let temp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    fs::write(&temp, data)?;
    fs::rename(temp, dir.join(name))
}
fn load(name: &str) -> Option<Vec<u8>> {
    let path = preferences::settings_dir().ok()?.join(name);
    (fs::metadata(&path).ok()?.len() <= 1024 * 1024).then(|| fs::read(path).ok())?
}
pub fn window_size() -> Option<(i32, i32)> {
    let (w, h) = serde_json::from_slice::<(i32, i32)>(&load("window-size.json")?).ok()?;
    (w >= 580 && h >= 370 && w <= 32768 && h <= 32768).then_some((w, h))
}
pub fn save_size(width: i32, height: i32) {
    if width >= 580 && height >= 370 {
        let _ = write("window-size.json", format!("[{width},{height}]").as_bytes());
    }
}
const FILE: &str = "workspaces.json";
pub fn forget() -> io::Result<()> {
    match fs::remove_file(preferences::settings_dir()?.join(FILE)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
pub fn save(app: &App) -> io::Result<()> {
    if !app.transient && preferences::read(Setting::Restore) {
        write(FILE, &serde_json::to_vec_pretty(&Layout::capture(app))?)?;
    }
    Ok(())
}
pub fn restore(app: &mut App, activate: bool) -> bool {
    !app.transient
        && preferences::read(Setting::Restore)
        && load(FILE)
            .and_then(|data| serde_json::from_slice::<Layout>(&data).ok())
            .is_some_and(|layout| layout.apply(app, activate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn restoring_the_manual_order_preserves_both_active_positions() {
        use crate::app::Target;
        let mut a = crate::app::tests::app();
        a.spaces[0].custom_name = Some("project".into());
        a.spaces[0].tabs[1].custom_name = Some("build".into());
        a.move_by(Target::Tab(1), -1);
        a.move_by(Target::Workspace(0), 1);
        let bytes = serde_json::to_vec(&Layout::capture(&a)).unwrap();
        let mut restored = App::empty(800, 500, Arc::new(|| {}));
        assert!(
            serde_json::from_slice::<Layout>(&bytes)
                .unwrap()
                .apply(&mut restored, false)
        );
        assert_eq!((restored.current, restored.workspace().active), (1, 0));
        assert_eq!(restored.workspace().display_name(), "project");
        assert_eq!(restored.tab().display_name(), "build");
    }

    #[test]
    fn splits_restore_visible_tabs_after_reordering_and_accept_legacy_sessions() {
        let mut a = crate::app::tests::app();
        let legacy = serde_json::to_string(&Layout::capture(&a)).unwrap();
        assert!(!legacy.contains("splits"));
        assert!(
            serde_json::from_str::<Layout>(&legacy)
                .unwrap()
                .apply(&mut App::empty(900, 600, Arc::new(|| {})), false)
        );
        a.pane_key('d', false);
        a.pane_key('d', true);
        a.move_by(crate::app::Target::Tab(3), -1);
        let before = a.panes().collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&Layout::capture(&a)).unwrap();
        let mut restored = App::empty(a.width, a.height, Arc::new(|| {}));
        restored.sidebar = a.sidebar;
        assert!(
            serde_json::from_slice::<Layout>(&bytes)
                .unwrap()
                .apply(&mut restored, true)
        );
        assert_eq!(restored.panes().collect::<Vec<_>>(), before);
        assert_eq!(restored.workspace().active, 2);
        assert!(restored.workspace().tabs[0].shell.is_none());
        for (i, _) in restored.panes() {
            assert!(restored.workspace().tabs[i].shell.is_some());
        }
        let mut bad = Layout::capture(&a);
        bad.spaces[0].tabs.pop();
        assert!(!bad.apply(&mut restored, false));
    }

    #[test]
    fn twenty_restored_tabs_only_start_shells_on_first_use() {
        let dir = std::env::temp_dir();
        let layout = Layout {
            current: 0,
            spaces: vec![Space {
                active: 13,
                splits: None,
                name: None,
                emoji: "📂".into(),
                tabs: (0..20)
                    .map(|i| Tab {
                        name: Some(format!("tab {i}")),
                        directory: dir.clone(),
                    })
                    .collect(),
            }],
        };
        let saved = serde_json::to_vec(&layout).unwrap();
        let mut app = App::empty(800, 500, Arc::new(|| {}));
        assert!(layout.apply(&mut app, true));
        app.resize(960, 610);
        assert_eq!(serde_json::to_vec(&Layout::capture(&app)).unwrap(), saved);
        for (i, tab) in app.workspace().tabs.iter().enumerate() {
            assert_eq!(tab.shell.is_some(), i == 13);
            if i != 13 {
                assert_eq!((tab.term.cols(), tab.term.rows()), (2, 1));
            }
        }
        app.set_display_scale(2.0);
        app.select_tab(2);
        assert!(app.tab().shell.is_some());
        let config = app.tab().term.reply_config();
        assert_eq!(i32::from(config.cell_width_px), app.font.cell_width() * 2);
        assert_eq!(i32::from(config.cell_height_px), app.font.line_height() * 2);
        assert_eq!(app.tab().dir, dir);
        assert_eq!((app.tab().term.cols(), app.tab().term.rows()), app.size());
        app.spaces[0].tabs[2].shell = None;
        app.select_tab(13);
        app.select_tab(2);
        assert!(app.tab().shell.is_none());

        let mut explicit = App::empty(800, 500, Arc::new(|| {}));
        let mut layout: Layout = serde_json::from_slice(&saved).unwrap();
        layout.spaces[0].tabs[3].directory = dir.join("hayatty-missing-test-folder");
        assert!(layout.apply(&mut explicit, false));
        assert!(
            explicit
                .workspace()
                .tabs
                .iter()
                .all(|tab| tab.shell.is_none())
        );
        explicit.select_tab(3);
        assert_eq!(explicit.tab().dir, Launch::shell().dir);
    }

    #[test]
    fn layout_round_trip_never_replays_terminal_input() {
        let mut app = App::new(800, 500, Arc::new(|| {}), Launch::shell());
        app.spaces[0].custom_name = Some("開発".into());
        app.spaces[0].emoji = "🧑‍💻".into();
        app.add();
        app.spaces[0].tabs[1].custom_name = Some("日本語".into());
        app.spaces[0].tabs[1].term.feed(b"not part of the layout");
        app.spaces[0].tabs[0].term.feed(b"\x1b]0;dynamic-title\x07");
        app.spaces[0].tabs[1].term.feed(b"\x1b]2;dynamic-title\x07");
        app.new_space(Launch::shell());
        app.select(0);
        let json = serde_json::to_string(&Layout::capture(&app)).unwrap();
        assert!(!json.contains("not part of the layout"));
        assert!(!json.contains("dynamic-title"));
        let mut restored = App::empty(800, 500, Arc::new(|| {}));
        assert!(
            serde_json::from_str::<Layout>(&json)
                .unwrap()
                .apply(&mut restored, true)
        );
        assert_eq!(restored.spaces.len(), 2);
        assert_eq!(restored.workspace().display_name(), "開発");
        assert_eq!(restored.workspace().emoji, "🧑‍💻");
        assert_eq!(restored.tab().custom_name.as_deref(), Some("日本語"));
        assert_eq!(restored.tab().dir, app.tab().dir);
        assert!(
            !Layout {
                current: 0,
                spaces: vec![]
            }
            .apply(&mut restored, true)
        );
    }
}
