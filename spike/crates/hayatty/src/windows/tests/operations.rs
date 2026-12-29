//! 操作のメッセージを `procedure` に渡し、変わった所だけを無効にして描くことを確かめる。
use super::{tests::Pump, *};
use crate::{
    app::tests::{agent_lines, connect_output, rewrites},
    shell::Output,
};

/// 点滅しないカーソル。画素を比べる間に消えない。
const STEADY: &str = "\x1b[2 q";
const NOTHING: (Vec<usize>, Vec<&str>) = (Vec::new(), Vec::new());
const ALL_BARS: [&str; 4] = ["title", "sidebar", "tabs", "status"];

#[test]
fn explorer_registration_keeps_processing_window_messages_and_output() {
    use crate::preferences::{Page, SETTINGS};
    use std::fs;

    Pump::run(|p| {
        let root = std::env::temp_dir().join(format!("hayatty-menu-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let script = root.join("wait.ps1");
        fs::write(
            &script,
            r#"param([switch] $Interactive)
$deadline = [DateTime]::UtcNow.AddSeconds(30)
[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'ready'), '1')
while (-not [IO.File]::Exists((Join-Path $PSScriptRoot 'release'))) {
    if ([DateTime]::UtcNow -gt $deadline) { exit 2 }
    Start-Sleep -Milliseconds 10
}
exit 1223"#,
        )
        .unwrap();
        with_app(|a| {
            a.settings = true;
            a.page = Page::Windows;
            a.options = vec![false; SETTINGS.len()];
            a.register_folder_menu(move || crate::associations::register_primary_menu(&script));
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !root.join("ready").exists() {
            p.flush();
            assert!(Instant::now() < deadline);
            assert_eq!(with_app(|a| a.registering_folder_menu()), Some(true));
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: このスレッドのウィンドウにデータを含まないメッセージを送る。
        assert_ne!(unsafe { PostMessageW(p.hwnd, WM_NULL, 0, 0) }, 0);
        while p.step().0 != WM_NULL {}
        p.show("ready");
        with_app(|a| {
            assert!(a.tab().term.row_text(0).contains("ready"));
            assert!(a.registering_folder_menu());
            assert!(a.message.is_none());
        })
        .unwrap();
        fs::write(root.join("release"), "").unwrap();
        while with_app(|a| a.registering_folder_menu()) == Some(true) {
            p.step();
        }
        fs::remove_dir_all(root).unwrap();
        with_app(|a| {
            let message = a.message.as_deref().unwrap();
            assert!(message.contains(tr!("キャンセル", "Canceled")));
        })
        .unwrap();
    });
}

impl Pump {
    /// 端末の行の外にある部分。
    fn bars() -> [(&'static str, [i32; 4]); 4] {
        let (left, w, h) = with_app(|a| (a.left(), a.width, a.height)).unwrap();
        let areas = [
            [0, 0, w, BAR],
            [0, BAR, left, h],
            [left, BAR, w, BAR + 41],
            [left, h - BOTTOM, w, h],
        ];
        std::array::from_fn(|i| (ALL_BARS[i], areas[i]))
    }

    /// 描き直しを待っている所。端末の行と、その外の部分に分ける。
    fn damage(&self) -> (Vec<usize>, Vec<&'static str>) {
        (self.stale_rows(), self.stale(Self::bars().into_iter()))
    }

    /// 操作のメッセージを、キューを通さずに処理させる。
    fn send(&self, message: u32, w: WPARAM, l: LPARAM) {
        // SAFETY: ポインタを含むメッセージは渡さない。
        unsafe { procedure(self.hwnd, message, w, l) };
    }

    /// 端末のセルの中央。ウィンドウの中の座標で返す。
    fn cell(row: i32, col: i32) -> (i32, i32) {
        with_app(|a| {
            let (cw, lh) = (a.font.cell_width(), a.font.line_height());
            (a.left() + PAD + col * cw + cw / 2, TOP + row * lh + lh / 2)
        })
        .unwrap()
    }

    fn pack((x, y): (i32, i32)) -> LPARAM {
        (u32::from(x as i16 as u16) | u32::from(y as i16 as u16) << 16) as LPARAM
    }

    /// ホイールを回す。正なら上へ動かす。
    fn wheel(&self, (x, y): (i32, i32), detents: i16) {
        let mut point = POINT { x, y };
        // SAFETY: このスレッドのウィンドウの中の座標を、画面の座標に直す。
        assert_ne!(unsafe { ClientToScreen(self.hwnd, &mut point) }, 0);
        let w = usize::from((detents * 120) as u16) << 16;
        self.send(WM_MOUSEWHEEL, w, Self::pack((point.x, point.y)));
    }

    /// 左ボタンを押すか離す。
    fn button(&self, at: (i32, i32), down: bool) {
        let message = if down { WM_LBUTTONDOWN } else { WM_LBUTTONUP };
        self.send(message, usize::from(down), Self::pack(at));
        if !down {
            // ReleaseCapture の通知は、クラスに登録していない `procedure` には届かない。
            self.send(WM_CAPTURECHANGED, 0, 0);
        }
    }

    fn focus(&self, focused: bool) {
        let message = if focused { WM_SETFOCUS } else { WM_KILLFOCUS };
        self.send(message, 0, 0);
    }

    /// 前面のタブに出力を届け、描く前まで進める。
    fn feed(&mut self, text: &str) {
        self.print(text);
        while self.step().0 != DATA {}
    }

    /// 更新周期を待たずに、受けた出力をすぐ無効にさせる。
    fn feed_now(&mut self, text: &str) {
        state(|s| s.frames.reset(self.hwnd));
        // 遅い機械で、1 秒後の解放が出力より先に届かないようにする。
        // SAFETY: このスレッドのウィンドウのタイマーを止める。
        unsafe { KillTimer(self.hwnd, repaint::RELEASE) };
        self.feed(text);
    }

    /// 出力の中には、描画を頼まずに表示を変えるものがある。保留中に置き換わったコマンドの操作ボタンと、
    /// 検索が解いた保留の 2 つ。それを次の描画に入れる。
    fn catch_up(&self) {
        state(|s| {
            let a = &s.app;
            if a.holding_frame() || a.searching() {
                s.refresh(self.hwnd);
            }
        });
    }

    /// 左上の隅が、ほかのウィンドウの陰から出たことにする。
    fn expose(&self) {
        let corner = RECT {
            left: 2,
            top: 2,
            right: 9,
            bottom: 9,
        };
        // SAFETY: このスレッドのウィンドウの一部を無効にする。
        unsafe { InvalidateRect(self.hwnd, &corner, 0) };
    }

    /// 全面を描き直す。
    fn redraw(&mut self) {
        // SAFETY: このスレッドのウィンドウの全面を無効にする。
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
        self.flush();
    }

    /// 無効にした所だけを描いた画面が、全面を描いた画面と同じになる。
    fn check(&mut self, label: &str) {
        self.settle();
        let partial = self.pixels();
        self.redraw();
        let wrong = partial.iter().zip(self.pixels()).position(|(a, b)| *a != b);
        let at = wrong.map(|i| (i as i32 % Self::SIZE.0, i as i32 / Self::SIZE.0));
        assert_eq!(at, None, "{label}");
    }

    fn center([left, top, right, bottom]: [i32; 4]) -> (i32, i32) {
        ((left + right) / 2, (top + bottom) / 2)
    }

    /// 印の画素を置く。そこを描き直せば消える。
    fn stain(&self, spots: &[(i32, i32)]) {
        // SAFETY: このスレッドのウィンドウにだけ描く。
        unsafe {
            let dc = GetDC(self.hwnd);
            for &(x, y) in spots {
                SetPixelV(dc, x, y, 0xff00ff);
            }
            ReleaseDC(self.hwnd, dc);
        }
    }

    fn stained(&self, (x, y): (i32, i32)) -> bool {
        self.pixels()[(y * Self::SIZE.0 + x) as usize] & 0xff_ffff == 0xff00ff
    }
}

#[test]
fn a_wheel_that_moves_nothing_paints_nothing() {
    Pump::run(|p| {
        p.show(&(STEADY.to_owned() + &"log\r\n".repeat(40)));
        let at = Pump::cell(5, 5);
        for screen in ["", "\x1b[?1049h\x1b[Hless"] {
            if !screen.is_empty() {
                p.show(screen);
            }
            for _ in 0..3 {
                p.wheel(at, -1);
                assert_eq!(p.damage(), NOTHING, "{screen:?}");
            }
        }
        // 代替画面には、上にも動く先が無い。
        p.wheel(at, 1);
        assert_eq!(p.damage(), NOTHING);
        p.check("wheel");
    });
}

#[test]
fn selected_rows_look_the_same_after_moving_to_the_history() {
    let wide = "wide ".repeat(40);
    // 短い行だけなら、行が履歴へ移っても描き直さない。空の行、折り返す行、全角文字の行も移す。
    for (lines, quiet) in [
        (vec!["log", "a longer line"], true),
        (vec!["log", "", &wide, "日本語の行"], false),
    ] {
        let text: String = lines
            .iter()
            .cycle()
            .take(60)
            .fold(STEADY.into(), |text, line| text + line + "\r\n");
        Pump::run(move |p| {
            p.show(&text);
            p.wheel(Pump::cell(5, 5), 1);
            p.settle();
            let history = with_app(|a| a.tab().history.rows.len()).unwrap() as i32;
            assert!(history > 0);
            for (from, to) in [
                ((history - 1, 2), (history + 6, 3)),
                ((history, 30), (history + 3, 60)),
            ] {
                let (from, to) = (Pump::cell(from.0, from.1), Pump::cell(to.0, to.1));
                p.button(from, true);
                p.send(WM_MOUSEMOVE, 1, Pump::pack(to));
                p.button(to, false);
                p.settle();
                for n in 0..4 {
                    assert!(with_app(|a| a.selection.is_some()).unwrap());
                    p.feed_now("next\r\n");
                    assert!(!quiet || p.damage() == NOTHING, "{n}");
                    p.check(&format!("{quiet}, {n}"));
                }
            }
        });
    }
}

#[test]
fn sidebar_capture_tracks_the_last_position_and_cancels_on_capture_loss() {
    Pump::run(|p| {
        let y = LIST + 10;
        let left = || with_app(|a| a.left()).unwrap();
        let start = left() - 1;
        p.button((start, y), true);
        p.send(WM_MOUSEMOVE, 1, Pump::pack((start + 64, y)));
        assert_eq!(left(), start + 65);
        p.check("sidebar drag");
        p.button((start + 80, y), false);
        assert_eq!(left(), start + 81);
        p.check("sidebar release");
        p.button((start + 80, y), true);
        p.send(WM_MOUSEMOVE, 1, Pump::pack((start, y)));
        // SAFETY: Only this thread's capture is released.
        unsafe { ReleaseCapture() };
        p.send(WM_CAPTURECHANGED, 0, 0);
        assert_eq!(left(), start + 81);
        p.check("sidebar capture lost");
    });
}

#[test]
fn a_sidebar_repaints_only_when_it_scrolls() {
    Pump::run(|p| {
        let at = (20, LIST + 10);
        p.wheel(at, -1);
        assert_eq!(p.damage(), NOTHING);
        with_app(|a| {
            while a.spaces.len() <= a.visible() {
                let mut space = crate::app::tests::app().spaces.remove(0);
                space.id = a.spaces.len() + 1;
                a.spaces.push(space);
            }
        });
        p.redraw();
        for (detents, moves) in [(1, false), (-1, true), (-1, false), (1, true)] {
            p.wheel(at, detents);
            assert_eq!(p.damage().1.contains(&"sidebar"), moves, "{detents}");
            p.check("sidebar");
        }
        // 開いている設定には、動くものが無い。
        with_app(App::open_settings);
        p.redraw();
        p.wheel(at, -1);
        assert_eq!(p.damage(), NOTHING);
    });
}

#[test]
fn a_wheel_at_the_latest_row_repaints_only_what_it_clears() {
    Pump::run(|p| {
        let link = "see https://example.invalid/one\r\n";
        p.show(&(STEADY.to_owned() + &link.repeat(40)));
        let at = Pump::cell(5, 8);
        with_app(|a| a.click_count(at.0, at.1, 2));
        with_app(App::finish_selection);
        assert!(with_app(|a| a.range().is_some()).unwrap());
        p.redraw();
        p.wheel(at, -1);
        assert!(with_app(|a| a.range().is_none()).unwrap());
        assert_eq!(p.damage(), (vec![5], vec![]));
        p.check("selection");

        let hover = with_app(|a| a.update_hover(Target::Screen, at.0, at.1));
        assert_eq!(hover, Some(true));
        p.redraw();
        p.wheel(at, -1);
        assert_eq!(p.damage(), (vec![5], vec!["status"]));
        p.check("link");

        p.feed("\x1b[?2026h\x1b7\x1b[3;1Hheld\x1b8");
        assert_eq!(with_app(|a| a.holding_frame()), Some(true));
        assert_eq!(p.damage(), NOTHING);
        p.wheel(at, -1);
        assert_eq!(with_app(|a| a.holding_frame()), Some(false));
        assert_eq!(p.damage(), (vec![2], vec![]));
        p.check("held frame");
    });
}

#[test]
fn composition_font_matches_the_text_in_each_field() {
    let mut app = crate::app::tests::app();
    app.font.family = "Segoe UI".into();
    app.font.size = 18;
    app.font.terminal_size = 15;
    app.set_display_scale(1.5);
    let check = |app: &App, target, height| {
        let font = composition_font(app);
        let face = wide(app.font.name(target));
        assert_eq!(&font.lfFaceName[..face.len()], face.as_slice());
        assert_eq!(font.lfHeight, height);
    };
    check(&app, FontTarget::Japanese, -23);
    app.tab_mut()
        .term
        .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07abc\r\n\x1b]133;D;0\x07");
    app.toggle_filter();
    assert!(app.tab().filter.is_some());
    check(&app, FontTarget::Japanese, -23);
    app.toggle_history_search();
    check(&app, FontTarget::Ui, -27);
    app.toggle_history_search();
    app.begin_rename(Target::Workspace(0));
    check(&app, FontTarget::Ui, -27);
    app.finish_rename(false);
    check(&app, FontTarget::Japanese, -23);
}

#[test]
fn composition_start_updates_the_windows_font_after_size_and_scale_changes() {
    Pump::run(|p| {
        // SAFETY: check availability on this thread without switching the user's IME.
        unsafe {
            let context = ImmGetContext(p.hwnd);
            if context.is_null() {
                eprintln!("入力コンテキストを利用できないため、OS の書体の確認を省略");
                return;
            }
            ImmReleaseContext(p.hwnd, context);
        }
        let check = |target, height| {
            p.send(WM_IME_STARTCOMPOSITION, 0, 0);
            let mut font = LOGFONTW::default();
            // SAFETY: Pump owns the window. Read the input context on this thread
            // and release it before dispatching any further messages.
            let read = unsafe {
                let context = ImmGetContext(p.hwnd);
                assert!(!context.is_null());
                let read = ImmGetCompositionFontW(context, &mut font);
                ImmReleaseContext(p.hwnd, context);
                read
            };
            p.send(WM_IME_ENDCOMPOSITION, 0, 0);
            assert_ne!(read, 0);
            let face = with_app(|a| wide(a.font.name(target))).unwrap();
            assert_eq!(&font.lfFaceName[..face.len()], face.as_slice());
            assert_eq!(font.lfHeight, height);
        };
        for (size, heights) in [
            (10, [-10, -15, -20]),
            (15, [-15, -23, -30]),
            (24, [-24, -36, -48]),
        ] {
            for (scale, height) in [1., 1.5, 2.].into_iter().zip(heights) {
                with_app(|a| {
                    a.font.terminal_size = size;
                    a.set_display_scale(scale);
                });
                check(FontTarget::Japanese, height);
            }
        }
        with_app(|a| {
            a.font.family = "Segoe UI".into();
            a.font.size = 18;
            a.toggle_history_search();
        });
        check(FontTarget::Ui, -36);
    });
}

#[test]
fn system_caret_tracks_the_painted_cell_and_releases_on_blur() {
    Pump::run(|p| {
        p.show(&("log\r\n".repeat(80) + STEADY + "\x1b[6;3H"));
        p.focus(true);
        let check = |p: &Pump, row, column| {
            let info = thread_caret();
            assert_eq!(info.hwndCaret, p.hwnd);
            let r = info.rcCaret;
            let (x, y, h) = with_app(|a| {
                let cw = a.font.cell_width();
                let lh = a.font.line_height();
                (a.left() + PAD + column * cw, TOP + row * lh, lh)
            })
            .unwrap();
            assert_eq!((r.left, r.top, r.bottom - r.top), (x, y, h));
        };
        check(p, 5, 2);
        p.show("abc");
        check(p, 5, 5);
        let at = Pump::cell(5, 5);
        p.wheel(at, 1);
        p.flush();
        p.show("\x1b[12;8H");
        p.wheel(at, -10);
        p.flush();
        check(p, 11, 7);
        p.focus(false);
        assert!(thread_caret().hwndCaret.is_null());
        p.redraw();
        assert!(thread_caret().hwndCaret.is_null());
        with_app(|a| a.bar_width = 0);
        p.focus(true);
        check(p, 11, 7);
        let r = thread_caret().rcCaret;
        assert_eq!(r.right - r.left, system_bar_width());
        assert!(r.right - r.left >= 2);
        p.focus(false);
    });
}

fn thread_caret() -> GUITHREADINFO {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Pump owns this thread's queue. Do not query the foreground thread.
    assert_ne!(
        unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &mut info) },
        0
    );
    info
}

#[test]
fn system_caret_uses_the_active_pane_and_device_row_grid() {
    Pump::run(|p| {
        let mut app = crate::app::panes::tests::split_app();
        let mut caret = NativeCaret::default();
        for scale in [1., 1.25, 1.5] {
            app.set_display_scale(scale);
            let px = |n: i32| (n as f32 * scale).round() as i32;
            for (tab, col) in [(2, 1), (0, 2), (1, 3)] {
                app.select_tab(tab);
                app.tab_mut()
                    .term
                    .feed(format!("\x1b[10;{col}H").as_bytes());
                caret.update(p.hwnd, &app, None);
                let r = thread_caret().rcCaret;
                let x = app.pane_area().left + PAD + (col - 1) * app.font.cell_width();
                let h = app.row_grid().pixels();
                assert_eq!(
                    (r.left, r.top, r.bottom - r.top),
                    (px(x), px(TOP) + 9 * h, h)
                );
            }
        }
    });
}

#[test]
fn system_caret_follows_the_visible_text_in_each_input_field() {
    Pump::run(|p| {
        p.show("\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07abc\r\n\x1b]133;D;0\x07");
        p.focus(true);
        with_app(App::toggle_filter);
        with_app(|a| a.write("ab"));
        p.redraw();
        let r = thread_caret().rcCaret;
        let x = with_app(|a| a.left() + PAD + 9 + 2 * a.font.cell_width()).unwrap();
        assert_eq!((r.left, r.top), (x, TOP + 34));
        with_app(App::toggle_filter);
        with_app(App::toggle_history_search);
        p.redraw();
        let empty = thread_caret().rcCaret;
        with_app(|a| a.write("Wi"));
        p.redraw();
        let search = thread_caret().rcCaret;
        assert_eq!(search.top, BAR + 10);
        assert!(search.left > empty.left);
        with_app(App::toggle_history_search);
        let (x, y) = with_app(|a| {
            a.begin_rename(Target::Workspace(0));
            a.write("Wi");
            a.rename.as_ref().unwrap().origin(a.width, a.height)
        })
        .unwrap();
        p.redraw();
        let rename = thread_caret().rcCaret;
        assert_eq!(rename.top, y + 62);
        assert_eq!(rename.left - (x + 31), search.left - empty.left);
        with_app(|a| a.finish_rename(false));
        p.redraw();
        let r = thread_caret().rcCaret;
        assert_eq!((r.left, r.top), with_app(|a| a.cursor_cell()).unwrap());
        p.focus(false);
    });
}

#[test]
fn a_focus_change_repaints_only_the_cursor() {
    Pump::run(|p| {
        p.show(&("log\r\n".repeat(10) + "\x1b[6;3H"));
        for (cursor, rows) in [
            ("\x1b[2 q", vec![5]),
            ("\x1b[4 q", vec![5]),
            ("\x1b[6 q", vec![5]),
            ("\x1b[?25l", vec![]),
        ] {
            p.show(cursor);
            for focused in [true, false, true, false] {
                p.focus(focused);
                let label = format!("{cursor:?}, focused {focused}");
                assert_eq!(p.damage(), (rows.clone(), vec![]), "{label}");
                p.check(&label);
            }
        }
    });
}

#[test]
fn a_click_repaints_the_chosen_command_and_a_release_nothing() {
    Pump::run(|p| {
        let run =
            "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\ntwo\r\n\x1b]133;D;0\x07";
        p.show(&(STEADY.to_owned() + "plain\r\n" + &run.repeat(3)));
        for (row, rows, bars) in [
            // コマンドの無い行。
            (0, vec![], vec![]),
            (15, vec![], vec![]),
            (4, vec![4, 5, 6], vec!["status"]),
            // 同じコマンドの中。
            (6, vec![], vec![]),
            (1, vec![1, 2, 3, 4, 5, 6], vec![]),
            (0, vec![1, 2, 3], vec!["status"]),
        ] {
            let at = Pump::cell(row, 5);
            p.button(at, true);
            assert_eq!(p.damage(), (rows, bars), "press at {row}");
            p.check(&format!("press at {row}"));
            p.button(at, false);
            assert_eq!(p.damage(), NOTHING, "release at {row}");
        }
        // 見出しを押して離しても、並べ替えていなければ何も変わらない。
        let tab = with_app(|a| (a.header_x(1) + 60, BAR + 20)).unwrap();
        p.button(tab, true);
        p.flush();
        p.button(tab, false);
        assert_eq!(p.damage(), NOTHING);
        p.check("release on a tab");
    });
}

#[test]
fn a_release_drops_the_highlight_of_an_expired_selection() {
    Pump::run(|p| {
        p.show(&(STEADY.to_owned() + &"log 0123456789\r\n".repeat(60)));
        p.wheel(Pump::cell(5, 5), 5);
        p.check("history");
        let end = Pump::cell(5, 6);
        p.button(Pump::cell(3, 2), true);
        p.send(WM_MOUSEMOVE, 1, Pump::pack(end));
        p.flush();
        // 選んだ行が履歴から消えると、離したときに選択を解く。
        let expired = with_app(|a| {
            a.tab_mut().term.history_mut().clear();
            let first = a.tab().term.history().first_id();
            matches!(a.selection, Some(Selection::Anchored { anchor, end, .. })
                if anchor != end && anchor.line.max(end.line) < first)
        });
        // 残っていれば、本物のクリップボードに書き込んでしまう。
        assert_eq!(expired, Some(true));
        p.button(end, false);
        assert_eq!(with_app(|a| a.selection.is_none()), Some(true));
        assert_eq!(p.damage(), (vec![3, 4, 5], vec![]));
        p.check("expired selection");
    });
}

#[test]
fn git_and_notice_changes_paint_only_their_bars() {
    Pump::run(|p| {
        let sender = with_app(|a| connect_output(&mut a.spaces[0].tabs[0])).unwrap();
        let wake = |p: &mut Pump| p.feed_now("");
        p.show(STEADY);
        with_app(|a| {
            a.changes.value = Some(crate::changes::Repository {
                name: "repo".into(),
                host: None,
                branch: "main".into(),
                changes: Some(crate::changes::Changes {
                    added: 12,
                    removed: 3,
                }),
            });
        });
        p.redraw();
        let [title, sidebar, tabs, status] = Pump::bars().map(|(_, area)| Pump::center(area));
        let text = Pump::cell(9, 60);
        // Git の管理外のフォルダへ移ると、上下のバーの表示が消える。
        with_app(|a| a.tab_mut().dir = "elsewhere".into());
        wake(p);
        assert_eq!(p.damage(), (vec![], vec!["title", "status"]));
        p.stain(&[title, sidebar, tabs, text, status]);
        p.flush();
        assert!([sidebar, tabs, text].iter().all(|&spot| p.stained(spot)));
        assert!(!p.stained(title) && !p.stained(status));
        p.redraw();

        let notice = Output::from_bytes(b"\x1b]9;done\x07");
        sender.send(notice).unwrap();
        wake(p);
        assert_eq!(p.damage().1, ALL_BARS);
        p.flush();
        // 通知を出したタブの名前は、見出しと、ステータスバーの通知に出る。
        let name = Output::from_bytes(b"\x1b]2;build\x07");
        sender.send(name).unwrap();
        wake(p);
        assert_eq!(p.damage(), (vec![], vec!["tabs", "status"]));
        p.stain(&[title, sidebar, text]);
        p.flush();
        assert!([title, sidebar, text].iter().all(|&spot| p.stained(spot)));
        p.redraw();
        p.check("notice");
    });
}

#[test]
fn an_operation_during_a_wait_paints_only_what_changed() {
    Pump::run(|p| {
        p.show(&(STEADY.to_owned() + &"log\r\n".repeat(40)));
        let bars = Pump::bars().map(|(_, area)| Pump::center(area));
        let spots: Vec<_> = bars.into_iter().chain([Pump::cell(9, 60)]).collect();
        let waiting = || state(|s| s.frames.waiting()) == Some(true);
        p.print_between_frames("\r\nfirst");
        // 何も変えない操作は、待っている出力の描画を早めない。
        p.wheel(Pump::cell(5, 5), -1);
        assert_eq!(p.damage(), NOTHING);
        assert!(waiting());
        // カーソルの形と一緒に、待っている出力も描く。残りの行は画素を移すだけで済む。
        p.focus(true);
        assert!(!waiting());
        assert_eq!(p.damage(), (vec![0, 18, 19], vec![]));
        p.stain(&spots);
        while p.step().0 != WM_PAINT {}
        assert!(spots.iter().all(|&spot| p.stained(spot)));
        p.redraw();

        // 待っている出力は、ほかのウィンドウの陰から出た所と一緒に描く。
        for stained in [true, false] {
            p.print_between_frames("\r\nsecond");
            p.expose();
            if stained {
                p.stain(&bars);
            }
            while p.step().0 != WM_PAINT {}
            assert!(!waiting());
            if stained {
                assert!(bars.iter().all(|&spot| p.stained(spot)));
                p.redraw();
            }
            p.check("exposed corner");
        }

        // 操作の後、描く前に届いた出力も一緒に描く。
        p.print_between_frames("\r\nthird");
        p.focus(false);
        p.msg.message = WM_NULL; // 描画より先に、次の出力を受ける。
        p.feed("\r\nfourth");
        while p.step().0 != WM_PAINT {}
        p.check("output after an operation");
    });
}

#[test]
fn a_rewritten_screen_paints_only_the_changed_row() {
    Pump::run(|p| {
        let frame = |way: usize, mark| rewrites(0, &agent_lines(mark)).swap_remove(way);
        p.show(STEADY);
        for way in 0..rewrites(0, &[]).len() {
            p.show(&frame(way, ' ').1);
            for (mark, rows) in [('|', vec![4]), ('/', vec![4]), ('/', vec![])] {
                let (name, bytes) = frame(way, mark);
                p.feed_now(&bytes);
                assert_eq!(p.damage(), (rows, vec![]), "{name}, {mark}");
                p.check(name);
            }
        }
    });
}

#[test]
fn a_rewrite_in_two_reads_never_repaints_the_window() {
    Pump::run(|p| {
        let frame = |way: usize, mark| rewrites(0, &agent_lines(mark)).swap_remove(way);
        p.show(STEADY);
        let full_paints = || state(|s| s.repaint.full_paints).unwrap();
        for way in 0..rewrites(0, &[]).len() {
            p.show(&frame(way, ' ').1);
            let (name, bytes) = frame(way, '|');
            let (first, last) = bytes.split_at(bytes.floor_char_boundary(bytes.len() / 2));
            p.feed_now(first);
            assert!(p.stale_rows().len() > 1, "{name}");
            // ウィンドウを動かしている間などは、頼んだ描画より先に残りが届く。無効にした行の
            // 多くは、元の文字に戻る。
            p.print(last);
            p.send(DATA, 0, 0);
            let before = full_paints();
            while p.step().0 != WM_PAINT {}
            assert_eq!(full_paints(), before, "{name}");
            p.check(name);
        }
    });
}

#[test]
fn a_pause_or_minimizing_drops_the_copy_of_the_painted_text() {
    Pump::run(|p| {
        let frame = rewrites(0, &agent_lines(' ')).swap_remove(0).1;
        p.show(&(STEADY.to_owned() + &frame));
        let rewrite = |p: &mut Pump| {
            p.feed_now(&frame);
            p.damage()
        };
        assert_eq!(rewrite(p), NOTHING);
        for minimized in [false, true] {
            if minimized {
                p.send(WM_SIZE, SIZE_MINIMIZED as WPARAM, 0);
                with_app(|a| a.change_visibility(true));
            } else {
                // 最後の描画から 1 秒たった。
                p.send(WM_TIMER, repaint::RELEASE, 0);
            }
            // 比べる相手が無いので、書いた行をすべて描く。4 行目は空のままで、印が付かない。
            let written = (vec![0, 1, 2, 4, 5, 6, 7], vec![]);
            assert_eq!(rewrite(p), written, "minimized {minimized}");
            p.settle();
            assert_eq!(rewrite(p), NOTHING, "minimized {minimized}");
            p.check("painted again");
        }
    });
}

#[test]
fn an_exposed_corner_does_not_hide_other_changes() {
    Pump::run(|p| {
        p.show(&(STEADY.to_owned() + &"log\r\n".repeat(40)));
        for lines in [3, -3] {
            // 描画を頼まずに変わった所も、描いたことにはしない。
            with_app(|a| a.scroll(false, lines));
            assert_eq!(p.damage(), NOTHING);
            p.expose();
            p.check(&format!("scrolled by {lines}"));
        }
    });
}

#[test]
fn split_progress_updates_only_the_header_and_changed_rows() {
    Pump::run(|p| {
        with_app(|a| {
            let active = a.workspace().active;
            assert!(a.pane_key('d', true));
            a.select_tab(active);
        });
        p.redraw();
        p.show(STEADY);
        for (step, text) in [(10, ""), (20, "output"), (30, "")] {
            let before = state(|s| s.repaint.full_paints);
            p.feed_now(&format!("\x1b]9;4;1;{step}\x07"));
            if !text.is_empty() {
                p.feed_now(text);
            }
            p.settle();
            assert_eq!(state(|s| s.repaint.full_paints), before);
            p.check("split progress with and without output");
        }
    });
}

#[test]
fn split_cursor_blinks_never_repaint_the_window_or_lose_pending_output() {
    Pump::run(|p| {
        with_app(|a| {
            let active = a.workspace().active;
            assert!(a.pane_key('d', true));
            a.select_tab(active);
        });
        p.redraw();
        p.show("\x1b[2 q\x1b[2;4H文字\x1b[2;4H");
        let cell = with_app(|a| a.cursor_cell()).unwrap();
        let text = (cell.0 + 100, cell.1);
        p.stain(&[text]);
        let before = state(|s| s.repaint.full_paints);
        for omit in [true, false, true, false] {
            state(|s| {
                s.app.omit_cursor = omit;
                s.repaint.invalidate_cursor(p.hwnd, &s.app, true);
            });
            p.settle();
            assert_eq!(state(|s| s.repaint.full_paints), before);
            assert!(p.stained(text));
        }
        p.redraw();
        state(|s| {
            s.app.omit_cursor = true;
            s.repaint.invalidate_cursor(p.hwnd, &s.app, true);
        });
        p.feed_now("\x1b7\x1b[4;1Hnew output\x1b8");
        p.check("split blink and output together");
    });
}

#[test]
fn output_that_changes_nothing_still_lights_the_cursor() {
    Pump::run(|p| {
        p.show(&(STEADY.to_owned() + "\x1b[6;3H"));
        // フォーカスのないカーソルは、セルの下端の線になる。
        let cursor = with_app(|a| {
            let (x, y) = a.cursor_cell();
            (x + 1, y + a.font.line_height() - 1)
        })
        .unwrap();
        let text = (cursor.0 + 200, cursor.1);
        p.stain(&[cursor, text]);
        // 点滅で消えているときに、何も変えない出力が届いたことにする。
        with_app(|a| a.omit_cursor = true);
        p.feed("\x1b[6;3H");
        p.settle();
        assert_eq!(with_app(|a| a.omit_cursor), Some(false));
        // 本文は描かずに、カーソルのセルだけを描く。
        assert!(!p.stained(cursor) && p.stained(text));
    });
}

/// 画面の全部の行を下へ動かしても、最後の行の下の余白には何も残らない。
#[test]
fn rows_pushed_off_the_bottom_leave_nothing_below_the_last_row() {
    Pump::run(|p| {
        p.fit();
        let rows = with_app(|a| a.size().1).unwrap();
        let lines: String = (1..=60).map(|n| format!("line {n}\r\n")).collect();
        p.show(&(STEADY.to_owned() + &lines));
        for up in 1..=3 {
            p.wheel(Pump::cell(5, 5), 1);
            // 履歴に入った後は、空いた行と、その隣の行だけを描く。
            if up > 1 {
                let (rows, bars) = p.damage();
                assert!(
                    rows.len() <= 4 && bars.is_empty(),
                    "wheel {up}: {rows:?} {bars:?}"
                );
            }
            p.check(&format!("wheel {up}"));
        }
        let screen: String = (1..=rows).map(|n| format!("\x1b[{n};1Hrow {n}")).collect();
        p.show(&format!("\x1b[?1049h{screen}\x1b[H"));
        for text in [
            "\x1bM", "\x1b[2T", "\x1b[L", "\x1b[?5h", "\x1bM", "\x1b[?5l", "\x1bM",
        ] {
            p.show(text);
            p.check(&format!("{text:?}"));
        }
    });
}

/// 操作と出力を無作為に混ぜても、変わった所だけを描いた画面は、全面を描いた画面と同じになる。
#[test]
fn mixed_operations_match_a_full_repaint() {
    const OUTPUT: [&str; 40] = [
        "\r\n",
        "\r\nline\r\n",
        "x",
        "\r\x1b[Kgjy 日本語",
        "\x1b[2;3Hedit\x1b[19;20Hpos",
        "\x1b[5;1H\x1b[2K\x1b[3mfgj日\x1b[m✅",
        "https://example.invalid/a ",
        "\x1b[999;1H\r\n一\r\n二\r\n三",
        "\x1b[H\x1bM\x1bM上",
        "\x1b[?5h",
        "\x1b[?5l",
        "\x1b[3;17r\x1b[17;1H\n\x1b[r",
        "\x1b[?25l",
        "\x1b[?25h",
        "\x1b[2 q",
        "\x1b[4 q",
        "\x1b[6 q",
        "\x1b[?2026hheld",
        "\x1b[?2026l",
        "\x1b]133;D;1\x07\r\n\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07",
        "\x1b[H折り返す行 abcdefghijklmnopqrstuvwxyz abcdefghijklmnopqrstuvwxyz abcdefghijklmnop",
        "\x1b[3;1H\x1b[2L",
        "\x1b[3;1H\x1b[2M",
        "\x1b[2S",
        "\x1b[2T",
        "\x1b[2J",
        "\x1b[3J",
        "\x1b[?1049h",
        "\x1b[?1049l",
        "\x1b]11;#203040\x07",
        "\x1b]111\x07",
        "\x1b]133;D;0\x07",
        "\r\n\x1b]133;A\x07$ \x1b]133;B\x07",
        "ls\r\n\x1b]133;C\x07",
        "\x1b[7mrev\x1b[m \x1b[44m bg\x1b[K\x1b[m",
        // 同じ内容の書き直し。
        "\x1b[H\x1b[2J一行目\r\n\x1b[31m赤い行\x1b[m\r\n\r\nlast\x1b[19;1H",
        "\x1b[H\x1b[J一行目\r\n\x1b[32m緑の行\x1b[m\r\n\r\nlast\x1b[19;1H",
        "\x1b7\x1b[H\x1b[2K一行目\r\n\x1b[2K\x1b[31m赤い行\x1b[m\x1b8",
        "\x1b[H一行目\x1b[K\r\ne\u{301}か\u{3099}\x1b[K\x1b[19;1H",
        // 「折り返す行」の右端の文字。つながりだけが切れる。
        "\x1b7\x1b[1;72Hg\x1b8",
    ];
    // 名前の変更は間引いて描くので、ここには入れない。
    const BACKGROUND: [&str; 5] = [
        "\x07",
        "\x1b]9;4;0\x07",
        "\x1b]9;4;1;40\x07",
        "\x1b]9;done\x07",
        "log",
    ];
    Pump::run(|p| {
        let hwnd = p.hwnd;
        let background = with_app(|a| connect_output(&mut a.spaces[0].tabs[0])).unwrap();
        p.fit();
        for seed in 1..=3u64 {
            let mut bits = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = |limit: i32| {
                bits ^= bits << 13;
                bits ^= bits >> 7;
                bits ^= bits << 17;
                (bits % limit as u64) as i32
            };
            p.show(&("\x1bc".to_owned() + STEADY + &"ログの行 abc\r\n".repeat(60)));
            let mut log = Vec::new();
            for step in 0..150 {
                let at = Pump::cell(random(20), random(60));
                let anywhere = (random(Pump::SIZE.0), random(Pump::SIZE.1));
                let (action, choice) = (random(21), random(1000));
                log.push(format!("{step}: {action} {choice} {at:?} {anywhere:?}"));
                match action {
                    0..5 => {
                        let text = OUTPUT[choice as usize % OUTPUT.len()];
                        log.push(format!("{text:?}"));
                        p.feed(text);
                        // 比べている間に、保留の期限が切れないようにする。
                        with_app(App::extend_held_frame);
                        p.catch_up();
                    }
                    5..8 => p.wheel(at, (choice % 7 - 3) as i16),
                    8 => {
                        p.button(at, true);
                        p.button(at, false);
                    }
                    9 => {
                        p.button(at, true);
                        p.send(WM_MOUSEMOVE, 1, Pump::pack(anywhere));
                        // 離すメッセージは、選んだ文字を本物のクリップボードに書き込む。
                        with_app(App::finish_selection);
                        // SAFETY: このスレッドのウィンドウが取ったキャプチャを放す。
                        unsafe { ReleaseCapture() };
                        p.send(WM_CAPTURECHANGED, 0, 0);
                    }
                    10 | 11 => {
                        let to = if choice % 3 == 0 { anywhere } else { at };
                        // 本物のポインターは外にあり、WM_MOUSEMOVE ではすぐに離れた扱いになる。
                        state(|s| {
                            let target = s.app.hit(to.0, to.1);
                            if s.app.update_hover(target, to.0, to.1) {
                                s.request_output(hwnd, frames::Request::Output);
                            }
                        });
                    }
                    12 => p.focus(choice % 2 == 0),
                    13 => p.send(WM_CHAR, usize::from(b'x'), 0),
                    14 | 15 => {
                        let bytes = BACKGROUND[choice as usize % BACKGROUND.len()].as_bytes();
                        background.send(Output::from_bytes(bytes)).unwrap();
                        p.feed("");
                        p.catch_up();
                    }
                    16 => {
                        // 貼り付けと、文字にならないキー。
                        state(|s| {
                            if choice % 2 == 0 {
                                s.app.paste("text");
                            } else {
                                s.app.send_key(TerminalKey::Enter, Default::default());
                            }
                            s.refresh(hwnd);
                        });
                    }
                    17 => {
                        with_app(
                            [App::toggle_history_search, App::toggle_filter, App::toggle]
                                [choice as usize % 3],
                        );
                        // SAFETY: このスレッドのウィンドウの全面を無効にする。
                        unsafe { InvalidateRect(hwnd, null(), 0) };
                    }
                    18 => {
                        // ほかのウィンドウの陰から出た所。
                        let rect = RECT {
                            left: at.0.min(anywhere.0),
                            top: at.1.min(anywhere.1),
                            right: at.0.max(anywhere.0) + 1,
                            bottom: at.1.max(anywhere.1) + 1,
                        };
                        // SAFETY: このスレッドのウィンドウの一部を無効にする。
                        unsafe { InvalidateRect(hwnd, &rect, 0) };
                    }
                    19 => p.send(WM_TIMER, repaint::RELEASE, 0),
                    _ => {
                        state(|s| {
                            s.app.changes.value = Some(crate::changes::Repository {
                                name: "repo".into(),
                                host: None,
                                branch: "main".into(),
                                changes: Some(crate::changes::Changes {
                                    added: choice as u64,
                                    removed: 1,
                                }),
                            });
                            s.app.title_dirty = true;
                            s.app.status_dirty = true;
                            s.request_output(hwnd, frames::Request::Output);
                        });
                    }
                }
                match random(3) {
                    // 次の操作と一緒に描く。
                    0 => {}
                    1 => p.flush(),
                    _ => {
                        let from = log.len().saturating_sub(24);
                        p.check(&format!("seed {seed}\n{}", log[from..].join("\n")));
                    }
                }
            }
        }
    });
    // Keep the original output channel on the focused side. The second pane
    // receives independent screen switches while the first owns the status bar.
    Pump::run(|p| {
        let other = with_app(|a| {
            let original = a.workspace().active;
            assert!(a.pane_key('d', false));
            let other = connect_output(a.tab_mut());
            a.select_tab(original);
            other
        })
        .unwrap();
        p.redraw();
        p.show("\x1b[2 qone\r\ntwo\r\nthree\r\n\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07out\r\n");
        let cols = with_app(|a| a.tab().term.cols()).unwrap();
        for text in [
            "\x1b[?1049h".to_owned(),
            "\x1b[?1049l".to_owned(),
            format!("\x1b7\x1b[H{}\x1b8", "x".repeat(cols + 5)),
            format!("\x1b7\x1b[1;{cols}Hx\x1b8"),
        ] {
            p.feed(&text);
            p.check(&format!("split {text:?}"));
        }
        let mut bits = 0x6197_8052u32;
        for step in 0..48 {
            bits = bits.wrapping_mul(1664525).wrapping_add(1013904223);
            let text = OUTPUT[bits as usize % OUTPUT.len()];
            if bits & 0x100 != 0 {
                other.send(Output::from_bytes(text.as_bytes())).unwrap();
                p.feed("");
            } else {
                p.feed(text);
            }
            with_app(App::extend_held_frame);
            p.catch_up();
            p.check(&format!("split step {step} {text:?}"));
        }
        other.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        p.show("\x1b[?2026l\x1b[?1049l");
        other.send(Output::End("Exit 1".into())).unwrap();
        p.feed("");
        p.check("neighbor exited");
        with_app(|a| {
            let tx = connect_output(a.tab_mut());
            tx.send(Output::End("Exit 1".into())).unwrap();
        });
        p.send(DATA, 0, 0);
        p.check("active shell exited");
    });
}
