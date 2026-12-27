//! Mouse gestures belong either to the terminal application or to Hayatty.
//! Never forward pointer coordinates from chrome, scrollback or a modal view.
use super::{Action, App, ITEM, Input, PAD, PtyBytes, Tab, Target, panes::Area};
use crate::shell::{MotionReport, REPORT_BYTES};
use hayatty_vt::{MouseEncoding, MouseMode, MouseTracking};
use std::io::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Middle = 1,
    Right = 2,
}

#[derive(Clone, Copy, Default)]
pub struct MouseModifiers {
    pub local: bool,
    pub alt: bool,
    pub control: bool,
}

impl MouseModifiers {
    fn bits(self) -> u8 {
        u8::from(self.alt) * 8 + u8::from(self.control) * 16
    }
}

/// Keep native pixels alongside the logical point used for selection and chrome.
/// Converting a rounded logical point back to pixels loses motion on HiDPI displays.
#[derive(Clone, Copy)]
pub(crate) struct Pointer {
    pub logical: (i32, i32),
    pub device: (i32, i32),
}

#[cfg(any(target_os = "macos", test))]
impl Pointer {
    pub(crate) fn from_points(x: f64, y: f64, scale: f32) -> Self {
        let px = |v: f64| (v * f64::from(scale)).floor() as i32;
        Self {
            logical: (x as i32, y as i32),
            device: (px(x), px(y)),
        }
    }
}

type Cell = (u16, u16);
type Coordinates = (u32, u32);

#[derive(Clone, Copy)]
struct Hit {
    cell: Cell,
    pixel: Coordinates,
}

impl Hit {
    fn coordinates(self, encoding: MouseEncoding) -> Coordinates {
        match encoding {
            MouseEncoding::SgrPixels => self.pixel,
            _ => (self.cell.0.into(), self.cell.1.into()),
        }
    }
}

const MAX_WHEEL_STEPS: usize = 32;

// An idle axis keeps its fraction. Only a reversal on that axis discards it.
fn wheel_total(remainder: f64, delta: f64) -> f64 {
    if delta == 0.0 || remainder.signum() == delta.signum() {
        remainder + delta
    } else {
        delta
    }
}

fn reports_releases_and_wheel(tracking: MouseTracking) -> bool {
    matches!(
        tracking,
        MouseTracking::Buttons | MouseTracking::Drag | MouseTracking::Any
    )
}

#[derive(Default)]
pub(super) struct MouseState {
    pressed: Option<MouseButton>,
    modifiers: u8,
    last: Option<Hit>,
    mode_changed: bool,
    wheel_y: f64,
    // These fit in MouseState's padding. Keep precise input in points so
    // whole points add up to exactly one cell even for odd cell widths.
    wheel_x: f32,
    precise_x: bool,
}

impl MouseState {
    fn wheel_columns(&mut self, dx: f64, precise: bool, width: i32) -> f64 {
        if dx == 0.0 {
            return 0.0;
        }
        if self.precise_x != precise {
            self.precise_x = precise;
            self.wheel_x = 0.0;
        }
        let step = if precise { width as f32 } else { 1.0 };
        let total = wheel_total(f64::from(self.wheel_x), dx) as f32;
        self.wheel_x = if total.is_finite() { total % step } else { 0.0 };
        f64::from(total / step)
    }

    /// The application set its mouse modes again or switched screens. Claude Code and tmux
    /// do so right after a press, so the button stays down until the user lets go of it.
    /// Its release then follows the modes in effect at that time.
    pub(super) fn modes_changed(&mut self) {
        if self.pressed.is_none() {
            self.last = None;
        }
        self.mode_changed = true;
        self.wheel_y = 0.0;
        self.wheel_x = 0.0;
    }

    pub(super) fn finish(self, tab: &Tab) {
        if let Some(shell) = &tab.shell {
            shell.discard_motion();
        }
        if let (Some(button), Some(hit)) = (self.pressed, self.last)
            && reports_releases_and_wheel(tab.term.mouse_mode().tracking)
        {
            report(tab, hit, button as u8 + self.modifiers, true, 1);
        }
    }
}

// Both X10-style encodings add 32. UTF-8 mode uses at most two bytes per value.
fn fits((col, row): Cell, mode: MouseMode) -> bool {
    let limit = match mode.encoding {
        MouseEncoding::Legacy => 223,
        MouseEncoding::Utf8 => 2015,
        MouseEncoding::Urxvt | MouseEncoding::Sgr | MouseEncoding::SgrPixels => return true,
    };
    col <= limit && row <= limit
}

fn encode_mouse_report(
    bytes: &mut [u8; REPORT_BYTES],
    (x, y): Coordinates,
    code: u8,
    release: bool,
    encoding: MouseEncoding,
) -> &[u8] {
    // Only SGR identifies a release by its final byte instead of button 3.
    let button = || 32 + if release { code | 3 } else { code };
    let mut output = &mut bytes[..];
    match encoding {
        MouseEncoding::Legacy => {
            bytes[..6].copy_from_slice(&[27, b'[', b'M', button(), 32 + x as u8, 32 + y as u8]);
            return &bytes[..6];
        }
        MouseEncoding::Utf8 => {
            bytes[..3].copy_from_slice(b"\x1b[M");
            let mut len = 3;
            for value in [u32::from(button()), 32 + x, 32 + y] {
                let ch = char::from_u32(value).unwrap();
                len += ch.encode_utf8(&mut bytes[len..]).len();
            }
            return &bytes[..len];
        }
        MouseEncoding::Urxvt => write!(&mut output, "\x1b[{};{x};{y}M", button()).unwrap(),
        MouseEncoding::Sgr | MouseEncoding::SgrPixels => {
            let end = if release { 'm' } else { 'M' };
            write!(&mut output, "\x1b[<{code};{x};{y}{end}").unwrap();
        }
    }
    let remaining = output.len();
    &bytes[..bytes.len() - remaining]
}

fn report(tab: &Tab, hit: Hit, code: u8, release: bool, count: usize) {
    let mode = tab.term.mouse_mode();
    // The encoding may have changed since the pointer was last seen in a cell.
    if !fits(hit.cell, mode) {
        return;
    }
    let mut bytes = [0; REPORT_BYTES];
    let data = encode_mouse_report(
        &mut bytes,
        hit.coordinates(mode.encoding),
        code,
        release,
        mode.encoding,
    );
    // Bit 5 identifies motion reports. Button and wheel events keep their place in the queue.
    if code & 32 != 0 {
        if let Some(shell) = &tab.shell {
            let len = data.len();
            let _ = shell.send_motion(MotionReport::new(bytes, len));
        }
        return;
    }
    let payload = if count == 1 {
        PtyBytes::copy(data)
    } else {
        PtyBytes::Owned(data.repeat(count))
    };
    tab.send(Input::Write(payload));
}

// A diagonal gesture occupies one queue entry, with the vertical reports first.
fn report_wheel(tab: &Tab, hit: Hit, mods: MouseModifiers, x: f64, y: f64) {
    let rows = (y.abs() as usize).min(MAX_WHEEL_STEPS);
    let cols = (x.abs() as usize).min(MAX_WHEEL_STEPS - rows);
    let vertical = if y > 0.0 { 64 } else { 65 } + mods.bits();
    let horizontal = if x > 0.0 { 66 } else { 67 } + mods.bits();
    match (rows, cols) {
        (0, 0) => return,
        (0, _) => return report(tab, hit, horizontal, false, cols),
        (_, 0) => return report(tab, hit, vertical, false, rows),
        _ => {}
    }
    let encoding = tab.term.mouse_mode().encoding;
    let coords = hit.coordinates(encoding);
    let mut v = [0; REPORT_BYTES];
    let mut h = [0; REPORT_BYTES];
    let up_down = encode_mouse_report(&mut v, coords, vertical, false, encoding);
    let left_right = encode_mouse_report(&mut h, coords, horizontal, false, encoding);
    let len = rows * up_down.len() + cols * left_right.len();
    let mut packet = if len <= PtyBytes::INLINE {
        PtyBytes::default()
    } else {
        PtyBytes::Owned(Vec::with_capacity(len))
    };
    for (count, data) in [(rows, up_down), (cols, left_right)] {
        for _ in 0..count {
            packet.append(data);
        }
    }
    tab.send(Input::Write(packet));
}

