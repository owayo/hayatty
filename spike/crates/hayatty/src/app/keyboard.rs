//! 端末に渡すキーだけをここで符号化する。IME の確定文字列は直接 App::write に渡す。
use super::{App, KeyModifiers, PtyBytes, Shell};
use std::io::Write;

#[derive(Clone, Copy, Debug)]
pub enum TerminalKey {
    Cursor(char),
    Insert,
    Delete,
    PageUp,
    PageDown,
    Function(u8),
    Enter,
    Escape,
    Backspace,
    Tab,
    Keypad(u8),
    // Ctrl / Alt と組み合わせた、配列に従う文字。大文字・記号は Shift 適用後。
    Character(char),
}

impl KeyModifiers {
    fn parameter(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8
    }
}

// JIS と US のどちらでも、キーの位置ではなく刻印の文字で決める。
fn control(ch: char) -> Option<u8> {
    match ch {
        'a'..='z' | '@'..='_' => Some(ch as u8 & 31),
        ' ' | '2' | '`' => Some(0),
        '3' => Some(27),
        '4' | '¥' => Some(28),
        '5' => Some(29),
        '6' | '~' => Some(30),
        '7' | '/' | '-' => Some(31),
        '8' | '?' => Some(127),
        _ => None,
    }
}

// DECKPAM の SS3 終端と、Kitty のテンキー専用番号。
fn keypad(key: u8) -> (u8, u16) {
    match key {
        b'0'..=b'9' => (b'p' + (key - b'0'), 57399 + u16::from(key - b'0')),
        b'.' => (b'n', 57409),
        b'/' => (b'o', 57410),
        b'*' => (b'j', 57411),
        b'-' => (b'm', 57412),
        b'+' => (b'k', 57413),
        b'\r' => (b'M', 57414),
        b'=' => (b'X', 57415),
        b',' => (b'l', 57416),
        _ => unreachable!("unknown keypad key"),
    }
}

// 数値を含む最長のキーも PTY キューに直接収まる。途中で別の打鍵を挟まない。
fn key_sequence(args: std::fmt::Arguments<'_>) -> PtyBytes {
    let mut bytes = [0; 15];
    let mut dst = &mut bytes[..];
    dst.write_fmt(args).expect("terminal key fits inline");
    let remaining = dst.len();
    PtyBytes::copy(&bytes[..bytes.len() - remaining])
}

impl App {
    // 小数点などは現在の入力ソースに従う。Kitty のフラグ 1 では
    // DECKPAM が有効でも文字を生むキーは OS に変換させる。
    pub fn keypad_via_text(&self, key: TerminalKey, mods: KeyModifiers) -> bool {
        if !matches!(key, TerminalKey::Keypad(ch) if ch != b'\r') {
            return false;
        }
        let term = &self.tab().term;
        if term.disambiguate_keys() {
            !mods.ctrl && !mods.alt
        } else {
            !term.modes().app_keypad && (cfg!(windows) || (!mods.ctrl && !mods.alt))
        }
    }

    pub(super) fn cursor_key(&self, end: u8) -> [u8; 3] {
        let term = &self.tab().term;
        let ss3 = term.modes().app_cursor_keys && !term.disambiguate_keys();
        [27, if ss3 { b'O' } else { b'[' }, end]
    }

    pub fn send_key(&mut self, key: TerminalKey, mods: KeyModifiers) -> bool {
        use TerminalKey::*;
        if self.searching() {
            self.search_key(key, mods);
            return true;
        }
        if let Keypad(ch) = key
            && ch != b'\r'
            && self.filtering()
        {
            return self.write([ch]);
        }
        if matches!(key, Character('c' | 'C'))
            && mods.ctrl
            && !mods.alt
            && !mods.shift
            && self.tab().shell.as_ref().is_some_and(Shell::is_log)
        {
            // A log can contain escape sequences enabling extended key encodings.
            return self.write(b"\x03");
        }
        let bytes = self.encode_key(key, mods);
        self.write(bytes.as_slice())
    }

