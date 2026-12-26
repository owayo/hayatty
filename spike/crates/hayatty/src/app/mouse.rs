//! Mouse gestures belong either to the terminal application or to Hayatty.
//! Never forward pointer coordinates from chrome, scrollback or a modal view.
use super::{Action, App, BOTTOM, ITEM, Input, PAD, PtyBytes, TOP, Tab, Target};
use hayatty_vt::{MouseEncoding, MouseTracking};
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

// Keep both positions for releases outside the grid after an encoding change.
#[derive(Clone, Copy)]
struct Position {
    cell: (u16, u16),
    pixel: (u32, u32),
}

impl Position {
    fn coordinates(self, encoding: MouseEncoding) -> (u32, u32) {
        match encoding {
            MouseEncoding::SgrPixels => self.pixel,
            _ => (self.cell.0.into(), self.cell.1.into()),
        }
    }

    fn fits(self, encoding: MouseEncoding) -> bool {
        encoding != MouseEncoding::Legacy || (self.cell.0 <= 223 && self.cell.1 <= 223)
    }
}

const MAX_WHEEL_STEPS: usize = 32;

#[derive(Default)]
pub(super) struct MouseState {
    pressed: Option<MouseButton>,
    modifiers: u8,
    last: Option<Position>,
    wheel: f64,
}

impl MouseState {
    /// The application set its mouse modes again or switched screens. Claude Code and tmux
    /// do so right after a press, so the button stays down until the user lets go of it.
    /// Its release then follows the modes in effect at that time.
    pub(super) fn modes_changed(&mut self) {
        if self.pressed.is_none() {
            self.last = None;
        }
        self.wheel = 0.0;
    }

    pub(super) fn finish(self, tab: &Tab) {
        if let Some(shell) = &tab.shell {
            shell.discard_motion();
        }
        if let (Some(button), Some(pos)) = (self.pressed, self.last)
            && tab.term.mouse_mode().tracking != MouseTracking::Off
        {
            report(tab, pos, button as u8 + self.modifiers, true, 1);
        }
    }
}

// CSI <, a three-digit code, two ten-digit positions, separators and M/m.
const REPORT_LEN: usize = 29;

fn encode(
    bytes: &mut [u8; REPORT_LEN],
    (x, y): (u32, u32),
    code: u8,
    release: bool,
    sgr: bool,
) -> &[u8] {
    if sgr {
        let end = if release { 'm' } else { 'M' };
        let mut output = &mut bytes[..];
        write!(&mut output, "\x1b[<{code};{x};{y}{end}").unwrap();
        let remaining = output.len();
        &bytes[..bytes.len() - remaining]
    } else {
        let code = if release { code | 3 } else { code };
        bytes[..6].copy_from_slice(&[27, b'[', b'M', 32 + code, 32 + x as u8, 32 + y as u8]);
        &bytes[..6]
    }
}

