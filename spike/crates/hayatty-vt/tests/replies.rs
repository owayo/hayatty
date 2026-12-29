//! 端末への問い合わせに対する応答と、シーケンスの扱いの記録。
//!
//! 応答は、解釈した順にたまり、呼び出し側が取り出して PTY へ書く。入力をどこで分けて渡しても、
//! 同じ応答になる。

use hayatty_vt::{
    HistoryConfig, Modes, OSC_MAX_BYTES, Outcome, PtyBytes, REPLY_BUFFER_MAX, ReplyConfig, SeqKey,
    SeqKind, Terminal,
};

fn term() -> Terminal {
    Terminal::new(80, 24, HistoryConfig::disabled())
}

/// 入力を渡して、応答を文字列で受け取る。
fn ask(t: &mut Terminal, input: &str) -> String {
    t.feed(input.as_bytes());
    String::from_utf8(t.take_replies()).expect("応答は ASCII である")
}

#[test]
fn visibility_queries_and_subscriptions_preserve_order_across_reads() {
    let input = b"\x1b[?998n\x1b[?2033h\x1b[?2033$p";
    for split in 0..=input.len() {
        let mut t = term();
        assert_eq!(ask(&mut t, "\x1b[?2033$p"), "\x1b[?2033;2$y");
        let mut replies = Vec::new();
        for bytes in [&input[..split], &input[split..]] {
            t.feed_with_replies(bytes, |reply| replies.extend(reply));
        }
        assert_eq!(replies, b"\x1b[?999;1n\x1b[?999;1n\x1b[?2033;1$y");
        t.feed(b"\x1b[5n");
        t.set_visible(true);
        t.set_visible(false);
        t.set_visible(false);
        t.feed(b"\x1b[?998n");
        t.set_visible(true);
        assert_eq!(
            t.take_replies(),
            b"\x1b[0n\x1b[?999;2n\x1b[?999;2n\x1b[?999;1n"
        );
    }
}

#[test]
fn visibility_mode_restore_and_reset_keep_the_host_visibility() {
    let mut t = term();
    t.set_visible(false);
    assert!(!t.has_replies());
    assert_eq!(ask(&mut t, "\x1b[?998n"), "\x1b[?999;2n");
    assert_eq!(
        ask(&mut t, "\x1b[?2026;2033h\x1b[?2033s\x1b[?2033l"),
        "\x1b[?999;2n"
    );
    t.set_visible(true);
    assert_eq!(ask(&mut t, "\x1b[?2033$p"), "\x1b[?2033;2$y");
    assert_eq!(
        ask(&mut t, "\x1b[?2033r\x1b[?2033h"),
        "\x1b[?999;1n\x1b[?999;1n"
    );
    assert!(t.modes().sync_output);
    t.set_visible(false);
    assert_eq!(
        ask(&mut t, "\x1bc\x1b[?2033r\x1b[?2033$p\x1b[?998n"),
        "\x1b[?999;2n\x1b[?2033;2$y\x1b[?999;2n"
    );
    t.set_visible(true);
    assert!(ask(&mut t, "\x1b[998n\x1b[?998;1n\x1b[?999;1n").is_empty());
}

#[test]
fn visibility_and_size_reports_share_the_reply_budget() {
    let mut t = term();
    t.set_reply_config(ReplyConfig {
        grid_px: (u32::MAX, u32::MAX),
        ..*t.reply_config()
    });
    let report = ask(&mut t, "\x1b[?2033;2048h");
    // 各報告は収まっても、同じ CSI の 32 個すべてでは残りを超える。
    let modes = format!(
        "\x1b[?{}{}h",
        "2033;".repeat(22),
        "2048;".repeat(10).trim_end_matches(';')
    );
    t.feed(&b"\x1b[5n".repeat(900));
    let mut replies = Vec::new();
    t.feed_with_replies(modes.as_bytes(), |part| replies.extend(part));
    let (visible, size) = report.split_at(b"\x1b[?999;1n".len());
    let expected = ["\x1b[0n".repeat(900), visible.repeat(22), size.repeat(10)].concat();
    assert_eq!(replies, expected.as_bytes());
    assert_eq!(t.counters().replies_dropped, 0);
}

#[test]
fn color_scheme_reports_only_subscribed_transitions_in_reply_order() {
    let mut t = term();
    let dark = *t.reply_config();
    let light = ReplyConfig {
        dark: false,
        ..dark
    };
    t.set_reply_config(light);
    assert_eq!(ask(&mut t, "\x1b[?2031$p"), "\x1b[?2031;2$y");
    assert_eq!(
        ask(&mut t, "\x1b[?2031h\x1b[?2031h\x1b[?2031$p"),
        "\x1b[?2031;1$y"
    );
    t.feed(b"\x1b[5n");
    t.set_reply_config(dark);
    t.set_reply_config(dark);
    t.set_reply_config(ReplyConfig {
        cursor: (0, 1, 2),
        ..dark
    });
    t.set_reply_config(light);
    assert_eq!(
        ask(&mut t, "\x1b[?996n"),
        "\x1b[0n\x1b[?997;1n\x1b[?997;2n\x1b[?997;2n"
    );
    t.feed(b"\x1b[?2031l");
    t.set_reply_config(dark);
    assert!(!t.has_replies());
    t.feed(b"\x1b[?2031h\x1bc");
    t.set_reply_config(light);
    assert_eq!(ask(&mut t, "\x1b[?2031$p"), "\x1b[?2031;2$y");
}

#[test]
fn screen_size_replies_preserve_order_at_every_split() {
    let input = b"\x1b[18t\x1b[19t\x1b[6n";
    for split in 0..=input.len() {
        let mut t = term();
        t.set_visible(false);
        t.feed(b"\x1b[?2026h");
        let mut replies = Vec::new();
        for bytes in [&input[..split], &input[split..]] {
            t.feed_with_replies(bytes, |reply| replies.extend(reply));
        }
        assert_eq!(
            replies, b"\x1b[8;24;80t\x1b[9;24;80t\x1b[1;1R",
            "split {split}"
        );
        assert!(t.modes().sync_output);
    }
}

#[test]
fn screen_size_replies_follow_the_current_grid() {
    let mut t = term();
    assert_eq!(ask(&mut t, "\x1b[19;1t\x1b[19;t\x1b[19;0t"), "");
    t.resize(43, 17);
    assert_eq!(
        ask(&mut t, "\x1b[18t\x1b[19t"),
        "\x1b[8;17;43t\x1b[9;17;43t"
    );
}

#[test]
fn in_band_resize_replies_on_every_enable_even_during_sync_output() {
    let input = b"\x1b[?2026;2048h\x1b[?2048$p\x1b[?2048h\x1b[18t";
    for split in 0..=input.len() {
        let mut t = term();
        assert_eq!(ask(&mut t, "\x1b[?2048$p"), "\x1b[?2048;2$y");
        let mut replies = Vec::new();
        for bytes in [&input[..split], &input[split..]] {
            t.feed_with_replies(bytes, |b| replies.extend(b));
        }
        assert_eq!(
            replies, b"\x1b[48;24;80;384;640t\x1b[?2048;1$y\x1b[48;24;80;384;640t\x1b[8;24;80t",
            "split {split}"
        );
        assert!(t.modes().sync_output);
    }
}

#[test]
fn in_band_resize_drains_before_repeated_mode_reports() {
    let mut t = term();
    t.set_reply_config(ReplyConfig {
        grid_px: (u32::MAX, u32::MAX),
        ..*t.reply_config()
    });
    let report = ask(&mut t, "\x1b[?2048h\x1b[?2048s");
    // 通常の応答（OSC 4 の 16 色）は収まるが、32 回分の寸法報告は収まらない。
    let prefix = b"\x1b[5n".repeat(900);
    let expected = ["\x1b[0n".repeat(900), report.repeat(32)].concat();
    for command in ['h', 'r'] {
        let csi = format!("\x1b[?2048{}{command}", ";2048".repeat(31));
        for split in [0, 1, 2, csi.len() - 1] {
            t.feed(&prefix);
            t.feed(&csi.as_bytes()[..split]);
            let mut replies = Vec::new();
            t.feed_with_replies(&csi.as_bytes()[split..], |b| replies.extend(b));
            assert_eq!(t.counters().replies_dropped, 0);
            assert_eq!(replies, expected.as_bytes());
        }
    }
}

#[test]
fn in_band_resize_matches_queries_and_stops_on_reset() {
    let mut t = term();
    assert_eq!(ask(&mut t, "\x1b[?2048h"), "\x1b[48;24;80;384;640t");
    t.resize(100, 30);
    t.resize(100, 30);
    assert_eq!(
        ask(&mut t, "\x1b[14t\x1b[18t"),
        "\x1b[48;30;100;480;800t\x1b[4;480;800t\x1b[8;30;100t"
    );
    t.feed(b"\x1b[?2048s\x1b[?2048l");
    t.resize(80, 24);
    assert_eq!(ask(&mut t, "\x1b[?2048$p"), "\x1b[?2048;2$y");
    assert_eq!(ask(&mut t, "\x1b[?2048r"), "\x1b[48;24;80;384;640t");
    t.feed(b"\x1bc");
    t.resize(100, 30);
    assert_eq!(ask(&mut t, "\x1b[?2048$p"), "\x1b[?2048;2$y");
}

#[test]
fn in_band_resize_waits_for_measured_pixels_and_skips_unchanged_sizes() {
    let mut t = term();
    let mut config = ReplyConfig {
        grid_px: (900, 552),
        ..*t.reply_config()
    };
    t.set_reply_config(config);
    assert_eq!(ask(&mut t, "\x1b[?2048h"), "\x1b[48;24;80;552;900t");
    t.resize(100, 30);
    assert!(!t.has_replies());
    config.grid_px = (1125, 690);
    t.set_reply_config(config);
    t.set_reply_config(config);
    assert_eq!(
        ask(&mut t, "\x1b[14t\x1b[18t"),
        "\x1b[48;30;100;690;1125t\x1b[4;690;1125t\x1b[8;30;100t"
    );
    // 列数だけ、または物理寸法だけが変わったときも 1 回ずつ通知する。
    t.resize(125, 30);
    t.set_reply_config(config);
    config.grid_px = (1250, 690);
    t.set_reply_config(config);
    config.dark = !config.dark;
    t.set_reply_config(config);
    assert_eq!(
        t.take_replies(),
        b"\x1b[48;30;125;690;1125t\x1b[48;30;125;690;1250t"
    );
}

#[test]
fn origin_mode_addresses_and_reports_rows_inside_the_scroll_region() {
    let input = b"header\x1b[3;6r\x1b[?6h\x1b[1;1HX\x1b[6n\x1b[?6n\x1b[?6$p";
    for split in 0..=input.len() {
        let mut t = Terminal::new(80, 10, HistoryConfig::disabled());
        assert_eq!(ask(&mut t, "\x1b[?6$p"), "\x1b[?6;2$y");
        t.feed(&input[..split]);
        t.feed(&input[split..]);
        assert_eq!(t.row_text(0), "header");
        assert_eq!(t.row_text(2), "X");
        assert_eq!(t.cursor(), (2, 1));
        assert_eq!(t.take_replies(), b"\x1b[1;2R\x1b[?1;2;1R\x1b[?6;1$y");
        assert_eq!(
            ask(&mut t, "\x1b[?6l\x1b[6n\x1b[?6$p"),
            "\x1b[1;1R\x1b[?6;2$y"
        );
        assert_eq!(t.cursor(), (0, 0));
    }
}

