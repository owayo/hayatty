use super::*;
use crate::app::{
    Action, BAR, Input, Output, OutputDamage, PtyBytes, Shell, Target,
    menubar::Command,
    tests::{app, connect_output, grid},
};
use std::sync::mpsc;

// Unequal widths expose accidental use of the focused pane's size. No real PTY is needed.
pub(crate) fn split_app() -> App {
    let mut a = app();
    a.append_tab(a.tab().shell_launch(), true);
    a.tab_mut().deferred = false;
    a.spaces[0].splits = Some(Box::new(Splits::new(
        Node::Split {
            axis: Axis::Right,
            ratio: SplitRatio::from_per_mille(375),
            children: Box::new([
                Node::Leaf {
                    tabs: vec![1, 2],
                    selected: 2,
                },
                Node::Leaf {
                    tabs: vec![3],
                    selected: 3,
                },
            ]),
        },
        false,
    )));
    grid(&mut a, 120, 40);
    a.select_tab(2);
    a
}

#[test]
fn split_buttons_follow_the_active_pane_and_match_the_final_grid() {
    let mut a = app();
    a.set_display_scale(1.25);
    a.resize(1101, 703);
    let buttons = a.split_buttons().collect::<Vec<_>>();
    assert_eq!(buttons.len(), 2);
    for &(axis, button) in &buttons {
        let (x, y) = (button.left + 10, button.top + 10);
        assert_eq!(a.hit(x, y), Target::Split(axis));
        a.update_hover(a.hit(x, y), x, y);
        let destination = a.split_destination(axis).unwrap();
        let count = a.workspace().tabs.len();
        assert_eq!(a.click(x, y), Action::None);
        assert_eq!(a.workspace().tabs.len(), count + 1);
        assert_eq!(a.pane_area(), destination);
        assert_eq!(a.hover, Target::None);
        assert_eq!(a.split_buttons().collect::<Vec<_>>(), buttons);
    }
    assert_eq!(a.panes().count(), 3);
}

#[test]
fn disabled_split_clicks_leave_input_and_layout_alone() {
    let mut a = app();
    grid(&mut a, 100, 4);
    let (_, down) = a.split_buttons().last().unwrap();
    let (x, y) = (down.left + 10, down.top + 10);
    let disabled = |a: &mut App| {
        assert_eq!(a.hit(x, y), Target::Split(Axis::Down));
        assert!(!a.menu_enabled(Command::SplitDown));
        assert!(a.split_destination(Axis::Down).is_err());
        let before = a.workspace().tabs.len();
        assert_eq!(a.click(x, y), Action::None);
        assert_eq!(a.workspace().tabs.len(), before);
    };
    assert!(a.menu_enabled(Command::SplitRight));
    disabled(&mut a);
    grid(&mut a, 100, 5);
    assert!(a.menu_enabled(Command::SplitDown));
    a.marked.push('あ');
    disabled(&mut a);
    assert_eq!(a.marked, "あ");
    a.marked.clear();
    a.tab_mut()
        .term
        .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07");
    a.toggle_filter();
    assert!(a.filtering());
    disabled(&mut a);
    assert!(a.filtering());
    a.toggle_filter();
    a.menu_action(Command::SplitRight);
    a.menu_action(Command::ZoomPane);
    disabled(&mut a);
    a.menu_action(Command::ZoomPane);
    assert!(a.menu_enabled(Command::SplitDown));
    a.menu_action(Command::Find);
    assert!(!matches!(a.hit(x, y), Target::Split(_)));
}

#[test]
fn split_buttons_reserve_space_for_tabs_and_the_add_button() {
    let mut a = app();
    let left = a.left();
    let y = BAR + 20;
    for width in 200..700 {
        a.resize(left + width, 600);
        let count = a.capacity().min(a.workspace().tabs.len());
        let plus = a.header_x(count);
        assert_eq!(a.hit(plus + 39, y), Target::Add);
        for (axis, button) in a.split_buttons() {
            assert!(button.left >= plus + 40);
            assert_eq!(a.hit(button.left, y), Target::Split(axis));
            assert_eq!(
                a.hit(button.left + button.width - 1, y),
                Target::Split(axis)
            );
        }
    }
    a.resize(left + 220, 600);
    assert_eq!(a.split_buttons().count(), 0);
    assert!(a.menu_enabled(Command::SplitDown));
}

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
    let Action::ConfirmClose(request) = a.close(3) else {
        panic!()
    };
    assert!(!a.apply_close(request));
    assert_eq!(a.panes().count(), 2);
    let Action::ConfirmClose(request) = a.close(2) else {
        panic!()
    };
    assert!(!a.apply_close(request));
    assert!(!a.split_view());
    assert_eq!(a.size(), (150, 40));
    assert_eq!(a.tab().term.cols(), 150);
}

#[test]
fn close_button_confirms_only_the_clicked_pane_without_switching_focus() {
    let mut a = split_app();
    let focused = a.tab().id;
    let panes = a.panes().collect::<Vec<_>>();
    let (index, left) = panes[0];
    a.spaces[0].tabs[index].custom_name = Some("build".into());
    let (x, y) = (left.left + left.width - 10, left.top + 5);
    assert_eq!(a.hit(x, y), Target::ClosePane(2));
    assert!(!a.focus_pane_on_click(x, y));
    let Action::ConfirmClose(request) = a.click(x, y) else {
        panic!()
    };
    assert!(request.needs_confirmation());
    crate::language::Choice::English.apply();
    assert!(a.question(request).contains("2 tabs"));
    crate::language::Choice::Japanese.apply();
    assert!(a.question(request).contains("「build」"));
    assert!(a.question(request).contains("タブ 2 個"));
    // Dismissing the prompt makes no further calls into App.
    assert_eq!(a.tab().id, focused);
    assert_eq!(a.panes().collect::<Vec<_>>(), panes);
    assert!(!a.selecting);
    assert_eq!(a.workspace().tabs.len(), 3);
    assert!(!a.apply_close(request));
    assert_eq!(a.tab().id, focused);
    assert_eq!(a.workspace().tabs.len(), 1);
    assert_eq!(a.spaces.len(), 2);
    assert!(!a.split_view());
    assert!(!matches!(
        a.hit(a.width - 10, TOP + 5),
        Target::ClosePane(_)
    ));
    assert_eq!(a.size(), (120, 40));
}

