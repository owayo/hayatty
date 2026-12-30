//! Keyboard navigation of the Windows settings dialog.
use super::*;
use crate::{
    language,
    palette::Editor,
    preferences::{PAGES, Page},
    theme::THEMES,
};
use shortcuts::Button;

type Area = [i32; 4];

fn center(a: &App, [x, y, w, h]: Area) -> (i32, i32) {
    let (left, top) = a.settings_origin();
    (left + x + w / 2, top + y + h / 2)
}

fn target(a: &App, area: Area) -> Target {
    let (x, y) = center(a, area);
    a.hit(x, y)
}

fn focused(a: &App) -> Target {
    a.settings_focus
        .map_or(Target::None, |area| target(a, area))
}

fn page_area(i: usize) -> Area {
    let x = 21 + i as i32 * PAGE_WIDTH;
    let w = if i + 1 == PAGES.len() {
        481 - x
    } else {
        PAGE_WIDTH
    };
    [x + 2, 51, w - 4, 36]
}

// Build the tab order only for a navigation key. Use the displayed rows and hit
// testing to dispatch actions, including controls specific to Store installations.
fn areas(a: &App) -> Vec<Area> {
    if let Some(editor) = &a.editor {
        let swatch = match focused(a) {
            Target::Palette(Control::Swatch(i)) => i,
            _ => 0,
        };
        return editor.keyboard_areas(swatch);
    }
    let mut fields = Vec::with_capacity(28);
    fields.extend((0..PAGES.len()).map(page_area));
    match a.page {
        Page::General => fields
            .extend(language::BUTTONS.map(|(x, w, ..)| [x, language::TOP, w, language::HEIGHT])),
        Page::Appearance => {
            fields.extend(
                (0..THEMES.len()).map(|i| [100 + THEME_STEP * i as i32, THEME_Y, THEME_BUTTON, 36]),
            );
            fields.push([396, THEME_Y, 84, 36]);
            fields.extend(CURSOR_BUTTONS.map(|(_, x, w)| [x, CURSOR_Y, w, 36]));
            fields.extend(
                WORKSPACE_NAME_BUTTONS.map(|(x, w, ..)| [x, WORKSPACE_NAME_Y, w, language::HEIGHT]),
            );
        }
        Page::Fonts => {
            let font = |(_, top, w)| [100, top, w, 36];
            fields.push(font(FONT_FIELDS[0]));
            for y in [UI_FONT_Y, TERMINAL_FONT_Y] {
                if y == TERMINAL_FONT_Y {
                    fields.push([222, y, 128, 36]);
                }
                fields.extend([[360, y, 36, 36], [440, y, 36, 36]]);
            }
            fields.extend(FONT_FIELDS.into_iter().skip(1).map(font));
        }
        Page::Keys => {
            use shortcuts::{CLEAR, HEIGHT, NAV, RESET, ROWS, TOP};
            for i in 0..ROWS {
                let y = TOP + i as i32 * HEIGHT;
                fields.extend([
                    [22, y, CLEAR - 22, HEIGHT - 2],
                    [CLEAR, y, 54, HEIGHT - 2],
                    [RESET, y, 54, HEIGHT - 2],
                ]);
            }
            for x in [22, 402] {
                if a.shortcuts.hit(x, NAV).is_some() {
                    fields.push([x, NAV, 78, 29]);
                }
            }
        }
        Page::Mcp => fields.extend(MCP_CONFIG.map(|(_, y, _)| [340, y, 140, 36])),
        Page::Controls | Page::Windows => {}
    }
    let row = a.preference_height();
    fields.extend(
        a.page_settings()
            .enumerate()
            .map(|(i, _)| [10, a.options_y() + i as i32 * row, 482, row]),
    );
    fields.push([450, 8, 38, 36]);
    fields
}

fn focus(a: &mut App, area: Area) {
    a.settings_focus = Some(area);
    a.hover = Target::None;
    if let Target::Shortcut(Button::Edit(i) | Button::Clear(i) | Button::Reset(i)) = focused(a) {
        a.shortcuts.select(i);
    }
}

fn focus_selected_key(a: &mut App) {
    let selected = Target::Shortcut(Button::Edit(a.shortcuts.selected()));
    a.settings_focus = areas(a)
        .into_iter()
        .find(|&area| target(a, area) == selected);
}