impl App {
    pub(crate) fn mouse_status(&self) -> Option<&'static str> {
        let tab = self.tab();
        let mode = tab.term.mouse_mode().tracking;
        if !self.mouse_enabled
            || self.searching()
            || mode == MouseTracking::Off
            || tab.shell.is_none()
            || tab.filter.is_some()
            || !tab.history.rows.is_empty()
        {
            return None;
        }
        Some(if tab.mouse_paused {
            tr!("マウス停止中", "Mouse off")
        } else if mode == MouseTracking::Any && self.mouse_motion_enabled {
            tr!("移動も送信中", "All motion")
        } else {
            tr!("マウス送信中", "Mouse on")
        })
    }

    fn terminal_mouse_cell(&self, x: i32, y: i32) -> Option<Cell> {
        self.mouse_cell_in(self.tab(), self.pane_area(), x, y)
    }

    fn mouse_cell_in(&self, tab: &Tab, area: Area, x: i32, y: i32) -> Option<Cell> {
        if !self.mouse_enabled
            || tab.mouse_paused
            || tab.shell.is_none()
            || !tab.history.rows.is_empty()
            || !self.terminal_input_active()
            || !self.marked.is_empty()
            || self.presentation.hidden
            || self.selecting
        {
            return None;
        }
        let left = area.left + PAD;
        if !(left..area.left + area.width - PAD).contains(&x) || !area.contains(x, y) {
            return None;
        }
        // Selection rounds to a boundary. Mouse reports use the cell under the pointer.
        let col = ((x - left) / self.font.cell_width()) as usize + 1;
        let row = ((y - area.top) / self.font.line_height()) as usize + 1;
        if col > tab.term.cols() || row > tab.term.rows() {
            return None;
        }
        Some((col as u16, row as u16))
    }

    fn mouse_hit(&self, pointer: Pointer, dragging: bool) -> Option<Hit> {
        self.mouse_hit_in(self.tab(), self.pane_area(), pointer, dragging)
    }

    fn mouse_hit_in(&self, tab: &Tab, area: Area, pointer: Pointer, dragging: bool) -> Option<Hit> {
        let (mut x, y) = pointer.logical;
        let mode = tab.term.mouse_mode();
        if mode.tracking == MouseTracking::Off {
            return None;
        }
        let pixels = mode.encoding == MouseEncoding::SgrPixels;
        // A drag can switch to pixel reports and end outside the grid. Keep both
        // coordinates of its last valid position until the button goes up.
        let mut pixel = (0, 0);
        if pixels || dragging {
            let left = area.left + PAD;
            let px = |n: i32| (n as f32 * self.display_scale()).round() as i32;
            let (w, h) = tab.term.reply_config().grid_px;
            let dx = pointer.device.0.saturating_sub(px(left));
            let dy = pointer
                .device
                .1
                .saturating_sub(self.row_grid().device(area.top));
            if pixels {
                if dx as u32 >= w || dy as u32 >= h {
                    return None;
                }
                // The first rounded device pixel may lie just before the logical edge.
                x = x.max(left);
            }
            pixel = ((dx.max(0) as u32 + 1).min(w), (dy.max(0) as u32 + 1).min(h));
        }
        let cell = self
            .mouse_cell_in(tab, area, x, y)
            .filter(|&cell| fits(cell, mode))?;
        Some(Hit { cell, pixel })
    }

    #[cfg(windows)]
    pub fn mouse_activation_click(&self, pointer: Pointer) -> bool {
        self.mouse_hit(pointer, false).is_some()
    }

    pub fn mouse_down_at(
        &mut self,
        pointer: Pointer,
        button: MouseButton,
        mods: MouseModifiers,
    ) -> bool {
        if self.mouse.pressed.is_some() {
            return true;
        }
        if mods.local || !self.focused {
            return false;
        }
        let Some(hit) = self.mouse_hit(pointer, true) else {
            return false;
        };
        let cell = hit.cell;
        if button == MouseButton::Left
            && mods.bits() == 0
            && self.display_images().is_some()
            && let Some(click) =
                crate::paint::image_click(self, usize::from(cell.0 - 1), usize::from(cell.1 - 1))
        {
            // The application may send the original only after receiving the click.
            // Leave the current fit alone when the user clicks again to collapse it.
            if !self
                .tab()
                .image_click
                .as_ref()
                .is_some_and(|previous| previous.showing(&click))
            {
                self.tab_mut().image_click = Some(Box::new(click));
            }
        }
        self.mouse.pressed = Some(button);
        self.mouse.last = Some(hit);
        self.mouse.mode_changed = false;
        self.mouse.modifiers = mods.bits();
        // Keep the actual modifiers in case the application changes modes before release.
        let mut code = button as u8;
        if self.tab().term.mouse_mode().tracking != MouseTracking::X10 {
            code += self.mouse.modifiers;
        }
        report(self.tab(), hit, code, false, 1);
        true
    }

    /// Called only when the terminal application did not take the press.
    pub fn local_right_click(&mut self, x: i32, y: i32, mods: MouseModifiers) -> Action {
        if mods.local || mods.alt || mods.control || self.hit(x, y) != Target::Screen {
            self.context(x, y);
            return Action::None;
        }
        if self.split_view() && !self.pane_area().contains(x, y) {
            return Action::None;
        }
        self.cancel_reorder();
        let tab = self.tab();
        // A mouse report can be suppressed in scrollback or outside the grid.
        // Never turn such a click into terminal input.
        if !self.focused
            || self.presentation.hidden
            || self.selecting
            || !self.marked.is_empty()
            || !self.terminal_input_active()
            || tab.shell.as_ref().is_none_or(|shell| shell.is_log())
            || (self.mouse_enabled
                && !tab.mouse_paused
                && tab.term.mouse_mode().tracking != MouseTracking::Off)
        {
            return Action::None;
        }
        Action::Paste
    }

    pub fn mouse_up_at(&mut self, pointer: Pointer, button: MouseButton) -> bool {
        if self.mouse.pressed != Some(button) {
            return false;
        }
        // A drag may end outside the terminal. Finish at the last valid position in that case.
        if let Some(hit) = self.mouse_hit(pointer, true) {
            self.mouse.last = Some(hit);
        }
        self.mouse.pressed = None;
        if self.focused
            && reports_releases_and_wheel(self.tab().term.mouse_mode().tracking)
            && let Some(hit) = self.mouse.last
        {
            report(
                self.tab(),
                hit,
                button as u8 + self.mouse.modifiers,
                true,
                1,
            );
        }
        true
    }

    pub fn reporting_drag(&self) -> bool {
        self.mouse.pressed.is_some()
    }

    pub fn wants_hover(&self) -> bool {
        self.mouse_motion_enabled
            && self.mouse_enabled
            && self.focused
            && self.tab().term.mouse_mode().tracking == MouseTracking::Any
    }

    pub fn mouse_moved_at(&mut self, pointer: Pointer, mods: MouseModifiers) {
        let mode = self.tab().term.mouse_mode();
        let tracking = mode.tracking;
        if !matches!(tracking, MouseTracking::Drag | MouseTracking::Any) || !self.focused {
            return;
        }
        let button = match self.mouse.pressed {
            Some(button) => button as u8,
            None if tracking == MouseTracking::Any && self.mouse_motion_enabled && !mods.local => 3,
            None => return,
        };
        let Some(hit) = self.mouse_hit(pointer, self.mouse.pressed.is_some()) else {
            return;
        };
        let previous = self.mouse.last.replace(hit);
        if !std::mem::take(&mut self.mouse.mode_changed)
            && previous.is_some_and(|last| {
                last.coordinates(mode.encoding) == hit.coordinates(mode.encoding)
            })
        {
            return;
        }
        report(self.tab(), hit, 32 + button + mods.bits(), false, 1);
    }

    /// Whether anything in the window changed. Reports to the application don't count.
    pub fn wheel_at(
        &mut self,
        pointer: Pointer,
        (dx, dy): (f64, f64),
        precise: bool,
        mods: MouseModifiers,
    ) -> bool {
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        if self.reorder.is_some() || self.grid_picker.is_some() || (dx == 0.0 && dy == 0.0) {
            return false;
        }
        let (x, y) = pointer.logical;
        let side = x < self.left();
        let active = self.focused && !mods.local;
        if dy == 0.0 && (!active || side || !self.mouse_enabled) {
            self.mouse.wheel_x = 0.0;
            return false;
        }
        if self.split_view()
            && !side
            && self.whole_area().contains(x, y)
            && !self.pane_area().contains(x, y)
        {
            // Horizontal input has no local action. Don't activate a pane
            // just to discard the event.
            if dy == 0.0
                && !self.panes().any(|(i, area)| {
                    let tab = &self.workspace().tabs[i];
                    area.contains(x, y)
                        && reports_releases_and_wheel(tab.term.mouse_mode().tracking)
                        && tab.filter.is_none()
                        && self.mouse_hit_in(tab, area, pointer, false).is_some()
                })
            {
                return false;
            }
            if !self.focus_pane(x, y) {
                return false;
            }
            self.wheel_at(pointer, (dx, dy), precise, mods);
            return true;
        }
        let units = if precise {
            dy / f64::from(if side { ITEM } else { self.font.line_height() })
        } else {
            dy
        };
        let term = &self.tab().term;
        let tracking = term.mouse_mode().tracking;
        let arrows = term.modes().alternate_scroll
            && term.alternate_screen()
            && tracking == MouseTracking::Off;
        // Local scrolling ends a drag. Keep X10's pending press until its matching button-up.
        if active && tracking == MouseTracking::X10 && self.mouse.pressed.is_some() && !side {
            return false;
        }
        let target = if active && reports_releases_and_wheel(tracking) {
            self.mouse_hit(pointer, false)
        } else {
            None
        };
        if let Some(hit) = target {
            self.wheel_remainder = 0.0;
            let horizontal = self
                .mouse
                .wheel_columns(dx, precise, self.font.cell_width());
            let vertical = wheel_total(self.mouse.wheel_y, units);
            self.mouse.wheel_y = vertical.fract();
            report_wheel(self.tab(), hit, mods, horizontal, vertical);
            return false;
        }
        self.mouse.wheel_x = 0.0;
        if dy == 0.0 {
            return false;
        }
        if active && arrows && self.terminal_mouse_cell(x, y).is_some() {
            self.wheel_remainder = 0.0;
            let total = wheel_total(self.mouse.wheel_y, units);
            self.mouse.wheel_y = total.fract();
            let count = total.abs().min(MAX_WHEEL_STEPS as f64) as usize;
            if count > 0 {
                // One queue entry per event. Up to five steps fit inline in PtyBytes.
                let key = self.cursor_key(if total > 0.0 { b'A' } else { b'B' });
                let mut packet = [0; 3 * MAX_WHEEL_STEPS];
                let data = &mut packet[..count * key.len()];
                for step in data.chunks_exact_mut(key.len()) {
                    step.copy_from_slice(&key);
                }
                return self.write(data);
            }
            return false;
        }
        self.mouse.wheel_y = 0.0;
        self.wheel(side, if precise || side { units } else { units * 3.0 })
    }

    pub(super) fn stop_mouse(&mut self) {
        let previous = std::mem::take(&mut self.mouse);
        if previous.last.is_some() {
            previous.finish(self.tab());
        }
    }
}

