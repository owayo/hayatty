//! タイトルバーから開いたときだけ Win32 メニューを組み立てる。
use super::*;
use menubar::{Command, Menu};

pub(super) fn shortcut(keys: &shortcuts::Shortcuts, command: Command) -> Option<String> {
    if command == Command::CloseWindow {
        return Some("Alt+F4".into());
    }
    keys.menu_key(command).map(|k| k.label())
}

struct Popup(HMENU);

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.0);
        }
    }
}

impl Popup {
    fn new() -> Option<Self> {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            None
        } else {
            Some(Self(menu))
        }
    }

    fn append(&self, flags: u32, id: usize, text: &str) -> Option<()> {
        (unsafe { AppendMenuW(self.0, flags, id, wide(text).as_ptr()) } != 0).then_some(())
    }

    fn build(app: &App, menu: Option<Menu>, maximized: bool) -> Option<Self> {
        let popup = Self::new()?;
        if let Some(menu) = menu {
            for (index, group) in menu.groups().iter().enumerate() {
                if index != 0 {
                    popup.append(MF_SEPARATOR, 0, "")?;
                }
                for &command in *group {
                    let label = if command == Command::Maximize && maximized {
                        tr!("元のサイズに戻す", "Restore")
                    } else {
                        command.label()
                    };
                    let mut title = label.to_owned();
                    if let Some(key) = shortcut(&app.shortcuts, command) {
                        title.push('\t');
                        title.push_str(&key);
                    }
                    let flags = if app.menu_enabled(command) {
                        MF_STRING
                    } else {
                        MF_GRAYED
                    };
                    popup.append(flags, command.id(), &title)?;
                }
            }
        } else {
            for &section in Menu::ALL {
                let child = Self::build(app, Some(section), maximized)?;
                popup.append(MF_POPUP, child.0 as usize, section.label())?;
                // 追加が成功した時点で親が子を所有し、DestroyMenu で一緒に破棄する。
                std::mem::forget(child);
            }
        }
        Some(popup)
    }
}

fn prepare(app: &App, menu: Option<Menu>, maximized: bool) -> Option<(i32, Popup)> {
    // The keyboard opens every section under the first title bar button,
    // whether the window shows four separate buttons or one compact button.
    let button = app
        .menu_buttons()
        .find(|b| menu.is_none() || b.menu == menu)?;
    Some((button.x, Popup::build(app, menu, maximized)?))
}

pub(super) fn show(hwnd: HWND, menu: Option<Menu>) {
    let maximized = unsafe { IsZoomed(hwnd) != 0 };
    let Some((x, popup)) = state(|s| {
        if s.composing {
            return None;
        }
        prepare(&s.app, menu, maximized)
    })
    .flatten() else {
        return;
    };
    let dpi = scale(hwnd);
    let mut point = POINT {
        x: (x as f32 * dpi).round() as i32,
        y: (BAR as f32 * dpi).round() as i32,
    };
    // TrackPopupMenu は別のウィンドウメッセージを処理するため App を借りたままにしない。
    let id = unsafe {
        if ClientToScreen(hwnd, &mut point) == 0 {
            return;
        }
        TrackPopupMenu(
            popup.0,
            TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        )
    };
    drop(popup);
    if let Some(command) = Command::from_id(id as usize)
        && let Some(action) = with_app(|a| a.menu_action(command))
    {
        act(hwnd, action);
    }
}

#[test]
fn keyboard_menu_contains_all_sections_at_both_title_bar_widths() {
    let mut a = crate::app::tests::app();
    for width in [1000, 560] {
        a.width = width;
        let (x, popup) = prepare(&a, None, false).unwrap();
        assert_eq!(x, a.menu_buttons().next().unwrap().x);
        // SAFETY: this test owns the temporary popup and never displays it.
        assert_eq!(unsafe { GetMenuItemCount(popup.0) }, Menu::ALL.len() as i32);
    }
}
