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
    fn apply(self, app: &mut App) -> bool {
        if self.current >= self.spaces.len()
            || self.spaces.iter().any(|s| s.active >= s.tabs.len())
            || self.spaces.iter().map(|s| s.tabs.len()).sum::<usize>() > 128
        {
            return false;
        }
        for (i, space) in self.spaces.into_iter().enumerate() {
            for (j, tab) in space.tabs.into_iter().enumerate() {
                let mut launch = Launch::shell();
                if tab.directory.is_absolute() && tab.directory.is_dir() {
                    launch.dir = tab.directory;
                }
                if j == 0 {
                    app.new_space(launch);
                } else {
                    app.open(launch);
                }
                app.spaces[i].tabs[j].custom_name = tab.name;
            }
            let ws = &mut app.spaces[i];
            ws.custom_name = space.name;
            ws.emoji = space.emoji;
            app.select_tab(space.active);
        }
        app.select(self.current);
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
pub fn restore(app: &mut App) -> bool {
    !app.transient
        && preferences::read(Setting::Restore)
        && load(FILE)
            .and_then(|data| serde_json::from_slice::<Layout>(&data).ok())
            .is_some_and(|layout| layout.apply(app))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn layout_round_trip_never_replays_terminal_input() {
        let mut app = App::new(800, 500, Arc::new(|| {}), Launch::shell());
        app.spaces[0].custom_name = Some("開発".into());
        app.spaces[0].emoji = "🧑‍💻".into();
        app.add();
        app.spaces[0].tabs[1].custom_name = Some("日本語".into());
        app.spaces[0].tabs[1].term.feed(b"not part of the layout");
        app.new_space(Launch::shell());
        app.select(0);
        let json = serde_json::to_string(&Layout::capture(&app)).unwrap();
        assert!(!json.contains("not part of the layout"));
        let mut restored = App::empty(800, 500, Arc::new(|| {}));
        assert!(
            serde_json::from_str::<Layout>(&json)
                .unwrap()
                .apply(&mut restored)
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
            .apply(&mut restored)
        );
    }
}