#[test]
fn changing_margins_and_moving_with_origin_mode_never_offsets_a_physical_row_twice() {
    let mut t = term();
    t.feed(b"\x1b[3;6r\x1b[?6h");
    assert_eq!(t.cursor(), (2, 0));
    t.feed(b"\x1b[99;99f");
    assert_eq!(t.cursor(), (5, 79));
    t.feed(b"\x1b[2d\x1b[4G\x1b[C");
    assert_eq!(t.cursor(), (3, 4));
    t.feed(b"\x1b[99A");
    assert_eq!(t.cursor(), (2, 4));
    t.feed(b"\x1b[99B");
    assert_eq!(t.cursor(), (5, 4));
    t.feed(b"\x1b[?6h");
    assert_eq!(t.cursor(), (2, 0));
    t.feed(b"\x1b[7;12r");
    assert_eq!(t.cursor(), (6, 0));
    t.feed(b"\x1b[8;2HX\x1b[8;7r");
    assert_eq!(t.cursor(), (11, 2));
    assert_eq!(ask(&mut t, "\x1b[?6n"), "\x1b[?6;3;1R");
    t.feed(b"\x1b[r");
    assert_eq!(t.cursor(), (0, 0));
    assert!(t.modes().origin);
}

#[test]
fn saved_origin_uses_physical_rows_clipped_to_the_current_region() {
    let mut t = term();
    t.feed(b"\x1b[3;6r\x1b[?6h\x1b[2;3H\x1b7\x1b[?6l\x1b8");
    assert_eq!(t.cursor(), (3, 2));
    assert_eq!(ask(&mut t, "\x1b[6n"), "\x1b[2;3R");
    t.feed(b"\x1b[8;12r\x1b8");
    assert_eq!(t.cursor(), (7, 2));
    t.feed(b"\x1b[?1049h\x1b[?6l\x1b[?1049l");
    assert_eq!(t.cursor(), (7, 2));
    assert!(t.modes().origin);
    t.feed(b"\x1b[1;3r\x1b8");
    assert_eq!(t.cursor(), (2, 2));
    t.resize(50, 10);
    assert_eq!(t.scroll_region(), (0, 9));
    assert!(t.modes().origin);
    t.feed(b"\x1b[4;7r\x1bc\x1b8");
    assert_eq!(t.cursor(), (0, 0));
    assert_eq!(t.scroll_region(), (0, 9));
    assert!(!t.modes().origin);
}

#[test]
fn status_and_cursor_reports() {
    let mut t = term();
    assert_eq!(ask(&mut t, "\x1b[5n"), "\x1b[0n");
    assert_eq!(ask(&mut t, "\x1b[6n"), "\x1b[1;1R");
    assert_eq!(ask(&mut t, "abc\r\n\r\nxy\x1b[6n"), "\x1b[3;3R");
    // DECXCPR は、ページの番号（1）を付けて答える。
    assert_eq!(ask(&mut t, "\x1b[?6n"), "\x1b[?3;3;1R");
    // 右端に書いた直後は、最終桁を答える。
    assert_eq!(ask(&mut t, "\x1b[5;80Hz\x1b[6n"), "\x1b[5;80R");
    // 全角文字のぶんも、セルで数える。
    assert_eq!(ask(&mut t, "\x1b[2;1H日本語\x1b[6n"), "\x1b[2;7R");
    assert!(!t.has_replies());
}

#[test]
fn device_attributes_and_version() {
    let mut t = term();
    assert_eq!(ask(&mut t, "\x1b[c"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, "\x1b[0c"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, "\x1bZ"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, "\x1b[>c"), "\x1b[>1;10;0c");
    assert_eq!(ask(&mut t, "\x1b[>0c"), "\x1b[>1;10;0c");
    let version = ask(&mut t, "\x1b[>0q");
    assert!(version.starts_with("\x1bP>|hayatty-vt "), "{version:?}");
    assert!(version.ends_with("\x1b\\"), "{version:?}");
    assert_eq!(ask(&mut t, "\x1b[>q"), version);
    // 引数つきの DA1 と、DA3 には答えない。
    assert_eq!(ask(&mut t, "\x1b[1c\x1b[=c"), "");
}

#[test]
fn da1_advertises_osc52_without_enabling_clipboard_access() {
    let mut t = term();
    t.set_reply_config(ReplyConfig {
        advertise_osc52: true,
        ..*t.reply_config()
    });
    for query in ["\x1b[c", "\x1b[0c", "\x1bZ"] {
        assert_eq!(ask(&mut t, query), "\x1b[?62;22;52c");
    }
    assert_eq!(ask(&mut t, "\x1b[>c"), "\x1b[>1;10;0c");
    assert_eq!(ask(&mut t, "\x1b]52;c;SGVsbG8=\x07"), "");
    assert!(t.take_clipboard_write().is_none());

    t.set_clipboard_writes(true);
    assert_eq!(ask(&mut t, "\x1b]52;c;?\x1b\\\x1b[c"), "\x1b[?62;22;52c");
    assert!(t.take_clipboard_write().is_none());
}

#[test]
fn screen_mode_reports_track_each_number_independently() {
    fn check(t: &mut Terminal, expected: [u8; 4]) {
        let cursor = t.cursor();
        let screen = t.alternate_screen();
        for (mode, state) in [47, 1047, 1048, 1049].into_iter().zip(expected) {
            for b in format!("\x1b[?{mode}$p").bytes() {
                t.feed(&[b]);
            }
            assert_eq!(
                t.take_replies(),
                format!("\x1b[?{mode};{state}$y").as_bytes()
            );
        }
        assert_eq!(ask(t, "\x1b[?9999$p"), "\x1b[?9999;0$y");
        assert_eq!(t.cursor(), cursor);
        assert_eq!(t.alternate_screen(), screen);
    }

    let mut t = term();
    check(&mut t, [2; 4]);
    for (index, mode) in [47, 1047, 1048, 1049].into_iter().enumerate() {
        t.feed(b"\x1b[3;5H");
        for byte in format!("\x1b[?{mode}h").bytes() {
            t.feed(&[byte]);
        }
        t.feed(b"\x1b[6;7H");
        let mut states = [2; 4];
        states[index] = 1;
        check(&mut t, states);
        assert_eq!(t.alternate_screen(), mode != 1048);
        t.feed(format!("\x1b[?{mode}l").as_bytes());
        check(&mut t, [2; 4]);
        assert!(!t.alternate_screen());
        assert_eq!(t.cursor(), if mode >= 1048 { (2, 4) } else { (5, 6) });
    }
    t.feed(b"\x1b[?47;1047;1048;1049h\x1b[?47l");
    assert!(!t.alternate_screen());
    check(&mut t, [2, 1, 1, 1]);
    t.feed(b"\x1bc");
    check(&mut t, [2; 4]);
}

/// DECRQM の `?12` と DECRQSS の ` q` の答え。どちらも画面で見えている状態を返す。
fn cursor_reports(t: &mut Terminal) -> (bool, u8) {
    let reply = ask(t, "\x1b[?12$p\x1bP$q q\x1b\\");
    let (mode, style) = reply
        .strip_prefix("\x1b[?12;")
        .and_then(|rest| rest.strip_suffix(" q\x1b\\"))
        .and_then(|rest| rest.split_once("$y\x1bP1$r"))
        .unwrap_or_else(|| panic!("{reply:?}"));
    assert_eq!(mode == "1", t.cursor_blinks(), "{reply:?}");
    (mode == "1", style.parse().unwrap())
}

#[test]
fn cursor_blinking_follows_the_last_request() {
    // xterm の terminfo の cnorm と cvvis。
    const NORMAL: &str = "\x1b[?12l\x1b[?25h";
    const VERY_VISIBLE: &str = "\x1b[?12;25h";
    let mut t = term();
    for (input, blinks, style) in [
        ("", true, 5),
        // ncurses のアプリが終わるときの cnorm で、既定の点滅を止めない。
        (NORMAL, true, 5),
        ("\x1b[1 q", true, 1),
        ("\x1b[2 q", false, 2),
        (NORMAL, false, 2),
        // ?12 は DECSCUSR の点灯より優先し、取り下げると元の指定に戻る。
        (VERY_VISIBLE, true, 1),
        (NORMAL, false, 2),
        // 後から届いた DECSCUSR は、残っていた ?12 の要求も置き換える。
        (VERY_VISIBLE, true, 1),
        ("\x1b[4 q", false, 4),
        ("\x1b[3 q", true, 3),
        ("\x1b[6 q", false, 6),
        ("\x1b[7 q", false, 6),
        ("\x1b[3;5 q", false, 6),
        ("\x1b[5 q", true, 5),
        ("\x1b[2 q\x1b[0 q", true, 5),
        ("\x1b[2 q\x1b[ q", true, 5),
        // ソフトリセットと完全リセットは、形も点滅も既定に戻す。
        ("\x1b[2 q\x1b[!p", true, 5),
        ("\x1b[4 q\x1bc", true, 5),
    ] {
        for byte in input.bytes() {
            t.feed(&[byte]);
        }
        assert_eq!(cursor_reports(&mut t), (blinks, style), "{input:?}");
        // 見え方を答えた後も、カーソルを隠したかどうかは別に保つ。
        assert!(t.modes().cursor_visible);
    }
}

#[test]
fn a_steady_cursor_setting_overrides_every_blink_request() {
    let mut t = term();
    let blinking = *t.reply_config();
    let steady = ReplyConfig {
        cursor_blink: false,
        ..blinking
    };
    t.set_reply_config(steady);
    assert!(!t.has_replies());
    for (input, style) in [
        ("", 6),
        ("\x1b[1 q", 2),
        ("\x1b[3 q", 4),
        ("\x1b[?12h", 4),
        ("\x1b[5 q", 6),
    ] {
        t.feed(input.as_bytes());
        assert_eq!(cursor_reports(&mut t), (false, style), "{input:?}");
    }
    // 設定を戻すと、その間に受け取った指定がそのまま効く。
    t.set_reply_config(blinking);
    assert_eq!(cursor_reports(&mut t), (true, 5));
}

#[test]
fn saved_blink_mode_restores_the_request_without_forcing_the_default() {
    let mut t = term();
    // 保存した時点では要求が無い。戻した後も、DECSCUSR の点灯の指定が効く。
    t.feed(b"\x1b[?12s\x1b[?12h\x1b[?12r\x1b[2 q");
    assert_eq!(cursor_reports(&mut t), (false, 2));
    t.feed(b"\x1b[?12h\x1b[?12s\x1b[?12l");
    assert_eq!(cursor_reports(&mut t), (false, 2));
    t.feed(b"\x1b[?12r");
    assert_eq!(cursor_reports(&mut t), (true, 1));
}

#[test]
fn cursor_style_queries_survive_every_split() {
    let query = b"\x1b[4 q\x1bP$q q\x1b\\";
    for split in 0..query.len() {
        let mut t = term();
        t.feed(&query[..split]);
        t.feed(&query[split..]);
        assert_eq!(t.take_replies(), b"\x1bP1$r4 q\x1b\\", "{split}");
    }
}

