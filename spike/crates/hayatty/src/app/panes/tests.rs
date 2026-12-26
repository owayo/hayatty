use super::*;
use crate::app::{
    Input, Output, OutputDamage, PtyBytes, Shell, Target,
    tests::{app, connect_output, grid},
};
use std::sync::mpsc;

#[test]
fn nested_panes_keep_their_tabs_directory_and_input_target() {
    let mut a = app();
    grid(&mut a, 150, 40);
    let dir = std::env::temp_dir();
    a.tab_mut().dir = dir.clone();
    a.tab_mut().term.feed(b"original");
    let (tx, left) = mpsc::channel();
    a.tab_mut().shell = Some(Shell::mock(tx, mpsc::channel().1));
    assert!(a.pane_key('d', false));
    assert_eq!(a.tab().dir, dir);
    assert!(
        matches!(left.try_recv(),Ok(Input::Resize(w,40)) if w as usize==a.spaces[0].tabs[1].term.cols())
    );
    assert!(a.pane_key('d', true));
    let areas: Vec<_> = a.panes().collect();
    assert_eq!(areas.len(), 3);
    assert_eq!(areas[0].0, 1);
    assert_eq!(areas[1].0, 2);
    assert_eq!(areas[2].0, 3);
    assert!(a.spaces[0].tabs[1].term.row_text(0).contains("original"));
    let bottom = areas[2].1;
    assert!(bottom.left > a.left() && bottom.top > TOP);
    assert_eq!(a.point(bottom.left + PAD, bottom.top), (0, 0));
    let (tx, keys) = mpsc::channel();
    a.tab_mut().shell = Some(Shell::mock(tx, mpsc::channel().1));
    a.tab_mut().term.feed(b"\x1b[H");
    assert_eq!(a.cursor(), (bottom.left + PAD, bottom.top));
    a.marked = "変換中".into();
    assert!(!a.pane_key('↑', false));
    a.marked.clear();
    a.write("日本語");
    assert!(matches!(keys.try_recv(),Ok(Input::Write(b)) if b.as_slice()=="日本語".as_bytes()));
    assert!(left.try_recv().is_err());
    assert!(a.pane_key('↑', false));
    assert_eq!(a.workspace().active, 2);
    a.add();
    assert_eq!(a.workspace().active, 4);
    a.cycle(false);
    assert_eq!(a.panes().collect::<Vec<_>>(), areas);
    a.cycle(true);
    assert_eq!(a.workspace().active, 4);
    a.add();
    a.cycle(true);
    assert_eq!(a.workspace().active, 4);
    let right = a.workspace().tabs[5].id;
    a.close(4);
    assert_eq!(a.tab().id, right);
    a.close(4);
    assert_eq!(a.workspace().active, 2);
    a.pane_key('←', false);
    assert_eq!(a.workspace().active, 1);
    a.pane_key('→', false);
    assert!(a.pane_area().left > a.left());
    a.focus_pane(bottom.left + PAD, bottom.top);
    assert_eq!(a.workspace().active, 3);
    a.close(3);
    assert_eq!(a.panes().count(), 2);
    a.close(2);
    assert!(!a.split_view());
    assert_eq!(a.size(), (150, 40));
    assert_eq!(a.tab().term.cols(), 150);
}

#[test]
fn arrows_stay_in_the_same_row_or_column_across_uneven_splits() {
    for (down, forward, back) in [(false, '→', '←'), (true, '↓', '↑')] {
        let mut a = app();
        grid(&mut a, 160, 40);
        // Two panes above three, then the same layout transposed.
        a.pane_key('d', !down);
        a.pane_key('d', down);
        a.pane_key('d', down);
        assert!(a.focus_pane(a.left(), TOP));
        a.pane_key('d', down);
        assert_eq!(a.panes().count(), 5);
        let second = (a.tab().id, a.pane_area());
        assert!(a.focus_pane(a.left(), TOP));
        let first = (a.tab().id, a.pane_area());

        for (key, expected) in [(forward, second), (back, first)] {
            assert!(a.pane_key(key, false));
            assert_eq!((a.tab().id, a.pane_area()), expected, "{key}");
        }
    }
}

#[test]
fn arrows_choose_the_closest_center_along_a_shared_edge() {
    let mut a = app();
    grid(&mut a, 160, 40);
    a.pane_key('d', false);
    a.pane_key('d', true);
    let bar = a.dividers().nth(1).unwrap();
    assert!(a.begin_divider(bar.left, bar.top));
    assert!(a.drag_divider(bar.left, TOP + 10 * a.font.line_height()));
    a.stop_divider();
    let lower = (a.tab().id, a.pane_area());

    // Narrow the upper neighbor so its center is closer horizontally.
    assert!(a.focus_pane(bar.left, TOP));
    a.pane_key('d', false);
    assert!(a.focus_pane(a.left(), TOP));
    let left = (a.tab().id, a.pane_area());
    assert!(a.pane_key('→', false));
    assert_eq!((a.tab().id, a.pane_area()), lower);
    assert!(a.pane_key('←', false));
    assert_eq!((a.tab().id, a.pane_area()), left);
}