// Test events at whole logical positions, including synthetic UI scenes.
#[cfg(test)]
impl App {
    pub(crate) fn send_test_pixel_drag(&mut self) {
        self.mouse_enabled = true;
        self.grid_metrics().apply(&mut self.tab_mut().term);
        self.tab_mut().term.feed(b"\x1b[?1002;1006;1016h");
        let x = self.left() + PAD + 9;
        let y = self.pane_area().top + 19;
        assert!(self.mouse_down(x, y, MouseButton::Left, MouseModifiers::default()));
        self.mouse_moved(x + 1, y, MouseModifiers::default());
        assert!(self.mouse_up(x + 1, y, MouseButton::Left));
    }

    fn test_pointer(&self, x: i32, y: i32) -> Pointer {
        Pointer {
            logical: (x, y),
            device: (
                (x as f32 * self.display_scale()).round() as i32,
                self.row_grid().device(y),
            ),
        }
    }

    pub fn mouse_down(
        &mut self,
        x: i32,
        y: i32,
        button: MouseButton,
        mods: MouseModifiers,
    ) -> bool {
        self.mouse_down_at(self.test_pointer(x, y), button, mods)
    }
    pub fn mouse_up(&mut self, x: i32, y: i32, button: MouseButton) -> bool {
        self.mouse_up_at(self.test_pointer(x, y), button)
    }
    fn mouse_moved(&mut self, x: i32, y: i32, mods: MouseModifiers) {
        self.mouse_moved_at(self.test_pointer(x, y), mods);
    }
    pub fn pointer_wheel(
        &mut self,
        x: i32,
        y: i32,
        dy: f64,
        precise: bool,
        mods: MouseModifiers,
    ) -> bool {
        self.wheel_at(self.test_pointer(x, y), (0., dy), precise, mods)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        App, Input,
        MouseButton::{Left, Middle, Right},
        MouseEncoding, MouseModifiers, PAD, PtyBytes, encode_mouse_report,
    };
    use crate::app::{Action, BOTTOM, TOP};
    use crate::shell::{Output, Shell};
    use std::sync::mpsc::{self, Receiver, Sender};

    fn mouse_app(modes: &[u8]) -> (App, Receiver<Input>, Sender<Output>) {
        let mut app = crate::app::tests::app();
        let (input, keys) = mpsc::channel();
        let (events, output) = mpsc::channel();
        app.tab_mut().shell = Some(Shell::mock(input, output));
        app.mouse_enabled = true;
        app.mouse_motion_enabled = false;
        app.select_tab(1);
        app.grid_metrics().apply(&mut app.tab_mut().term);
        app.tab_mut().term.feed(modes);
        (app, keys, events)
    }

    fn check_bytes(keys: &Receiver<Input>, expected: &[u8]) {
        match keys.try_recv().unwrap() {
            Input::Write(bytes) => {
                assert_eq!(bytes.as_slice(), expected);
                if expected.len() <= PtyBytes::INLINE {
                    assert!(matches!(bytes, PtyBytes::Inline { .. }));
                }
            }
            Input::Motion(motion) => {
                let report = motion.take().expect("pending position");
                assert_eq!(report.as_slice(), expected);
            }
            _ => panic!("unexpected command"),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn middle_click_targets_the_clicked_pane() {
        let (mut a, left, _) = mouse_app(b"\x1b[?1000;1006h");
        let left_id = a.tab().id;
        let pointer = a.test_pointer(a.left() + PAD, TOP);
        assert!(a.pane_key('d', false));
        assert_ne!(a.tab().id, left_id);
        assert!(
            left.try_iter()
                .all(|input| matches!(input, Input::Resize(..)))
        );
        let (input, right) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, mpsc::channel().1));
        a.tab_mut().term.feed(b"\x1b[?1000;1006h");

        let app = std::cell::RefCell::new(a);
        for changed in [true, false] {
            let mut redrawn = false;
            crate::platform::middle_mouse_down(&app, pointer, MouseModifiers::default(), || {
                assert_eq!(app.borrow().tab().id, left_id);
                assert!(left.try_recv().is_err());
                redrawn = true;
            });
            assert_eq!(app.borrow().tab().id, left_id);
            assert_eq!(redrawn, changed);
            check_bytes(&left, b"\x1b[<1;1;1M");
            assert!(left.try_recv().is_err());
            assert!(app.borrow_mut().mouse_up_at(pointer, Middle));
            check_bytes(&left, b"\x1b[<1;1;1m");
            assert!(left.try_recv().is_err());
            assert!(right.try_recv().is_err());
        }
    }

    #[test]
    fn right_click_targets_the_clicked_pane_and_skips_the_divider() {
        let (mut a, _keys, _events) = mouse_app(b"");
        let mods = MouseModifiers::default();
        let original = a.tab().id;
        a.pane_key('d', false);
        let divider = a.dividers().next().unwrap();
        assert_eq!(a.local_right_click(divider.left, TOP, mods), Action::None);
        let x = a.left() + PAD;
        assert!(a.focus_pane(x, TOP));
        assert!(!a.mouse_down(x, TOP, Right, mods));
        assert_eq!(a.local_right_click(x, TOP, mods), Action::Paste);
        assert_eq!(a.tab().id, original);
    }