#[test]
fn mode_reports_tell_what_the_core_really_tracks() {
    let mut t = term();
    // 状態を持っているモードは、いまの状態（1: 設定、2: 解除）を答える。
    assert_eq!(ask(&mut t, "\x1b[?7$p"), "\x1b[?7;1$y");
    assert_eq!(ask(&mut t, "\x1b[?25$p"), "\x1b[?25;1$y");
    assert_eq!(ask(&mut t, "\x1b[?1004$p"), "\x1b[?1004;2$y");
    assert_eq!(ask(&mut t, "\x1b[?1000$p"), "\x1b[?1000;2$y");
    assert_eq!(ask(&mut t, "\x1b[?1005$p"), "\x1b[?1005;2$y");
    assert_eq!(ask(&mut t, "\x1b[?1006$p"), "\x1b[?1006;2$y");
    assert_eq!(ask(&mut t, "\x1b[?1015$p"), "\x1b[?1015;2$y");
    assert_eq!(ask(&mut t, "\x1b[?1016$p"), "\x1b[?1016;2$y");
    assert_eq!(ask(&mut t, "\x1b[?2004$p"), "\x1b[?2004;2$y");
    assert_eq!(ask(&mut t, "\x1b[?2026$p"), "\x1b[?2026;2$y");
    assert_eq!(ask(&mut t, "\x1b[?1049$p"), "\x1b[?1049;2$y");
    assert_eq!(
        ask(
            &mut t,
            "\x1b[?7l\x1b[?25l\x1b[?1004h\x1b[?2004h\x1b[?2026h\x1b[?1049h"
        ),
        ""
    );
    assert_eq!(ask(&mut t, "\x1b[?7$p"), "\x1b[?7;2$y");
    assert_eq!(ask(&mut t, "\x1b[?25$p"), "\x1b[?25;2$y");
    assert_eq!(ask(&mut t, "\x1b[?1004$p"), "\x1b[?1004;1$y");
    assert_eq!(ask(&mut t, "\x1b[?2004$p"), "\x1b[?2004;1$y");
    assert_eq!(ask(&mut t, "\x1b[?2026$p"), "\x1b[?2026;1$y");
    assert_eq!(ask(&mut t, "\x1b[?1049$p"), "\x1b[?1049;1$y");
    // 持っていないモードには、0（知らない）を答える。2 と答えると、設定できると言ったことになる。
    assert_eq!(ask(&mut t, "\x1b[?9001$p"), "\x1b[?9001;0$y");
    assert_eq!(ask(&mut t, "\x1b[?12345$p"), "\x1b[?12345;0$y");
    assert_eq!(ask(&mut t, "\x1b[?2027$p"), "\x1b[?2027;1$y");
    assert_eq!(ask(&mut t, "\x1b[?9999$p"), "\x1b[?9999;0$y");
    // ANSI のモード。
    assert_eq!(ask(&mut t, "\x1b[20$p"), "\x1b[20;2$y");
    assert_eq!(ask(&mut t, "\x1b[20h\x1b[20$p"), "\x1b[20;1$y");
    assert_eq!(ask(&mut t, "\x1b[4$p"), "\x1b[4;2$y");
    assert_eq!(ask(&mut t, "\x1b[4h\x1b[4$p"), "\x1b[4;1$y");
    for reset in ["\x1b[4l", "\x1b[!p", "\x1bc"] {
        assert_eq!(
            ask(&mut t, &format!("\x1b[4h{reset}\x1b[4$p")),
            "\x1b[4;2$y"
        );
    }
    assert_eq!(ask(&mut t, "\x1b[12$p"), "\x1b[12;0$y");
}

#[test]
fn input_modes_preserve_the_public_iterators_auto_traits() {
    use std::panic::{RefUnwindSafe, UnwindSafe};

    fn check<T: Send + Sync + Unpin + UnwindSafe + RefUnwindSafe>(_: &T) {}
    let t = term();
    check(&t);
    check(&t.mouse_mode());
    check(&t.row_starts());
    check(&t.unhandled().iter());
}

#[test]
fn mouse_tracking_is_exclusive_and_encoding_is_independent() {
    use hayatty_vt::MouseTracking::{Any, Buttons, Drag, Off};
    let input = b"\x1b[?1000;1006h\x1b[?1002h\x1b[?1000l\x1b[?1000$p\x1b[?1002$p\x1b[?1006$p";
    for split in 0..=input.len() {
        let mut t = term();
        t.feed(&input[..split]);
        t.feed(&input[split..]);
        assert_eq!(t.mouse_mode().tracking, Drag);
        assert_eq!(t.mouse_mode().encoding, hayatty_vt::MouseEncoding::Sgr);
        let before = t.mouse_mode();
        t.feed(b"\x1b[?1002;1006h\x1b[?1000l");
        assert_eq!(t.mouse_mode(), before);
        t.feed(b"\x1b[?1002l\x1b[?1002h");
        assert_ne!(t.mouse_mode(), before);
        assert_eq!(
            t.take_replies(),
            b"\x1b[?1000;2$y\x1b[?1002;1$y\x1b[?1006;1$y"
        );
        assert_eq!(
            ask(&mut t, "\x1b[?1006l\x1b[?1003h\x1b[?1003$p"),
            "\x1b[?1003;1$y"
        );
        assert_eq!(t.mouse_mode().tracking, Any);
        assert_eq!(t.mouse_mode().encoding, hayatty_vt::MouseEncoding::Legacy);
        t.feed(b"\x1b[?1003l");
        assert_eq!(t.mouse_mode().tracking, Off);
        t.feed(b"\x1b[?1000;1006h");
        assert_eq!(t.mouse_mode().tracking, Buttons);
        t.feed(b"\x1bc");
        assert_eq!(t.mouse_mode().tracking, Off);
        assert_eq!(t.mouse_mode().encoding, hayatty_vt::MouseEncoding::Legacy);
        assert_eq!(*t.modes(), Modes::default());
    }
}

#[test]
fn x10_can_be_queried_saved_and_restored_across_tracking_changes() {
    use hayatty_vt::MouseTracking::{Any, Buttons, Drag, Off, X10};

    let mut t = term();
    for byte in b"\x1b[?9$p\x1b[?1006;9h\x1b[?9$p\x1b[?9s" {
        t.feed(&[*byte]);
    }
    assert_eq!(t.take_replies(), b"\x1b[?9;2$y\x1b[?9;1$y");
    assert_eq!(t.mouse_mode().tracking, X10);
    for (number, tracking) in [(1000, Buttons), (1002, Drag), (1003, Any)] {
        let before = t.mouse_mode();
        t.feed(format!("\x1b[?9h\x1b[?{number}l").as_bytes());
        assert_eq!(t.mouse_mode(), before);
        t.feed(format!("\x1b[?{number}h\x1b[?9l").as_bytes());
        assert_eq!(t.mouse_mode().tracking, tracking);
        assert_eq!(ask(&mut t, "\x1b[?9$p"), "\x1b[?9;2$y");
        assert_eq!(
            ask(&mut t, &format!("\x1b[?9r\x1b[?9$p\x1b[?{number}$p")),
            format!("\x1b[?9;1$y\x1b[?{number};2$y")
        );
        assert_eq!(t.mouse_mode().tracking, X10);
        assert_eq!(t.mouse_mode().encoding, hayatty_vt::MouseEncoding::Sgr);
        assert_ne!(t.mouse_mode(), before);
    }
    t.feed(b"\x1b[?9l\x1b[?9s\x1b[?9h\x1b[?9r");
    assert_eq!(t.mouse_mode().tracking, Off);
    t.feed(b"\x1b[?9h\x1b[?9s\x1bc\x1b[?9r");
    assert_eq!(t.mouse_mode().tracking, Off);
}

#[test]
fn extended_cell_encodings_are_exclusive_and_independent_of_tracking() {
    use hayatty_vt::{MouseEncoding::Legacy, MouseTracking};

    for (mode, other) in [(1005, 1015), (1015, 1005)] {
        let mut t = term();
        for byte in format!("\x1b[?1006;1016;{other};{mode}h").bytes() {
            t.feed(&[byte]);
        }
        let selected = t.mouse_mode();
        assert_eq!(selected.tracking, MouseTracking::Off);
        assert_eq!(
            ask(
                &mut t,
                &format!("\x1b[?{mode}$p\x1b[?{other}$p\x1b[?1006$p\x1b[?1016$p")
            ),
            format!("\x1b[?{mode};1$y\x1b[?{other};2$y\x1b[?1006;2$y\x1b[?1016;2$y")
        );
        t.feed(format!("\x1b[?{mode}h\x1b[?{other};1006;1016l").as_bytes());
        assert_eq!(t.mouse_mode(), selected);
        t.feed(b"\x1b[?1002h\x1b[?1005;1015s\x1b[?1016h\x1b[?1005;1015r");
        assert_eq!(t.mouse_mode().encoding, selected.encoding);
        assert_eq!(t.mouse_mode().tracking, MouseTracking::Drag);
        t.feed(format!("\x1b[?{mode}l").as_bytes());
        assert_eq!(t.mouse_mode().encoding, Legacy);
        assert_eq!(t.mouse_mode().tracking, MouseTracking::Drag);
        t.feed(b"\x1b[?1005;1015r\x1bc\x1b[?1005;1015r");
        assert_eq!(t.mouse_mode().encoding, Legacy);
        assert_eq!(t.mouse_mode().tracking, MouseTracking::Off);
    }
}

#[test]
fn pixel_mouse_is_an_encoding_and_survives_split_reads() {
    use hayatty_vt::{
        MouseEncoding::{Legacy, Sgr, SgrPixels},
        MouseTracking::{Drag, Off},
    };
    let input = b"\x1b[?1002;1006;1016h\x1b[?1016$p";
    for split in 0..=input.len() {
        let mut t = term();
        t.feed(&input[..split]);
        t.feed(&input[split..]);
        assert_eq!(t.take_replies(), b"\x1b[?1016;1$y");
        assert_eq!(t.mouse_mode().tracking, Drag);
        let pixels = t.mouse_mode();
        assert_eq!(pixels.encoding, SgrPixels);
        assert_eq!(
            ask(&mut t, "\x1b[?1006l\x1b[?1016h\x1b[?1006$p"),
            "\x1b[?1006;2$y"
        );
        assert_eq!(t.mouse_mode(), pixels);
        t.feed(b"\x1b[?1006;1016s\x1b[?1006h\x1b[?1016l");
        assert_eq!(t.mouse_mode().encoding, Sgr);
        t.feed(b"\x1b[?1006;1016r");
        assert_eq!(t.mouse_mode().encoding, SgrPixels);
        assert_ne!(t.mouse_mode(), pixels);
        t.feed(b"\x1b[?1016l");
        assert_eq!(t.mouse_mode().encoding, Legacy);
        assert_eq!(t.mouse_mode().tracking, Drag);
        t.feed(b"\x1b[?1016h\x1bc\x1b[?1016r");
        assert_eq!(t.mouse_mode().encoding, Legacy);
        assert_eq!(t.mouse_mode().tracking, Off);
        t.feed(b"\x1b[?1016h");
        assert_eq!(t.mouse_mode().tracking, Off);
    }
}

#[test]
fn alternate_scroll_is_independent_of_tracking_and_resets_on_ris() {
    let mut t = term();
    assert_eq!(ask(&mut t, "\x1b[?1007$p"), "\x1b[?1007;2$y");
    t.feed(b"\x1b[?1049;1007h");
    assert_eq!(ask(&mut t, "\x1b[?1007$p"), "\x1b[?1007;1$y");
    let enabled = t.mouse_mode();
    t.feed(b"\x1b[?1007h");
    assert_eq!(t.mouse_mode(), enabled);
    t.feed(b"\x1b[?1007l\x1b[?1007h");
    assert_ne!(t.mouse_mode(), enabled);
    t.feed(b"\x1b[?1000;1006h");
    let tracking = t.mouse_mode();
    t.feed(b"\x1b[?1007l\x1b[?1007h");
    assert_eq!(t.mouse_mode(), tracking);
    t.feed(b"\x1b[?1049l");
    assert_eq!(ask(&mut t, "\x1b[?1007$p"), "\x1b[?1007;1$y");
    t.feed(b"\x1b[?1007l");
    assert_eq!(ask(&mut t, "\x1b[?1007$p"), "\x1b[?1007;2$y");
    assert_eq!(t.mouse_mode().tracking, hayatty_vt::MouseTracking::Buttons);
    assert_eq!(t.mouse_mode().encoding, hayatty_vt::MouseEncoding::Sgr);
    t.feed(b"\x1b[?1007h\x1bc");
    assert_eq!(ask(&mut t, "\x1b[?1007$p"), "\x1b[?1007;2$y");
}

#[test]
fn modes_are_tracked_and_reset() {
    let mut t = term();
    assert_eq!(*t.modes(), Modes::default());
    assert!(t.modes().cursor_visible);
    t.feed(b"\x1b[?25l\x1b[?1h\x1b=\x1b[?2004h\x1b[?1004h\x1b[?2026h");
    let m = *t.modes();
    assert!(!m.cursor_visible);
    assert!(m.app_cursor_keys && m.app_keypad && m.bracketed_paste);
    assert!(m.focus_events && m.sync_output);
    // 1 つのシーケンスに並べた指定も、1 つずつ効く。
    t.feed(b"\x1b[?2004;2026l\x1b[?25;7h\x1b>");
    let m = *t.modes();
    assert!(m.cursor_visible && !m.bracketed_paste && !m.sync_output && !m.app_keypad);
    assert!(m.app_cursor_keys && m.focus_events);
    // RIS で、全部が初期値に戻る。
    t.feed(b"\x1bc");
    assert_eq!(*t.modes(), Modes::default());
}