#[test]
fn closing_a_pane_focuses_the_expanding_sibling_on_either_axis() {
    for vertical in [true, false] {
        for (four, closing, expected) in [
            (true, 2, 4),
            (true, 4, 2),
            (true, 3, 5),
            (true, 5, 3),
            (false, 2, 4),
            (false, 4, 2),
            (false, 3, 2),
        ] {
            let mut a = app();
            grid(&mut a, 150, 40);
            a.pane_key('d', vertical);
            a.select_tab(1);
            a.pane_key('d', !vertical);
            if four {
                a.select_tab(2);
                a.pane_key('d', !vertical);
            }
            let index = a
                .workspace()
                .tabs
                .iter()
                .position(|t| t.id == closing)
                .unwrap();
            a.select_tab(index);
            let Action::ConfirmClose(request) = a.menu_action(Command::ClosePane) else {
                panic!()
            };
            assert!(!a.apply_close(request));
            assert_eq!(
                a.tab().id,
                expected,
                "vertical={vertical}, closing={closing}"
            );
        }
    }
}

#[test]
fn menu_and_last_tab_share_confirmation_and_recheck_the_target() {
    let mut a = app();
    grid(&mut a, 120, 40);
    assert!(!a.menu_enabled(Command::ClosePane));
    a.menu_action(Command::SplitRight);
    a.menu_action(Command::SplitDown);
    assert_eq!(a.panes().count(), 3);
    let action = a.menu_action(Command::ClosePane);
    assert_eq!(action, a.menu_action(Command::CloseTab));
    let Action::ConfirmClose(request) = action else {
        panic!()
    };
    assert!(request.needs_confirmation());
    assert!(!a.apply_close(request));
    assert_eq!(a.panes().count(), 2);
    assert_eq!(a.tab().id, 3);

    a.select_tab(1);
    let Action::ConfirmClose(request) = a.menu_action(Command::ClosePane) else {
        panic!()
    };
    a.select_tab(0);
    assert!(!a.apply_close(request));
    assert_eq!(a.workspace().tabs.len(), 3);
    let Action::ConfirmClose(request) = a.menu_action(Command::ClosePane) else {
        panic!()
    };
    a.add();
    assert!(!a.apply_close(request));
    assert_eq!(a.workspace().tabs.len(), 4);
    assert_eq!(a.close(0), Action::None);
    assert_eq!(a.workspace().tabs.len(), 3);
    assert_eq!(a.panes().count(), 2);
}

#[test]
fn divider_grab_preserves_offset_and_defers_hidden_tabs_until_release() {
    let mut a = split_app();
    a.set_display_scale(1.25);
    let bar = a.dividers().next().unwrap();
    let (x, y) = (bar.left - GRAB, bar.top + 4);
    let hidden = a.workspace().tabs[0].term.cols();
    assert_eq!(a.hit(x, y), Target::PaneResize(Axis::Right));
    assert!(!a.focus_pane_on_click(x, y));
    assert_eq!(a.click(x, y), Action::None);
    assert!(!a.drag(x, y + 30));
    assert!(a.drag(x + 60, y));
    assert_eq!(a.dividers().next().unwrap().left, bar.left + 60);
    assert_eq!(a.workspace().tabs[0].term.cols(), hidden);
    assert!(a.workspace().tabs[1].term.cols() > hidden);
    assert!(a.finish_layout_drag(x + 70, y));
    assert_eq!(a.dividers().next().unwrap().left, bar.left + 70);
    assert_eq!(
        a.workspace().tabs[0].term.cols(),
        a.workspace().tabs[1].term.cols()
    );
    assert!(!a.resizing());
    assert_eq!(a.tab().id, 3);
    assert!(!a.selecting);
}

#[test]
fn divider_drag_keeps_other_layouts_until_the_window_changes() {
    let mut a = split_app();
    a.select(1);
    assert!(a.pane_key('d', false));
    OutputDamage::default().presented(&mut a, 1.);
    a.select(0);
    let other = |a: &App| {
        a.spaces[1].splits.as_ref().unwrap().panes[0]
            .painted
            .is_some()
    };
    assert!(other(&a));
    let bar = a.dividers().next().unwrap();
    assert!(a.begin_divider(bar.left, bar.top));
    assert!(a.drag_divider(bar.left + 32, bar.top));
    assert!(other(&a));
    let before = a.spaces[1].tabs[0].term.cols();
    grid(&mut a, 160, 40);
    assert!(!other(&a));
    assert_eq!(a.spaces[1].tabs[0].term.cols(), before);
    a.stop_divider();
    assert!(a.spaces[1].tabs[0].term.cols() > before);
}