    #[test]
    fn right_click_pastes_once_even_over_output_and_shift_opens_the_menu() {
        let (mut a, keys, _) = mouse_app(
            b"\x1b]133;A\x07> \x1b]133;B\x07echo test\r\n\x1b]133;C\x07test\r\n\x1b]133;D;0\x07",
        );
        let x = a.left() + PAD;
        let y = TOP + a.font.line_height();
        let mods = MouseModifiers::default();
        for row in [y, y + a.font.line_height() * 2] {
            assert!(!a.mouse_down(x, row, Right, mods));
            assert_eq!(a.local_right_click(x, row, mods), Action::Paste);
            assert!(!a.mouse_up(x, row, Right));
            assert!(a.menu.is_none());
        }
        let shift = MouseModifiers {
            local: true,
            ..mods
        };
        assert_eq!(a.local_right_click(x, y, shift), Action::None);
        assert!(a.menu.is_some());
        assert_eq!(a.local_right_click(x, y, mods), Action::None);
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn right_click_never_pastes_into_an_inactive_terminal() {
        let (mut a, keys, _) = mouse_app(b"");
        let x = a.left() + PAD;
        let click = |a: &mut App| a.local_right_click(x, TOP, MouseModifiers::default());
        a.marked = "変換中".into();
        assert_eq!(click(&mut a), Action::None);
        a.marked.clear();
        a.open_settings();
        assert_eq!(click(&mut a), Action::None);
        a.open_settings();
        a.toggle_history_search();
        assert_eq!(click(&mut a), Action::None);
        a.close_search();
        a.set_focused(false);
        assert_eq!(click(&mut a), Action::None);
        a.set_focused(true);
        assert_eq!(click(&mut a), Action::Paste);
        a.tab_mut().term.feed(b"\x1b[?1000;1006h");
        assert!(a.mouse_down(x, TOP, Right, MouseModifiers::default()));
        assert!(a.mouse_up(x, TOP, Right));
        check_bytes(&keys, b"\x1b[<2;1;1M");
        check_bytes(&keys, b"\x1b[<2;1;1m");
        assert!(!a.mouse_down(x - 1, TOP, Right, MouseModifiers::default()));
        assert_eq!(
            a.local_right_click(x - 1, TOP, MouseModifiers::default()),
            Action::None
        );
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn x10_reports_only_button_presses_without_modifiers() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?9h");
        let x = a.left() + PAD;
        let mods = MouseModifiers {
            alt: true,
            control: true,
            local: false,
        };
        a.mouse_motion_enabled = true;
        assert!(!a.wants_hover());
        for button in [Left, Middle, Right] {
            assert!(a.mouse_down(x, TOP, button, mods));
            check_bytes(&keys, &[27, b'[', b'M', 32 + button as u8, 33, 33]);
            a.mouse_moved(x + a.font.cell_width(), TOP, mods);
            assert!(a.mouse_up(x, TOP, button));
            a.mouse_moved(x, TOP, mods);
            a.pointer_wheel(x, TOP, 1.0, false, mods);
            assert!(keys.try_recv().is_err());
        }

        assert!(a.mouse_down(x, TOP, Right, mods));
        check_bytes(&keys, b"\x1b[M\"!!");
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.tab_mut().term.feed(b"\x1b[?1002;1006h");
        assert!(a.mouse_up(x, TOP, Right));
        check_bytes(&keys, b"\x1b[<26;1;1m");

        a.tab_mut().term.feed(b"\x1b[?9;1007;1049h");
        a.pointer_wheel(x, TOP, -1.0, false, mods);
        assert!(a.mouse_down(x, TOP, Middle, mods));
        check_bytes(&keys, b"\x1b[<1;1;1M");
        a.set_focused(false);
        assert!(!a.reporting_drag());
        assert!(!a.mouse_up(x, TOP, Middle));
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn x10_right_click_stays_with_the_pane_until_tracking_stops() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?9h");
        let mods = MouseModifiers::default();
        let x = a.left() + PAD;
        assert!(a.pane_key('d', false));
        assert!(a.focus_pane(x, TOP));
        assert!(
            keys.try_iter()
                .all(|input| matches!(input, Input::Resize(..)))
        );
        assert!(a.mouse_down(x, TOP, Right, mods));
        check_bytes(&keys, b"\x1b[M\"!!");
        assert!(!a.focus_pane(a.width - PAD - 1, TOP));
        assert!(a.mouse_up(-1, -1, Right));
        assert!(!a.mouse_down(x - 1, TOP, Right, mods));
        assert_eq!(a.local_right_click(x - 1, TOP, mods), Action::None);
        a.tab_mut().mouse_paused = true;
        assert!(!a.mouse_down(x, TOP, Right, mods));
        a.tab_mut().mouse_paused = false;
        a.mouse_enabled = false;
        assert!(!a.mouse_down(x, TOP, Right, mods));
        a.mouse_enabled = true;
        a.tab_mut().term.feed(b"\x1b[?9l");
        assert!(!a.mouse_down(x, TOP, Right, mods));
        assert_eq!(a.local_right_click(x, TOP, mods), Action::Paste);
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn buttons_use_one_based_cells_even_at_cell_edges_and_release_outside() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1000;1006h");
        let x = a.left() + PAD;
        let w = a.font.cell_width();
        let h = a.font.line_height();
        let mods = MouseModifiers {
            alt: true,
            control: true,
            local: false,
        };
        for button in [Left, Middle, Right] {
            assert!(a.mouse_down(x + w - 1, TOP + h - 1, button, mods));
            let code = 24 + button as u8;
            check_bytes(&keys, format!("\x1b[<{code};1;1M").as_bytes());
            a.mouse_moved(x + w, TOP + h, mods);
            assert!(keys.try_recv().is_err());
            assert!(a.mouse_up(x + w, TOP + h, button));
            check_bytes(&keys, format!("\x1b[<{code};2;2m").as_bytes());
        }
        assert!(a.mouse_down(x, TOP, Right, mods));
        assert!(a.mouse_up(-500, -500, Right));
        check_bytes(&keys, b"\x1b[<26;1;1M");
        check_bytes(&keys, b"\x1b[<26;1;1m");
        assert!(!a.mouse_up(x, TOP, Right));
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn pixel_drag_keeps_subcell_motion_and_orders_pending_input() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1002;1006;1016h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x + 9, TOP + 19, Left, mods));
        check_bytes(&keys, b"\x1b[<0;10;20M");
        a.mouse_moved(x + 10, TOP + 19, mods);
        check_bytes(&keys, b"\x1b[<32;11;20M");
        a.mouse_moved(x + 10, TOP + 19, mods);
        assert!(keys.try_recv().is_err());
        assert!(a.mouse_up(x + 10, TOP + 19, Left));
        check_bytes(&keys, b"\x1b[<0;11;20m");
        a.pointer_wheel(x + 10, TOP + 19, 1., false, mods);
        check_bytes(&keys, b"\x1b[<64;11;20M");
        assert!(a.mouse_down(x, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[<0;1;1M");
        for n in 0..10_000 {
            a.mouse_moved(x + n % 4, TOP, mods);
        }
        a.write(b"k");
        a.mouse_moved(x + 1, TOP, mods);
        assert!(a.mouse_up(-1, -1, Left));
        check_bytes(&keys, b"\x1b[<32;4;1M");
        check_bytes(&keys, b"k");
        check_bytes(&keys, b"\x1b[<32;2;1M");
        check_bytes(&keys, b"\x1b[<0;2;1m");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn pixel_drag_keeps_four_digit_reports_inline_before_and_after_coalescing() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1002;1006;1016h");
        a.resize(1600, 1300);
        assert!(
            keys.try_iter()
                .all(|input| matches!(input, Input::Resize(..)))
        );
        let x = a.left() + PAD;
        let y = TOP + 999;
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x, y, Left, mods));
        check_bytes(&keys, b"\x1b[<0;1;1000M");
        let check_motion = |expected: &[u8]| {
            let Input::Motion(motion) = keys.try_recv().unwrap() else {
                panic!("missing motion");
            };
            let report = motion.take().unwrap();
            assert_eq!(report.as_slice(), expected);
            let start = std::ptr::from_ref(&report).addr();
            let storage = start..start + size_of_val(&report);
            assert!(storage.contains(&report.as_slice().as_ptr().addr()));
        };
        a.mouse_moved(x + 998, y, mods);
        check_motion(b"\x1b[<32;999;1000M");
        a.mouse_moved(x + 999, y, mods);
        check_motion(b"\x1b[<32;1000;1000M");
        a.mouse_moved(x + 998, y, mods);
        a.mouse_moved(x + 999, y, mods);
        a.mouse_moved(x + 1000, y, mods);
        assert!(a.mouse_up(x + 1000, y, Left));
        check_motion(b"\x1b[<32;1001;1000M");
        check_bytes(&keys, b"\x1b[<0;1001;1000m");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn pixel_reports_keep_native_precision_and_stay_inside_the_reported_grid() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1003;1016h");
        let mods = MouseModifiers::default();
        for scale in [1.25, 1.5, 2.0] {
            a.set_display_scale(scale);
            assert!(
                keys.try_iter()
                    .all(|input| matches!(input, Input::Resize(..)))
            );
            let x = a.left() + PAD;
            let mut point = a.test_pointer(x, TOP);
            a.mouse_motion_enabled = false;
            a.mouse_moved_at(point, mods);
            assert!(keys.try_recv().is_err());
            a.mouse_motion_enabled = true;
            a.mouse_moved_at(point, mods);
            check_bytes(&keys, b"\x1b[<35;1;1M");
            point.device.0 += 1;
            point.device.1 += 1;
            if scale == 2.0 {
                let retina =
                    super::Pointer::from_points(f64::from(x) + 0.5, f64::from(TOP) + 0.5, scale);
                assert_eq!(retina.logical, point.logical);
                assert_eq!(retina.device, point.device);
            }
            a.mouse_moved_at(point, mods);
            check_bytes(&keys, b"\x1b[<35;2;2M");
            let (w, h) = a.tab().term.reply_config().grid_px;
            let mut edge = a.test_pointer(x, TOP);
            edge.device.0 += w as i32 - 1;
            edge.device.1 += h as i32 - 1;
            edge.logical = (
                x + a.tab().term.cols() as i32 * a.font.cell_width() - 1,
                a.grid_bottom() - 1,
            );
            a.mouse_moved_at(edge, mods);
            check_bytes(&keys, format!("\x1b[<35;{w};{h}M").as_bytes());
            edge.device.0 += 1;
            assert!(!a.mouse_down_at(edge, Left, mods));
            a.tab_mut().mouse_paused = true;
            assert!(!a.mouse_down_at(point, Left, mods));
            a.tab_mut().mouse_paused = false;
            assert!(keys.try_recv().is_err());
        }
    }