    /// 端末が有効にした方式でキーを符号化する。送る前に相手を確かめるキーにも使う。
    pub(super) fn encode_key(&self, key: TerminalKey, mods: KeyModifiers) -> PtyBytes {
        use TerminalKey::*;
        let term = &self.tab().term;
        let modes = *term.modes();
        let kitty = term.disambiguate_keys();
        let modifier = mods.parameter();
        let modified = modifier != 1;
        let extended = |code: u32| {
            if modified {
                key_sequence(format_args!("\x1b[{code};{modifier}u"))
            } else {
                key_sequence(format_args!("\x1b[{code}u"))
            }
        };
        let tilde = |code: u8| {
            if modified {
                key_sequence(format_args!("\x1b[{code};{modifier}~"))
            } else {
                key_sequence(format_args!("\x1b[{code}~"))
            }
        };
        match key {
            Cursor(_) | Function(1..=4) => {
                let sequence = match key {
                    Cursor(code) => self.cursor_key(code as u8),
                    Function(3) if kitty => return tilde(13),
                    Function(n) => [27, if kitty { b'[' } else { b'O' }, b'P' + (n - 1)],
                    _ => unreachable!(),
                };
                if modified {
                    PtyBytes::copy(&[27, b'[', b'1', b';', b'0' + modifier, sequence[2]])
                } else {
                    PtyBytes::copy(&sequence)
                }
            }
            Function(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
            // xterm-256color の kf13..kf24 は Shift + F1..F12 と同じ。
            Function(n @ 13..=24) if !kitty => self.encode_key(
                Function(n - 12),
                KeyModifiers {
                    shift: true,
                    ..mods
                },
            ),
            Function(n) => extended(57363 + u32::from(n)),
            Insert => tilde(2),
            Delete => tilde(3),
            PageUp => tilde(5),
            PageDown => tilde(6),
            Keypad(k) if kitty && k != b'\r' && !mods.ctrl && !mods.alt => PtyBytes::copy(&[k]),
            Keypad(k) if kitty => extended(u32::from(keypad(k).1)),
            Keypad(k) if modes.app_keypad => {
                let end = keypad(k).0;
                if modified {
                    PtyBytes::copy(&[27, b'O', b'0' + modifier, end])
                } else {
                    PtyBytes::copy(&[27, b'O', end])
                }
            }
            Keypad(b'\r') => self.encode_key(Enter, mods),
            Keypad(k) => self.encode_key(Character(char::from(k)), mods),
            Enter | Escape | Backspace | Tab | Character(_) => {
                let ch = match key {
                    Enter => '\r',
                    Escape => '\x1b',
                    Backspace => '\x7f',
                    Tab => '\t',
                    Character(ch) => ch,
                    _ => unreachable!(),
                };
                if kitty && (modified || matches!(key, Escape)) {
                    return extended(ch.to_ascii_lowercase() as u32);
                }
                // レベル 1 は Ctrl+C、Shift+Tab、Alt+文字などの従来の操作を残す。
                let modify = match term.modify_other_keys() {
                    1 => match key {
                        Enter => mods.shift || mods.ctrl,
                        Tab | Escape => mods.ctrl,
                        Character(_) => mods.ctrl && (mods.shift || control(ch).is_none()),
                        _ => false,
                    },
                    2 => modified,
                    _ => false,
                };
                if modify {
                    let code = ch as u32;
                    return key_sequence(format_args!("\x1b[27;{modifier};{code}~"));
                }
                if matches!(key, Tab) && mods.shift {
                    return PtyBytes::copy(if mods.alt {
                        &b"\x1b\x1b[Z"[..]
                    } else {
                        b"\x1b[Z"
                    });
                }
                if matches!(key, Enter) && term.newline_mode() {
                    return PtyBytes::copy(if mods.alt { b"\x1b\r\n" } else { b"\r\n" });
                }
                let ch = if matches!(key, Backspace) {
                    let bs = !kitty && term.modify_other_keys() == 0 && term.backspace_mode();
                    if bs ^ mods.ctrl { '\x08' } else { '\x7f' }
                } else if mods.ctrl {
                    control(ch).map_or(ch, char::from)
                } else {
                    ch
                };
                let mut bytes = [27; 5];
                let start = usize::from(mods.alt);
                let len = ch.encode_utf8(&mut bytes[start..]).len();
                PtyBytes::copy(&bytes[..start + len])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Input, PtyBytes, Shell, tests::app};
    use super::{KeyModifiers, TerminalKey::*};
    use std::sync::mpsc;

    const PLAIN: KeyModifiers = KeyModifiers {
        shift: false,
        alt: false,
        ctrl: false,
    };
    const SHIFT: KeyModifiers = KeyModifiers {
        shift: true,
        ..PLAIN
    };
    const ALT: KeyModifiers = KeyModifiers { alt: true, ..PLAIN };
    const CTRL: KeyModifiers = KeyModifiers {
        ctrl: true,
        ..PLAIN
    };

    fn check(mode: &[u8], cases: &[(super::TerminalKey, KeyModifiers, &str)]) {
        let mut a = app();
        let (tx, input) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(tx, mpsc::channel().1));
        a.tab_mut().term.feed(mode);
        for &(key, mods, expected) in cases {
            a.send_key(key, mods);
            let Input::Write(bytes) = input.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(
                bytes.as_slice(),
                expected.as_bytes(),
                "{key:?} {expected:?}"
            );
            assert!(matches!(bytes, PtyBytes::Inline { .. }));
            assert!(input.try_recv().is_err());
        }
    }

    #[test]
    fn xterm_function_and_editing_keys_preserve_modifiers() {
        // xterm-256color の kf1..kf12 と kIC / kDC / kPRV / kNXT。
        let codes = [
            "\x1bOP", "\x1bOQ", "\x1bOR", "\x1bOS", "\x1b[15~", "\x1b[17~", "\x1b[18~", "\x1b[19~",
            "\x1b[20~", "\x1b[21~", "\x1b[23~", "\x1b[24~",
        ];
        for (i, code) in codes.into_iter().enumerate() {
            check(b"", &[(Function(i as u8 + 1), PLAIN, code)]);
        }
        check(
            b"\x1b[?1h",
            &[
                (Function(1), SHIFT, "\x1b[1;2P"),
                (Function(3), CTRL, "\x1b[1;5R"),
                (Function(4), ALT, "\x1b[1;3S"),
                (
                    Function(5),
                    KeyModifiers {
                        shift: true,
                        ..CTRL
                    },
                    "\x1b[15;6~",
                ),
                (Function(12), SHIFT, "\x1b[24;2~"),
                (Insert, SHIFT, "\x1b[2;2~"),
                (Delete, CTRL, "\x1b[3;5~"),
                (PageUp, ALT, "\x1b[5;3~"),
                (PageDown, KeyModifiers { ctrl: true, ..ALT }, "\x1b[6;7~"),
                (Enter, ALT, "\x1b\r"),
                (Backspace, ALT, "\x1b\x7f"),
                (Backspace, CTRL, "\x08"),
                (Tab, SHIFT, "\x1b[Z"),
                (Character('b'), ALT, "\x1bb"),
            ],
        );
    }

    #[test]
    fn decbkm_swaps_only_legacy_backspace_and_ctrl_backspace() {
        let default = [(Backspace, PLAIN, "\x7f"), (Backspace, CTRL, "\x08")];
        check(b"", &default);
        check(
            b"\x1b[?67h",
            &[
                (Backspace, PLAIN, "\x08"),
                (Backspace, CTRL, "\x7f"),
                (Backspace, ALT, "\x1b\x08"),
                (Backspace, KeyModifiers { ctrl: true, ..ALT }, "\x1b\x7f"),
                (Character('h'), CTRL, "\x08"),
                (Delete, PLAIN, "\x1b[3~"),
            ],
        );
        check(b"\x1b[?67h\x1b[?67l", &default);
        check(b"\x1b[?67h\x1b[>4;1m", &default);
        check(
            b"\x1b[?67h\x1b[>4;2m",
            &[
                (Backspace, PLAIN, "\x7f"),
                (Backspace, CTRL, "\x1b[27;5;127~"),
            ],
        );
        check(
            b"\x1b[?67h\x1b[>1u",
            &[(Backspace, PLAIN, "\x7f"), (Backspace, CTRL, "\x1b[127;5u")],
        );
    }

    #[test]
    fn upper_function_keys_use_terminfo_until_kitty_is_enabled() {
        let codes = [
            "\x1b[1;2P",
            "\x1b[1;2Q",
            "\x1b[1;2R",
            "\x1b[1;2S",
            "\x1b[15;2~",
            "\x1b[17;2~",
            "\x1b[18;2~",
            "\x1b[19;2~",
            "\x1b[20;2~",
            "\x1b[21;2~",
            "\x1b[23;2~",
            "\x1b[24;2~",
        ];
        for (i, code) in codes.into_iter().enumerate() {
            let n = i as u8;
            check(
                b"",
                &[
                    (Function(n + 13), PLAIN, code),
                    (Function(n + 1), SHIFT, code),
                ],
            );
        }
        check(
            b"\x1b[>1u",
            &[
                (Function(13), PLAIN, "\x1b[57376u"),
                (Function(24), CTRL, "\x1b[57387;5u"),
            ],
        );
    }

    #[test]
    fn legacy_controls_follow_the_character_on_jis_and_us_layouts() {
        for (i, ch) in ('a'..='z').enumerate() {
            assert_eq!(super::control(ch), Some(i as u8 + 1));
            assert_eq!(super::control(ch.to_ascii_uppercase()), Some(i as u8 + 1));
        }
        check(
            b"",
            &[
                (Character(' '), CTRL, "\0"),
                (Character('@'), CTRL, "\0"),
                (Character('['), CTRL, "\x1b"),
                (Character('\\'), CTRL, "\x1c"),
                (Character('¥'), CTRL, "\x1c"),
                (Character(']'), CTRL, "\x1d"),
                (Character('^'), CTRL, "\x1e"),
                (Character('~'), CTRL, "\x1e"),
                (Character('_'), CTRL, "\x1f"),
                (Character('/'), CTRL, "\x1f"),
                (Character(':'), CTRL, ":"),
            ],
        );
    }

    #[test]
    fn filter_accepts_keypad_text_in_every_terminal_mode() {
        for mode in ["", "\x1b=", "\x1b[>1u", "\x1b=\x1b[>1u"] {
            let mut a = app();
            let term = &mut a.tab_mut().term;
            term.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x075\r\n\x1b]133;D;0\x07");
            term.feed(mode.as_bytes());
            a.toggle_filter();
            a.send_key(Keypad(b'5'), PLAIN);
            a.send_key(Keypad(b'\r'), PLAIN);
            a.send_key(Cursor('A'), PLAIN);
            assert_eq!(a.tab().filter.as_ref().unwrap().query(), "5", "{mode:?}");
        }
    }

    #[test]
    fn kitty_keeps_text_keypad_keys_as_text_even_in_application_mode() {
        for mode in [b"\x1b[>1u".as_slice(), b"\x1b=\x1b[>1u"] {
            let mut a = app();
            a.tab_mut().term.feed(mode);
            assert!(a.keypad_via_text(Keypad(b'.'), PLAIN));
            assert!(a.keypad_via_text(Keypad(b'5'), SHIFT));
            assert!(!a.keypad_via_text(Keypad(b'5'), CTRL));
            assert!(!a.keypad_via_text(Keypad(b'+'), ALT));
            assert!(!a.keypad_via_text(Keypad(b'\r'), PLAIN));
            check(
                mode,
                &[
                    (Keypad(b'0'), PLAIN, "0"),
                    (Keypad(b'5'), PLAIN, "5"),
                    (Keypad(b'9'), SHIFT, "9"),
                    (Keypad(b'.'), PLAIN, "."),
                    (Keypad(b','), PLAIN, ","),
                    (Keypad(b'+'), PLAIN, "+"),
                    (Keypad(b'-'), PLAIN, "-"),
                    (Keypad(b'*'), PLAIN, "*"),
                    (Keypad(b'/'), PLAIN, "/"),
                    (Keypad(b'='), PLAIN, "="),
                    (Keypad(b'\r'), PLAIN, "\x1b[57414u"),
                    (Keypad(b'5'), CTRL, "\x1b[57404;5u"),
                    (Keypad(b'+'), ALT, "\x1b[57413;3u"),
                ],
            );
        }
    }

    #[test]
    fn keyboard_negotiation_distinguishes_newline_submit_and_interrupt() {
        check(
            b"\x1b[>1u",
            &[
                (Enter, PLAIN, "\r"),
                (Tab, PLAIN, "\t"),
                (Backspace, PLAIN, "\x7f"),
                (Enter, SHIFT, "\x1b[13;2u"),
                (Tab, SHIFT, "\x1b[9;2u"),
                (Escape, PLAIN, "\x1b[27u"),
                (Character('c'), CTRL, "\x1b[99;5u"),
                (Character('j'), CTRL, "\x1b[106;5u"),
                (Character('i'), CTRL, "\x1b[105;5u"),
                (Character('b'), ALT, "\x1b[98;3u"),
                (Character(' '), CTRL, "\x1b[32;5u"),
                (Cursor('D'), SHIFT, "\x1b[1;2D"),
                (Function(3), PLAIN, "\x1b[13~"),
                (Keypad(b'\r'), PLAIN, "\x1b[57414u"),
            ],
        );
        check(
            b"\x1b[>4;1m",
            &[
                (Enter, SHIFT, "\x1b[27;2;13~"),
                (Enter, CTRL, "\x1b[27;5;13~"),
                (Tab, SHIFT, "\x1b[Z"),
                (Character('c'), CTRL, "\x03"),
                (Character('b'), ALT, "\x1bb"),
                (Character(' '), CTRL, "\0"),
                (Character(':'), CTRL, "\x1b[27;5;58~"),
            ],
        );
        check(
            b"\x1b[>4;2m",
            &[
                (Enter, SHIFT, "\x1b[27;2;13~"),
                (Tab, SHIFT, "\x1b[27;2;9~"),
                (Character('c'), CTRL, "\x1b[27;5;99~"),
            ],
        );
        check(
            b"\x1b[>1u\x1b[<u",
            &[
                (Enter, PLAIN, "\r"),
                (Escape, PLAIN, "\x1b"),
                (Character('c'), CTRL, "\x03"),
            ],
        );
        check(
            b"\x1b=\x1b[20h",
            &[
                (Enter, PLAIN, "\r\n"),
                (Keypad(b'5'), PLAIN, "\x1bOu"),
                (Keypad(b'\r'), PLAIN, "\x1bOM"),
                (Keypad(b'+'), PLAIN, "\x1bOk"),
            ],
        );
    }
}
