//! Operate tabs, panes, the settings and the filter, and paint each result into a bitmap.
//! The clicks and movements go through the handlers of the window. `updates` counts the rows of
//! small changes instead. Most operations here repaint everything even when all is well.
use super::updates::line;
use crate::{
    app::{Action, App, BAR, BOTTOM, Part, Pointer, TOP, Target, panes::Axis},
    platform,
    preferences::StartupConfig,
    shell::{Input, Launch, Output, Shell},
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const SIZE: (i32, i32) = (1120, 710);
/// The first trial and 20 repetitions.
const TRIALS: usize = 21;
const SETTINGS: &str = "restore-workspaces = false
show-git-diff = false
show-sidebar = true
sidebar-width = 228
auto-tab-width = true
copy-on-select = false
workspace-name = \"number\"
terminal-font-size = 13
";

/// Why a scene has no values. Without the check, an operation that does nothing looks fast.
type Checked<T = ()> = Result<T, String>;

thread_local! {
    static RUNNING: Cell<bool> = const { Cell::new(false) };
}

/// The new tabs must not start a real shell, in the unit tests either.
pub(super) fn running() -> bool {
    RUNNING.get()
}

/// Every group starts with an app of its own, so none of them sees the tabs of another one.
struct Group {
    scenes: &'static [&'static str],
    run: fn(&mut Window) -> Checked,
}

const GROUPS: [Group; 11] = [
    Group {
        scenes: &["tab-create"],
        run: create_tabs,
    },
    Group {
        scenes: &["tab-switch"],
        run: switch_tabs,
    },
    Group {
        scenes: &[
            "divider-right-drag",
            "divider-right-release",
            "divider-down-drag",
            "divider-down-release",
        ],
        run: drag_dividers,
    },
    Group {
        scenes: &["settings-open", "settings-close"],
        run: toggle_settings,
    },
    Group {
        scenes: &[
            "filter-open",
            "filter-search",
            "filter-append",
            "filter-scroll",
            "filter-copy",
        ],
        run: |window| filter(window, GROUPS[4].scenes, 1000),
    },
    // Beyond 256 KiB the filter reads the output in pages instead of keeping a copy.
    Group {
        scenes: &[
            "filter-paged-open",
            "filter-paged-search",
            "filter-paged-append",
            "filter-paged-scroll",
            "filter-paged-copy",
        ],
        run: |window| filter(window, GROUPS[5].scenes, 4000),
    },
    Group {
        scenes: &[
            "split-right-hover",
            "split-right-output",
            "split-down-hover",
            "split-down-output",
            "split-leave",
        ],
        run: preview_splits,
    },
    Group {
        scenes: &["split-right", "split-down"],
        run: split,
    },
    Group {
        scenes: &["tab-title-1"],
        run: |window| long_title(window, "tab-title-1", 1),
    },
    Group {
        scenes: &["tab-title-2"],
        run: |window| long_title(window, "tab-title-2", 2),
    },
    Group {
        scenes: &["tab-title-10"],
        run: |window| long_title(window, "tab-title-10", 10),
    },
];

/// Returns the number of rows it drew, or `None` after painting everything.
type Paint<'a> = &'a mut dyn FnMut(&mut App) -> Option<usize>;
/// Provides a bitmap for as long as the scenes of a group run.
type Bitmap = fn(&mut App, &mut dyn FnMut(&mut App, Paint));

pub(super) fn run() -> Vec<Value> {
    run_on(|app, scenes| platform::draw_updates(app, |app, paint| scenes(app, paint)))
}

fn run_on(bitmap: Bitmap) -> Vec<Value> {
    RUNNING.set(true);
    let cases = GROUPS.iter().flat_map(|group| measure(group, bitmap));
    let cases = cases.collect();
    RUNNING.set(false);
    cases
}