#[test]
fn colour_queries_are_answered_with_the_terminator_that_was_used() {
    let mut t = term();
    assert_eq!(
        ask(&mut t, "\x1b]10;?\x07"),
        "\x1b]10;rgb:d0d0/d0d0/d0d0\x07"
    );
    assert_eq!(
        ask(&mut t, "\x1b]11;?\x1b\\"),
        "\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\"
    );
    assert_eq!(
        ask(&mut t, "\x1b]12;?\x1b\\"),
        "\x1b]12;rgb:d0d0/d0d0/d0d0\x1b\\"
    );
    // 色とセルの大きさは、描画の側が決めて渡す。
    t.set_reply_config(ReplyConfig {
        foreground: (0x10, 0x20, 0x30),
        background: (0xFF, 0xFE, 0xFD),
        cursor: (1, 2, 3),
        dark: false,
        cell_width_px: 9,
        cell_height_px: 20,
        ..*t.reply_config()
    });
    assert_eq!(
        ask(&mut t, "\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07"),
        "\x1b]10;rgb:1010/2020/3030\x07\x1b]11;rgb:ffff/fefe/fdfd\x07\x1b]12;rgb:0101/0202/0303\x07"
    );
    assert_eq!(ask(&mut t, "\x1b[?996n"), "\x1b[?997;2n");
    assert_eq!(ask(&mut t, "\x1b[14t"), "\x1b[4;480;720t");
    assert_eq!(ask(&mut t, "\x1b[16t"), "\x1b[6;20;9t");
    assert_eq!(ask(&mut t, "\x1b[18t"), "\x1b[8;24;80t");
    // 256 色の表。
    assert_eq!(
        ask(&mut t, "\x1b]4;1;?\x07"),
        "\x1b]4;1;rgb:cdcd/0000/0000\x07"
    );
    assert_eq!(
        ask(&mut t, "\x1b]4;16;?;231;?;255;?\x1b\\"),
        "\x1b]4;16;rgb:0000/0000/0000\x1b\\\x1b]4;231;rgb:ffff/ffff/ffff\x1b\\\x1b]4;255;rgb:eeee/eeee/eeee\x1b\\"
    );
    // 色を設定する指定には、答えない。
    assert_eq!(
        ask(&mut t, "\x1b]4;1;rgb:00/00/00\x07\x1b]11;#101010\x07"),
        ""
    );
    assert_eq!(ask(&mut t, "\x1b[?996n"), "\x1b[?997;2n");
}

#[test]
fn decbkm_reports_saves_and_resets_at_every_split() {
    let input = b"\x1b[?67$p\x1b[?67h\x1b[?67$p\x1b[?67s\x1b[?67l\x1b[?67$p\
                  \x1b[?67r\x1b[?67$p\x1bc\x1b[?67r\x1b[?67$p";
    for split in 0..=input.len() {
        let mut t = term();
        t.feed(&input[..split]);
        t.feed(&input[split..]);
        assert_eq!(
            t.take_replies(),
            b"\x1b[?67;2$y\x1b[?67;1$y\x1b[?67;2$y\x1b[?67;1$y\x1b[?67;2$y",
            "split {split}"
        );
    }
}

#[test]
fn keyboard_modes_are_negotiated_per_screen_and_survive_split_reads() {
    let mut t = term();
    for b in b"\x1b[?u\x1b[c\x1b[>31u\x1b[?u" {
        t.feed(&[*b]);
    }
    let replies = String::from_utf8(t.take_replies()).unwrap();
    assert!(replies.starts_with("\x1b[?0u\x1b[?"));
    assert!(replies.ends_with("c\x1b[?1u"));
    assert!(t.disambiguate_keys());
    assert_eq!(ask(&mut t, "\x1b[?1u\x1b[?0u"), "");
    assert_eq!(ask(&mut t, "\x1b[?1049h\x1b[?u"), "\x1b[?0u");
    assert_eq!(ask(&mut t, "\x1b[>1u\x1b[>u\x1b[?u"), "\x1b[?0u");
    t.resize(72, 18);
    assert_eq!(ask(&mut t, "\x1b[<u\x1b[?u"), "\x1b[?1u");
    assert_eq!(ask(&mut t, "\x1b[=1;3u\x1b[?u"), "\x1b[?0u");
    assert_eq!(ask(&mut t, "\x1b[?1049l\x1b[?u"), "\x1b[?1u");
    assert_eq!(ask(&mut t, "\x1b[>0u\x1b[<2u\x1b[?u"), "\x1b[?0u");
    assert_eq!(ask(&mut t, "\x1b[=1;2u\x1b[?u"), "\x1b[?1u");
    t.feed(&b"\x1b[>1u".repeat(64));
    assert_eq!(ask(&mut t, "\x1b[<15u\x1b[?u"), "\x1b[?1u");
    assert_eq!(ask(&mut t, "\x1b[<65535u\x1b[?u"), "\x1b[?0u");
    assert_eq!(
        ask(
            &mut t,
            "\x1b[=1u\x1b[?1049h\x1b[=1u\x1bc\x1b[?u\x1b[?1049h\x1b[?u"
        ),
        "\x1b[?0u\x1b[?0u"
    );
}

#[test]
fn xterm_keyboard_options_can_be_queried_and_reset() {
    let mut t = term();
    for level in [1, 2, 0] {
        let set = format!("\x1b[>4;{level}m");
        assert_eq!(ask(&mut t, &format!("{set}\x1b[?4m")), set);
        assert_eq!(t.modify_other_keys(), level);
    }
    assert_eq!(ask(&mut t, "\x1b[>4;2m\x1b[>4n\x1b[?4m"), "\x1b[>4;0m");
    assert_eq!(ask(&mut t, "\x1b[?66h\x1b[?66$p"), "\x1b[?66;1$y");
    assert!(t.modes().app_keypad);
    t.feed(b"\x1b[20h\x1b[>4;2m\x1b>");
    assert!(!t.modes().app_keypad);
    assert!(t.newline_mode());
    t.feed(b"\x1bc");
    assert!(!t.newline_mode());
    assert_eq!(t.modify_other_keys(), 0);
    assert_eq!(*t.modes(), Modes::default());
}

#[test]
fn some_queries_are_never_answered() {
    let mut t = term();
    // クリップボードの読み出しと、タイトルの報告。画面の外の情報を、入力として返さない。
    assert_eq!(ask(&mut t, "\x1b]52;c;?\x07"), "");
    assert_eq!(ask(&mut t, "\x1b]0;title\x07\x1b[21t\x1b[20t"), "");
    // 答えなかったことは、件数に残る。
    let u = t.unhandled();
    assert_eq!(u.count(SeqKey::osc(52), Outcome::Ignored), 1);
    assert_eq!(u.count(SeqKey::csi(0, [0; 2], b't'), Outcome::Ignored), 2);
}

#[test]
fn setting_queries_report_current_attributes_and_margins() {
    let mut t = term();
    let both = "\x1bP$qm\x1b\\\x1bP$qr\x1b\\";
    let defaults = "\x1bP1$r0m\x1b\\\x1bP1$r1;24r\x1b\\";
    assert_eq!(ask(&mut t, both), defaults);
    t.feed(b"\x1b[2;4r\x1b[1m");
    assert_eq!(ask(&mut t, both), "\x1bP1$r0;1m\x1b\\\x1bP1$r2;4r\x1b\\");

    // 消去保護は SGR に含めない。直後の文字がまだ無くても現在の書式を答える。
    t.feed(b"\x1b[1\"q\x1b[3;4;7;9;53;38;5;200;48;2;1;2;3;58:2::255:0:128m");
    let expected = "0;1;3;4;7;9;53;38:5:200;48:2::1:2:3;58:2::255:0:128m";
    let style = t.current_style();
    assert_eq!(
        ask(&mut t, "\x1bP$qm\x1b\\"),
        format!("\x1bP1$r{expected}\x1b\\")
    );
    assert_eq!(t.current_style(), style);
    t.feed(format!("\x1b[{expected}").as_bytes());
    assert_eq!(t.current_style(), style);
    t.feed(b"\x1b[0m\x1b[r");
    assert_eq!(ask(&mut t, both), defaults);
}

#[test]
fn setting_queries_during_sync_keep_order_and_respect_reply_limits() {
    let mut t = term();
    t.feed(b"\x1b[?2026h\x1b[1;2;3;4;7;8;9;53;38;2;255;255;255;48;2;255;255;255;58;2;255;255;255m");
    let query = b"\x1bP$qm\x1b\\";
    let reply =
        b"\x1bP1$r0;1;2;3;4;7;8;9;53;38:2::255:255:255;48:2::255:255:255;58:2::255:255:255m\x1b\\";
    let mut got = Vec::new();
    for b in b"\x1bP$qr\x1b\\\x1b[5n".iter().chain(query) {
        let used = t.feed_display_segment_with_replies(&[*b], |bytes| got.extend(bytes));
        assert_eq!(used, 1);
    }
    assert_eq!(
        got,
        [b"\x1bP1$r1;24r\x1b\\\x1b[0n".as_slice(), reply].concat()
    );
    assert!(t.modes().sync_output);

    let count = REPLY_BUFFER_MAX / reply.len();
    t.feed(&query.repeat(count + 1));
    assert_eq!(t.take_replies(), reply.repeat(count));
    assert_eq!(t.counters().replies_dropped, 1);
    let mut streamed = Vec::new();
    t.feed_with_replies(&query.repeat(200), |bytes| {
        assert!(bytes.len() <= REPLY_BUFFER_MAX);
        streamed.extend(bytes);
    });
    assert_eq!(streamed, reply.repeat(200));
    assert_eq!(t.counters().replies_dropped, 1);
}

#[test]
fn unsupported_setting_queries_never_echo_input() {
    let mut t = term();
    assert_eq!(ask(&mut t, "\x1bP$qx\x1b\\"), "\x1bP0$r\x1b\\");
    assert_eq!(ask(&mut t, "\x1bP$q\"q\x1b\\"), "\x1bP0$r\x1b\\");
    assert_eq!(
        ask(&mut t, "\x1bP+q544e;636f\x1b\\"),
        "\x1bP0+r\x1b\\\x1bP0+r\x1b\\"
    );
    let u = t.unhandled();
    assert_eq!(
        u.count(
            SeqKey::string(SeqKind::Dcs, [b'$', 0], b'q'),
            Outcome::Unsupported
        ),
        2
    );
    assert_eq!(
        u.count(
            SeqKey::string(SeqKind::Dcs, [b'+', 0], b'q'),
            Outcome::Unsupported
        ),
        1
    );
    for input in [
        "\x1bP$q",
        "\x1bP1$qm",
        "\x1bP$qmm",
        "\x1bP$qmr",
        "\x1bP$q ",
        "\x1bP$qq",
        "\x1bP$q  q",
        "\x1bP$q qq",
        "\x1bP$qm q",
    ] {
        for byte in input.bytes() {
            t.feed(&[byte]);
        }
        assert!(!t.has_replies());
        assert_eq!(ask(&mut t, "\x1b\\"), "\x1bP0$r\x1b\\");
    }
    t.feed(b"\x1bP$qm");
    t.feed(&vec![b'r'; 65_536]);
    assert_eq!(
        ask(&mut t, "\x1b\\\x1bP$qm\x1b\\"),
        "\x1bP0$r\x1b\\\x1bP1$r0m\x1b\\"
    );
    assert_eq!(ask(&mut t, "\x1bP1;2qmr\x1b\\"), "");
    assert_eq!(ask(&mut t, "\x1bP$qr\x1a"), "");
    // 終端（ST）が来ないまま打ち切られた問い合わせには、答えない。
    assert_eq!(ask(&mut t, "\x1bP$qm\x18"), "");
    assert_eq!(ask(&mut t, "\x1bP$qm\x1b[0m"), "");
}