#[test]
fn divider_motion_skips_row_copies_and_release_keeps_the_painted_layout() {
    let mut a = split_app();
    assert!(a.pane_key('d', true));
    let output = connect_output(&mut a.spaces[0].tabs[0]);
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    assert_eq!(damage.panes.len(), 3);
    let dx = 4 * a.font.cell_width();
    let dy = 3 * a.font.line_height();
    for (index, dx, dy) in [(0, dx, 0), (1, 0, dy)] {
        let bar = a.dividers().nth(index).unwrap();
        let (x, y) = (bar.left + 1, bar.top + 1);
        assert!(a.begin_divider(x, y));
        for offset in [1, -1, 1, -1] {
            output.send(Output::from_bytes(b"log\r\n")).unwrap();
            a.sync_output();
            assert!(a.drag_divider(x + offset * dx, y + offset * dy));
            assert!(a.pane_changes(&damage).is_none());
            damage.presented(&mut a, 1.);
            assert!(damage.panes.is_empty());
        }
        assert!(!a.finish_layout_drag(x - dx, y - dy));
        assert!(a.pane_changes(&damage).unwrap().is_empty());
        assert_eq!(
            a.hit(x - dx, y - dy),
            Target::PaneResize(if index == 0 { Axis::Right } else { Axis::Down })
        );
        // The first update after release must work without a saved row.
        a.spaces[0].tabs[1]
            .term
            .feed(format!("\x1b[3;1H{index}").as_bytes());
        let changes = a.pane_changes(&damage).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].index, 1);
        assert_eq!(changes[0].rows, 2..3);
        damage.presented(&mut a, 1.);
        assert_eq!(damage.panes.len(), 3);
    }
    assert!(a.spaces[0].tabs[0].term.row_text(7).contains("log"));
}

#[test]
#[ignore = "synthetic divider timings; run on an idle desktop"]
fn divider_round_trips_during_output() {
    let mut a = split_app();
    assert!(a.pane_key('d', true));
    let tx = connect_output(a.tab_mut());
    let line = a.font.line_height();
    let col = a.font.cell_width();
    for (index, dx, dy) in [(0, 4 * col, 0), (1, 0, 3 * line)] {
        for turn in 0..=3 {
            let bar = a.dividers().nth(index).unwrap();
            let (x, y) = (bar.left + 1, bar.top + 1);
            let hidden = a.workspace().tabs[0].term.cols();
            assert!(a.begin_divider(x, y));
            let start = std::time::Instant::now();
            for offset in [1, -1, 1, -1] {
                tx.send(Output::from_bytes(b"output\r\n")).unwrap();
                a.sync_output();
                assert!(a.drag_divider(x + offset * dx, y + offset * dy));
                assert_eq!(a.workspace().tabs[0].term.cols(), hidden);
            }
            let drag = start.elapsed();
            let release = std::time::Instant::now();
            assert!(a.finish_layout_drag(x, y));
            let finish = release.elapsed();
            let end = a.dividers().nth(index).unwrap();
            assert_eq!((bar.left, bar.top), (end.left, end.top));
            assert_eq!(
                a.workspace().tabs[0].term.cols(),
                a.workspace().tabs[1].term.cols()
            );
            if turn != 0 {
                eprintln!("divider {index} round {turn} four moves {drag:?} release {finish:?}");
            }
        }
    }
}

#[test]
fn nested_horizontal_drag_snaps_to_rows_and_respects_the_minimum() {
    let mut a = split_app();
    a.pane_key('d', true);
    let outer = a.dividers().next().unwrap();
    let bar = a.dividers().nth(1).unwrap();
    let lh = a.font.line_height();
    let (x, y) = (bar.left + 12, bar.top + lh - 1);
    assert_eq!(a.hit(bar.left, bar.top), Target::PaneResize(Axis::Down));
    assert_eq!(a.hit(x, y), Target::PaneResize(Axis::Down));
    a.click(x, y);
    assert!(!a.drag(x, y + 1));
    assert!(a.drag(x, y - 3 * lh));
    assert_eq!(a.dividers().nth(1).unwrap().top, bar.top - 3 * lh);
    assert!(a.drag(x, a.height + 100));
    assert_eq!(a.size().1, MIN_ROWS as usize);
    assert!(!a.drag(x, a.height + 200));
    a.set_focused(false);
    assert!(!a.resizing());
    assert_eq!(a.dividers().next().unwrap(), outer);
    assert!(!a.drag(x, y));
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

fn fill_log(a: &mut App) {
    let t = &mut a.tab_mut().term;
    t.feed(b"\x1b[?25l");
    for row in 1..=t.rows() {
        t.feed(format!("\x1b[{row};1H{row:03} :: build \x1b[32m日本語\x1b[0m done").as_bytes());
    }
}

#[test]
fn pane_scroll_only_redraws_the_line_appended_to_a_log() {
    for height in [40, 80] {
        let mut a = app();
        grid(&mut a, 160, height);
        assert!(a.pane_key('d', false));
        a.select_tab(1);
        fill_log(&mut a);
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        let rows = height as usize;
        for i in 0..100 {
            let line = format!("\x1b[{height};1H\r\n{i:03} :: build \x1b[32m日本語\x1b[0m done");
            a.tab_mut().term.feed(line.as_bytes());
            let parts = a.pane_changes(&damage).unwrap();
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0].index, 1);
            assert_eq!(parts[0].rows, rows - 1..rows);
            assert_eq!(parts[0].shift, -1);
            damage.presented(&mut a, 1.);
        }
        for i in 0..100 {
            a.tab_mut().term.feed(if i % 2 == 0 {
                b"\x1b[3;5H0"
            } else {
                b"\x1b[3;5H1"
            });
            let parts = a
                .pane_updates(&damage, 1., |_, _| unreachable!())
                .unwrap()
                .bands;
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0].rows, 2..3);
            damage.presented(&mut a, 1.);
        }
    }
}