fn measure(group: &Group, bitmap: Bitmap) -> Vec<Value> {
    let mut launch = Launch::shell();
    launch.dir = std::env::temp_dir();
    let config = StartupConfig {
        doc: SETTINGS.parse().expect("settings"),
        error: None,
    };
    let mut app = App::new(SIZE.0, SIZE.1, Arc::new(|| {}), launch, config);
    app.resize(SIZE.0, SIZE.1);
    let (cols, rows) = (app.tab().term.cols(), app.tab().term.rows());
    let mut cases = Vec::new();
    bitmap(&mut app, &mut |app, paint| {
        let mut window = Window {
            app,
            paint,
            trials: Vec::new(),
            terminals: Vec::new(),
        };
        window.attach(0);
        window.show();
        let result = (group.run)(&mut window);
        let scene = |name: &&'static str| {
            let mut report = json!({
                "scene": name, "width": SIZE.0, "height": SIZE.1, "cols": cols, "rows": rows,
            });
            let trials = window.trials.iter().filter(|(scene, _)| scene == name);
            let trials: Vec<_> = trials.map(|(_, trial)| *trial).collect();
            match (&result, trials.as_slice()) {
                (Err(reason), _) => report["failed"] = json!(reason),
                (Ok(()), [first, repeated @ ..]) if !repeated.is_empty() => {
                    report["trials"] = json!(trials.len());
                    report["full_paints"] = json!(trials.iter().filter(|t| t.full).count());
                    report["first"] = first.report();
                    report["repeated"] = json!({
                        "operation_ms": spread(repeated, |t| t.operation),
                        "draw_ms": spread(repeated, |t| t.total - t.operation),
                        "total_ms": spread(repeated, |t| t.total),
                    });
                }
                _ => report["failed"] = json!("too few trials"),
            }
            report
        };
        cases.extend(group.scenes.iter().map(scene));
    });
    cases
}

#[derive(Clone, Copy)]
struct Trial {
    operation: Duration,
    /// Until the paint after the operation is complete.
    total: Duration,
    full: bool,
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.
}

impl Trial {
    fn report(self) -> Value {
        json!({
            "operation_ms": ms(self.operation),
            "draw_ms": ms(self.total - self.operation),
            "total_ms": ms(self.total),
        })
    }
}

/// There are too few trials for a 99th percentile.
fn spread(trials: &[Trial], time: impl Fn(&Trial) -> Duration) -> Value {
    let mut times: Vec<_> = trials.iter().map(time).collect();
    times.sort_unstable();
    let n = times.len();
    json!({"p50": ms(times[(n - 1) / 2] + times[n / 2]) / 2., "max": ms(times[n - 1])})
}

fn expect<T: PartialEq + std::fmt::Debug>(what: &str, found: T, expected: T) -> Checked {
    if found == expected {
        return Ok(());
    }
    Err(format!("{what}: expected {expected:?}, got {found:?}"))
}

struct Window<'a> {
    app: &'a mut App,
    paint: Paint<'a>,
    trials: Vec<(&'static str, Trial)>,
    /// Both ends of the shells, which would count as closed without them.
    terminals: Vec<(mpsc::Sender<Output>, mpsc::Receiver<Input>)>,
}