#[test]
fn xtgettcap_reports_only_co_in_query_order() {
    let mut t = term();
    let colors = "\x1bP1+r436f=323536\x1b\\";
    let failure = "\x1bP0+r\x1b\\";
    let key = SeqKey::string(SeqKind::Dcs, [b'+', 0], b'q');
    assert_eq!(ask(&mut t, "\x1bP+q436f\x1b\\"), colors);
    assert_eq!(
        ask(&mut t, "\x1bP+q544e;436F;636f;436f\x1b\\A\x1b[6n"),
        format!("{failure}{colors}{failure}{colors}\x1b[1;2R")
    );
    assert_eq!(t.unhandled().count(key, Outcome::Partly), 1);
    for name in ["", "436", "436g", "436f00", "input", "00436f"] {
        assert_eq!(ask(&mut t, &format!("\x1bP+q{name}\x1b\\")), failure);
    }
    assert_eq!(ask(&mut t, "\x1bP1+q436f\x1b\\"), failure);
    t.feed(b"\x1bP+q436f");
    t.feed(&vec![b'0'; 65_536]);
    assert_eq!(
        ask(&mut t, ";436f\x1b\\B\x1bP+q436F\x1b\\C"),
        format!("{failure}{colors}{colors}")
    );
    assert_eq!(t.row_text(0), "ABC");
}

#[test]
fn xtgettcap_waits_for_st_and_discards_cancelled_queries() {
    let mut t = term();
    for &byte in b"\x1bP+q436f;436;436F\x1b" {
        t.feed(&[byte]);
        assert!(!t.has_replies());
    }
    assert_eq!(
        ask(&mut t, "\\A"),
        "\x1bP1+r436f=323536\x1b\\\x1bP0+r\x1b\\\x1bP1+r436f=323536\x1b\\"
    );
    assert_eq!(ask(&mut t, "\x1bP+q436f;436f\x18B\x1bP+q436f\x1aC"), "");
    assert_eq!(ask(&mut t, "\x1bP+q436f;436f\x1b[5nD"), "\x1b[0n");
    assert_eq!(t.row_text(0), "ABCD");
}

#[test]
fn xtgettcap_bounds_queries_and_streams_whole_replies() {
    let mut t = term();
    let query = format!("\x1bP+q436f{}\x1b\\", ";436f".repeat(7));
    let colors = "\x1bP1+r436f=323536\x1b\\".repeat(8);
    let key = SeqKey::string(SeqKind::Dcs, [b'+', 0], b'q');
    let mut streamed = Vec::new();
    t.feed_with_replies(query.repeat(100).as_bytes(), |chunk| {
        assert!(chunk.len() <= REPLY_BUFFER_MAX);
        assert_eq!(chunk.len() % colors.len(), 0);
        streamed.extend(chunk);
    });
    assert_eq!(streamed, colors.repeat(100).as_bytes());
    assert_eq!(t.counters().replies_dropped, 0);
    assert_eq!(t.unhandled().count(key, Outcome::Dropped), 0);
    let too_many = format!("\x1bP+q436f{}\x1b\\Z", ";436f".repeat(1024));
    assert_eq!(ask(&mut t, &too_many), colors);
    assert_eq!(t.unhandled().count(key, Outcome::Dropped), 1);
    assert_eq!(t.row_text(0), "Z");
}

#[test]
fn replies_come_in_the_order_of_the_queries() {
    let mut t = term();
    let got = ask(
        &mut t,
        "\x1b[>0q\x1b[c\x1b]11;?\x07ab\x1b[6n\x1b[?2004$p\x1b[5n",
    );
    let version = format!("\x1bP>|hayatty-vt {}\x1b\\", env!("CARGO_PKG_VERSION"));
    assert_eq!(
        got,
        format!(
            "{version}\x1b[?62;22c\x1b]11;rgb:1e1e/1e1e/1e1e\x07\x1b[1;3R\x1b[?2004;2$y\x1b[0n"
        )
    );
}

#[test]
fn replies_do_not_depend_on_how_the_input_is_split() {
    let input: &[u8] = b"\x1b[>0q\x1b[c\x1b]11;?\x1b\\ab\r\n\x1b[6n\x1b[?2004h\x1b[?2004$p\x1b[5n\
        \x1b]4;200;?\x07\x1b[?6n\x1b[18t\x1bP$qm\x1b\\\x1b[20$p\x1b[>c\x1b]10;?\x07";
    let mut whole = term();
    whole.feed(input);
    let expected = whole.take_replies();
    assert!(expected.len() > 100);

    // 分ける位置を全部試す。問い合わせの途中で切れても、応答は同じになる。
    for cut in 0..=input.len() {
        let mut t = term();
        t.feed(&input[..cut]);
        let mut got = t.take_replies();
        t.feed(&input[cut..]);
        got.extend(t.take_replies());
        assert_eq!(got, expected, "cut={cut}");
    }
    // 1 バイトずつ渡し、そのたびに取り出す。
    let mut t = term();
    let mut got = Vec::new();
    for b in input {
        t.feed(std::slice::from_ref(b));
        got.extend(t.take_replies());
    }
    assert_eq!(got, expected);
    // 途中まで届いた問い合わせには、まだ答えない。
    let mut t = term();
    t.feed(b"\x1b[6");
    assert!(!t.has_replies());
    t.feed(b"n");
    assert_eq!(t.take_replies(), b"\x1b[1;1R");
}

#[test]
fn position_replies_match_at_each_decimal_boundary() {
    for (width, height) in [(4096, 2), (2, 4096)] {
        let mut t = Terminal::new(width, height, HistoryConfig::disabled());
        for pos in [1, 9, 10, 99, 100, 999, 1000, 4096] {
            let (row, col) = (height.min(pos), width.min(pos));
            let seq = format!("\x1b[{row};{col}H\x1b[6n\x1b[?6n");
            for b in seq.bytes() {
                t.feed(&[b]);
            }
            let expected = format!("\x1b[{row};{col}R\x1b[?{row};{col};1R");
            assert_eq!(t.take_replies(), expected.as_bytes());
            assert_eq!(t.counters().replies_dropped, 0);
        }
    }
}

#[test]
fn position_replies_fill_the_buffer_or_drop_one_whole_report() {
    let mut t = Terminal::new(200, 2, HistoryConfig::disabled());
    for (prefix, q, answer) in [
        (123, "\x1b[6n", "\x1b[1;123R"),
        (12, "\x1b[1G\x1b[?6n", "\x1b[?1;1;1R"),
    ] {
        let init = b"\x1b[5n".repeat((REPLY_BUFFER_MAX - 16) / 4);
        let expected = [
            "\x1b[0n".repeat(init.len() / 4),
            format!("\x1b[1;{prefix}R"),
        ]
        .concat();
        assert_eq!(expected.len() + answer.len(), REPLY_BUFFER_MAX);
        let drops = t.counters().replies_dropped;
        t.feed(&init);
        t.feed(format!("\x1b[{prefix}G\x1b[6n{q}{q}").as_bytes());
        assert_eq!(t.take_replies(), format!("{expected}{answer}").as_bytes());
        assert_eq!(t.counters().replies_dropped, drops + 1);
    }
    // 残り 8 バイトに 9 バイトの応答を入れず、次の 8 バイトの応答をそのまま返す。
    let drops = t.counters().replies_dropped;
    t.feed(&b"\x1b[5n".repeat((REPLY_BUFFER_MAX - 8) / 4));
    t.feed(b"\x1b[1G\x1b[?6n\x1b[123G\x1b[6n");
    let replies = t.take_replies();
    assert_eq!(replies.len(), REPLY_BUFFER_MAX);
    assert!(replies.ends_with(b"\x1b[0n\x1b[1;123R"));
    assert_eq!(t.counters().replies_dropped, drops + 1);
}

#[test]
fn individual_cursor_reports_stay_inline_on_every_read() {
    let mut t = term();
    let mut calls = 0;
    for _ in 0..4096 {
        let used = t.feed_display_segment_with_reply_bytes(b"\x1b[6n", |reply| {
            assert!(matches!(reply, PtyBytes::Inline { .. }));
            assert_eq!(reply.as_slice(), b"\x1b[1;1R");
            calls += 1;
        });
        assert_eq!(used, 4);
    }
    assert_eq!(calls, 4096);
    assert!(!t.has_replies());
    assert_eq!(t.counters().replies_dropped, 0);
}

#[test]
fn mixed_replies_move_to_a_vec_only_when_the_batch_exceeds_fifteen_bytes() {
    let mut t = term();
    for (query, expected) in [
        ("\x1b[6n\x1b[?25$p", "\x1b[1;1R\x1b[?25;1$y"),
        ("\x1b[6n\x1b[18t", "\x1b[1;1R\x1b[8;24;80t"),
        ("\x1b[?25$p\x1b[6n", "\x1b[?25;1$y\x1b[1;1R"),
        ("\x1b[18t\x1b[6n", "\x1b[8;24;80t\x1b[1;1R"),
    ] {
        for split in 0..=query.len() {
            t.feed(&query.as_bytes()[..split]);
            let mut calls = 0;
            t.feed_with_reply_bytes(&query.as_bytes()[split..], |reply| {
                assert_eq!(reply.as_slice(), expected.as_bytes());
                assert_eq!(
                    matches!(reply, PtyBytes::Inline { .. }),
                    expected.len() == 15
                );
                calls += 1;
            });
            assert_eq!(calls, 1);
            assert!(matches!(
                t.take_reply_bytes(),
                PtyBytes::Inline { len: 0, .. }
            ));
        }
    }
    assert_eq!(t.counters().replies_dropped, 0);
}

#[test]
fn formatted_replies_drop_only_the_report_that_does_not_fit() {
    let mut t = term();
    let count = (REPLY_BUFFER_MAX - 8) / 4;
    t.feed(&b"\x1b[5n".repeat(count));
    // 残り 8 バイトに 9 バイトの応答は入らない。次の 8 バイトの応答は入る。
    t.feed(b"\x1b[?25$p\x1b[20$p");
    let mut expected = b"\x1b[0n".repeat(count);
    expected.extend_from_slice(b"\x1b[20;2$y");
    assert_eq!(expected.len(), REPLY_BUFFER_MAX);
    let reply = t.take_reply_bytes();
    assert!(matches!(reply, PtyBytes::Owned(_)));
    assert_eq!(reply.as_slice(), expected);
    assert_eq!(t.counters().replies_dropped, 1);
}

#[test]
fn formatted_replies_preserve_batch_sizes() {
    for (query, reply, batches) in [
        ("\x1b[?25$p", "\x1b[?25;1$y", 11),
        ("\x1b[?u", "\x1b[?0u", 6),
        ("\x1b[18t", "\x1b[8;24;80t", 12),
        ("\x1b[19t", "\x1b[9;24;80t", 12),
        ("\x1b[6n", "\x1b[1;1R", 7),
    ] {
        let mut t = term();
        let input = query.repeat(4096);
        let mut received = Vec::new();
        let mut calls = 0;
        let consumed = t.feed_display_segment_with_replies(input.as_bytes(), |chunk| {
            assert!(chunk.len() <= REPLY_BUFFER_MAX);
            assert_eq!(chunk.len() % reply.len(), 0);
            received.extend(chunk);
            calls += 1;
        });
        assert_eq!(consumed, input.len());
        assert_eq!(calls, batches, "{query:?}");
        assert_eq!(received, reply.repeat(4096).as_bytes());
        assert!(!t.has_replies());
        assert_eq!(t.counters().replies_dropped, 0);
    }
}