#[test]
fn pane_scroll_repaints_the_down_preview_border_only_in_the_active_pane() {
    let mut a = app();
    grid(&mut a, 120, 40);
    assert!(a.pane_key('d', false));
    fill_log(&mut a);
    a.update_hover(Target::Split(Axis::Down), 0, 0);
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    a.spaces[0].tabs[1].term.feed(b"\x1b[S");
    a.tab_mut().term.feed(b"\r\nnext");
    let bands = a.pane_changes(&damage).unwrap();
    let rows: Vec<_> = bands
        .into_iter()
        .map(|b| (b.index, b.rows, b.shift))
        .collect();
    // The preview starts at row 21. Its border would move up to row 20.
    assert_eq!(rows, [(1, 39..40, -1), (2, 20..22, -1), (2, 39..40, 0)]);
    // A failed transfer must replace both preview bands with one full repaint.
    let retried = a
        .pane_updates(&damage, 1., |part, _| part.index == 1)
        .unwrap();
    assert_eq!(retried.bands.len(), 2);
    assert_eq!(retried.bands[1].rows, 0..40);
}

#[test]
fn pane_scroll_rejects_stale_pixels_and_keeps_independent_panes_separate() {
    let mut a = app();
    grid(&mut a, 160, 40);
    assert!(a.pane_key('d', false));
    a.tab_mut().term.feed(b"\x1b[?25l");
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    a.spaces[0].tabs[1].term.feed(b"\x1b[S\x1b[7;1HX");
    a.spaces[0].tabs[2].term.feed(b"\x1b[2T");
    assert!(
        a.pane_updates(&damage, 1.25, |_, _| unreachable!())
            .is_none()
    );
    let mut attempts = vec![];
    let parts = a
        .pane_updates(&damage, 1., |part, dy| {
            attempts.push((part.index, dy));
            part.index == 2
        })
        .unwrap()
        .bands;
    assert_eq!(attempts, [(1, -1), (2, 2)]);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].rows, 0..40);
    assert_eq!(parts[1].rows, 0..2);
    damage.presented(&mut a, 1.);
    a.tab_mut().term.feed(b"\x1b[20S");
    let parts = a
        .pane_updates(&damage, 1., |_, _| unreachable!())
        .unwrap()
        .bands;
    assert_eq!(parts[0].rows, 0..40);
    damage.presented(&mut a, 1.);
    a.tab_mut().term.feed(b"\x1b[S");
    a.set_display_scale(1.25);
    assert!(
        a.pane_updates(&damage, 1.25, |_, _| unreachable!())
            .is_none()
    );
}