impl Window<'_> {
    /// Put a full screen into a tab. Returns the shell that can add more.
    fn attach(&mut self, tab: usize) -> usize {
        let (input, keys) = mpsc::channel();
        let (send, output) = mpsc::channel();
        let current = self.app.current;
        let tab = &mut self.app.spaces[current].tabs[tab];
        tab.shell = Some(Shell::mock(input, output));
        for step in 0..2 * tab.term.rows() {
            tab.term.feed(line(step).as_bytes());
        }
        self.terminals.push((send, keys));
        self.terminals.len() - 1
    }

    fn print(&self, shell: usize, text: &str) {
        let output = Output::from_bytes(text.as_bytes());
        self.terminals[shell].0.send(output).expect("open terminal");
    }

    /// Paint what is not part of a scene, so that the next trial starts from a finished window.
    fn show(&mut self) {
        (self.paint)(self.app);
    }

    fn time<T>(&mut self, scene: &'static str, operate: impl FnOnce(&mut App) -> T) -> T {
        let start = Instant::now();
        let result = operate(self.app);
        let operation = start.elapsed();
        let full = (self.paint)(self.app).is_none();
        let total = start.elapsed();
        let trial = Trial {
            operation,
            total,
            full,
        };
        self.trials.push((scene, trial));
        result
    }

    /// The first point that a click would send to the target.
    fn find(
        &self,
        target: Target,
        mut points: impl Iterator<Item = (i32, i32)>,
    ) -> Checked<(i32, i32)> {
        points
            .find(|&(x, y)| self.app.hit(x, y) == target)
            .ok_or_else(|| format!("{target:?} is not in the window"))
    }

    fn in_header(&self, target: Target) -> Checked<(i32, i32)> {
        self.find(target, (0..SIZE.0).map(|x| (x, (BAR + TOP) / 2)))
    }

    fn in_status_bar(&self, target: Target) -> Checked<(i32, i32)> {
        self.find(target, (0..SIZE.0).map(|x| (x, SIZE.1 - BOTTOM / 2)))
    }

    fn add_tabs(&mut self, count: usize) -> Checked {
        for _ in 1..count {
            click(self.app, self.in_header(Target::Add)?);
            release(self.app, (0, 0));
            self.attach(self.app.workspace().active);
        }
        self.show();
        expect("tabs", self.app.workspace().tabs.len(), count)
    }
}

fn click(app: &mut App, (x, y): (i32, i32)) -> Action {
    app.local_click(x, y, 1, Default::default())
}

fn release(app: &mut App, (x, y): (i32, i32)) {
    app.finish_layout_drag(x, y);
    app.finish_selection();
}

fn hover(app: &mut App, (x, y): (i32, i32)) {
    app.update_hover(app.hit(x, y), x, y);
}

fn create_tabs(window: &mut Window) -> Checked {
    let add = window.in_header(Target::Add)?;
    for _ in 0..TRIALS {
        window.time("tab-create", |app| click(app, add));
        release(window.app, add);
        let ws = window.app.workspace();
        expect("tabs", (ws.tabs.len(), ws.active), (2, 1))?;
        window.app.close(1);
        expect("tabs", window.app.workspace().tabs.len(), 1)?;
        window.show();
    }
    Ok(())
}

fn switch_tabs(window: &mut Window) -> Checked {
    const TABS: usize = 5;
    window.add_tabs(TABS)?;
    // The last tab is the active one.
    for tab in (0..TABS).cycle().take(TRIALS) {
        let target = window.in_header(Target::Tab(tab))?;
        window.time("tab-switch", |app| click(app, target));
        release(window.app, target);
        expect("active tab", window.app.workspace().active, tab)?;
        window.show();
    }
    Ok(())
}