    #[test]
    fn pixel_positions_start_in_the_clicked_pane_even_after_a_wheel_switch() {
        let (mut a, _, _) = mouse_app(b"");
        a.set_display_scale(1.25);
        crate::app::tests::grid(&mut a, 150, 40);
        assert!(a.pane_key('d', false));
        assert!(a.pane_key('d', true));
        let area = a.pane_area();
        assert!(area.left > a.left() && area.top > TOP);
        let (input, keys) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, mpsc::channel().1));
        a.tab_mut().term.feed(b"\x1b[?1002;1016h");
        let mut pointer = a.test_pointer(area.left + PAD, area.top);
        let mods = MouseModifiers::default();
        assert!(a.mouse_down_at(pointer, Left, mods));
        check_bytes(&keys, b"\x1b[<0;1;1M");
        pointer.device.0 += 1;
        assert!(a.mouse_up_at(pointer, Left));
        check_bytes(&keys, b"\x1b[<0;2;1m");
        assert!(a.focus_pane(a.left() + PAD, TOP));
        assert!(a.wheel_at(pointer, (0., 1.), false, mods));
        check_bytes(&keys, b"\x1b[<64;2;1M");
        let divider = a.dividers().next().unwrap();
        let edge = a.test_pointer(divider.left, divider.top);
        assert!(!a.wheel_at(edge, (1., 0.), false, mods));
        let inactive = a.test_pointer(a.left() + PAD, TOP);
        assert!(!a.wheel_at(inactive, (1., 0.), false, mods));
        assert!(keys.try_recv().is_err());
        assert!(a.focus_pane(a.left() + PAD, TOP));
        assert!(a.wheel_at(pointer, (-1., 0.), false, mods));
        check_bytes(&keys, b"\x1b[<67;2;1M");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn outside_release_uses_the_new_encoding_of_the_last_valid_position() {
        let (mut a, keys, events) = mouse_app(b"\x1b[?1002;1006h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[<0;1;1M");
        a.mouse_moved(x + 1, TOP, mods);
        assert!(keys.try_recv().is_err());
        events.send(Output::from_bytes(b"\x1b[?1016h")).unwrap();
        a.sync_output();
        assert!(a.mouse_up(-1, -1, Left));
        check_bytes(&keys, b"\x1b[<0;2;1m");
        assert!(a.mouse_down(x + 2, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[<0;3;1M");
        a.mouse_moved(x + 3, TOP, mods);
        events.send(Output::from_bytes(b"\x1b[?1006h")).unwrap();
        a.sync_output();
        assert!(matches!(keys.try_recv(), Ok(Input::Motion(motion)) if motion.take().is_none()));
        a.mouse_moved(x + 3, TOP, mods);
        check_bytes(&keys, b"\x1b[<32;1;1M");
        assert!(a.mouse_up(-1, -1, Left));
        check_bytes(&keys, b"\x1b[<0;1;1m");
    }

    #[test]
    fn dragging_reports_cell_changes_and_preserves_input_order_under_backpressure() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1002;1006h");
        let x = a.left() + PAD;
        let w = a.font.cell_width();
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x, TOP, Middle, mods));
        check_bytes(&keys, b"\x1b[<1;1;1M");
        for n in 0..10_000 {
            a.mouse_moved(x + n % w, TOP, mods);
        }
        assert!(keys.try_recv().is_err());
        for n in 0..10_000 {
            a.mouse_moved(x + (n % 10) * w, TOP, mods);
        }
        a.write(b"k");
        a.mouse_moved(x, TOP, mods);
        a.mouse_moved(x + w * 2, TOP, mods);
        assert!(a.mouse_up(-1, -1, Middle));
        check_bytes(&keys, b"\x1b[<33;10;1M");
        check_bytes(&keys, b"k");
        check_bytes(&keys, b"\x1b[<33;3;1M");
        check_bytes(&keys, b"\x1b[<1;3;1m");
        a.mouse_moved(x + w, TOP, mods);
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn motion_requires_opt_in_and_a_focused_visible_terminal() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1003;1006h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        assert_eq!(a.mouse_status(), Some("マウス送信中"));
        assert!(!a.wants_hover());
        a.mouse_moved(x, TOP, mods);
        assert!(keys.try_recv().is_err());
        a.mouse_motion_enabled = true;
        assert!(a.wants_hover());
        assert_eq!(a.mouse_status(), Some("移動も送信中"));
        a.mouse_moved(x, TOP, mods);
        check_bytes(&keys, b"\x1b[<35;1;1M");
        a.mouse_moved(x, TOP, mods);
        assert!(keys.try_recv().is_err());
        let other = x + a.font.cell_width();
        a.mouse_moved(
            other,
            TOP,
            MouseModifiers {
                local: true,
                ..mods
            },
        );
        a.set_focused(false);
        assert!(!a.wants_hover());
        a.mouse_moved(other, TOP, mods);
        assert!(!a.mouse_down(other, TOP, Left, mods));
        a.set_focused(true);
        a.change_visibility(false);
        a.mouse_moved(other, TOP, mods);
        a.change_visibility(true);
        assert!(keys.try_recv().is_err());
        a.mouse_moved(other, TOP, mods);
        check_bytes(&keys, b"\x1b[<35;2;1M");
        a.mouse_moved(x, TOP, mods);
        check_bytes(&keys, b"\x1b[<35;1;1M");
    }

    #[test]
    fn focus_loss_discards_queued_motion_and_releases_the_original_button() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1002;1006h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x, TOP, Left, mods));
        assert!(a.mouse_down(x, TOP, Right, mods));
        assert!(!a.mouse_up(x, TOP, Right));
        assert!(a.reporting_drag());
        a.mouse_moved(x + a.font.cell_width(), TOP, mods);
        a.set_focused(false);
        check_bytes(&keys, b"\x1b[<0;1;1M");
        assert!(matches!(keys.try_recv(), Ok(Input::Motion(motion)) if motion.take().is_none()));
        check_bytes(&keys, b"\x1b[<0;2;1m");
        assert!(!a.reporting_drag());
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn bottom_padding_is_outside_the_last_row() {
        use crate::app::Target;

        let (mut a, _keys, _) = mouse_app(b"\x1b[?1000;1006h");
        a.resize(1000, 600);
        let x = a.left() + PAD;
        let rows = a.tab().term.rows() as i32;
        let bottom = TOP + rows * a.font.line_height();
        assert!(a.height - BOTTOM - bottom >= 24);
        assert_eq!(a.hit(x, bottom - 1), Target::Screen);
        assert_eq!(a.terminal_mouse_cell(x, bottom - 1), Some((1, rows as u16)));
        for y in [bottom, a.height - BOTTOM - 1] {
            assert_eq!(a.hit(x, y), Target::None);
            assert_eq!(a.terminal_mouse_cell(x, y), None);
            a.click(x, y);
            assert!(!a.selecting);
        }
    }

    #[test]
    fn shift_keeps_multi_clicks_local_during_mouse_reporting() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1000;1006halpha beta");
        let x = a.left() + PAD;
        let local = MouseModifiers {
            local: true,
            ..Default::default()
        };
        for clicks in 1..=3 {
            assert!(a.mouse_down(x, TOP, Left, Default::default()));
            assert!(a.mouse_up(x, TOP, Left));
            check_bytes(&keys, b"\x1b[<0;1;1M");
            check_bytes(&keys, b"\x1b[<0;1;1m");
            assert!(!a.mouse_down(x, TOP, Left, local));
            a.click_count(x, TOP, clicks);
            assert!(!a.mouse_up(x, TOP, Left));
            a.finish_selection();
            assert!(keys.try_recv().is_err());
            if clicks > 1 {
                assert_eq!(a.copy(), if clicks == 2 { "alpha" } else { "alpha beta" });
            }
        }
    }

    #[test]
    fn local_selection_chrome_modals_and_history_are_never_forwarded() {
        for modes in [
            b"\x1b[?9h".as_slice(),
            b"\x1b[?1003;1005h",
            b"\x1b[?1003;1006h",
            b"\x1b[?1003;1015h",
            b"\x1b[?1003;1016h",
        ] {
            local_input_stays_local(modes);
        }
    }

    fn local_input_stays_local(modes: &[u8]) {
        let (mut a, keys, _) = mouse_app(modes);
        a.mouse_motion_enabled = true;
        a.copy_on_select = true;
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        let local = MouseModifiers {
            local: true,
            ..mods
        };
        for (u, v) in [
            (0, TOP),
            (x - 1, TOP),
            (x, TOP - 1),
            (a.width - PAD, TOP),
            (x, a.height - BOTTOM),
        ] {
            assert!(!a.mouse_down(u, v, Left, mods));
            a.mouse_moved(u, v, mods);
        }
        assert!(!a.mouse_down(x, TOP, Left, local));
        a.click(x, TOP);
        assert!(!a.drag(x, TOP));
        let next = x + a.font.cell_width();
        assert!(a.drag(next, TOP));
        assert!(!a.drag(next, TOP));
        a.mouse_moved(next, TOP, mods);
        assert!(a.finish_selection());
        assert!(!a.finish_selection());
        a.marked = "入力".to_string();
        assert!(!a.mouse_down(x, TOP, Right, mods));
        a.marked.clear();
        a.open_settings();
        assert!(!a.mouse_down(x, TOP, Left, mods));
        a.open_settings();
        a.show_mcp(1);
        assert!(!a.mouse_down(x, TOP, Left, mods));
        a.escape();
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07> \x1b]133;B\x07test\r\n\x1b]133;C\x07");
        a.tab_mut().term.feed(&b"line\r\n".repeat(40));
        assert!(a.pointer_wheel(x, TOP, 1.0, false, local));
        assert!(!a.tab().history.rows.is_empty());
        assert!(a.mouse_status().is_none());
        assert!(!a.mouse_down(x, TOP, Left, mods));
        assert!(!a.mouse_down(x, TOP, Right, mods));
        assert_eq!(a.local_right_click(x, TOP, mods), Action::None);
        assert!(a.pointer_wheel(x, TOP, -1.0, false, mods));
        assert!(a.tab().history.rows.is_empty());
        a.toggle_filter();
        assert!(a.filtering());
        assert!(!a.mouse_down(x, TOP, Left, mods));
        a.mouse_moved(x, TOP, mods);
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn status_button_pauses_only_the_requested_tab() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1000;1006h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        for width in [580, 1200] {
            a.width = width;
            let (left, _, target) = a.status_actions().next().unwrap();
            assert_eq!(target, super::super::Target::Mouse);
            assert!(left >= a.left());
            assert_eq!(a.hit(left + 1, a.height - 10), target);
            a.click(left + 1, a.height - 10);
            assert_eq!(a.mouse_status(), Some("マウス停止中"));
            assert!(!a.mouse_down(x, TOP, Left, mods));
            a.select_tab(0);
            assert!(!a.tab().mouse_paused);
            a.select_tab(1);
            assert!(a.tab().mouse_paused);
            a.click(left + 1, a.height - 10);
            assert_eq!(a.mouse_status(), Some("マウス送信中"));
        }
        a.mouse_enabled = false;
        assert!(a.mouse_status().is_none());
        assert!(!a.mouse_down(x, TOP, Left, mods));
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn utf8_and_urxvt_report_both_axes_beyond_the_legacy_limit() {
        let (mut a, keys, _) = mouse_app(b"");
        let w = a.font.cell_width();
        let h = a.font.line_height();
        a.width = a.left() + PAD * 2 + 240 * w;
        a.height = TOP + BOTTOM + 241 * h;
        a.tab_mut().term = hayatty_vt::Terminal::new(240, 240, Default::default());
        let mods = MouseModifiers::default();
        a.tab_mut().term.feed(b"\x1b[?1000h");
        for (n, utf8) in [
            (1, "!"),
            (95, "\x7f"),
            (96, "\u{80}"),
            (223, "\u{ff}"),
            (224, "\u{100}"),
            (240, "\u{110}"),
        ] {
            for (col, row, cx, cy) in [(n, 1, utf8, "!"), (1, n, "!", utf8)] {
                let x = a.left() + PAD + (col - 1) * w;
                let y = TOP + (row - 1) * h;
                a.tab_mut().term.feed(b"\x1b[?1005h");
                assert!(a.mouse_down(x, y, Left, mods));
                assert!(a.mouse_up(x, y, Left));
                check_bytes(&keys, format!("\x1b[M {cx}{cy}").as_bytes());
                check_bytes(&keys, format!("\x1b[M#{cx}{cy}").as_bytes());
                a.tab_mut().term.feed(b"\x1b[?1015h");
                assert!(a.mouse_down(x, y, Left, mods));
                assert!(a.mouse_up(x, y, Left));
                check_bytes(&keys, format!("\x1b[32;{col};{row}M").as_bytes());
                check_bytes(&keys, format!("\x1b[35;{col};{row}M").as_bytes());
            }
        }
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn utf8_stops_at_two_bytes_and_rechecks_the_limit_on_release() {
        let (mut a, keys, _) = mouse_app(b"");
        let w = a.font.cell_width();
        a.width = a.left() + PAD * 2 + 2016 * w;
        a.tab_mut().term = hayatty_vt::Terminal::new(2016, 20, Default::default());
        let x = a.left() + PAD + 2014 * w;
        let mods = MouseModifiers::default();
        a.tab_mut().term.feed(b"\x1b[?1002;1005h");
        assert!(super::fits((1, 2015), a.tab().term.mouse_mode()));
        assert!(!super::fits((1, 2016), a.tab().term.mouse_mode()));
        assert!(!a.mouse_down(x + w, TOP, Left, mods));
        assert!(a.mouse_down(x, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[M \xdf\xbf!");
        a.mouse_moved(x + w, TOP, mods);
        assert!(a.mouse_up(x + w, TOP, Left));
        check_bytes(&keys, b"\x1b[M#\xdf\xbf!");
        a.tab_mut().term.feed(b"\x1b[?1015h");
        assert!(a.mouse_down(x + w, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[32;2016;1M");
        a.tab_mut().term.feed(b"\x1b[?1005h");
        assert!(a.mouse_up(-1, -1, Left));
        assert!(!a.reporting_drag());
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn extended_mouse_reports_follow_mode_changes_during_a_drag() {
        let (mut a, keys, events) = mouse_app(b"\x1b[?1003;1005h");
        let x = a.left() + PAD;
        let w = a.font.cell_width();
        let mods = MouseModifiers {
            alt: true,
            control: true,
            local: false,
        };
        a.mouse_moved(x, TOP, mods);
        assert!(keys.try_recv().is_err());
        assert!(a.mouse_down(x, TOP, Right, mods));
        check_bytes(&keys, b"\x1b[M:!!");
        a.mouse_moved(x + w, TOP, mods);
        check_bytes(&keys, b"\x1b[MZ\"!");
        events.send(Output::from_bytes(b"\x1b[?1015h")).unwrap();
        a.sync_output();
        a.mouse_moved(x + w, TOP, mods);
        check_bytes(&keys, b"\x1b[90;2;1M");
        assert!(a.mouse_up(-1, -1, Right));
        check_bytes(&keys, b"\x1b[59;2;1M");
        a.mouse_moved(x, TOP, mods);
        assert!(keys.try_recv().is_err());
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        check_bytes(&keys, b"\x1b[120;1;1M");
        a.tab_mut().term.feed(b"\x1b[?1005h");
        a.pointer_wheel(x, TOP, -1.0, false, mods);
        check_bytes(&keys, b"\x1b[My!!");
    }

    #[test]
    fn legacy_coordinates_never_wrap_and_sgr_handles_wide_grids() {
        let (mut a, keys, _) = mouse_app(b"");
        a.width = a.left() + PAD * 2 + 300 * a.font.cell_width();
        a.tab_mut().term = hayatty_vt::Terminal::new(300, 20, Default::default());
        let x = a.left() + PAD + 222 * a.font.cell_width();
        let next = x + a.font.cell_width();
        let mods = MouseModifiers::default();
        assert!(!a.mouse_down(x, TOP, Right, mods));
        a.tab_mut().term.feed(b"\x1b[?9h");
        assert!(a.mouse_down(x, TOP, Right, mods));
        assert!(a.mouse_up(x, TOP, Right));
        check_bytes(&keys, b"\x1b[M\"\xff!");
        assert!(!a.mouse_down(next, TOP, Right, mods));
        assert_eq!(a.local_right_click(next, TOP, mods), Action::None);
        assert!(keys.try_recv().is_err());
        a.tab_mut().term.feed(b"\x1b[?1002h");
        assert!(!a.mouse_down(next, TOP, Right, mods));
        assert!(a.mouse_down(x, TOP, Right, mods));
        a.mouse_moved(next, TOP, mods);
        assert!(a.mouse_up(next, TOP, Right));
        check_bytes(&keys, &[27, 91, 77, 34, 255, 33]);
        check_bytes(&keys, &[27, 91, 77, 35, 255, 33]);
        a.tab_mut().term.feed(b"\x1b[?1006h");
        assert!(a.mouse_down(next, TOP, Right, mods));
        check_bytes(&keys, b"\x1b[<2;224;1M");
        a.tab_mut().term.feed(b"\x1b[?1006l");
        assert!(a.mouse_up(next, TOP, Right));
        assert!(!a.reporting_drag());
        assert!(keys.try_recv().is_err());
        // Arrow keys carry no coordinates. The legacy mouse limit does not apply.
        a.tab_mut().term.feed(b"\x1b[?1002;1006l\x1b[?1049;1007h");
        a.pointer_wheel(next, TOP, 1.0, false, mods);
        check_bytes(&keys, b"\x1b[A");
        assert_eq!(
            encode_mouse_report(
                &mut [0; super::REPORT_BYTES],
                (u32::MAX, u32::MAX),
                255,
                false,
                MouseEncoding::SgrPixels
            ),
            b"\x1b[<255;4294967295;4294967295M"
        );
    }

    #[test]
    fn horizontal_wheel_reports_both_directions_without_redrawing() {
        for mode in [1000, 1002, 1003] {
            let (mut a, keys, _) = mouse_app(format!("\x1b[?{mode};1006h").as_bytes());
            let p = a.test_pointer(a.left() + PAD, TOP);
            let mods = MouseModifiers::default();
            assert!(!a.wheel_at(p, (1., 0.), false, mods));
            check_bytes(&keys, b"\x1b[<66;1;1M");
            assert!(!a.wheel_at(p, (-1., 0.), false, mods));
            check_bytes(&keys, b"\x1b[<67;1;1M");
            assert!(keys.try_recv().is_err());
        }
    }

    #[test]
    fn precise_wheel_keeps_independent_fractions_and_resets_on_mode_change() {
        let (mut a, keys, events) = mouse_app(b"\x1b[?1002;1006h");
        let p = a.test_pointer(a.left() + PAD, TOP);
        let mods = MouseModifiers::default();
        let x = f64::from(a.font.cell_width()) / 2.;
        let y = f64::from(a.font.line_height()) / 2.;
        for delta in [(x, -y), (-x, 0.), (0., -y)] {
            assert!(!a.wheel_at(p, delta, true, mods));
        }
        check_bytes(&keys, b"\x1b[<65;1;1M");
        assert!(!a.wheel_at(p, (-x, 0.), true, mods));
        check_bytes(&keys, b"\x1b[<67;1;1M");
        assert!(!a.wheel_at(p, (x, y), true, mods));
        events.send(Output::from_bytes(b"\x1b[?1003h")).unwrap();
        a.sync_output();
        assert!(!a.wheel_at(p, (x, y), true, mods));
        assert!(keys.try_recv().is_err());
        assert!(!a.wheel_at(p, (x, y), true, mods));
        check_bytes(&keys, b"\x1b[<64;1;1M\x1b[<66;1;1M");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn horizontal_wheel_finishes_a_step_on_the_last_delta() {
        assert!(size_of::<super::MouseState>() <= 32);
        let (mut a, keys, _) = mouse_app(b"\x1b[?1000;1006h");
        let p = a.test_pointer(a.left() + PAD, TOP);
        let mods = MouseModifiers::default();
        for dx in [0.7, 0.3] {
            assert!(!a.wheel_at(p, (dx, 0.), false, mods));
        }
        check_bytes(&keys, b"\x1b[<66;1;1M");
        for _ in 0..a.font.cell_width() {
            assert!(!a.wheel_at(p, (-1., 0.), true, mods));
        }
        check_bytes(&keys, b"\x1b[<67;1;1M");
        assert!(!a.wheel_at(p, (f64::NAN, 1.), false, mods));
        check_bytes(&keys, b"\x1b[<64;1;1M");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn diagonal_wheel_queues_one_bounded_packet_before_the_next_key() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1003;1006h");
        let p = a.test_pointer(a.left() + PAD, TOP);
        let mods = MouseModifiers {
            alt: true,
            control: true,
            local: false,
        };
        assert!(!a.wheel_at(p, (-f64::MAX, 2.), false, mods));
        a.write(b"k");
        let mut expected = b"\x1b[<88;1;1M".repeat(2);
        expected.extend(b"\x1b[<91;1;1M".repeat(30));
        check_bytes(&keys, &expected);
        check_bytes(&keys, b"k");
        assert!(!a.wheel_at(p, (1., -f64::MAX), false, mods));
        check_bytes(&keys, &b"\x1b[<89;1;1M".repeat(32));
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn horizontal_wheel_stays_local_without_an_active_mouse_target() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1000;1006h");
        let p = a.test_pointer(a.left() + PAD, TOP);
        let mods = MouseModifiers::default();
        let local = MouseModifiers {
            local: true,
            ..mods
        };
        let horizontal = (1., 0.);
        assert!(!a.wheel_at(p, horizontal, false, local));
        a.set_focused(false);
        assert!(!a.wheel_at(p, horizontal, false, mods));
        a.set_focused(true);
        a.mouse_enabled = false;
        assert!(!a.wheel_at(p, horizontal, false, mods));
        a.mouse_enabled = true;
        a.tab_mut().mouse_paused = true;
        assert!(!a.wheel_at(p, horizontal, false, mods));
        a.tab_mut().mouse_paused = false;
        a.tab_mut().term.feed(b"\x1b[?9h");
        assert!(!a.wheel_at(p, horizontal, false, mods));
        a.tab_mut().term.feed(b"\x1b[?9l\x1b[?1049;1007h");
        assert!(!a.wheel_at(p, horizontal, false, mods));
        a.wheel_at(p, (2., -0.5), false, mods);
        assert!(!a.wheel_at(p, horizontal, false, mods));
        assert!(keys.try_recv().is_err());
        a.wheel_at(p, (-2., -0.5), false, mods);
        check_bytes(&keys, b"\x1b[B");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn wheel_accumulates_fractional_steps_and_caps_a_single_packet() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1000;1006h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        let half = f64::from(a.font.line_height()) / 2.0;
        for dy in [0.0, f64::NAN, half, -half] {
            assert!(!a.pointer_wheel(x, TOP, dy, true, mods));
        }
        assert!(keys.try_recv().is_err());
        assert!(!a.pointer_wheel(x, TOP, -half, true, mods));
        check_bytes(&keys, b"\x1b[<65;1;1M");
        assert!(!a.pointer_wheel(x, TOP, 200., false, mods));
        check_bytes(&keys, &b"\x1b[<64;1;1M".repeat(32));
        assert!(!a.pointer_wheel(x, TOP, 0.5, false, mods));
        a.select_tab(0);
        a.select_tab(1);
        assert!(!a.pointer_wheel(x, TOP, 0.5, false, mods));
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn alternate_scroll_uses_cursor_keys_only_without_mouse_tracking() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1007h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        assert!(keys.try_recv().is_err());
        a.tab_mut().term.feed(b"\x1b[?1049h");
        assert!(!a.mouse_down(x, TOP, Left, mods));
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        check_bytes(&keys, b"\x1b[A");
        a.tab_mut().term.feed(b"\x1b[?1h");
        a.pointer_wheel(x, TOP, -2.0, false, mods);
        check_bytes(&keys, b"\x1bOB\x1bOB");
        a.tab_mut().term.feed(b"\x1b[>1u");
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        check_bytes(&keys, b"\x1b[A");
        a.tab_mut().term.feed(b"\x1b[?1000;1006h");
        a.pointer_wheel(x, TOP, -1.0, false, mods);
        check_bytes(&keys, b"\x1b[<65;1;1M");
        a.tab_mut().mouse_paused = true;
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.tab_mut().mouse_paused = false;
        a.tab_mut().term.feed(b"\x1b[?1000;1007l");
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn alternate_scroll_obeys_pointer_boundaries_and_local_input() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1049;1007h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        let local = MouseModifiers {
            local: true,
            ..mods
        };
        for (u, v) in [
            (0, TOP),
            (x - 1, TOP),
            (x, TOP - 1),
            (a.width - PAD, TOP),
            (x, a.height - BOTTOM),
        ] {
            a.pointer_wheel(u, v, 1.0, false, mods);
        }
        a.pointer_wheel(x, TOP, 1.0, false, local);
        a.focused = false;
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.focused = true;
        a.mouse_enabled = false;
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.mouse_enabled = true;
        a.tab_mut().mouse_paused = true;
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.tab_mut().mouse_paused = false;
        a.marked = "入力".to_string();
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.marked.clear();
        a.open_settings();
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.open_settings();
        a.tab_mut().term.feed(b"\x1b[?1049l");
        a.toggle_history_search();
        a.tab_mut().term.feed(b"\x1b[?1049h");
        assert!(a.searching());
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        a.close_search();
        a.tab_mut().term.feed(b"\x1b[?1049l");
        a.tab_mut().term.feed(&b"line\r\n".repeat(40));
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        assert!(!a.tab().history.rows.is_empty());
        a.tab_mut().term.feed(b"\x1b[?1049h");
        a.pointer_wheel(x, TOP, 1.0, false, mods);
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn alternate_scroll_batches_bounded_steps_and_discards_stale_fractions() {
        let (mut a, keys, events) = mouse_app(b"\x1b[?1049;1007h");
        let x = a.left() + PAD;
        let half = f64::from(a.font.line_height()) / 2.0;
        let mods = MouseModifiers::default();
        for dy in [0.0, f64::NAN, f64::INFINITY, half, -half] {
            a.pointer_wheel(x, TOP, dy, true, mods);
        }
        assert!(keys.try_recv().is_err());
        a.pointer_wheel(x, TOP, -half, true, mods);
        check_bytes(&keys, b"\x1b[B");
        a.pointer_wheel(x, TOP, -half, true, mods);
        for data in [
            b"\x1b[?1007l\x1b[?1007h".as_slice(),
            b"\x1b[?1049l\x1b[?1049h",
            b"\x1b[?1002h\x1b[?1002l",
        ] {
            events.send(Output::from_bytes(data)).unwrap();
            a.sync_output();
            a.pointer_wheel(x, TOP, -half, true, mods);
        }
        assert!(keys.try_recv().is_err());
        a.pointer_wheel(x, TOP, -half, true, mods);
        check_bytes(&keys, b"\x1b[B");
        a.pointer_wheel(x, TOP, f64::MAX, false, mods);
        a.write(b"x");
        check_bytes(&keys, &b"\x1b[A".repeat(32));
        check_bytes(&keys, b"x");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn release_precedes_focus_out_and_never_reaches_a_new_tab() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1002;1004;1006h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x, TOP, Left, mods));
        a.select_tab(0);
        check_bytes(&keys, b"\x1b[<0;1;1M");
        check_bytes(&keys, b"\x1b[<0;1;1m");
        check_bytes(&keys, b"\x1b[O");
        assert!(!a.mouse_up(x, TOP, Left));
        a.select_tab(1);
        check_bytes(&keys, b"\x1b[I");
    }

    #[test]
    fn release_follows_the_modes_in_effect_when_the_button_goes_up() {
        let (mut a, keys, events) = mouse_app(b"");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        let receive = |a: &mut App, data: &[u8]| {
            events.send(Output::from_bytes(data)).unwrap();
            a.sync_output();
        };
        let sgr = Some(b"\x1b[<0;3;1m".as_slice());
        for (data, release) in [
            // Claude Code sets its modes again on the first input after a pause.
            ("\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h", sgr),
            // tmux clears all of them first when the pane under the pointer needs others.
            (
                "\x1b[?1006l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006h\x1b[?1000h",
                sgr,
            ),
            ("\x1b[?1049h", sgr),
            ("\x1b[?1049h\x1b[?1049l", sgr),
            ("\x1b[?1006l", Some(b"\x1b[M##!")),
            ("\x1b[?9h", None),
            ("\x1b[?1003l", None),
            ("\x1bc", None),
        ] {
            // Where the reads split the output makes no difference.
            for split in 0..=data.len() {
                receive(&mut a, b"\x1bc\x1b[?1003;1006h");
                assert!(a.mouse_down(x, TOP, Left, mods));
                check_bytes(&keys, b"\x1b[<0;1;1M");
                receive(&mut a, &data.as_bytes()[..split]);
                receive(&mut a, &data.as_bytes()[split..]);
                assert!(a.reporting_drag());
                assert!(a.mouse_up(x + 2 * a.font.cell_width(), TOP, Left));
                assert!(!a.reporting_drag());
                if let Some(expected) = release {
                    check_bytes(&keys, expected);
                }
                assert!(keys.try_recv().is_err(), "{data:?} split at {split}");
            }
        }
    }

    #[test]
    fn a_drag_continues_in_the_new_mode_without_the_motion_left_from_the_old_one() {
        let (mut a, keys, events) = mouse_app(b"\x1b[?1002;1006h");
        let x = a.left() + PAD;
        let w = a.font.cell_width();
        let mods = MouseModifiers::default();
        let receive = |a: &mut App, data: &[u8]| {
            events.send(Output::from_bytes(data)).unwrap();
            a.sync_output();
        };
        assert!(a.mouse_down(x, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[<0;1;1M");
        a.mouse_moved(x + w, TOP, mods);
        receive(&mut a, b"\x1b[?1006l");
        assert!(matches!(keys.try_recv(), Ok(Input::Motion(motion)) if motion.take().is_none()));
        a.mouse_moved(x + 2 * w, TOP, mods);
        check_bytes(&keys, b"\x1b[M@#!");
        receive(&mut a, b"\x1b[?9h");
        a.mouse_moved(x + 3 * w, TOP, mods);
        assert!(keys.try_recv().is_err());
        receive(&mut a, b"\x1b[?1000h");
        a.mouse_moved(x + 3 * w, TOP, mods);
        assert!(keys.try_recv().is_err());
        receive(&mut a, b"\x1b[?1002;1006h");
        a.mouse_moved(x + 4 * w, TOP, mods);
        check_bytes(&keys, b"\x1b[<32;5;1M");
        // Released outside the terminal, the button goes up at the last known cell.
        assert!(a.mouse_up(-1, -1, Left));
        check_bytes(&keys, b"\x1b[<0;5;1m");
        assert!(keys.try_recv().is_err());
    }
}