// Scroll the lower right pane. Compare the whole window, including both neighbours and dividers.
pub(crate) fn exercise_pane_scroll(
    scale: f32,
    mut present: impl FnMut(&mut App, &str, bool) -> Option<usize>,
) {
    let mut a = app();
    a.font = crate::preferences::Fonts::defaults();
    a.set_display_scale(scale);
    grid(&mut a, 100, 25);
    assert!(a.pane_key('d', false));
    assert!(a.pane_key('d', true));
    let _tx = connect_output(a.tab_mut());
    for tab in &mut a.spaces[0].tabs[1..3] {
        tab.term.feed(b"neighbour\r\n\x1b[44m protected \x1b[0m");
    }
    fill_log(&mut a);
    let n = a.tab().term.rows();
    assert_eq!(present(&mut a, "initial", true), None);
    let mut check = |a: &mut App, label: &str, bytes: &[u8], expected| {
        a.tab_mut().term.feed(bytes);
        assert_eq!(present(a, label, true), expected, "{label}");
    };
    a.update_hover(Target::Workspace(1), 0, 0);
    check(&mut a, "enter sidebar", b"", None);
    check(&mut a, "output over sidebar", b"\x1b[2;1HX", Some(1));
    a.update_hover(Target::CloseWorkspace(1), 0, 0);
    check(&mut a, "move in sidebar", b"", None);
    a.update_hover(Target::None, 0, 0);
    check(&mut a, "leave sidebar", b"", None);
    for (axis, rows) in [(Axis::Right, 1), (Axis::Down, 3)] {
        a.update_hover(Target::Split(axis), 0, 0);
        check(&mut a, "show split preview", b"", None);
        check(&mut a, "scroll under preview", b"\x1b[S", Some(rows));
        check(&mut a, "reverse under preview", b"\x1b[T", Some(rows));
    }
    a.update_hover(Target::None, 0, 0);
    check(&mut a, "hide split preview", b"", None);
    for target in [
        Target::Tab(0),
        Target::Close(0),
        Target::Toggle,
        Target::GridSize,
        Target::None,
    ] {
        a.update_hover(target, 0, 0);
        check(&mut a, "move between strips", b"", Some(0));
    }
    a.mouse_enabled = true;
    check(&mut a, "mouse enabled", b"\x1b[?1000h", Some(0));
    check(&mut a, "mouse disabled", b"\x1b[?1000l", Some(0));
    a.changes.value = Some(crate::changes::Repository {
        name: "repo".into(),
        host: None,
        branch: "main".into(),
        changes: Some(crate::changes::Changes {
            added: 12,
            removed: 3,
        }),
    });
    a.title_dirty = true;
    a.status_dirty = true;
    check(&mut a, "git labels and counts", b"", Some(0));
    let link = b"\x1b]8;;https://example.com/\x07link\x1b]8;;\x07";
    for row in [5, 8] {
        a.tab_mut().term.feed(format!("\x1b[{row};1H").as_bytes());
        check(&mut a, "write link", link, Some(1));
    }
    for (row, count) in [(5, 1), (8, 2)] {
        let x = a.pane_area().left + PAD + 1;
        let y = a.pane_area().top + (row - 1) * a.font.line_height() + 1;
        a.update_hover(Target::Screen, x, y);
        assert!(a.hovered_link().is_some());
        check(&mut a, "link underline and preview", b"", Some(count));
    }
    a.update_hover(Target::None, 0, 0);
    check(&mut a, "link scrolls away", b"\x1b[S", Some(2));
    fill_log(&mut a);
    check(&mut a, "restore log", b"", Some(n));
    check(&mut a, "append", b"\r\nnext", Some(1));
    // The text from row four is now in row three and will move again.
    check(
        &mut a,
        "rewrite while scrolling",
        b"\x1b[3;1H004\x1b[S",
        Some(1),
    );
    check(&mut a, "rewrite moved row", b"\x1b[2;1H004", Some(0));
    check(&mut a, "edit moved row", b"\x1b[2;1H005", Some(1));
    check(
        &mut a,
        "before and after",
        b"\x1b[6;1Hprev\x1b[2S\x1b[8;4Hnow",
        Some(4),
    );
    check(&mut a, "reverse", b"\x1b[2T", Some(2));
    check(&mut a, "partial", b"\x1b[2;8r\x1b[S\x1b[r", Some(n));
    check(&mut a, "mixed", b"\x1b[S\x1b[3;7r\x1b[T\x1b[r", Some(n));
    check(&mut a, "directions", b"\x1b[2S\x1b[T", Some(n));
    check(&mut a, "show cursor", b"\x1b[?25h\x1b[6;1H", Some(1));
    check(&mut a, "cursor", b"\x1b[S", Some(3));
    a.selection = Some(crate::app::Selection::Drag((2, 0), (2, 4)));
    check(&mut a, "selection", b"\x1b[S", Some(4));
    a.selection = None;
    a.marked = "変換中".into();
    check(&mut a, "preedit", b"", None);
    check(&mut a, "move under preedit", b"\x1b[S", Some(n));
    a.marked.clear();
    check(&mut a, "clear preedit", b"\x1b[?25l", None);
    check(
        &mut a,
        "screen round trip",
        b"\x1b[?1049h\x1b[S\x1b[?1049l",
        Some(n),
    );
    // Feed the presentation directly so a pending title update or the
    // synchronization timeout cannot change the frame under test.
    let active = a.workspace().active;
    a.presentation.feed(
        &mut a.spaces[0].tabs[active],
        b"\x1b[7;2HA\x1b[?2026h\x1b[S\x1b[8;1HB",
    );
    assert!(a.holding_frame());
    assert_eq!(a.pane_row(active, 6).0[1].codepoint(), u32::from(b'A'));
    assert_eq!(a.tab().term.row_cells(7)[0].codepoint(), u32::from(b'B'));
    check(&mut a, "held", b"", Some(1));
    a.presentation
        .feed(&mut a.spaces[0].tabs[active], b"\x1b[?2026l");
    assert!(!a.holding_frame());
    assert_eq!(a.pane_row(active, 5).0[1].codepoint(), u32::from(b'A'));
    assert_eq!(a.pane_row(active, 7).0[0].codepoint(), u32::from(b'B'));
    check(&mut a, "released", b"", Some(n));
    assert!(a.scroll(false, 1));
    check(&mut a, "history", b"", None);
    check(&mut a, "scroll with history", b"\x1b[S", Some(n));
    assert!(a.scroll(false, -100));
    check(&mut a, "latest", b"", None);
    a.tab_mut().term.feed(b"\x1b[S\x1b[4;2Hchanged");
    assert_eq!(present(&mut a, "transfer failed", false), Some(n));
    use crate::images::tests::{placeholders, transmit};
    a.tab_mut()
        .term
        .feed(&transmit("i=1,c=2,r=1,f=32,s=1,v=1", &[255, 0, 0, 255]));
    a.tab_mut().term.feed(placeholders(1, 2, 1).as_bytes());
    assert_eq!(present(&mut a, "image", true), Some(n));
    a.tab_mut().term.feed(b"\x1b[S");
    assert_eq!(present(&mut a, "image moved", true), Some(n));
    a.tab_mut().term.feed(b"\x1bc\x1b[?25l");
    assert_eq!(present(&mut a, "reset", true), Some(n));
    for (label, bytes, rows) in [
        (
            "command starts",
            "\x1b[3;1H\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07",
            n - 2,
        ),
        ("output", "done\r\n", 1),
        ("command ends", "\x1b]133;D;0\x07", n - 4),
        ("next prompt", "\x1b]133;A\x07$ ", 1),
    ] {
        a.tab_mut().term.feed(bytes.as_bytes());
        assert_eq!(present(&mut a, label, true), Some(rows), "{label}");
    }
    for target in [Target::More(3), Target::None] {
        a.update_hover(target, 0, 0);
        assert_eq!(present(&mut a, "command dots", true), Some(1));
    }
}