fn report(tab: &Tab, pos: Position, code: u8, release: bool, count: usize) {
    let encoding = tab.term.mouse_mode().encoding;
    // SGR may have been turned off since the pointer was last seen in a cell.
    if !pos.fits(encoding) {
        return;
    }
    let mut bytes = [0; REPORT_LEN];
    let data = encode(
        &mut bytes,
        pos.coordinates(encoding),
        code,
        release,
        encoding != MouseEncoding::Legacy,
    );
    // Bit 5 identifies motion reports. Button and wheel events keep their place in the queue.
    if code & 32 != 0 {
        if let Some(shell) = &tab.shell {
            let _ = shell.send_motion(PtyBytes::copy(data));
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

    fn mouse_position(&self, x: i32, y: i32) -> Option<Position> {
        let mode = self.tab().term.mouse_mode();
        if mode.tracking == MouseTracking::Off {
            return None;
        }
        self.terminal_position(x, y)
            .filter(|pos| pos.fits(mode.encoding))
    }

    // Mouse reports take client pixels. Local gestures keep logical coordinates.
    fn terminal_position(&self, x: i32, y: i32) -> Option<Position> {
        let tab = self.tab();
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
        let grid = self.grid_metrics();
        let left = grid.px(grid.left);
        let top = grid.height.device(TOP);
        if !(left..grid.px(self.width - PAD)).contains(&x)
            || !(top..grid.px(self.height - BOTTOM)).contains(&y)
        {
            return None;
        }
        // At fractional DPI the rounded column boundaries can be a pixel apart
        // from a grid of fixed-width cells. Use the same edges as CSI 14 t.
        let col = ((x - left) as f32 / (grid.width as f32 * grid.scale)) as i32;
        let col = if x < grid.px(grid.left + col * grid.width) {
            col - 1
        } else {
            col + i32::from(x >= grid.px(grid.left + (col + 1) * grid.width))
        };
        let row = (y - top) / grid.height.pixels();
        if col as usize >= tab.term.cols() || row as usize >= tab.term.rows() {
            return None;
        }
        Some(Position {
            cell: (col as u16 + 1, row as u16 + 1),
            pixel: ((x - left) as u32, (y - top) as u32),
        })
    }

    #[cfg(windows)]
    pub fn mouse_activation_click(&self, x: i32, y: i32) -> bool {
        self.mouse_position(x, y).is_some()
    }

    pub fn mouse_down(
        &mut self,
        x: i32,
        y: i32,
        button: MouseButton,
        mods: MouseModifiers,
    ) -> bool {
        if self.mouse.pressed.is_some() {
            return true;
        }
        if mods.local || !self.focused {
            return false;
        }
        let Some(pos) = self.mouse_position(x, y) else {
            return false;
        };
        let cell = pos.cell;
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
        self.mouse.last = Some(pos);
        self.mouse.modifiers = mods.bits();
        report(self.tab(), pos, button as u8 + mods.bits(), false, 1);
        true
    }

    /// Called only when the terminal application did not take the press.
    pub fn local_right_click(&mut self, x: i32, y: i32, mods: MouseModifiers) -> Action {
        if mods.local || mods.alt || mods.control || self.hit(x, y) != Target::Screen {
            self.context(x, y);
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

    pub fn mouse_up(&mut self, x: i32, y: i32, button: MouseButton) -> bool {
        if self.mouse.pressed != Some(button) {
            return false;
        }
        // A drag may end outside the terminal. Finish at the last known position.
        if let Some(pos) = self.mouse_position(x, y) {
            self.mouse.last = Some(pos);
        }
        self.mouse.pressed = None;
        if self.focused
            && self.tab().term.mouse_mode().tracking != MouseTracking::Off
            && let Some(pos) = self.mouse.last
        {
            report(
                self.tab(),
                pos,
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

    pub fn mouse_moved(&mut self, x: i32, y: i32, mods: MouseModifiers) {
        let tracking = self.tab().term.mouse_mode().tracking;
        if !matches!(tracking, MouseTracking::Drag | MouseTracking::Any) || !self.focused {
            return;
        }
        let button = match self.mouse.pressed {
            Some(button) => button as u8,
            None if tracking == MouseTracking::Any && self.mouse_motion_enabled && !mods.local => 3,
            None => return,
        };
        let Some(pos) = self.mouse_position(x, y) else {
            return;
        };
        let encoding = self.tab().term.mouse_mode().encoding;
        if self
            .mouse
            .last
            .replace(pos)
            .is_some_and(|prev| prev.coordinates(encoding) == pos.coordinates(encoding))
        {
            return;
        }
        report(self.tab(), pos, 32 + button + mods.bits(), false, 1);
    }

    /// Whether anything in the window changed. Reports to the application don't count.
    pub fn pointer_wheel(
        &mut self,
        x: i32,
        y: i32,
        dy: f64,
        precise: bool,
        mods: MouseModifiers,
    ) -> bool {
        if self.reorder.is_some() || self.grid_picker.is_some() || !dy.is_finite() || dy == 0.0 {
            return false;
        }
        let side = x < (self.left() as f32 * self.display_scale()).round() as i32;
        let units = if precise {
            dy / f64::from(if side { ITEM } else { self.font.line_height() })
        } else {
            dy
        };
        let term = &self.tab().term;
        let arrows = term.modes().alternate_scroll
            && term.alternate_screen()
            && term.mouse_mode().tracking == MouseTracking::Off;
        let target = if !self.focused || mods.local {
            None
        } else if arrows {
            self.terminal_position(x, y)
        } else {
            self.mouse_position(x, y)
        };
        if let Some(pos) = target {
            self.wheel_remainder = 0.0;
            if self.mouse.wheel.signum() != units.signum() {
                self.mouse.wheel = 0.0;
            }
            let total = self.mouse.wheel + units;
            self.mouse.wheel = total.fract();
            let count = total.abs().min(MAX_WHEEL_STEPS as f64) as usize;
            if count > 0 {
                if arrows {
                    // One queue entry per event. Up to five steps fit inline in PtyBytes.
                    let key = self.cursor_key(if total > 0.0 { b'A' } else { b'B' });
                    let mut packet = [0; 3 * MAX_WHEEL_STEPS];
                    let data = &mut packet[..count * key.len()];
                    for step in data.chunks_exact_mut(key.len()) {
                        step.copy_from_slice(&key);
                    }
                    return self.write(data);
                }
                let button = if total > 0.0 { 64 } else { 65 };
                report(self.tab(), pos, button + mods.bits(), false, count);
            }
            return false;
        }
        self.mouse.wheel = 0.0;
        self.wheel(side, if precise || side { units } else { units * 3.0 })
    }

    pub(super) fn stop_mouse(&mut self) {
        let previous = std::mem::take(&mut self.mouse);
        if previous.last.is_some() {
            previous.finish(self.tab());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        App, BOTTOM, Input,
        MouseButton::{Left, Middle, Right},
        MouseModifiers, PAD, PtyBytes, TOP, encode,
    };
    use crate::app::Action;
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
        app.tab_mut().term.feed(modes);
        (app, keys, events)
    }

    fn check_bytes(keys: &Receiver<Input>, expected: &[u8]) {
        let bytes = match keys.try_recv().unwrap() {
            Input::Write(bytes) => bytes,
            Input::Motion(motion) => motion.take().expect("pending position"),
            _ => panic!("unexpected command"),
        };
        assert_eq!(bytes.as_slice(), expected);
        if expected.len() <= 15 {
            assert!(matches!(bytes, PtyBytes::Inline { .. }));
        }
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
    fn pixel_drag_reports_distinct_pixels_and_coalesces_only_pending_motion() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1002;1006;1016h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x + 10, TOP + 20, Left, mods));
        check_bytes(&keys, b"\x1b[<0;10;20M");
        a.mouse_moved(x + 11, TOP + 20, mods);
        check_bytes(&keys, b"\x1b[<32;11;20M");
        a.mouse_moved(x + 11, TOP + 20, mods);
        assert!(a.mouse_up(x + 11, TOP + 20, Left));
        check_bytes(&keys, b"\x1b[<0;11;20m");

        assert!(a.mouse_down(x, TOP, Left, mods));
        for n in 0..10_000 {
            a.mouse_moved(x + n % 4, TOP, mods);
        }
        a.write(b"k");
        a.mouse_moved(x + 4, TOP, mods);
        assert!(a.mouse_up(-1, -1, Left));
        check_bytes(&keys, b"\x1b[<0;0;0M");
        check_bytes(&keys, b"\x1b[<32;3;0M");
        check_bytes(&keys, b"k");
        check_bytes(&keys, b"\x1b[<32;4;0M");
        check_bytes(&keys, b"\x1b[<0;4;0m");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn outside_release_uses_the_current_encoding_and_the_last_valid_position() {
        let (mut a, keys, events) = mouse_app(b"\x1b[?1002;1006h");
        let x = a.left() + PAD;
        let mods = MouseModifiers::default();
        assert!(a.mouse_down(x, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[<0;1;1M");
        a.mouse_moved(x + 2, TOP + 1, mods);
        events.send(Output::from_bytes(b"\x1b[?1016h")).unwrap();
        a.sync_output();
        assert!(a.mouse_up(-1, -1, Left));
        check_bytes(&keys, b"\x1b[<0;2;1m");
        assert!(a.mouse_down(x, TOP, Left, mods));
        check_bytes(&keys, b"\x1b[<0;0;0M");
        a.mouse_moved(x + a.font.cell_width(), TOP + 1, mods);
        events.send(Output::from_bytes(b"\x1b[?1006h")).unwrap();
        a.sync_output();
        assert!(matches!(keys.try_recv(), Ok(Input::Motion(motion)) if motion.take().is_none()));
        assert!(a.mouse_up(-1, -1, Left));
        check_bytes(&keys, b"\x1b[<0;2;1m");
    }

    #[test]
    fn pixel_hover_and_wheel_use_device_pixels_only_with_permission() {
        let (mut a, keys, _) = mouse_app(b"\x1b[?1003;1016h");
        a.set_display_scale(2.);
        assert!(
            keys.try_iter()
                .all(|input| matches!(input, Input::Resize(..)))
        );
        let x = (a.left() + PAD) * 2;
        let y = TOP * 2;
        let mods = MouseModifiers::default();
        a.mouse_moved(x, y, mods);
        assert!(!a.mouse_down(
            x,
            y,
            Left,
            MouseModifiers {
                local: true,
                ..mods
            }
        ));
        a.mouse_motion_enabled = true;
        a.marked = "変換".to_owned();
        a.mouse_moved(x, y, mods);
        a.marked.clear();
        a.tab_mut().mouse_paused = true;
        a.mouse_moved(x, y, mods);
        a.tab_mut().mouse_paused = false;
        a.mouse_moved(x + 1, y + 1, mods);
        a.pointer_wheel(x + 2, y + 1, 1., false, mods);
        check_bytes(&keys, b"\x1b[<35;1;1M");
        check_bytes(&keys, b"\x1b[<64;2;1M");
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
        assert_eq!(
            a.mouse_position(x, bottom - 1).unwrap().cell,
            (1, rows as u16)
        );
        for y in [bottom, a.height - BOTTOM - 1] {
            assert_eq!(a.hit(x, y), Target::None);
            assert!(a.mouse_position(x, y).is_none());
            a.click(x, y);
            assert!(!a.selecting);
        }
    }

    #[test]
    fn pixel_reports_share_the_edges_of_the_reported_grid() {
        for scale in [1., 1.25, 1.5, 1.75, 2., 106. / 96.] {
            let (mut a, _, _) = mouse_app(b"\x1b[?1000;1016h");
            a.font.terminal_size = 13;
            a.set_display_scale(scale);
            a.resize(900, 600);
            let grid = a.grid_metrics();
            let x = grid.px(grid.left);
            let y = grid.height.device(TOP);
            let (w, h) = a.tab().term.reply_config().grid_px;
            let right = x + w as i32;
            let bottom = y + h as i32;
            assert_eq!(a.mouse_position(x, y).unwrap().pixel, (0, 0));
            assert_eq!(
                a.mouse_position(right - 1, bottom - 1).unwrap().pixel,
                (w - 1, h - 1)
            );
            for (px, py) in [(x - 1, y), (x, y - 1), (right, y), (x, bottom)] {
                assert!(a.mouse_position(px, py).is_none());
            }
            for col in 0..a.tab().term.cols() as i32 {
                let start = grid.px(grid.left + col * grid.width);
                let end = grid.px(grid.left + (col + 1) * grid.width);
                for px in start..end {
                    assert_eq!(a.mouse_position(px, y).unwrap().cell, (col as u16 + 1, 1));
                }
            }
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
        let (mut a, keys, _) = mouse_app(b"\x1b[?1003;1006h");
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
    fn legacy_coordinates_never_wrap_and_sgr_handles_wide_grids() {
        let (mut a, keys, _) = mouse_app(b"");
        a.width = a.left() + PAD * 2 + 300 * a.font.cell_width();
        a.tab_mut().term = hayatty_vt::Terminal::new(300, 20, Default::default());
        let x = a.left() + PAD + 222 * a.font.cell_width();
        let next = x + a.font.cell_width();
        let mods = MouseModifiers::default();
        assert!(!a.mouse_down(x, TOP, Right, mods));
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
            encode(
                &mut [0; super::REPORT_LEN],
                (u32::MAX, u32::MAX),
                u8::MAX,
                false,
                true
            ),
            b"\x1b[<255;4294967295;4294967295M"
        );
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