/// Three panes, and a tab behind them that keeps printing.
fn drag_dividers(window: &mut Window) -> Checked {
    const PRESSES: usize = 5;
    window.add_tabs(2)?;
    for (axis, tab) in [(Axis::Right, 2), (Axis::Down, 3)] {
        click(window.app, window.in_header(Target::Split(axis))?);
        window.attach(tab);
    }
    window.show();
    expect("panes", window.app.panes().count(), 3)?;
    let line_height = window.app.font.line_height();
    let steps = [16, 32, 16, 0, -16, -32, -16, 0];
    let lines = [1, 3, 1, 0, -1, -3, -1, 0].map(|n| n * line_height);
    for (axis, steps, tab, drag, release) in [
        (
            Axis::Right,
            steps,
            2,
            GROUPS[2].scenes[0],
            GROUPS[2].scenes[1],
        ),
        (
            Axis::Down,
            lines,
            3,
            GROUPS[2].scenes[2],
            GROUPS[2].scenes[3],
        ),
    ] {
        // The pane behind the divider starts where the divider ends.
        let position = |app: &App| {
            let area = app.panes().find(|(i, _)| *i == tab).map(|(_, area)| area);
            area.map(|area| match axis {
                Axis::Right => area.left,
                Axis::Down => area.top,
            })
        };
        let start = position(window.app).ok_or("no pane behind the divider")?;
        let target = Target::PaneResize(axis);
        let middle = (SIZE.0 - (SIZE.0 - window.app.left()) / 4, TOP + 20);
        let grab = match axis {
            Axis::Right => window.find(target, (0..SIZE.0).map(|x| (x, middle.1)))?,
            Axis::Down => window.find(target, (TOP..SIZE.1).map(|y| (middle.0, y)))?,
        };
        let point = |distance| match axis {
            Axis::Right => (grab.0 + distance, grab.1),
            Axis::Down => (grab.0, grab.1 + distance),
        };
        for press in 0..PRESSES {
            click(window.app, grab);
            for (i, distance) in steps.into_iter().enumerate() {
                window.print(0, &line(press * steps.len() + i));
                window.app.handle_wake();
                let (x, y) = point(distance);
                window.time(drag, |app| app.drag(x, y));
                expect("divider", position(window.app), Some(start + distance))?;
            }
            window.time(release, |app| self::release(app, grab));
            // Another movement must not find a pressed button.
            let (x, y) = point(steps[0]);
            window.app.drag(x, y);
            expect("released divider", position(window.app), Some(start))?;
            window.show();
        }
    }
    Ok(())
}

fn toggle_settings(window: &mut Window) -> Checked {
    for _ in 0..TRIALS {
        window.time("settings-open", App::open_settings);
        let app = &window.app;
        expect(
            "settings",
            (app.settings, app.options.is_empty()),
            (true, false),
        )?;
        window.time("settings-close", App::open_settings);
        expect("settings", window.app.settings, false)?;
    }
    Ok(())
}

/// The output of a command. Only the last line has the word that the filter looks for.
fn log(lines: usize) -> String {
    let mut log = "\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07".to_owned();
    for step in 0..lines - 1 {
        // The emoji ends up at different columns, also at the right edge of the window.
        let text = "compiling 更新 module ".repeat(2 + step % 3);
        log += &format!("{step:06} {text}✅ done\r\n");
    }
    log + "needle"
}

/// Run the steps that the window runs in the background, until the filter is up to date.
fn finish_search(app: &mut App, total: usize) -> Checked {
    for _ in 0..10_000 {
        let filter = app.tab().filter.as_ref().ok_or("the filter closed")?;
        if filter.total() == total && !filter.scanning() {
            return Ok(());
        }
        app.handle_wake();
    }
    Err("the search did not finish".into())
}