#[test]
fn dragging_zoom_and_equalizing_keep_grid_and_mouse_in_sync() {
    let mut a = app();
    grid(&mut a, 120, 36);
    a.set_display_scale(1.25);
    a.pane_key('d', false);
    let initial = a.pane_area();
    let divider = a.dividers().next().unwrap();
    a.click(divider.left + 1, TOP + 4);
    assert!(a.drag(divider.left - 70, TOP + 3));
    assert!(!a.finish_selection());
    let adjusted = a.pane_area();
    assert!(adjusted.width > initial.width);
    assert_eq!(a.tab().term.cols(), a.size().0);
    assert_eq!(a.pointer_cell(adjusted.left + PAD, TOP), Some((0, 0)));
    assert_eq!(a.pointer_cell(a.left() + PAD, TOP), None);
    a.pane_key('z', false);
    assert_eq!(a.panes().count(), 1);
    assert_eq!(a.pane_area(), a.whole_area());
    a.pane_key('z', false);
    assert_eq!(a.pane_area(), adjusted);
    a.pane_key('e', false);
    assert_eq!(a.pane_area(), initial);
    a.pane_key('d', true);
    let bar = a.dividers().nth(1).unwrap();
    let before = a.size().1;
    a.click(bar.left + 8, bar.top + 1);
    a.drag(bar.left + 8, bar.top - 4 * a.font.line_height());
    a.finish_selection();
    assert!(a.size().1 > before);
    let (x, y) = a.cursor_cell();
    assert_eq!(a.cursor(), (x, a.window_y(y)));
    a.resize(100, 140);
    assert_eq!(a.panes().count(), 1);
    grid(&mut a, 120, 36);
    assert_eq!(a.panes().count(), 3);
}

#[test]
fn equalize_shares_space_between_panes_instead_of_halving_each_split() {
    for down in [false, true] {
        for first in [false, true] {
            let mut a = app();
            grid(&mut a, 150, 62);
            a.pane_key('d', down);
            for count in [3, 4] {
                if first {
                    a.pane_key(if down { '↑' } else { '←' }, false);
                }
                a.pane_key('d', down);
                let active = a.tab().id;
                a.pane_key('z', false);
                a.pane_key('e', false);
                let panes: Vec<_> = a.panes().collect();
                assert_eq!(panes.len(), count);
                assert_eq!(a.tab().id, active);
                let cell = (a.font.cell_width(), a.font.line_height());
                let lengths: Vec<_> = panes
                    .iter()
                    .map(|&(i, area)| {
                        let term = &a.workspace().tabs[i].term;
                        assert_eq!((term.cols(), term.rows()), area.size(cell.0, cell.1));
                        if down { term.rows() } else { term.cols() }
                    })
                    .collect();
                assert!(
                    lengths.iter().max().unwrap() - lengths.iter().min().unwrap() <= 1,
                    "{lengths:?}"
                );
                if down && count == 3 {
                    assert_eq!(lengths, [20; 3]);
                }
                a.pane_key('e', false);
                assert_eq!(a.panes().collect::<Vec<_>>(), panes);
            }
        }
    }
}

#[test]
fn equalize_keeps_sub_column_precision_when_restoring_a_wide_layout() {
    // Old sessions contain just the per-mille ratio, even for nested splits.
    let mut splits: Splits = serde_json::from_str(
        r#"{
        "zoom":false,
        "root":{"Split":{"axis":"Right","ratio":500,"children":[
            {"Leaf":{"tabs":[1],"selected":1}},
            {"Split":{"axis":"Right","ratio":500,"children":[
                {"Leaf":{"tabs":[2],"selected":2}},
                {"Leaf":{"tabs":[3],"selected":3}}
            ]}}
        ]}}
    }"#,
    )
    .unwrap();
    assert!(splits.valid(3, 0));
    let area = Area {
        width: 20_508,
        height: 600,
        ..Area::default()
    };
    let cell = (8, 16);
    splits.root.equalize(area, cell);
    let mut restored: Splits =
        serde_json::from_slice(&serde_json::to_vec(&splits).unwrap()).unwrap();
    assert!(restored.valid(3, 0));
    restored.layout(1, area, cell);
    for pane in restored.panes {
        assert_eq!(pane.area.size(cell.0, cell.1).0, 849);
    }
}

#[test]
fn equalize_counts_a_perpendicular_split_and_a_tab_group_once_each() {
    let mut a = app();
    grid(&mut a, 150, 40);
    a.pane_key('d', false);
    a.pane_key('d', false);
    a.pane_key('d', true);
    a.resize(100, 140);
    a.pane_key('e', false);
    assert_eq!(a.panes().count(), 1);
    grid(&mut a, 150, 40);
    a.pane_key('e', false);
    let ws = a.workspace();
    let areas: Vec<_> = a.panes().map(|(_, area)| area).collect();
    assert_eq!(areas.len(), 4);
    assert_eq!(areas[2].left, areas[3].left);
    assert!(areas.iter().all(|p| p.width.abs_diff(areas[0].width) <= 2));
    assert_eq!(
        a.pointer_cell(areas[3].left + PAD, areas[3].top),
        Some((0, 0))
    );
    let mut saved = ws.splits.as_ref().unwrap().saved(&ws.tabs);
    assert!(saved.valid(ws.tabs.len(), ws.active));
    saved.layout(
        ws.active + 1,
        a.whole_area(),
        (a.font.cell_width(), a.font.line_height()),
    );
    assert!(saved.panes.iter().map(|p| p.area).eq(areas));
}