// Both native renderers also replay these updates and compare them to a full paint.
pub(crate) fn exercise_pane_damage(mut present: impl FnMut(&mut App, &str) -> Option<Vec<Band>>) {
    let mut a = app();
    a.font = crate::preferences::Fonts::defaults();
    grid(&mut a, 120, 40);
    a.pane_key('d', false);
    a.select_tab(1);
    let left = connect_output(a.tab_mut());
    let right = connect_output(&mut a.spaces[0].tabs[2]);
    a.tab_mut().term.feed(&b"sample line\r\n".repeat(60));
    a.tab_mut()
        .term
        .feed(b"\x1b[?25l\x1b[Hhttps://example.com/");
    let mut check = |a: &mut App, label: &str, expected: Option<(usize, Range<usize>)>| {
        let actual = present(a, label).map(|mut bands| {
            assert_eq!(bands.len(), 1, "{label}");
            let band = bands.pop().unwrap();
            (band.index, band.rows)
        });
        assert_eq!(actual, expected, "{label}");
        assert!(
            a.pane_changes(&OutputDamage::default()).unwrap().is_empty(),
            "{label}"
        );
    };
    let progress = |a: &mut App, text: &[u8]| {
        right.send(Output::from_bytes(text)).unwrap();
        a.sync_output();
    };
    let first = b"\x1b[5;1H\x1b[2K42%";
    let second = b"\x1b[5;1H\x1b[2K43%";
    check(&mut a, "split", None);
    let button = a
        .panes()
        .nth(1)
        .unwrap()
        .1
        .close_button(a.font.line_height());
    let (bx, by) = (button.left + 4, button.top + 4);
    a.update_hover(a.hit(bx, by), bx, by);
    check(&mut a, "hover inactive close button", Some((2, 0..1)));
    a.update_hover(Target::None, 0, 0);
    check(&mut a, "leave close button", Some((2, 0..1)));
    a.update_hover(Target::Split(Axis::Right), 0, 0);
    check(&mut a, "preview right", None);
    progress(&mut a, second);
    check(&mut a, "output outside preview", Some((2, 4..5)));
    a.update_hover(Target::Split(Axis::Down), 0, 0);
    check(&mut a, "preview down", None);
    left.send(Output::from_bytes(b"\x1b[32;1Hchanged")).unwrap();
    a.sync_output();
    check(&mut a, "output inside preview", Some((1, 31..32)));
    a.update_hover(Target::None, 0, 0);
    check(&mut a, "leave preview", None);
    progress(&mut a, first);
    check(&mut a, "plain", Some((2, 4..5)));
    progress(&mut a, b"\x1b[5;1H\x1b[2K42%\x1b[9;1H\x1b[32mgreen\x1b[m");
    check(&mut a, "same text and new row", Some((2, 8..9)));
    progress(&mut a, b"\x1b[9;1H\x1b[31mgreen\x1b[m");
    check(&mut a, "style only", Some((2, 8..9)));

    let x = a.pane_area().left + PAD + 1;
    let y = TOP + a.font.line_height() + 1;
    a.click(x, y);
    assert!(a.drag(x + 5 * a.font.cell_width(), y));
    a.finish_selection();
    check(&mut a, "select", Some((1, 1..2)));
    progress(&mut a, second);
    check(&mut a, "selection unchanged", Some((2, 4..5)));
    a.selection = None;
    check(&mut a, "clear selection", Some((1, 1..2)));

    a.update_hover(Target::Screen, x, TOP + 1);
    assert!(a.hovered_link().is_some());
    check(&mut a, "show link preview", Some((1, 0..1)));
    progress(&mut a, first);
    check(&mut a, "link unchanged", Some((2, 4..5)));
    left.send(Output::from_bytes(b"\x1b[H\x1b[2Kgone")).unwrap();
    a.sync_output();
    assert!(a.hovered_link().is_none());
    check(&mut a, "hide link preview", Some((1, 0..1)));

    assert!(a.scroll(false, 3));
    check(&mut a, "enter history", None);
    progress(&mut a, second);
    check(&mut a, "history unchanged", Some((2, 4..5)));
    assert!(a.scroll(false, 1));
    check(&mut a, "move history", Some((1, 0..40)));
    // A second read can clear the first read's dirty flag before the paint.
    left.send(Output::from_bytes(b"\x1b[2;1Hnew")).unwrap();
    a.sync_output();
    a.sync_output();
    assert!(a.reading_dirty);
    check(&mut a, "updated live row", Some((1, 0..40)));
    a.scrollback.total = 0;
    assert!(a.enforce_scrollback());
    assert!(a.tab().history.rows.is_empty());
    check(&mut a, "visible history evicted", None);

    progress(&mut a, b"\x1b[?5h");
    check(&mut a, "reverse video", Some((2, 0..40)));
    let col = a.tab().term.cols();
    a.tab_mut()
        .term
        .feed(format!("\x1b[?25h\x1b[7;{col}H").as_bytes());
    a.marked = "変換中".into();
    check(&mut a, "begin preedit", None);
    progress(&mut a, first);
    check(&mut a, "preedit unchanged", Some((2, 4..5)));
    a.tab_mut().term.feed(b"\x1b7\x1b[8;1HX\x1b8");
    check(&mut a, "row under wrapped preedit", Some((1, 0..40)));
    a.tab_mut().term.feed(b"\x1b[?25l");
    check(&mut a, "hide cursor and preedit", None);
    a.tab_mut().term.feed(b"\x1b[10;3H");
    assert!(a.pane_changes(&OutputDamage::default()).unwrap().is_empty());
    progress(&mut a, second);
    check(&mut a, "hidden preedit moved", Some((2, 4..5)));
    a.tab_mut().term.feed(b"\x1b[?25h");
    check(&mut a, "show preedit at new position", None);
    a.tab_mut().term.feed(b"\x1b[11;3H");
    check(&mut a, "visible preedit moved", None);
    a.marked.clear();
    check(&mut a, "end preedit", None);
    a.tab_mut().term.feed(b"\x1b[10;3H");
    check(&mut a, "move cursor", Some((1, 9..11)));
    a.tab_mut().term.feed(b"\x1b[?25l");
    check(&mut a, "hide cursor", Some((1, 9..10)));
    progress(&mut a, b"\x1b]4;1;#123456\x07");
    check(&mut a, "palette", Some((2, 0..40)));
    use crate::images::tests::{placeholders, transmit};
    progress(&mut a, placeholders(1, 2, 1).as_bytes());
    check(&mut a, "image cells", Some((2, 4..5)));
    progress(&mut a, &transmit("i=1,c=2,r=1,f=24,s=1,v=1", &[255, 0, 0]));
    check(&mut a, "image arrives", Some((2, 0..40)));
    a.pane_key('d', true);
    check(&mut a, "layout changed", None);
}