fn activate(a: &mut App, area: Area) -> Action {
    let current = target(a, area);
    let (x, y) = center(a, area);
    let palette = a.editor.is_some();
    let action = a.local_click(x, y, 1, MouseModifiers::default());
    if let Some(editor) = &mut a.editor {
        editor.drag = None;
    }
    if palette == a.editor.is_some() {
        if matches!(current, Target::Shortcut(Button::Previous | Button::Next)) {
            focus_selected_key(a);
        } else {
            focus(a, area);
        }
    }
    action
}

pub(super) fn navigate(a: &mut App, k: u16, mods: KeyModifiers, repeat: bool) -> Action {
    if mods.alt || (mods.ctrl && k != VK_TAB) || (repeat && matches!(k, VK_RETURN | VK_SPACE)) {
        return Action::None;
    }
    let current = focused(a);
    let back = matches!(k, VK_UP | VK_LEFT | VK_PRIOR) || (k == VK_TAB && mods.shift);
    if a.page == Page::Keys
        && matches!(current, Target::None | Target::Shortcut(_))
        && matches!(
            k,
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_BACK | VK_DELETE
        )
    {
        a.shortcut_editor(shortcut_key(k, mods), repeat);
        focus_selected_key(a);
        return Action::None;
    }
    if a.editor.is_some() {
        match (current, k) {
            (_, VK_TAB) if mods.ctrl => {
                a.next_color_field(mods.shift);
                a.settings_focus = None;
                return Action::None;
            }
            (Target::Palette(Control::Swatch(i)), VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN) => {
                let step = if matches!(k, VK_UP | VK_DOWN) { 24 } else { 1 };
                let i = if back {
                    i.saturating_sub(step)
                } else {
                    (i + step).min(143)
                };
                focus(a, Editor::swatch_area(i));
                return Action::None;
            }
            (Target::Palette(Control::Slider(i)), VK_LEFT | VK_RIGHT) => {
                if let Some(editor) = &mut a.editor {
                    editor.step_channel(i, if back { -1 } else { 1 });
                }
                return Action::None;
            }
            (Target::Palette(Control::Slider(_)), VK_SPACE | VK_RETURN) => return Action::None,
            (Target::None | Target::Palette(Control::Hex), VK_RETURN) => {
                a.edit_color(Control::Apply, 0);
                a.settings_focus = None;
                return Action::None;
            }
            _ => {}
        }
    } else if (k == VK_TAB && mods.ctrl)
        || matches!(k, VK_PRIOR | VK_NEXT)
        || (matches!(current, Target::Page(_)) && matches!(k, VK_LEFT | VK_RIGHT))
    {
        let page = match current {
            Target::Page(page) if !mods.ctrl => page,
            _ => a.page,
        };
        let i = PAGES.iter().position(|&(p, _)| p == page).unwrap();
        let delta = if back { PAGES.len() - 1 } else { 1 };
        return activate(a, page_area((i + delta) % PAGES.len()));
    }
    if matches!(k, VK_RETURN | VK_SPACE) {
        if a.settings_focus.is_none() && a.page == Page::Keys {
            focus_selected_key(a);
        }
        if let Some(area) = a.settings_focus {
            return activate(a, area);
        }
    }
    if matches!(
        k,
        VK_TAB | VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END
    ) {
        let fields = areas(a);
        let n = fields.len();
        let i = fields
            .iter()
            .position(|&area| Some(area) == a.settings_focus);
        let next = match k {
            VK_HOME => 0,
            VK_END => n - 1,
            _ if back => (i.unwrap_or(0) + n - 1) % n,
            _ => i.map_or(0, |i| (i + 1) % n),
        };
        focus(a, fields[next]);
    }
    Action::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app;

    fn press(a: &mut App, key: u16, shift: bool) -> Action {
        navigate(
            a,
            key,
            KeyModifiers {
                shift,
                ..Default::default()
            },
            false,
        )
    }

    #[test]
    fn tab_visits_every_settings_page_and_visible_control_in_both_directions() {
        let mut a = app();
        a.open_settings();
        for &(page, _) in PAGES {
            a.page = page;
            a.settings_focus = None;
            let mut seen = Vec::new();
            for bounds in areas(&a) {
                press(&mut a, VK_TAB, false);
                assert_eq!(a.settings_focus, Some(bounds));
                let t = focused(&a);
                assert_ne!(t, Target::None, "{page:?} {bounds:?}");
                assert!(!seen.contains(&t), "{page:?} {t:?}");
                seen.push(t);
            }
            for &(page, _) in PAGES {
                assert!(seen.contains(&Target::Page(page)));
            }
            for (i, _) in a.page_settings() {
                assert!(seen.contains(&Target::Preference(i)));
            }
            let controls = match page {
                Page::General => crate::language::BUTTONS.len(),
                Page::Appearance => {
                    THEMES.len() + 1 + CURSOR_BUTTONS.len() + WORKSPACE_NAME_BUTTONS.len()
                }
                Page::Fonts => FONT_FIELDS.len() + 5,
                Page::Keys => shortcuts::ROWS * 3 + 1,
                Page::Mcp => MCP_CONFIG.len(),
                Page::Controls | Page::Windows => 0,
            };
            assert_eq!(
                seen.len(),
                PAGES.len() + controls + a.page_settings().count() + 1
            );
            press(&mut a, VK_TAB, false);
            for target in seen.into_iter().rev() {
                press(&mut a, VK_TAB, true);
                assert_eq!(focused(&a), target);
            }
        }
    }

    #[test]
    fn activation_uses_the_same_page_and_mcp_actions_as_a_click() {
        let mut a = app();
        a.open_settings();
        for _ in 0..PAGES.len() {
            press(&mut a, VK_TAB, false);
            if focused(&a) == Target::Page(Page::Mcp) {
                break;
            }
        }
        press(&mut a, VK_SPACE, false);
        assert_eq!(a.page, Page::Mcp);
        for _ in 0..PAGES.len() {
            press(&mut a, VK_TAB, false);
            if focused(&a) == Target::McpButton(MCP_CONFIG[0].0) {
                break;
            }
        }
        assert_eq!(
            press(&mut a, VK_RETURN, false),
            Action::CopyMcp(MCP_CONFIG[0].0)
        );
        assert_eq!(
            navigate(&mut a, VK_RETURN, KeyModifiers::default(), true),
            Action::None
        );
    }

    #[test]
    fn key_rows_keep_arrow_navigation_recording_and_a_way_out() {
        let mut a = app();
        a.open_settings();
        a.page = Page::Keys;
        press(&mut a, VK_DOWN, false);
        assert_eq!(focused(&a), Target::Shortcut(Button::Edit(1)));
        press(&mut a, VK_RETURN, false);
        assert!(a.shortcuts.recording);
        assert!(a.escape());
        press(&mut a, VK_TAB, false);
        assert_eq!(focused(&a), Target::Shortcut(Button::Clear(1)));
        press(&mut a, VK_TAB, false);
        assert_eq!(focused(&a), Target::Shortcut(Button::Reset(1)));
        press(&mut a, VK_NEXT, false);
        assert_eq!(focused(&a), Target::Shortcut(Button::Edit(shortcuts::ROWS)));
        press(&mut a, VK_TAB, true);
        assert!(matches!(focused(&a), Target::Page(_)));
    }

    #[test]
    fn palette_swatches_and_channels_are_keyboard_accessible_without_dragging() {
        let mut a = app();
        a.open_settings();
        a.page = Page::Appearance;
        a.editor = Some(crate::palette::Editor::for_cursor(0xff0000));
        press(&mut a, VK_TAB, false);
        assert_eq!(focused(&a), Target::Palette(Control::Hex));
        press(&mut a, VK_TAB, false);
        press(&mut a, VK_RIGHT, false);
        assert_eq!(focused(&a), Target::Palette(Control::Swatch(1)));
        press(&mut a, VK_SPACE, false);
        let editor = a.editor.as_ref().unwrap();
        assert_eq!(editor.cursor_color(), Some(0x0b0b0b));
        assert!(editor.drag.is_none());
        press(&mut a, VK_TAB, false);
        press(&mut a, VK_LEFT, false);
        assert_eq!(a.editor.as_ref().unwrap().cursor_color(), Some(0x0a0b0b));
        assert!(a.escape());
        assert!(a.settings && a.settings_focus.is_none());
    }
}