#[test]
fn draw_places_visible_text_and_preedit_in_their_own_panes() {
    use crate::paint::{Canvas, Font, UiIcon, draw};
    #[derive(Default)]
    struct Screen(Vec<(i32, i32, String)>);
    impl Canvas for Screen {
        fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
        fn text_width(&self, _: Font, text: &str) -> i32 {
            text.len() as i32
        }
        fn text(&mut self, x: i32, y: i32, font: Font, _: u32, text: &str) {
            if matches!(font, Font::Mono | Font::Bold) && y >= TOP {
                self.0.push((x, y, text.to_owned()));
            }
        }
    }
    let mut a = app();
    grid(&mut a, 150, 40);
    a.pane_key('d', false);
    a.pane_key('d', true);
    let _active = connect_output(a.tab_mut());
    for (tab, text) in a.spaces[0].tabs.iter_mut().zip(["X", "L", "R", "B"]) {
        tab.term.feed(text.as_bytes());
    }
    a.marked = "変換".into();
    let mut screen = Screen::default();
    draw(&a, &mut screen);
    for ((_, area), expected) in a.panes().zip(["L", "R", "B変換"]) {
        let text: String = screen
            .0
            .iter()
            .filter(|(x, y, _)| area.contains(*x, *y))
            .map(|(_, _, s)| s.trim())
            .collect();
        assert_eq!(text, expected);
    }
}

#[test]
fn split_mouse_status_changes_request_a_full_repaint() {
    let mut a = app();
    a.mouse_enabled = true;
    grid(&mut a, 120, 36);
    a.pane_key('d', false);
    let active = connect_output(a.tab_mut());
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    assert_eq!(a.mouse_status(), None);
    assert!(a.pane_changes().unwrap().is_empty());

    for (mode, label) in [
        (b"\x1b[?1000h", Some("マウス送信中")),
        (b"\x1b[?1000l", None),
    ] {
        active.send(Output::Data(PtyBytes::copy(mode))).unwrap();
        assert!(a.handle_wake());
        assert_eq!(a.mouse_status(), label);
        assert!(a.pane_changes().is_none());
        damage.presented(&mut a, 1.);

        active.send(Output::Data(PtyBytes::copy(mode))).unwrap();
        a.sync_output();
        assert_eq!(a.mouse_status(), label);
        assert!(a.pane_changes().unwrap().is_empty());
    }
}

#[test]
fn unchanged_split_mouse_status_keeps_partial_repaints() {
    let mut a = app();
    a.mouse_enabled = true;
    a.mouse_motion_enabled = true;
    grid(&mut a, 120, 36);
    a.pane_key('d', false);
    let active = connect_output(a.tab_mut());
    let other = connect_output(&mut a.spaces[0].tabs[1]);
    a.tab_mut().term.feed(b"\x1b[?1000h");
    OutputDamage::default().presented(&mut a, 1.);

    for (tx, mode) in [(active, b"\x1b[?1002h"), (other, b"\x1b[?1003h")] {
        tx.send(Output::Data(PtyBytes::copy(mode))).unwrap();
        a.sync_output();
        assert_eq!(a.mouse_status(), Some("マウス送信中"));
        assert!(a.pane_changes().unwrap().is_empty());
    }
}

#[test]
fn only_visible_changed_rows_request_paint() {
    let mut a = app();
    grid(&mut a, 120, 36);
    a.pane_key('d', false);
    let _active = connect_output(a.tab_mut());
    a.marked = "変換中".into();
    let tx = connect_output(&mut a.spaces[0].tabs[1]);
    let hidden = connect_output(&mut a.spaces[0].tabs[0]);
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    tx.send(Output::Data(PtyBytes::copy(b"\x1b[4;1HX")))
        .unwrap();
    assert!(a.handle_wake());
    let ranges = a.pane_changes().unwrap();
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].index, 1);
    assert_eq!(ranges[0].rows, 3..4);
    damage.presented(&mut a, 1.);
    assert!(a.pane_changes().unwrap().is_empty());
    a.marked.clear();
    assert!(a.pane_changes().is_none());
    damage.presented(&mut a, 1.);
    hidden
        .send(Output::Data(PtyBytes::copy(b"hidden")))
        .unwrap();
    a.sync_output();
    assert!(a.panes().all(|(index, _)| index != 0));
    a.move_by(Target::Tab(1), -1);
    assert_eq!(a.panes().next().unwrap().0, 0);
    a.select(1);
    assert!(!a.split_view());
    a.select(0);
    assert_eq!(a.panes().count(), 2);
}