#[test]
fn a_stationary_pointer_keeps_output_in_each_pane_local() {
    let mut a = split_app();
    let mut damage = OutputDamage::default();
    for (i, target) in [
        Target::Workspace(1),
        Target::Tab(0),
        Target::Toggle,
        Target::GridSize,
        Target::None,
        Target::Screen,
    ]
    .into_iter()
    .enumerate()
    {
        a.update_hover(target, 0, 0);
        damage.presented(&mut a, 1.);
        for index in [1, 2] {
            a.spaces[0].tabs[index]
                .term
                .feed(format!("\x1b[4;1H{i}").as_bytes());
            let updates = a.pane_damage(&damage).expect("partial paint");
            assert!(!updates.title && !updates.status, "{target:?}");
            assert!(a.dirty_headers().next().is_none(), "{target:?}");
            let bands = updates.bands;
            assert_eq!(bands.len(), 1, "{target:?}");
            assert_eq!((bands[0].index, &bands[0].rows), (index, &(3..4)));
            damage.presented(&mut a, 1.);
        }
    }
}

#[test]
fn split_command_output_updates_only_changed_marks_and_actions() {
    let mut a = split_app();
    let tx = connect_output(a.tab_mut());
    a.tab_mut().term.feed(b"\x1b[?25l");
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    for (bytes, status, rows) in [
        (
            "\x1b[4;1H\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07",
            true,
            3..40,
        ),
        ("done\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ", false, 4..40),
    ] {
        tx.send(Output::from_bytes(bytes.as_bytes())).unwrap();
        assert!(a.handle_wake());
        let updates = a.pane_damage(&damage).unwrap();
        assert!(!updates.title);
        assert_eq!(updates.status, status);
        assert_eq!(updates.bands.len(), 1);
        assert_eq!(updates.bands[0].index, 2);
        assert_eq!(updates.bands[0].rows, rows);
        damage.presented(&mut a, 1.);
    }
    // The dots and selection depend on the command, even when the text stays put.
    let prompt = a.tab().term.commands()[0].prompt;
    for selected in [Some(prompt), None] {
        a.tab_mut().selected = selected;
        let updates = a.pane_damage(&damage).unwrap();
        assert!(updates.status && !updates.title);
        assert_eq!(updates.bands.len(), 1);
        assert_eq!(updates.bands[0].rows, 3..5);
        damage.presented(&mut a, 1.);
    }
}

#[test]
fn split_rewrites_only_repaint_the_changed_row() {
    for height in [40, 80] {
        let mut a = app();
        grid(&mut a, 160, height);
        assert!(a.pane_key('d', false));
        let page = |value| -> String {
            (1..=height)
                .map(|r| {
                    let digit = if r == 3 { value } else { 0 };
                    format!("\x1b[{r};1H\x1b[2K{r:03} {digit} :: build \x1b[32m日本語\x1b[0m done")
                })
                .collect()
        };
        let pages = [page(0), page(1)];
        let mut damage = OutputDamage::default();
        for active in [1, 2] {
            a.select_tab(active);
            let left = &mut a.spaces[0].tabs[1].term;
            assert_eq!(left.rows(), height as usize);
            left.feed(b"\x1b[?25l");
            left.feed(pages[0].as_bytes());
            damage.presented(&mut a, 1.);
            for updates in [
                [pages[0].as_str(), pages[1].as_str()],
                ["\x1b[3;5H0", "\x1b[3;5H1"],
            ] {
                for frame in 1..=100 {
                    a.spaces[0].tabs[1].term.feed(updates[frame % 2].as_bytes());
                    let bands = a.pane_changes(&damage).unwrap();
                    assert_eq!(bands.len(), 1);
                    assert_eq!((bands[0].index, &bands[0].rows), (1, &(2..3)));
                    damage.presented(&mut a, 1.);
                }
            }
        }
    }
}

#[test]
fn only_changed_pane_rows_are_invalidated_with_stable_overlays() {
    let mut damage = OutputDamage::default();
    exercise_pane_damage(|a, _| {
        let parts = a.pane_changes(&damage);
        a.reading_dirty = false;
        damage.presented(a, 1.);
        parts
    });
}

#[test]
fn inactive_history_offsets_live_rows_and_moves_when_old_lines_are_lost() {
    let mut a = app();
    grid(&mut a, 120, 40);
    a.pane_key('d', false);
    a.tab_mut().term.feed(&b"old\r\n".repeat(64));
    a.scroll(false, 3);
    a.select_tab(1);
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    let tab = &mut a.spaces[0].tabs[2];
    assert_eq!(tab.history.rows.len(), 3);
    tab.term.feed(b"\x1b[2;1Hnew");
    let bands = a.pane_changes(&damage).unwrap();
    assert_eq!(bands.len(), 1);
    assert_eq!(bands[0].index, 2);
    assert_eq!(bands[0].rows, 4..5);
    damage.presented(&mut a, 1.);
    let tab = &mut a.spaces[0].tabs[2];
    tab.term.feed(b"\x1b[3J");
    tab.refresh_history(true);
    assert!(tab.history.rows.is_empty());
    let bands = a.pane_changes(&damage).unwrap();
    assert_eq!(bands.len(), 1);
    assert_eq!(bands[0].index, 2);
    assert_eq!(bands[0].rows, 0..40);
}

#[test]
fn split_alternate_screen_and_wraps_update_actions_and_guide_rows() {
    let mut a = split_app();
    let mut damage = OutputDamage::default();
    a.tab_mut()
        .term
        .feed(b"one\r\ntwo\r\nthree\r\n\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07out\r\n");
    damage.presented(&mut a, 1.);
    for bytes in [b"\x1b[?1049h", b"\x1b[?1049l"] {
        a.tab_mut().term.feed(bytes);
        assert!(a.pane_changes(&damage).is_none());
        damage.presented(&mut a, 1.);
        a.spaces[0].tabs[1].term.feed(bytes);
        let bands = a.pane_changes(&damage).unwrap();
        assert_eq!(bands.len(), 1);
        assert_eq!(bands[0].index, 1);
        damage.presented(&mut a, 1.);
    }
    let cols = a.tab().term.cols();
    for (text, expected) in [
        (
            format!("\x1b7\x1b[H{}\x1b8", "x".repeat(cols + 5)),
            vec![0, 1, 3, 4],
        ),
        (format!("\x1b7\x1b[1;{cols}Hx\x1b8"), vec![3, 4]),
        ("y".repeat(cols + 5), vec![5, 6]),
    ] {
        a.tab_mut().term.feed(text.as_bytes());
        let bands = a.pane_changes(&damage).unwrap();
        assert_eq!(
            bands.into_iter().flat_map(|b| b.rows).collect::<Vec<_>>(),
            expected
        );
        damage.presented(&mut a, 1.);
    }
}