fn filter(window: &mut Window, scenes: &[&'static str], lines: usize) -> Checked {
    const APPENDED: usize = 10;
    let &[open, search, append, scroll, copy] = scenes else {
        return Err("five scenes".into());
    };
    window.app.tab_mut().term.feed(log(lines).as_bytes());
    window.show();
    let matched = |app: &App| app.tab().filter.as_ref().map(|f| (f.total(), f.matched()));
    let button = window.in_status_bar(Target::Filter)?;
    for trial in 0..TRIALS {
        if trial > 0 {
            window.app.toggle_filter();
            window.show();
        }
        window.time(open, |app| {
            click(app, button);
            finish_search(app, lines)
        })?;
        expect("lines", matched(window.app), Some((lines, lines)))?;
    }
    for trial in 0..TRIALS {
        if trial > 0 {
            for _ in "needle".chars() {
                window.app.write("\x7f");
            }
            finish_search(window.app, lines)?;
            expect("lines", matched(window.app), Some((lines, lines)))?;
            window.show();
        }
        window.time(search, |app| {
            app.write("needle");
            finish_search(app, lines)
        })?;
        expect("matches", matched(window.app), Some((lines, 1)))?;
    }
    let mut total = lines;
    for trial in 1..=TRIALS {
        window.print(0, &("\r\n更新 done".repeat(APPENDED - 1) + "\r\nneedle"));
        total += APPENDED;
        window.time(append, |app| finish_search(app, total))?;
        expect("matches", matched(window.app), Some((total, 1 + trial)))?;
    }
    for _ in "needle".chars() {
        window.app.write("\x7f");
    }
    finish_search(window.app, total)?;
    window.show();
    let point = (SIZE.0 / 2, SIZE.1 / 2);
    let pointer = Pointer {
        logical: point,
        device: point,
    };
    // Leave one end of the log and come back.
    let ends = window.app.filter_rows();
    for trial in 0..TRIALS {
        // One step of the wheel moves three rows.
        let step = if trial % 8 < 4 { -1. } else { 1. };
        let before = window
            .app
            .tab()
            .filter
            .as_ref()
            .map(|f| f.visible_key(ends));
        window.time(scroll, |app| {
            app.wheel_at(pointer, (0., step), false, Default::default());
            finish_search(app, total)
        })?;
        let after = window
            .app
            .tab()
            .filter
            .as_ref()
            .map(|f| f.visible_key(ends));
        if before == after {
            return Err("the filter did not scroll".into());
        }
    }
    let button = window.in_status_bar(Target::Copy(Part::Output))?;
    for _ in 0..TRIALS {
        // The window puts this text on the clipboard. Leave that of the user alone.
        let text = window.time(copy, |app| {
            let action = click(app, button);
            matches!(action, Action::Copy(Part::Output)).then(|| app.copy_part(Part::Output))
        });
        expect("copied lines", text.map(|t| t.lines().count()), Some(total))?;
    }
    Ok(())
}

fn preview_splits(window: &mut Window) -> Checked {
    let right = window.in_header(Target::Split(Axis::Right))?;
    let down = window.in_header(Target::Split(Axis::Down))?;
    let terminal = (SIZE.0 / 2, SIZE.1 / 2);
    for trial in 0..TRIALS {
        for (point, axis, over, output) in [
            (
                right,
                Axis::Right,
                "split-right-hover",
                "split-right-output",
            ),
            (down, Axis::Down, "split-down-hover", "split-down-output"),
        ] {
            window.time(over, |app| hover(app, point));
            expect("hover", window.app.hover, Target::Split(axis))?;
            window.print(0, &line(trial));
            window.time(output, App::handle_wake);
            let term = &window.app.tab().term;
            let last = term.row_text(term.rows() - 1);
            expect(
                "last line",
                last.trim_end(),
                format!("{trial:06} 更新 module done").as_str(),
            )?;
            expect("hover", window.app.hover, Target::Split(axis))?;
        }
        window.time("split-leave", |app| hover(app, terminal));
        expect("hover", window.app.hover, Target::Screen)?;
    }
    Ok(())
}

fn split(window: &mut Window) -> Checked {
    for _ in 0..TRIALS {
        for (axis, scene) in [(Axis::Right, "split-right"), (Axis::Down, "split-down")] {
            let button = window.in_header(Target::Split(axis))?;
            hover(window.app, button);
            window.show();
            window.time(scene, |app| click(app, button));
            release(window.app, button);
            let areas: Vec<_> = window.app.panes().map(|(_, area)| area).collect();
            let &[old, new] = areas.as_slice() else {
                return Err(format!("expected 2 panes, got {}", areas.len()));
            };
            let beside = (new.left > old.left, new.top > old.top);
            let expected = (axis == Axis::Right, axis == Axis::Down);
            expect("new pane is right of or below", beside, expected)?;
            // The new pane has a single tab, so its close button asks before it closes the pane.
            let Action::ConfirmClose(request) = window.app.close(1) else {
                return Err("the pane did not ask to close".into());
            };
            window.app.apply_close(request);
            expect("panes", window.app.panes().count(), 0)?;
            window.show();
        }
    }
    Ok(())
}

fn long_title(window: &mut Window, scene: &'static str, tabs: usize) -> Checked {
    window.add_tabs(tabs)?;
    for (i, tab) in window.app.spaces[0].tabs.iter_mut().enumerate() {
        tab.custom_name = Some(match i {
            0 => format!("作業用🧪{}末尾0", "長いタイトルの確認".repeat(8)),
            _ => format!("S{i}"),
        });
    }
    let first = window.in_header(Target::Tab(0));
    let first = first.or_else(|_| {
        window.app.select_tab(0);
        window.in_header(Target::Tab(0))
    })?;
    click(window.app, first);
    release(window.app, first);
    for _ in 0..TRIALS {
        window.time(scene, |app| app.chrome_dirty = true);
        let full = window.trials.last().is_some_and(|(_, trial)| trial.full);
        expect("full paint", full, true)?;
    }
    expect("active tab", window.app.workspace().active, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the main thread may draw on macOS. The states do not depend on the paint.
    const BITMAP: Bitmap = if cfg!(windows) {
        |app, scenes| platform::draw_updates(app, |app, paint| scenes(app, paint))
    } else {
        |app, scenes| scenes(app, &mut |_| None)
    };

    #[test]
    fn every_operation_reaches_its_expected_state() {
        let cases = run_on(BITMAP);
        let names: Vec<_> = cases.iter().map(|case| case["scene"].as_str()).collect();
        let expected = GROUPS.iter().flat_map(|group| group.scenes);
        assert_eq!(names, expected.map(|name| Some(*name)).collect::<Vec<_>>());
        for case in &cases {
            assert!(case["failed"].is_null(), "{case}");
            assert_eq!(
                (&case["width"], &case["height"]),
                (&json!(1120), &json!(710))
            );
            assert!(case["trials"].as_u64().unwrap() >= 5, "{case}");
            for part in ["operation_ms", "draw_ms", "total_ms"] {
                assert!(case["first"][part].as_f64().unwrap() >= 0., "{case}");
                let repeated = &case["repeated"][part];
                let (p50, max) = (repeated["p50"].as_f64(), repeated["max"].as_f64());
                assert!(p50.unwrap() <= max.unwrap(), "{case}");
            }
        }
        assert!(!running());
    }

    #[test]
    fn a_scene_without_its_expected_state_has_no_values() {
        RUNNING.set(true);
        let cases = measure(
            &Group {
                scenes: &["done", "skipped"],
                run: |window| {
                    window.time("done", |_| ());
                    window.time("done", |_| ());
                    expect("tabs", 1, 2)
                },
            },
            BITMAP,
        );
        for case in &cases {
            assert_eq!(case["failed"], "tabs: expected 2, got 1");
            assert!(case["repeated"].is_null() && case["first"].is_null());
        }
        // A scene that a group forgot is not a fast one.
        let cases = measure(
            &Group {
                scenes: &["done", "skipped"],
                run: |window| {
                    window.time("done", |_| ());
                    window.time("done", |_| ());
                    Ok(())
                },
            },
            BITMAP,
        );
        RUNNING.set(false);
        assert_eq!(cases[0]["trials"], 2);
        assert_eq!(cases[1]["failed"], "too few trials");
    }

    #[test]
    fn the_first_trial_is_kept_apart_from_the_median_and_the_maximum() {
        let trials: Vec<_> = [1, 2, 3, 10]
            .map(|n| Trial {
                operation: Duration::from_millis(n),
                total: Duration::from_millis(2 * n),
                full: true,
            })
            .into();
        assert_eq!(
            spread(&trials, |t| t.operation),
            json!({"p50": 2.5, "max": 10.0})
        );
        assert_eq!(
            trials[3].report(),
            json!({"operation_ms": 10.0, "draw_ms": 10.0, "total_ms": 20.0})
        );
    }
}