#[test]
fn formatted_replies_keep_order_across_synchronized_output_and_split_queries() {
    let mut t = term();
    let input = b"\x1b[?2026h\x1b[9$p\x1b[10$p\x1b[?99$p\x1b[?100$p\x1b[?2026$p\
        \x1b]4;9;#010203;10;#abcdef\x07\x1b]4;9;?;10;?\x07\x1b[>0q\
        \x1b]10;?;?;?\x1b\\\x1b[?2026l\x1b[?2026$p";
    for byte in input {
        t.feed(std::slice::from_ref(byte));
    }
    let expected = format!(
        "\x1b[9;0$y\x1b[10;0$y\x1b[?99;0$y\x1b[?100;0$y\x1b[?2026;1$y\
         \x1b]4;9;rgb:0101/0202/0303\x07\x1b]4;10;rgb:abab/cdcd/efef\x07\
         \x1bP>|hayatty-vt {}\x1b\\\
         \x1b]10;rgb:d0d0/d0d0/d0d0\x1b\\\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\\
         \x1b]12;rgb:d0d0/d0d0/d0d0\x1b\\\x1b[?2026;2$y",
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(t.take_replies(), expected.as_bytes());
    assert_eq!(t.counters().replies_dropped, 0);
}

#[test]
fn streaming_drains_pending_replies_before_the_largest_query() {
    let mut t = term();
    let palette = format!("\x1b]4{}\x1b\\", ";255;?".repeat(16));
    let colors = ask(&mut t, &palette);
    let expected = b"\x1b[0n".repeat(REPLY_BUFFER_MAX / 4);
    for split in 0..palette.len() {
        t.feed(&b"\x1b[5n".repeat(REPLY_BUFFER_MAX / 4));
        t.feed(&palette.as_bytes()[..split]);
        let mut actual = vec![];
        t.feed_with_replies(&palette.as_bytes()[split..], |chunk| {
            assert!(chunk.len() <= REPLY_BUFFER_MAX);
            actual.extend(chunk);
        });
        assert_eq!(&actual[..expected.len()], expected);
        assert_eq!(&actual[expected.len()..], colors.as_bytes());
        assert!(!t.has_replies());
        assert_eq!(t.counters().replies_dropped, 0);
    }
}

#[test]
fn the_reply_buffer_is_bounded() {
    let mut t = term();
    // 取り出さないまま、問い合わせを大量に送る。
    for _ in 0..10_000 {
        t.feed(b"\x1b[c");
    }
    let replies = t.take_replies();
    assert!(replies.len() <= REPLY_BUFFER_MAX, "{}", replies.len());
    // 応答が途中で切れることは無い。
    assert_eq!(replies.len() % b"\x1b[?62;22c".len(), 0);
    let kept = (replies.len() / b"\x1b[?62;22c".len()) as u64;
    assert_eq!(t.counters().replies_dropped, 10_000 - kept);
    assert_eq!(
        t.unhandled()
            .count(SeqKey::csi(0, [0; 2], b'c'), Outcome::Dropped),
        10_000 - kept
    );
    // 取り出した後は、また答える。
    assert_eq!(ask(&mut t, "\x1b[5n"), "\x1b[0n");
}

#[test]
fn bells_are_latched_until_acknowledged_and_osc_terminators_never_ring() {
    let mut t = term();
    assert!(t.is_bell_run(b"\x07\x07"));
    assert!(!t.is_bell_run(b""));
    assert!(!t.is_bell_run(b"\x07x"));
    for byte in b"\x1b]0;Title\x07" {
        assert!(!t.is_bell_run(&[*byte]));
        t.feed(&[*byte]);
        assert!(!t.has_bell());
    }
    for byte in b"A\x07B" {
        t.feed(&[*byte]);
    }
    assert_eq!(t.row_text(0), "AB");
    assert!(t.has_bell());
    t.feed(b"\x1b[?1049h\x1b[?1049l");
    assert!(t.has_bell());
    t.clear_bell();
    assert!(!t.has_bell());
    t.feed(b"\xe3");
    assert!(!t.is_bell_run(b"\x07"));
    t.feed(b"\x07");
    assert!(t.has_bell());
    t.feed(b"\x1bc");
    assert!(!t.has_bell());
}

#[test]
fn cursor_style_is_independent_of_visibility_and_text() {
    use hayatty_vt::CursorShape::{Bar, Block, Underline};
    let mut t = term();
    t.feed("語\r\x1b[?25l".as_bytes());
    for (n, shape) in [
        ("1", Block),
        ("2", Block),
        ("3", Underline),
        ("4", Underline),
        ("5", Bar),
        ("6", Bar),
        ("2", Block),
        ("7", Block),
        ("3;5", Block),
        ("3:2", Block),
        ("0", Bar),
        ("4", Underline),
        ("", Bar),
    ] {
        for b in format!("\x1b[{n} q").bytes() {
            t.feed(&[b]);
        }
        assert_eq!(t.modes().cursor_shape, shape, "{n}");
        assert!(!t.modes().cursor_visible);
        assert_eq!(t.row_text(0), "語");
        assert_eq!(t.cursor(), (0, 0));
    }
    t.feed(b"\x1b[2 q\x1b[?25h");
    assert_eq!(t.modes().cursor_shape, Block);
    t.feed(b"\x1bc");
    assert_eq!(t.modes().cursor_shape, Bar);
    assert!(t.modes().cursor_visible);
}

#[test]
fn sequences_that_are_not_executed_are_counted() {
    let mut t = term();
    t.feed(b"\x1b[1;5;31;53mx\x1b[5m\x1b[38;5m\x1b[4:9m\x1b[0m");
    t.feed(b"\x1b[?25;9999h\x1b[?1000;1006;1016h\x1b[?1005;1015h\x1b[?9999l\x1b[9999h");
    t.feed(b"\x1b[1;10s\x1b]9999;x\x07\x1b]0;title\x07\x1b(0\x1b(B\x1b[2 q\x07\x07\x0e");
    t.feed(b"\x1b_Gf=24;AAAA\x1b\\\x1bPq#0\x1b\\\x1b^pm\x1b\\\x1b[1;2");
    t.feed(b"\x18\xff");
    let mut osc = b"\x1b]133;".to_vec();
    osc.resize(osc.len() + OSC_MAX_BYTES, b'x');
    osc.push(0x07);
    t.feed(&osc);
    let u = t.unhandled();
    let c = |key: SeqKey, outcome: Outcome| u.count(key, outcome);
    let csi = |private: u8, interm: [u8; 2], fin: u8| SeqKey::csi(private, interm, fin);

    // SGR。扱えない指定が混ざったシーケンスは「一部」、扱えない指定だけなら「対応していない」。
    assert_eq!(c(SeqKey::sgr(5), Outcome::Unsupported), 2);
    assert_eq!(c(SeqKey::sgr(53), Outcome::Unsupported), 0);
    assert_eq!(c(SeqKey::sgr(38), Outcome::Malformed), 1);
    assert_eq!(c(SeqKey::sgr(4), Outcome::Partly), 1);
    assert_eq!(c(csi(0, [0; 2], b'm'), Outcome::Partly), 2);
    assert_eq!(c(csi(0, [0; 2], b'm'), Outcome::Unsupported), 1);
    assert_eq!(c(csi(0, [0; 2], b'm'), Outcome::Malformed), 1);
    // 実行した指定は、数えない。
    assert_eq!(c(SeqKey::sgr(1), Outcome::Executed), 0);
    assert_eq!(c(SeqKey::sgr(31), Outcome::Executed), 0);

    // モード。指定ごとに数える。
    assert_eq!(c(SeqKey::mode(b'?', 9999, true), Outcome::Unsupported), 1);
    assert_eq!(c(SeqKey::mode(b'?', 9999, false), Outcome::Unsupported), 1);
    assert_eq!(c(SeqKey::mode(b'?', 1000, true), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::mode(b'?', 1006, true), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::mode(b'?', 1005, true), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::mode(b'?', 1015, true), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::mode(b'?', 1016, true), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::mode(0, 9999, true), Outcome::Unsupported), 1);
    assert_eq!(c(csi(b'?', [0; 2], b'h'), Outcome::Partly), 1);
    assert_eq!(c(csi(b'?', [0; 2], b'h'), Outcome::Ignored), 0);
    assert_eq!(c(csi(b'?', [0; 2], b'l'), Outcome::Unsupported), 1);
    assert_eq!(c(csi(0, [0; 2], b'h'), Outcome::Unsupported), 1);

    // そのほか。
    assert_eq!(c(csi(0, [0; 2], b's'), Outcome::Unsupported), 1);
    assert_eq!(c(SeqKey::osc(9999), Outcome::Unsupported), 1);
    assert_eq!(c(SeqKey::osc(0), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::osc(133), Outcome::Dropped), 1);
    assert_eq!(c(SeqKey::esc([b'(', 0], b'0'), Outcome::Unsupported), 0);
    assert_eq!(c(SeqKey::esc([b'(', 0], b'B'), Outcome::Ignored), 0);
    assert_eq!(c(csi(0, [b' ', 0], b'q'), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::c0(0x07), Outcome::Ignored), 0);
    assert_eq!(c(SeqKey::c0(0x0E), Outcome::Unsupported), 0);
    assert_eq!(
        c(
            SeqKey::string(SeqKind::Apc, [b'G', 0], 0),
            Outcome::Unsupported
        ),
        1
    );
    assert_eq!(
        c(
            SeqKey::string(SeqKind::Dcs, [0; 2], b'q'),
            Outcome::Unsupported
        ),
        1
    );
    assert_eq!(
        c(SeqKey::string(SeqKind::Pm, [b'p', 0], 0), Outcome::Ignored),
        1
    );
    // 終端バイトが来ないまま打ち切られた CSI と、UTF-8 として正しくないバイト。
    assert_eq!(c(csi(0, [0; 2], 0), Outcome::Malformed), 1);
    assert_eq!(c(SeqKey::utf8(), Outcome::Malformed), 1);
    assert_eq!(t.counters().osc_dropped, 1);

    // 実行したシーケンスだけなら、何も数えない。
    let mut t = term();
    t.feed(b"\x1b[1;31mhello\x1b[0m\r\n\x1b[2J\x1b[H\x1b[?25l\x1b[?25h\x1b[K\x1b[3;4r\x1b[r");
    assert_eq!(t.unhandled().iter().count(), 0);
    assert_eq!(t.unhandled().sequences(), 0);
}

#[test]
fn charset_designations_and_shifts_are_audited_as_executed() {
    let mut t = term();
    t.set_audit(true);
    t.feed(b"\x1b(0\x1b)0\x0e\x0f\x1b(B\x1b)B");
    let records = t.take_audit();
    assert_eq!(records.len(), 6);
    assert!(records.iter().all(|r| r.outcome == Outcome::Executed));
    assert_eq!(t.unhandled().iter().count(), 0);
}

#[test]
fn program_status_replies_precede_da1_at_every_split() {
    for end in ["\x07", "\x1b\\"] {
        let input = format!("\x1b]7501;?{end}\x1b]7501;state=blocked:kind=permission{end}\x1b[c");
        for i in 0..=input.len() {
            let mut t = term();
            let mut replies = Vec::new();
            for mut part in [&input.as_bytes()[..i], &input.as_bytes()[i..]] {
                while !part.is_empty() {
                    let n = t.feed_display_segment_with_replies(part, |b| replies.extend(b));
                    assert_ne!(n, 0);
                    part = &part[n..];
                }
            }
            assert_eq!(replies, format!("\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth{end}\x1b[?62;22c").as_bytes(), "{i}");
            assert_eq!(t.row_text(0), "");
            assert!(!t.has_bell());
        }
    }
}

#[test]
fn sequences_seen_in_agent_cli_sessions_are_recognised() {
    let mut t = term();
    t.feed(b"\x1b]7501;state=working:app=codex\x07\x1b]7501;state=idle:app=codex\x1b\\");
    t.feed(b"\x1b[?1007l\x1b[?1007h");
    let u = t.unhandled();
    assert_eq!(u.count(SeqKey::osc(7501), Outcome::Ignored), 0);
    assert_eq!(u.count(SeqKey::osc(7501), Outcome::Unsupported), 0);
    assert_eq!(u.sequences(), 0);
    assert_eq!(ask(&mut t, "\x1b[?1007$p"), "\x1b[?1007;1$y");
    assert_eq!(t.row_text(0), "");
}

#[test]
fn the_audit_records_every_sequence_with_its_outcome() {
    let mut t = term();
    t.set_audit(true);
    t.feed(b"ab\x1b[1;53;31mc\x1b[?25;9999h\x1b[2J\x1b]0;t\x07\x1b[6n\x07");
    let records: Vec<(String, Outcome)> = t
        .take_audit()
        .into_iter()
        .map(|r| (r.key.label(), r.outcome))
        .collect();
    let expect = |label: &str, outcome: Outcome| (label.to_string(), outcome);
    assert_eq!(
        records,
        vec![
            // SGR は、指定ごとの記録の後に、シーケンスの記録が来る。
            expect("SGR 1", Outcome::Executed),
            expect("SGR 53", Outcome::Executed),
            expect("SGR 31", Outcome::Executed),
            expect("CSI m", Outcome::Executed),
            expect("モード ?25 h", Outcome::Executed),
            expect("モード ?9999 h", Outcome::Unsupported),
            expect("CSI ? h", Outcome::Partly),
            expect("CSI J", Outcome::Executed),
            expect("OSC 0", Outcome::Executed),
            expect("CSI n", Outcome::Executed),
            expect("C0 BEL", Outcome::Executed),
        ]
    );
    assert_eq!(t.take_replies(), b"\x1b[1;4R");
    // 取り出した後は空になる。記録をやめると、たまらない。
    assert!(t.take_audit().is_empty());
    t.set_audit(false);
    t.feed(b"\x1b[1m\x1b[2J");
    assert!(t.take_audit().is_empty());
}

#[test]
fn display_segment_skips_finished_frames_and_stops_before_partial_output() {
    let mut t = term();
    let input = b"a\x1b[?2026hb\x1b[?2026lc\x1b[?2026hd\x1b[?2026l\x1b[?25;2026htail";
    assert_eq!(t.feed_display_segment(input), input.len() - 4);
    assert_eq!(t.cursor(), (0, 4));
    assert!(t.modes().sync_output);
    let rest = b"tail\x1b[?2026h\x1b[?25;2026lmore";
    assert_eq!(t.feed_display_segment(rest), rest.len() - 4);
    assert_eq!(t.cursor(), (0, 8));
    assert!(!t.modes().sync_output);
    assert!(!t.modes().cursor_visible);
    t.feed(b"\x1b[?2026h");
    assert_eq!(t.feed_display_segment(b"\x1bcnext"), 2);
    assert!(!t.modes().sync_output);
    assert_eq!(t.cursor(), (0, 0));
}

#[test]
fn display_segments_preserve_replies_and_text_at_every_byte_boundary() {
    let mut data = "日\x1b[?2026h本語\x1b[6n\x1b[?2026$p\x1b[?2026l"
        .as_bytes()
        .to_vec();
    data.extend_from_slice(b"\x1b[?2026;25hX\x1b[?2026h\x1b[?25;2026l\x1b[?2026$p\x1b[c");
    data.extend_from_slice(b"\x1b[?2026h\x1b]2;cut\x1b[?2026l!\x1b[?2026h\x1bPq\x1b[?2026l");
    data.extend_from_slice(b"\x1b[?2026h\x1b[23\x1b[?2026l\x1b[?2026h\x1b(\x1b[?2026l");
    data.extend_from_slice(b"\x1b[?2026h\xe3\x81\x1b[?2026l\x1b[?2026\x18h\x1b[6n");
    let mut expected = term();
    expected.feed(&data);
    assert!(!expected.modes().sync_output);
    let replies = expected.take_replies();
    for split in 0..=data.len() {
        let mut t = term();
        for mut chunk in [&data[..split], &data[split..]] {
            while !chunk.is_empty() {
                let used = t.feed_display_segment(chunk);
                assert!(used > 0 && used <= chunk.len());
                chunk = &chunk[used..];
            }
        }
        assert_eq!(t.take_replies(), replies, "split {split}");
        assert_eq!(t.cursor(), expected.cursor());
        assert_eq!(t.modes(), expected.modes());
        assert_eq!(t.row_cells(0), expected.row_cells(0));
        assert_eq!(t.unhandled().count(SeqKey::osc(2), Outcome::Malformed), 1);
    }
}

#[test]
fn display_segment_requires_an_unambiguous_reset() {
    let mut t = term();
    let data = b"\x1b[?2026hold\x1bc\x1b[?2026hshow\x1b[?25;2026l\x1b[?2026hhide";
    assert_eq!(t.feed_display_segment(data), data.len() - 4);
    assert_eq!(t.row_text(0), "show");
    assert!(t.modes().sync_output);
    assert!(!t.modes().cursor_visible);

    let too_many = format!("\x1b[?{}2026l", "1;".repeat(32));
    for invalid in [
        "\x1b[?1:2026l",
        "\x1b[?12026l",
        "\x1b[?2026;",
        "\x1b[?2026$l",
        "\x1b[?25;2026h",
        "\x1b[?2026\x18l",
        &too_many,
    ] {
        let mut t = term();
        let seq = format!("\x1b[?2026htext{invalid}");
        assert_eq!(t.feed_display_segment(seq.as_bytes()), 8, "{invalid:?}");
        assert!(t.modes().sync_output);
        assert_eq!(t.row_text(0), "");
    }
}

#[test]
fn palette_changes_follow_input_order_and_local_resets() {
    let mut t = term();
    let mut other = term();
    let original = ask(&mut other, "\x1b]4;1;?;255;?\x07");
    let data = b"\x1b]4;1;#abcdef;1;?;255;rgb:f/0000/8;255;?\x07";
    for byte in data {
        t.feed(&[*byte]);
    }
    assert_eq!(
        t.take_replies(),
        b"\x1b]4;1;rgb:abab/cdcd/efef\x07\x1b]4;255;rgb:ffff/0000/8888\x07"
    );
    assert_eq!(ask(&mut other, "\x1b]4;1;?;255;?\x07"), original);
    assert_eq!(
        ask(&mut t, "\x1b]104;1\x1b\\\x1b]4;1;?;255;?\x1b\\"),
        "\x1b]4;1;rgb:cdcd/0000/0000\x1b\\\x1b]4;255;rgb:ffff/0000/8888\x1b\\"
    );
    assert_eq!(ask(&mut t, "\x1b]104\x07\x1b]4;1;?;255;?\x07"), original);
    t.feed(b"\x1b]4;1;#fff;255;#fff\x07\x1b]104;1;255\x07");
    assert_eq!(ask(&mut t, "\x1b]4;1;?;255;?\x07"), original);
}

#[test]
fn osc21_shares_palette_at_every_split() {
    let input = b"\x1b]4;2;rgb:01/02/03\x1b\\\x1b]21;2=rgb:aa/bb/cc\x1b\\\
                  \x1b]21;2=?\x1b\\\x1b]4;2;?\x1b\\";
    for cut in 0..=input.len() {
        let mut t = term();
        t.feed(&input[..cut]);
        t.feed(&input[cut..]);
        assert_eq!(
            t.take_replies(),
            b"\x1b]21;2=rgb:aa/bb/cc\x1b\\\x1b]4;2;rgb:aaaa/bbbb/cccc\x1b\\",
            "split {cut}"
        );
    }

    let mut t = Terminal::new(8, 2, HistoryConfig::default());
    t.feed(b"\x1b[32mA\r\nB\r\nC\x1b]4;2;#123\x07\x1b[?2026h");
    let held = t.palette().clone();
    assert_eq!(
        ask(&mut t, "\x1b]21;2=?;2=#abc;2=?\x07"),
        "\x1b]21;2=rgb:11/22/33;2=rgb:aa/bb/cc\x07"
    );
    t.feed(b"\x1b[?2026l");
    let first = t.history().first_id();
    let history = t
        .history_mut()
        .with_line(first, |l| l.resolved_spans()[0].0)
        .unwrap();
    for style in [history, t.style_of(t.row_cells(0)[0])] {
        assert_eq!(held.resolve(style.fg, 0), 0x112233);
        assert_eq!(t.palette().resolve(style.fg, 0), 0xaabbcc);
    }
    assert_eq!(term().palette().indexed(2), 0x00cd00);
    assert_eq!(
        ask(&mut t, "\x1b]21;2=;2=?\x07"),
        "\x1b]21;2=rgb:00/cd/00\x07"
    );
}

#[test]
fn osc21_keeps_query_order_and_uses_current_defaults() {
    let mut t = term();
    let before = t.screen_allocated_bytes();
    t.feed(b"\x1b]21;foreground=#123;background=#456;cursor=#789;255=#abc\x07");
    assert_eq!(
        ask(&mut t, "\x1b]10;?;?;?\x07"),
        "\x1b]10;rgb:1111/2222/3333\x07\x1b]11;rgb:4444/5555/6666\x07\x1b]12;rgb:7777/8888/9999\x07"
    );
    t.set_reply_config(ReplyConfig {
        foreground: (1, 2, 3),
        background: (4, 5, 6),
        cursor: (7, 8, 9),
        ..ReplyConfig::default()
    });
    assert_eq!(
        ask(
            &mut t,
            "\x1b]111\x07\x1b]21;cursor=?;255=?;background=?;foreground=;foreground=?;cursor=;cursor=?\x07"
        ),
        "\x1b]21;cursor=rgb:77/88/99;255=rgb:aa/bb/cc;background=rgb:04/05/06;\
         foreground=rgb:01/02/03;cursor=rgb:07/08/09\x07"
    );
    t.feed(b"\x1b]21;255=\x07");
    assert_eq!(t.screen_allocated_bytes(), before);
    t.feed(b"\x1b]21;255=#123;cursor=#abc\x07\x1bc");
    assert_eq!(
        ask(&mut t, "\x1b]21;255=?;cursor=?\x07"),
        "\x1b]21;255=rgb:ee/ee/ee;cursor=rgb:07/08/09\x07"
    );
}

#[test]
fn osc21_bare_keys_restore_current_defaults_and_release_overrides() {
    let mut t = term();
    let before = t.screen_allocated_bytes();
    t.feed(b"\x1b]21;foreground=#fff;background=#102030;cursor=#456;2=#123\x07");
    assert!(t.screen_allocated_bytes() > before);
    assert_eq!(
        ask(
            &mut t,
            "\x1b]21;background=?;foreground=green;cursor=;background;background=?;\
             foreground;foreground=?;cursor=#123;cursor;cursor=?;2;2=?\x07"
        ),
        "\x1b]21;background=rgb:10/20/30;background=rgb:1e/1e/1e;\
         foreground=rgb:d0/d0/d0;cursor=rgb:d0/d0/d0;2=rgb:00/cd/00\x07"
    );
    assert_eq!(t.screen_allocated_bytes(), before);
}

#[test]
fn osc21_encodes_unknown_queries_in_order_during_sync_at_every_split() {
    let input = b"\x1b]21;2=#abc;2=?;nonsense=?;2;selection_background=?;2=?\x1b\\";
    for cut in 0..=input.len() {
        let mut t = term();
        t.feed(b"\x1b[?2026h");
        t.feed(&input[..cut]);
        t.feed(&input[cut..]);
        assert!(t.modes().sync_output);
        assert_eq!(
            t.take_replies(),
            b"\x1b]21;2=rgb:aa/bb/cc;unknown=bm9uc2Vuc2U;\
              unknown=c2VsZWN0aW9uX2JhY2tncm91bmQ;2=rgb:00/cd/00\x1b\\",
            "split {cut}"
        );
    }
}

#[test]
fn osc21_does_not_echo_unrecognized_input_verbatim() {
    let mut t = term();
    t.feed(b"\x1b]21;2=#fff;2=?\x18\x1b]21;2=#fff;fore\nground=?\x07");
    t.feed(b"\x1b]21;unknown=?;256=?;+2=?;-1=?;=?;2;2==;2=#ggg;2=??;002=?;2=?\x07");
    assert_eq!(
        t.take_replies(),
        b"\x1b]21;unknown=dW5rbm93bg;unknown=MjU2;unknown=KzI;unknown=LTE;\
          2=rgb:00/cd/00;2=rgb:00/cd/00\x07"
    );
    assert_eq!(t.unhandled().count(SeqKey::osc(21), Outcome::Partly), 1);
}

#[test]
fn osc21_limits_answers_but_keeps_later_changes() {
    let mut t = term();
    let expected = format!("\x1b]21{}\x1b\\", ";background=rgb:1e/1e/1e".repeat(16));
    for count in [16, 17] {
        let query = format!("\x1b]21{};0=#abc\x1b\\", ";background=?".repeat(count));
        assert_eq!(ask(&mut t, &query), expected);
        assert_eq!(t.palette().indexed(0), 0xaabbcc);
        t.feed(b"\x1b]104\x07");
    }
    assert_eq!(t.unhandled().count(SeqKey::osc(21), Outcome::Dropped), 1);
}

#[test]
fn osc21_bounds_unknown_names_and_flushes_before_a_long_response() {
    let mut t = term();
    let key = "abc".repeat(16);
    let field = format!(";unknown={}", "YWJj".repeat(16));
    assert_eq!(
        ask(&mut t, &format!("\x1b]21;{key}x=?;{key}=?;1=?\x07")),
        format!("\x1b]21{field};1=rgb:cd/00/00\x07")
    );
    let query = format!("\x1b]21{};1=?;2=#abc\x1b\\", format!(";{key}=?").repeat(16));
    let reply = format!("\x1b]21{}\x1b\\", field.repeat(16));
    // Space for the usual 16 OSC 4 answers but not for 16 encoded names.
    let count = (REPLY_BUFFER_MAX - 512) / 4;
    t.feed(&b"\x1b[5n".repeat(count));
    let mut stream = Vec::new();
    t.feed_with_replies(query.as_bytes(), |bytes| {
        assert!(bytes.len() <= REPLY_BUFFER_MAX);
        stream.extend(bytes);
    });
    assert_eq!(
        stream,
        format!("{}{reply}", "\x1b[0n".repeat(count)).as_bytes()
    );
    assert_eq!(t.palette().indexed(2), 0xaabbcc);
    assert_eq!(t.counters().replies_dropped, 0);
    assert_eq!(t.unhandled().count(SeqKey::osc(21), Outcome::Dropped), 2);
}

#[test]
fn osc21_drops_whole_oversized_requests_and_replies() {
    for extra in [0, 1] {
        let mut t = term();
        let body = "21;0=#abc;0=?;unknown=";
        let padding = "x".repeat(OSC_MAX_BYTES - body.len() + extra);
        t.feed(format!("\x1b]{body}{padding}\x07").as_bytes());
        assert_eq!(t.counters().osc_dropped, extra as u64);
        assert_eq!(
            t.palette().indexed(0),
            if extra == 0 { 0xaabbcc } else { 0 }
        );
        assert_eq!(t.has_replies(), extra == 0);
    }

    let reply = b"\x1b]21;0=rgb:00/00/00;1=rgb:cd/00/00\x1b\\";
    let count = (REPLY_BUFFER_MAX - reply.len()) / 4;
    let mut t = term();
    t.feed(&b"\x1b[5n".repeat(count));
    // The first response lacks one byte for ST. The next fits exactly.
    t.feed(b"\x1b]21;0=?;16=?;2=#abc\x1b\\\x1b]21;0=?;1=?\x1b\\");
    let mut expected = b"\x1b[0n".repeat(count);
    expected.extend_from_slice(reply);
    assert_eq!(expected.len(), REPLY_BUFFER_MAX);
    assert_eq!(t.counters().replies_dropped, 1);
    assert_eq!(t.take_replies(), expected);
    assert_eq!(t.palette().indexed(2), 0xaabbcc);
}

#[test]
fn reverse_video_tracks_the_tab_and_preserves_osc_colors() {
    let sequence = b"A\x1b[?5h\x1b[?5$p\x1b[?5l\x1b[?5$p";
    for cut in 0..=sequence.len() {
        let mut t = term();
        t.feed(&sequence[..cut]);
        t.feed(&sequence[cut..]);
        assert_eq!(t.take_replies(), b"\x1b[?5;1$y\x1b[?5;2$y", "split {cut}");
        assert_eq!(t.row_text(0).trim(), "A");
    }
    let mut t = term();
    let query = "\x1b]10;?;?\x07";
    t.feed(b"\x1b]10;#123;#456\x07");
    let colors = ask(&mut t, query);
    let generation = t.palette().generation();
    t.feed(b"\x1b[?5h\x1b[?5s\x1b[?5l\x1b[?5r");
    assert_eq!(ask(&mut t, "\x1b[?5$p"), "\x1b[?5;1$y");
    assert_eq!(ask(&mut t, query), colors);
    assert_eq!(t.palette().generation(), generation);
    assert_eq!(ask(&mut term(), "\x1b[?5$p"), "\x1b[?5;2$y");
    assert_eq!(ask(&mut t, "\x1bc\x1b[?5r\x1b[?5$p"), "\x1b[?5;2$y");
}

#[test]
fn dynamic_colours_return_to_the_latest_defaults() {
    let mut t = term();
    let query = "\x1b]10;?;?;?\x07";
    t.feed(b"\x1b]10;#123;#010203;rgb:ab/cd/ef\x1b\\\x1b]104\x07");
    t.set_reply_config(ReplyConfig {
        foreground: (1, 2, 3),
        background: (4, 5, 6),
        cursor: (7, 8, 9),
        ..ReplyConfig::default()
    });
    assert_eq!(
        ask(&mut t, query),
        "\x1b]10;rgb:1111/2222/3333\x07\x1b]11;rgb:0101/0202/0303\x07\x1b]12;rgb:abab/cdcd/efef\x07"
    );
    t.feed(b"\x1b]111\x07");
    assert_eq!(
        ask(&mut t, query),
        "\x1b]10;rgb:1111/2222/3333\x07\x1b]11;rgb:0404/0505/0606\x07\x1b]12;rgb:abab/cdcd/efef\x07"
    );
    t.feed(b"\x1b]110\x1b\\\x1b]112\x07");
    let reset = "\x1b]10;rgb:0101/0202/0303\x07\x1b]11;rgb:0404/0505/0606\x07\x1b]12;rgb:0707/0808/0909\x07";
    assert_eq!(ask(&mut t, query), reset);
    t.feed(b"\x1b]12;#aaa\x07\x1bc");
    assert_eq!(ask(&mut t, query), reset);
}

#[test]
fn x11_names_share_the_palette_with_numeric_colours() {
    let input = b"\x1b]4;2;#123;2; ReD ;2;?\x07\x1b]10;green;Light Goldenrod Yellow;Gray\x1b\\\
                  \x1b]10;?;?;?\x1b\\";
    for cut in 0..=input.len() {
        let mut t = term();
        t.feed(&input[..cut]);
        t.feed(&input[cut..]);
        assert_eq!(
            t.take_replies(),
            b"\x1b]4;2;rgb:ffff/0000/0000\x07\x1b]10;rgb:0000/ffff/0000\x1b\\\
              \x1b]11;rgb:fafa/fafa/d2d2\x1b\\\x1b]12;rgb:bebe/bebe/bebe\x1b\\"
        );
    }

    let mut t = term();
    let defaults = ask(&mut t, "\x1b]4;2;?\x07\x1b]10;?\x07");
    t.feed(b"\x1b]4;2;navyblue\x07\x1b]10;RED\x07");
    for invalid in [
        "not a colour",
        "r ed",
        "redredredredredredredred",
        "#red",
        "rgb:red",
    ] {
        t.feed(format!("\x1b]4;2;{invalid}\x07\x1b]10;{invalid}\x07").as_bytes());
    }
    assert_eq!(
        ask(&mut t, "\x1b]4;2;?\x07\x1b]10;?\x07"),
        "\x1b]4;2;rgb:0000/0000/8080\x07\x1b]10;rgb:ffff/0000/0000\x07"
    );
    assert_eq!(ask(&mut term(), "\x1b]4;2;?\x07\x1b]10;?\x07"), defaults);
    t.feed(b"\x1b]104;2\x07\x1b]110\x07");
    assert_eq!(ask(&mut t, "\x1b]4;2;?\x07\x1b]10;?\x07"), defaults);
}

#[test]
fn malformed_colours_do_not_change_or_clear_the_palette() {
    let mut t = term();
    let before = t.screen_allocated_bytes();
    let invalid = [
        "#ff",
        "#00ff0g",
        "rgb:a/b",
        "rgb:1//2",
        "rgb:01/02/03/04",
        "rgb:12345/a/b",
    ];
    for spec in invalid {
        t.feed(format!("\x1b]11;{spec}\x07\x1b]4;1;{spec}\x07").as_bytes());
    }
    t.feed(b"\x1b]4;256;#abc;-1;#abc;1\x07\x1b]11;#abc\x18");
    assert_eq!(t.screen_allocated_bytes(), before);
    assert_eq!(
        ask(&mut t, "\x1b]11;?\x07"),
        "\x1b]11;rgb:1e1e/1e1e/1e1e\x07"
    );
    t.feed(b"\x1b]4;1;#000000\x07\x1b]104;no\x07\x1b]104x\x07");
    assert!(t.screen_allocated_bytes() > before);
    let batch = format!("\x1b]4{};1;#abcdef\x07", ";1;?".repeat(20));
    assert_eq!(
        ask(&mut t, &batch),
        "\x1b]4;1;rgb:0000/0000/0000\x07".repeat(16)
    );
    assert_eq!(
        ask(&mut t, "\x1b]4;1;?\x07"),
        "\x1b]4;1;rgb:abab/cdcd/efef\x07"
    );
    t.feed(b"\x1b]104\x1b\\");
    assert_eq!(t.screen_allocated_bytes(), before);
}

#[test]
fn underline_variants_round_trip_in_reports_and_history_styles() {
    use hayatty_vt::style::Underline::*;
    let mut t = term();
    t.feed(b"\x1b[58;5;42m");
    for (i, (sgr, kind, reply)) in [
        ("4:2", Double, ";4:2"),
        ("4:3", Curly, ";4:3"),
        ("4:4", Dotted, ";4:4"),
        ("4:5", Dashed, ";4:5"),
        ("24", None, ""),
        ("21", Double, ";4:2"),
        ("4", Single, ";4"),
        ("4:0", None, ""),
        ("4:1", Single, ";4"),
    ]
    .into_iter()
    .enumerate()
    {
        for b in format!("\x1b[{sgr}mx").bytes() {
            t.feed(&[b]);
        }
        let style = t.style_of(t.row_cells(0)[i]);
        assert_eq!(style.underline(), kind);
        assert_eq!(style.ul, hayatty_vt::Color::indexed(42));
        let mut encoded = Vec::new();
        style.encode(&mut encoded);
        assert_eq!(
            hayatty_vt::Style::decode(&encoded.try_into().unwrap()),
            style
        );
        assert_eq!(
            ask(&mut t, "\x1bP$qm\x1b\\"),
            format!("\x1bP1$r0{reply};58:5:42m\x1b\\")
        );
    }
    assert_eq!(t.unhandled().count(SeqKey::sgr(4), Outcome::Partly), 0);
    t.feed(b"\x1b[4:3;59m");
    assert_eq!(t.current_style().ul, hayatty_vt::Color::DEFAULT);
    assert_eq!(t.current_style().underline(), Curly);
    t.feed(b"\x1b[0m");
    assert!(t.current_style().is_default());
    assert_eq!(size_of::<hayatty_vt::Cell>(), 8);
    assert_eq!(size_of::<hayatty_vt::Style>(), 16);
}