#[test]
fn unchanged_notifications_do_not_repaint_the_neighbouring_pane() {
    let mut a = split_app();
    let tx = connect_output(&mut a.spaces[0].tabs[1]);
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    for bytes in [&b"\x07"[..], b"\x1b]9;4;1;42\x07"] {
        for turn in 0..3 {
            tx.send(Output::from_bytes(bytes)).unwrap();
            assert_eq!(a.drain_output(None), turn == 0);
            damage.presented(&mut a, 1.);
        }
    }
    tx.send(Output::from_bytes(b"text\x07")).unwrap();
    assert!(a.drain_output(None));
    tx.send(Output::End("Exit 2".into())).unwrap();
    assert!(a.drain_output(None));
}

#[test]
fn active_shell_exit_updates_the_status_bar_once_in_split_view() {
    for (named, title, run) in [
        (false, false, false),
        (false, false, true),
        (true, true, true),
        (false, true, false),
    ] {
        let mut a = split_app();
        let active = connect_output(a.tab_mut());
        let other = connect_output(&mut a.spaces[0].tabs[1]);
        a.tab_mut().custom_name = named.then(|| "named".into());
        if title {
            active.send(Output::from_bytes(b"\x1b]2;app\x07")).unwrap();
        }
        if run {
            active
                .send(Output::from_bytes(
                    b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07",
                ))
                .unwrap();
        }
        a.sync_output();
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        active.send(Output::End("Exit 1".into())).unwrap();
        a.sync_output();
        assert_eq!(a.tab().exit_label().as_deref(), Some("終了 1"));
        assert!(a.pane_changes(&damage).is_none());
        damage.presented(&mut a, 1.);
        other.send(Output::from_bytes(b"next")).unwrap();
        a.sync_output();
        assert!(a.pane_changes(&damage).is_some());
        damage.presented(&mut a, 1.);
        other.send(Output::End("Exit 2".into())).unwrap();
        a.sync_output();
        assert!(a.pane_changes(&damage).is_some());
        assert_eq!(a.tab().exit_label().as_deref(), Some("終了 1"));
    }
}

#[test]
fn split_mouse_status_changes_leave_pane_rows_untouched() {
    let mut a = app();
    a.mouse_enabled = true;
    grid(&mut a, 120, 36);
    a.pane_key('d', false);
    let active = connect_output(a.tab_mut());
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    assert_eq!(a.mouse_status(), None);
    assert!(a.pane_changes(&damage).unwrap().is_empty());

    for (mode, label) in [
        (b"\x1b[?1000h", Some("マウス送信中")),
        (b"\x1b[?1000l", None),
    ] {
        active.send(Output::Data(PtyBytes::copy(mode))).unwrap();
        assert!(a.handle_wake());
        assert_eq!(a.mouse_status(), label);
        let updates = a.pane_damage(&damage).unwrap();
        assert!(updates.status && !updates.title && updates.bands.is_empty());
        damage.presented(&mut a, 1.);

        active.send(Output::Data(PtyBytes::copy(mode))).unwrap();
        a.sync_output();
        assert_eq!(a.mouse_status(), label);
        let updates = a.pane_damage(&damage).unwrap();
        assert!(!updates.status && !updates.title && updates.bands.is_empty());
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
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);

    for (tx, mode) in [(active, b"\x1b[?1002h"), (other, b"\x1b[?1003h")] {
        tx.send(Output::Data(PtyBytes::copy(mode))).unwrap();
        a.sync_output();
        assert_eq!(a.mouse_status(), Some("マウス送信中"));
        assert!(a.pane_changes(&damage).unwrap().is_empty());
    }
}

#[test]
fn revealing_panes_clears_only_visible_output_marks_before_the_first_paint() {
    for action in ["switch", "zoom", "hide", "filter"] {
        let mut a = split_app();
        let left = connect_output(&mut a.spaces[0].tabs[1]);
        let hidden = connect_output(&mut a.spaces[0].tabs[0]);
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07done\r\n\x1b]133;D;0\x07");
        let show = |a: &mut App, visible: bool| match action {
            "switch" => a.select(usize::from(!visible)),
            "zoom" => assert!(a.pane_key('z', false)),
            "hide" => a.change_visibility(visible),
            _ => a.toggle_filter(),
        };
        show(&mut a, false);
        left.send(Output::from_bytes(b"built\x07\x1b]9;done\x07"))
            .unwrap();
        hidden.send(Output::from_bytes(b"hidden")).unwrap();
        a.sync_output();
        assert!(a.spaces[0].tabs[1].unread, "{action}");
        show(&mut a, true);
        assert!(!a.workspace().tabs[1].unread, "{action}");
        assert!(a.workspace().tabs[0].unread);
        assert!(a.workspace().tabs[1].term.has_bell());
        assert!(a.notices.unread((1, 2)));
        a.select_tab(1);
        assert!(!a.tab().term.has_bell());
        assert!(!a.notices.unread((1, 2)));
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
    let ranges = a.pane_changes(&damage).unwrap();
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].index, 1);
    assert_eq!(ranges[0].rows, 3..4);
    damage.presented(&mut a, 1.);
    assert!(a.pane_changes(&damage).unwrap().is_empty());
    a.marked.clear();
    assert!(a.pane_changes(&damage).is_none());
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
