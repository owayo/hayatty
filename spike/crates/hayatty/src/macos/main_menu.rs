//! AppKit のレスポンダーチェーンから入力先の View を選ぶ。メニューは View を保持しない。
use super::*;
use menubar::{Command, Menu};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Destination {
    Current,
    Restore,
    Disabled,
}

pub(super) fn destination(command: Command, minimized: bool) -> Destination {
    use Command::*;
    if !minimized {
        return Destination::Current;
    }
    match command {
        About | NewWindow => Destination::Current,
        Settings | NewWorkspace | NewTab => Destination::Restore,
        _ => Destination::Disabled,
    }
}

#[test]
fn minimized_window_rejects_commands_that_act_on_hidden_content() {
    use Command::*;
    for command in Menu::ALL
        .iter()
        .flat_map(|m| m.groups())
        .flat_map(|g| g.iter())
        .copied()
    {
        assert_eq!(destination(command, false), Destination::Current);
        let expected = match command {
            Settings | NewWorkspace | NewTab => Destination::Restore,
            About | NewWindow => Destination::Current,
            SplitRight | SplitDown | CloseTab | ClosePane | CloseWorkspace | Copy | CopyOutput
            | Paste | Find | Larger | Smaller | ResetSize | Sidebar | ZoomPane | Equalize
            | PreviousTab | NextTab => Destination::Disabled,
        };
        assert_eq!(destination(command, true), expected, "{command:?}");
    }
}

fn shortcut(command: Command) -> (&'static str, Mods) {
    use Command::*;
    let cmd = Mods::Command;
    let shift = cmd | Mods::Shift;
    let option = cmd | Mods::Option;
    match command {
        Settings => (",", cmd),
        NewWindow => ("n", shift),
        NewWorkspace => ("n", cmd),
        NewTab => ("t", cmd),
        SplitRight => ("d", cmd),
        SplitDown => ("d", shift),
        CloseTab => ("w", cmd),
        CloseWorkspace => ("w", shift),
        Copy => ("c", cmd),
        CopyOutput => ("c", shift | Mods::Option),
        Paste => ("v", cmd),
        Find => ("f", cmd),
        Larger => ("+", cmd),
        Smaller => ("-", cmd),
        ResetSize => ("0", cmd),
        Sidebar => ("b", cmd),
        ZoomPane => ("z", option),
        Equalize => ("e", option),
        PreviousTab => ("[", shift),
        NextTab => ("]", shift),
        ClosePane | About => ("", Mods::empty()),
    }
}

fn item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    (key, mods): (&str, Mods),
) -> Retained<NSMenuItem> {
    // All selectors take one sender and return void.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(mods);
    item
}

pub(super) fn install(ns: &NSApplication, mtm: MainThreadMarker) {
    let bar = NSMenu::new(mtm);
    for &menu in Menu::ALL {
        let title = NSString::from_str(menu.label());
        let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
        for (index, group) in menu.groups().iter().enumerate() {
            if index != 0 {
                sub.addItem(&NSMenuItem::separatorItem(mtm));
            }
            for &command in *group {
                let entry = item(mtm, command.label(), sel!(hayattyMenu:), shortcut(command));
                entry.setTag(command.id() as isize);
                sub.addItem(&entry);
            }
        }
        match menu {
            Menu::Application => {
                sub.addItem(&NSMenuItem::separatorItem(mtm));
                sub.addItem(&item(
                    mtm,
                    tr!("Hayatty を隠す", "Hide Hayatty"),
                    sel!(hide:),
                    ("h", Mods::Command),
                ));
                sub.addItem(&NSMenuItem::separatorItem(mtm));
                // ウィンドウを閉じる経路でセッションの保存と終了確認を行う。
                sub.addItem(&item(
                    mtm,
                    tr!("Hayatty を終了", "Quit Hayatty"),
                    sel!(hayattyQuit:),
                    ("q", Mods::Command),
                ));
            }
            Menu::Window => {
                sub.addItem(&NSMenuItem::separatorItem(mtm));
                sub.addItem(&item(
                    mtm,
                    tr!("しまう", "Minimize"),
                    sel!(performMiniaturize:),
                    ("m", Mods::Command),
                ));
                sub.addItem(&item(
                    mtm,
                    tr!("拡大／縮小", "Zoom"),
                    sel!(performZoom:),
                    ("", Mods::empty()),
                ));
                sub.addItem(&item(
                    mtm,
                    tr!("フルスクリーンを切り替える", "Toggle Full Screen"),
                    sel!(toggleFullScreen:),
                    ("f", Mods::Control | Mods::Command),
                ));
            }
            _ => {}
        }
        let root = NSMenuItem::new(mtm);
        root.setTitle(&title);
        root.setSubmenu(Some(&sub));
        bar.addItem(&root);
    }
    ns.setMainMenu(Some(&bar));
}
