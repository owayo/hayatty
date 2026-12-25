//! Kitty graphics protocol のうち、Unicode プレースホルダーで置く画像。

use base64::{Engine, engine::general_purpose::STANDARD};
use hayatty_vt::{
    Color, HistoryConfig, ImageFormat, Outcome, Placeholder, Style, Terminal, TextPos,
};

const MIB: usize = 1024 * 1024;

fn term() -> Terminal {
    Terminal::new(40, 6, HistoryConfig::default())
}

/// 先頭だけが正しい PNG。端末コアは本文を復号しない。
fn png(width: u32, height: u32, len: usize) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    data.extend(width.to_be_bytes());
    data.extend(height.to_be_bytes());
    data.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    data.resize(len.max(data.len()), 0x5a);
    data
}

fn command(control: &str, data: &[u8]) -> String {
    format!("\x1b_G{control};{}\x1b\\", STANDARD.encode(data))
}

fn send(t: &mut Terminal, control: &str, data: &[u8]) -> String {
    t.feed(command(control, data).as_bytes());
    replies(t)
}

fn replies(t: &mut Terminal) -> String {
    String::from_utf8(t.take_replies())
        .unwrap()
        .replace("\x1b_G", "<")
        .replace("\x1b\\", ">")
}

fn has(t: &Terminal, id: u32) -> bool {
    t.images().is_some_and(|i| i.find(id, 0).is_some())
}

/// 結合文字の番号。公式の表から、続きの切れ目を含む所を選んである。
const MARKS: [(u16, char); 14] = [
    (0, '\u{305}'),
    (1, '\u{30d}'),
    (2, '\u{30e}'),
    (3, '\u{310}'),
    (4, '\u{312}'),
    (5, '\u{33d}'),
    (6, '\u{33e}'),
    (7, '\u{33f}'),
    (8, '\u{346}'),
    (9, '\u{34a}'),
    (29, '\u{36f}'),
    (30, '\u{483}'),
    (255, '\u{a8e5}'),
    (296, '\u{1d244}'),
];

fn mark(n: u16) -> char {
    MARKS.iter().find(|m| m.0 == n).unwrap().1
}

fn cell(row: u16, column: u16) -> String {
    format!("{}{}{}", Placeholder::CHAR, mark(row), mark(column))
}

#[test]
fn transmitted_images_keep_their_data_size_and_placement() {
    let mut t = term();
    assert!(t.images().is_none());
    // Claude Code 2.1.357 が送る形。
    let data = png(205, 128, 900);
    assert_eq!(
        send(&mut t, "a=T,U=1,q=2,f=100,i=13905976,c=26,r=8,p=1", &data),
        ""
    );
    let images = t.images().unwrap();
    let (image, place) = images.find(13_905_976, 0).unwrap();
    assert_eq!(
        (image.format, image.width, image.height),
        (ImageFormat::Png, 205, 128)
    );
    assert_eq!(*image.data, *data);
    assert_eq!((place.columns, place.rows), (26, 8));
    assert_eq!(images.find(13_905_976, 1).unwrap().1, place);
    assert!(images.find(13_905_976, 2).is_none() && images.find(1, 0).is_none());
    assert_eq!(t.image_bytes(), 900);

    // 送信と配置を分ける形。画素のままの 2 形式も受け取る。
    assert_eq!(send(&mut t, "i=5,f=24,s=2,v=1", &[1; 6]), "<i=5;OK>");
    assert!(!has(&t, 5));
    t.feed(b"\x1b_Ga=p,U=1,i=5,p=9,c=4,r=2\x1b\\");
    assert_eq!(replies(&mut t), "<i=5,p=9;OK>");
    let (image, place) = t.images().unwrap().find(5, 9).unwrap();
    assert_eq!(image.format, ImageFormat::Rgb);
    assert_eq!((place.columns, place.rows), (4, 2));
    assert_eq!(send(&mut t, "a=T,U=1,i=6,s=2,v=1", &[1; 8]), "<i=6;OK>");
    let image = t.images().unwrap().find(6, 0).unwrap().0;
    assert_eq!((image.format, image.width), (ImageFormat::Rgba, 2));
}

#[test]
fn every_split_and_chunk_size_gives_the_same_image() {
    let data = png(30, 20, 200);
    let text = STANDARD.encode(&data);
    let whole = command("a=T,U=1,f=100,i=7,c=3,r=2", &data);
    for split in 0..whole.len() {
        let mut t = term();
        t.feed(&whole.as_bytes()[..split]);
        assert!(t.images().is_none() && !t.has_replies());
        t.feed(&whole.as_bytes()[split..]);
        assert_eq!(*t.images().unwrap().find(7, 0).unwrap().0.data, *data);
        assert_eq!(replies(&mut t), "<i=7;OK>");
        assert_eq!(t.row_text(0), "");
    }
    for size in [4, 8, 100, 256] {
        let mut t = term();
        let chunks: Vec<_> = text.as_bytes().chunks(size).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let head = if i == 0 { "a=T,U=1,f=100,i=7," } else { "" };
            let more = i32::from(i + 1 < chunks.len());
            t.feed(format!("\x1b_G{head}m={more};").as_bytes());
            t.feed(chunk);
            assert!(!t.has_replies());
            t.feed(b"\x1b\\");
        }
        assert_eq!(*t.images().unwrap().find(7, 0).unwrap().0.data, *data);
        assert_eq!(replies(&mut t), "<i=7;OK>", "{size}");
    }
    // 空の区切りで終える形、`=` を省く形、区切りごとに番号を付ける形。
    let mut t = term();
    let bare = text.trim_end_matches('=');
    t.feed(format!("\x1b_Ga=T,U=1,f=100,i=7,m=1;{bare}\x1b\\").as_bytes());
    t.feed(b"\x1b_Gm=0\x1b\\");
    assert_eq!(*t.images().unwrap().find(7, 0).unwrap().0.data, *data);
    t.feed(format!("\x1b_Ga=t,f=100,i=8,m=1;{}\x1b\\", &text[..40]).as_bytes());
    t.feed(format!("\x1b_Ga=t,f=100,i=8,m=0;{}\x1b\\", &text[40..]).as_bytes());
    assert_eq!(replies(&mut t), "<i=7;OK><i=8;OK>");
}

#[test]
fn an_unfinished_image_never_replaces_the_shown_one_or_the_next() {
    let old = png(4, 4, 64);
    let first = STANDARD.encode(png(8, 8, 600));
    let begin = format!("\x1b_Ga=T,U=1,f=100,i=1,m=1;{}\x1b\\", &first[..400]);
    for stop in [
        "\x18",
        "\x1b[31m",
        "\x1b_Gm=1;AAAA\x18",
        "\x1b_Gm=1;AAAA\x1b[m",
        "\x1b]133;A\x07",
        "\x1b]133;D;137\x1b\\",
        "\x1b[?1049h\x1b[?1049l",
        "\x1b_Ga=d\x1b\\",
        "\x1b_Ga=d,d=I,i=9\x1b\\",
        "\x1b_Gm=x;AAAA\x1b\\",
    ] {
        let mut t = term();
        send(&mut t, "a=T,U=1,f=100,i=1,q=1", &old);
        t.feed(begin.as_bytes());
        assert!(t.image_bytes() >= old.len() + 300);
        assert_eq!(*t.images().unwrap().find(1, 0).unwrap().0.data, *old);
        // 通常の画面に戻る操作だけでは、続きを待つ。
        let waits = matches!(stop, "\x18" | "\x1b[31m");
        t.feed(stop.as_bytes());
        assert_eq!(t.image_bytes() == old.len(), !waits, "{stop:?}");
        // 続きが来ないまま別の番号が届いたら、新しい画像として読む。
        assert_eq!(send(&mut t, "a=T,U=1,f=100,i=2", &old), "<i=2;OK>");
        assert!(has(&t, 1) && has(&t, 2));
        assert_eq!(t.image_bytes(), old.len() * 2);
    }
    // 残りだけが届いても、画像にはならない。代替画面にも持ち越さない。
    for enter in ["", "\x1b[?47h", "\x1b[?1047h", "\x1b[?1049h"] {
        let mut t = term();
        t.feed(begin.as_bytes());
        if enter.is_empty() {
            t.cancel_image_transfer();
        }
        t.feed(enter.as_bytes());
        assert_eq!(t.image_bytes(), 0, "{enter:?}");
        t.feed(format!("\x1b_Gm=0;{}\x1b\\", &first[400..]).as_bytes());
        assert!(t.images().is_none() && !t.has_replies(), "{enter:?}");
    }
}

#[test]
fn invalid_and_unsupported_images_are_refused_without_being_kept() {
    let good = png(4, 4, 64);
    for (control, data, reply) in [
        ("a=T,U=1,i=1,f=100", &b"not a png"[..], "EBADMSG"),
        ("a=T,U=1,i=1,f=100", &good[..20], "EBADMSG"),
        ("a=T,U=1,i=1,f=100", &png(0, 4, 64), "EINVAL"),
        ("a=T,U=1,i=1,f=100", &png(10_001, 1, 64), "EFBIG"),
        ("a=T,U=1,i=1,f=100", &png(8_000, 8_000, 64), "EFBIG"),
        ("a=T,U=1,i=1,f=99", &good, "EINVAL"),
        ("a=T,U=1,i=1,f=24,s=2,v=2", &[0; 11], "EBADMSG"),
        ("a=T,U=1,i=1,f=24,s=2,v=2", &[0; 15], "EFBIG"),
        ("a=T,U=1,i=1,f=32", &[0; 4], "EINVAL"),
        ("a=T,U=1,i=1,s=4000,v=4000", &[0; 4], "EFBIG"),
        ("a=T,U=1,i=1,s=4294967295,v=4294967295", &[0; 4], "EFBIG"),
        // 対応しない置き方と渡し方。
        ("a=T,i=1,f=100", &good, "ENOTSUP"),
        ("a=T,U=1,P=2,i=1,f=100", &good, "EINVAL"),
        ("a=T,U=1,i=1,f=100,t=f", b"/etc/hosts", "ENOTSUP"),
        ("a=T,U=1,i=1,f=100,t=t", b"/etc/hosts", "ENOTSUP"),
        ("a=T,U=1,i=1,f=100,t=s", b"/name", "ENOTSUP"),
        ("a=T,U=1,i=1,f=24,s=1,v=1,o=z", &[0; 9], "ENOTSUP"),
        ("a=f,i=1,f=100", &good, "ENOTSUP"),
        ("a=a,i=1", b"", "ENOTSUP"),
        ("a=p,i=1,U=1", b"", "ENOENT"),
        ("a=p,i=1", b"", "ENOTSUP"),
    ] {
        let mut t = term();
        let answer = send(&mut t, control, data);
        assert!(
            answer.starts_with(&format!("<i=1;{reply}:")) && answer.ends_with('>'),
            "{control}: {answer:?}"
        );
        assert!(t.images().is_none() && t.image_bytes() == 0, "{control}");
        assert_eq!(send(&mut t, &format!("{control},q=1"), data), answer);
        assert_eq!(send(&mut t, &format!("{control},q=2"), data), "");
        // 同じ端末で、次の画像は受け取る。
        assert_eq!(send(&mut t, "a=T,U=1,i=1,f=100", &good), "<i=1;OK>");
        assert_eq!(t.row_text(0), "");
    }
    // 番号のない画像と、読めない制御部には答えようがない。
    for control in [
        "a=T,U=1,f=100",
        "",
        "a=T,U=1,i=x",
        "a=T,U=1,i=-1",
        "a=T,U=1,i=99999999999",
        "a=TT,i=1",
        "ai=1",
        "=,i=1",
        &"z=0,".repeat(200),
    ] {
        let mut t = term();
        assert_eq!(send(&mut t, control, &good), "", "{control}");
        assert!(t.images().is_none() && t.image_bytes() == 0, "{control}");
        assert_eq!(t.unhandled().iter().count(), 1, "{control}");
    }
    let mut t = term();
    assert_eq!(
        send(&mut t, "a=T,U=1,I=3,f=100", &good),
        "<I=3;ENOTSUP:not supported>"
    );
    t.feed(b"\x1b_Ga=T,U=1,i=1,f=100;iVBO*w0K\x1b\\");
    assert_eq!(replies(&mut t), "<i=1;EBADMSG:invalid image data>");
}

#[test]
fn quiet_controls_each_reply_and_can_be_raised_by_a_later_chunk() {
    let data = png(4, 4, 90);
    let text = STANDARD.encode(&data);
    for (first, last, ok, bad) in [
        ("", "", true, true),
        (",q=1", "", false, true),
        (",q=2", "", false, false),
        ("", ",q=1", false, true),
        ("", ",q=2", false, false),
    ] {
        for (body, shown) in [(&text[..], ok), ("AAAA", bad)] {
            let mut t = term();
            t.feed(format!("\x1b_Ga=T,U=1,f=100,i=3,m=1{first};{}\x1b\\", &body[..4]).as_bytes());
            assert!(!t.has_replies());
            t.feed(format!("\x1b_Gm=0{last};{}\x1b\\", &body[4..]).as_bytes());
            assert_eq!(t.has_replies(), shown, "{first} {last} {}", body.len());
        }
    }
}

#[test]
fn only_feature_queries_are_answered() {
    let mut t = term();
    for query in [
        // Claude Code などが対応を確かめる形。答えると、対応していない配置まで使われる。
        "i=31,s=1,v=1,a=q,t=d,f=24;AAAA",
        "a=q,i=31,t=f;L3RtcC94",
        "a=q,i=31,e=T",
        "a=q,i=31,e=T,C=1",
        "a=q,i=31,e=f,r=1,X=1",
        "a=q,i=31,e=t",
        "a=q,i=31,e=T,U=1,P=3",
        "a=q,e=T,U=1",
        "a=q,i=31,e=T,U=1,q=1",
    ] {
        t.feed(format!("\x1b_G{query}\x1b\\").as_bytes());
        assert!(!t.has_replies(), "{query}");
    }
    for (query, answer) in [
        ("a=q,i=31,e=T,U=1,C=1", "i=31,e=T,U=1,C=1;OK"),
        (
            "a=q,i=31,e=T,U=1,f=100,c=3,r=2,p=1,t=f,o=z,z=5",
            "i=31,e=T,U=1,f=100,c=3,r=2,p=1;OK",
        ),
        (
            "a=q,i=31,e=T,U=1,f=32,s=10001,v=9;AAAA",
            "i=31,e=T,U=1,v=9;OK",
        ),
        ("a=q,i=31,e=p,U=1,c=3,f=100", "i=31,e=p,U=1,c=3;OK"),
    ] {
        t.feed(format!("\x1b_G{query}\x1b\\").as_bytes());
        assert_eq!(replies(&mut t), format!("<{answer}>"));
    }
    // 受け取っている途中の画像に影響しない。
    let data = png(4, 4, 90);
    let text = STANDARD.encode(&data);
    t.feed(format!("\x1b_Ga=T,U=1,f=100,i=3,m=1;{}\x1b\\", &text[..20]).as_bytes());
    t.feed(b"\x1b_Ga=q,i=31,e=T,U=1;AAAA\x1b\\\x1b_Ga=q,i=31,s=1,v=1,f=24;AAAA\x1b\\");
    t.feed(format!("\x1b_Gm=0;{}\x1b\\", &text[20..]).as_bytes());
    assert_eq!(replies(&mut t), "<i=31,e=T,U=1;OK><i=3;OK>");
    assert_eq!(*t.images().unwrap().find(3, 0).unwrap().0.data, *data);
}

#[test]
fn deletion_by_number_removes_placements_and_uppercase_frees_the_data() {
    let data = png(4, 4, 100);
    let setup = || {
        let mut t = term();
        for id in 1..=4 {
            send(&mut t, &format!("a=T,U=1,q=2,f=100,i={id},p=1"), &data);
        }
        t.feed(b"\x1b_Ga=p,U=1,q=2,i=1,p=2,c=9\x1b\\");
        assert_eq!(t.image_bytes(), 400);
        t
    };
    for (delete, bytes, shown) in [
        ("d=i,i=2", 400, &[1, 3, 4][..]),
        ("d=I,i=2", 300, &[1, 3, 4]),
        ("d=I,i=1,p=2", 400, &[1, 2, 3, 4]),
        ("d=I,i=1", 300, &[2, 3, 4]),
        ("d=r,x=2,y=3", 400, &[1, 4]),
        ("d=R,x=2,y=9", 100, &[1]),
        // 位置や重なりで選ぶ削除は、プレースホルダーの画像に効かない。
        ("", 400, &[1, 2, 3, 4]),
        ("d=A", 400, &[1, 2, 3, 4]),
        ("d=C", 400, &[1, 2, 3, 4]),
        ("d=P,x=1,y=1", 400, &[1, 2, 3, 4]),
        ("d=Z,z=0", 400, &[1, 2, 3, 4]),
        ("d=I", 400, &[1, 2, 3, 4]),
        ("d=N,I=1", 400, &[1, 2, 3, 4]),
        ("d=R,x=9,y=2", 400, &[1, 2, 3, 4]),
    ] {
        let mut t = setup();
        t.feed(format!("\x1b_Ga=d,{delete}\x1b\\").as_bytes());
        assert!(!t.has_replies());
        assert_eq!(t.image_bytes(), bytes, "{delete}");
        let left: Vec<_> = (1..=4).filter(|&id| has(&t, id)).collect();
        assert_eq!(left, shown, "{delete}");
    }
    let mut t = setup();
    t.feed(b"\x1b_Ga=d,d=i,i=1,p=2\x1b\\");
    let images = t.images().unwrap();
    assert!(images.find(1, 2).is_none() && images.find(1, 1).is_some());
}

#[test]
fn erasing_and_resizing_keep_images_but_leaving_the_screen_drops_them() {
    let data = png(4, 4, 100);
    let mut t = term();
    send(&mut t, "a=T,U=1,q=2,f=100,i=1", &data);
    t.feed(b"\x1b[?1049h");
    assert!(t.images().is_none());
    send(&mut t, "a=T,U=1,q=2,f=100,i=2", &data);
    // Claude Code は、大きさが変わると画面を消し、画像を送り直さずに同じ番号を使う。
    t.resize(20, 9);
    t.feed(b"\x1b[2J\x1b[3J\x1b[H\x1b[!p");
    assert!(has(&t, 2) && !has(&t, 1));
    assert_eq!(t.image_bytes(), 200);
    for leave in ["\x1b[?1049l", "\x1b[?1047l", "\x1b[?47l"] {
        t.feed(leave.as_bytes());
        assert!(has(&t, 1) && !has(&t, 2), "{leave}");
        assert_eq!(t.image_bytes(), 100, "{leave}");
        t.feed(b"\x1b[?1049h");
        assert!(t.images().is_none());
        send(&mut t, "a=T,U=1,q=2,f=100,i=2", &data);
    }
    t.feed(b"\x1b_Ga=t,f=100,i=9,m=1;iVBORw0K\x1b\\\x1bc");
    assert_eq!(t.image_bytes(), 0);
    assert!(t.images().is_none());
}

#[test]
fn erased_images_shrink_to_a_few_recent_ones_once_output_settles() {
    const ERASE: &str = "\x1b[H\x1b[2J\x1b[3J";
    let data = png(4, 4, MIB);
    let show = |id: u32| format!("\x1b[38;5;{id}m\u{10eeee}\u{305}\u{305}\x1b[m\r\n");
    let setup = || {
        let mut t = term();
        for id in 1..=7 {
            send(&mut t, &format!("a=T,U=1,q=2,f=100,i={id}"), &data);
            t.feed(show(id).as_bytes());
        }
        t
    };
    let left = |t: &Terminal| -> Vec<u32> { (1..=9).filter(|&id| has(t, id)).collect() };
    let all: Vec<u32> = (1..=7).collect();

    // 履歴に残っている間は捨てない。
    let mut t = setup();
    assert!(t.history().line_count() > 0);
    t.trim();
    assert_eq!(left(&t), all);

    // 送り直さずに置き直した画像と、消した後に届いた画像は残す。ほかは新しい順に 4 MiB まで。
    t.feed(ERASE.as_bytes());
    assert_eq!(left(&t), all);
    assert!(t.holds_spare_memory());
    t.feed(show(1).as_bytes());
    send(&mut t, "a=T,U=1,q=2,f=100,i=8", &data);
    let version = t.images().unwrap().version();
    t.trim();
    assert_eq!(left(&t), [1, 4, 5, 6, 7, 8]);
    assert_eq!(t.image_bytes(), 6 * MIB);
    assert_ne!(t.images().unwrap().version(), version);
    // 1 回消すごとに 1 回だけ調べる。
    assert!(!t.holds_spare_memory());
    let version = t.images().unwrap().version();
    t.trim();
    assert_eq!(t.images().unwrap().version(), version);

    // 枠のない画像は、後で置くために先に届いたもの。
    let mut t = setup();
    send(&mut t, "a=t,q=2,f=100,i=9", &data);
    t.feed(ERASE.as_bytes());
    t.trim();
    assert_eq!(t.image_bytes(), 5 * MIB);
    t.feed(b"\x1b_Ga=p,U=1,q=2,i=9\x1b\\");
    assert_eq!(left(&t), [4, 5, 6, 7, 9]);

    // 消した後の出力が流れたら、履歴の行が指しているかもしれないので捨てない。
    let mut t = setup();
    t.feed(format!("{ERASE}{}", show(1).repeat(20)).as_bytes());
    t.trim();
    assert_eq!(left(&t), all);

    // 代替画面を使っている間は調べずに、戻ってから減らす。
    let mut t = setup();
    t.feed(format!("{ERASE}\x1b[?1049h").as_bytes());
    assert!(!t.holds_spare_memory());
    t.trim();
    t.feed(b"\x1b[?1049l");
    assert_eq!(left(&t), all);
    t.trim();
    assert_eq!(left(&t), [4, 5, 6, 7]);

    // 代替画面での消去は、主画面の履歴に触れない。
    let mut t = setup();
    t.feed(format!("\x1b[?1049h{ERASE}\x1b[?1049l").as_bytes());
    t.trim();
    assert_eq!(left(&t), all);
}

#[test]
fn limits_drop_the_oldest_images_and_stop_a_transfer_early() {
    let mut t = term();
    for id in 1..=5 {
        let data = png(4, 4, 15 * MIB);
        assert_eq!(
            send(&mut t, &format!("a=T,U=1,f=100,i={id}"), &data),
            format!("<i={id};OK>")
        );
    }
    assert_eq!(t.image_bytes(), 60 * MIB);
    assert!(!has(&t, 1) && has(&t, 2));
    // 送り直した画像は、新しいものとして扱う。
    send(&mut t, "a=T,U=1,q=2,f=100,i=2", &png(4, 4, 15 * MIB));
    t.feed(b"\x1b[?1049h");
    send(&mut t, "a=T,U=1,q=2,f=100,i=6", &png(4, 4, 15 * MIB));
    assert!(has(&t, 6));
    t.feed(b"\x1b[?1049l");
    assert!(has(&t, 2) && !has(&t, 3) && has(&t, 4));

    let mut t = term();
    t.feed(b"\x1b_Ga=T,U=1,f=100,i=1;");
    let block = STANDARD.encode(vec![0; 3 * MIB]);
    let mut most = 0;
    for _ in 0..12 {
        t.feed(block.as_bytes());
        most = most.max(t.image_bytes());
    }
    assert!((30 * MIB..=32 * MIB + 2).contains(&most), "{most}");
    assert_eq!(t.image_bytes(), 0);
    t.feed(b"\x1b\\");
    assert_eq!(replies(&mut t), "<i=1;EFBIG:image is too large>");

    let mut t = term();
    for id in 1..=1100 {
        send(&mut t, &format!("a=T,U=1,q=2,f=100,i={id}"), &png(1, 1, 0));
    }
    assert!(!has(&t, 76) && has(&t, 77) && has(&t, 1100));
    for id in 1..=100 {
        t.feed(format!("\x1b_Ga=p,U=1,q=2,i=1100,p={id}\x1b\\").as_bytes());
    }
    let images = t.images().unwrap();
    assert!(images.find(1100, 36).is_none() && images.find(1100, 37).is_some());
}

#[test]
fn the_oldest_image_can_be_dropped_across_terminals() {
    let mut a = term();
    let mut b = term();
    assert!(a.oldest_image().is_none() && !a.discard_oldest_image());
    send(&mut a, "a=T,U=1,q=2,f=100,i=1", &png(1, 1, 50));
    send(&mut b, "a=T,U=1,q=2,f=100,i=1", &png(1, 1, 50));
    assert!(a.oldest_image() < b.oldest_image());
    let version = a.images().unwrap().version();
    assert_ne!(version, b.images().unwrap().version());
    send(&mut a, "a=T,U=1,q=2,f=100,i=1", &png(1, 1, 50));
    assert!(a.oldest_image() > b.oldest_image());
    assert_ne!(a.images().unwrap().version(), version);
    a.feed(b"\x1b_Ga=t,f=100,i=9,m=1;iVBORw0K\x1b\\");
    assert!(a.discard_oldest_image() && a.images().is_none());
    assert!(a.image_bytes() > 0 && a.discard_oldest_image());
    assert_eq!(a.image_bytes(), 0);
    assert!(!a.discard_oldest_image());
}

#[test]
fn the_same_image_sent_again_is_not_a_new_image() {
    let mut t = term();
    send(&mut t, "a=T,U=1,q=2,f=100,i=1,c=2", &png(4, 4, 50));
    let first = t.images().unwrap().find(1, 0).unwrap().0.serial();
    send(&mut t, "a=T,U=1,q=2,f=100,i=1,c=3", &png(4, 4, 50));
    let (image, place) = t.images().unwrap().find(1, 0).unwrap();
    assert_eq!((image.serial(), place.columns), (first, 3));
    // 表を写して持っている間も、写しは変わらない。
    let held = t.images().unwrap().clone();
    send(&mut t, "a=T,U=1,q=2,f=100,i=1", &png(4, 4, 51));
    assert_ne!(t.images().unwrap().find(1, 0).unwrap().0.serial(), first);
    assert_eq!(held.find(1, 0).unwrap().0.serial(), first);
}

fn style(fg: Color, ul: Color) -> Style {
    Style {
        fg,
        ul,
        ..Style::default()
    }
}

#[test]
fn placeholders_read_the_image_row_and_column() {
    let id = style(Color::rgb(1, 2, 3), Color::DEFAULT);
    let read = |text: &str, style: &Style, left| Placeholder::read(text, style, left);
    let at = |image, placement, row, column| {
        Some(Placeholder {
            image,
            placement,
            row,
            column,
        })
    };
    let ch = Placeholder::CHAR;
    assert_eq!(read(&cell(2, 7), &id, None), at(0x01_0203, 0, 2, 7));
    for (n, c) in MARKS {
        assert_eq!(
            read(&format!("{ch}{c}{c}"), &id, None),
            at(0x01_0203, 0, n, n)
        );
    }
    assert_eq!(
        read(&format!("{}{}", cell(0, 0), mark(255)), &id, None),
        at(0xff01_0203, 0, 0, 0)
    );
    let indexed = style(Color::indexed(200), Color::rgb(0, 1, 0));
    assert_eq!(read(&cell(0, 1), &indexed, None), at(200, 256, 0, 1));
    let under = style(Color::indexed(200), Color::indexed(7));
    assert_eq!(read(&cell(0, 1), &under, None), at(200, 7, 0, 1));
    // 番号のない色、ほかの文字、表にない結合文字。
    assert_eq!(read(&cell(0, 1), &Style::default(), None), None);
    assert_eq!(read("a", &id, None), None);
    assert_eq!(read("", &id, None), None);
    assert_eq!(
        read(&format!("{ch}\u{301}\u{305}"), &id, None),
        at(0x01_0203, 0, 0, 0)
    );
}

#[test]
fn omitted_numbers_continue_from_the_left_cell() {
    let id = style(Color::rgb(0, 0, 9), Color::DEFAULT);
    let ch = Placeholder::CHAR;
    let left = Placeholder {
        image: 0x0400_0009,
        placement: 0,
        row: 2,
        column: 5,
    };
    let read = |text: String, style: &Style| {
        let p = Placeholder::read(&text, style, Some(left)).unwrap();
        (p.image, p.row, p.column)
    };
    assert_eq!(read(format!("{ch}"), &id), (0x0400_0009, 2, 6));
    assert_eq!(read(format!("{ch}{}", mark(2)), &id), (0x0400_0009, 2, 6));
    assert_eq!(read(cell(2, 6), &id), (0x0400_0009, 2, 6));
    // 続いていないセルには引き継がない。
    assert_eq!(read(format!("{ch}{}", mark(3)), &id), (9, 3, 0));
    assert_eq!(read(cell(2, 7), &id), (9, 2, 7));
    assert_eq!(read(cell(3, 6), &id), (9, 3, 6));
    let other = style(Color::rgb(0, 0, 8), Color::DEFAULT);
    assert_eq!(read(format!("{ch}"), &other), (8, 0, 0));
    let other = style(Color::rgb(0, 0, 9), Color::indexed(1));
    assert_eq!(read(format!("{ch}"), &other), (9, 0, 0));
}

fn all_marks() -> impl Iterator<Item = char> {
    let id = style(Color::rgb(0, 0, 9), Color::DEFAULT);
    // 表の文字だけが番号になる。2 番目に置くと、0 番と表にない文字を区別できる。
    let left = Placeholder {
        image: 9,
        placement: 0,
        row: 0,
        column: 400,
    };
    (0x300..=0x1d244)
        .filter_map(char::from_u32)
        .filter(move |c| {
            let text = format!("{}\u{305}{c}", Placeholder::CHAR);
            Placeholder::read(&text, &id, Some(left)).unwrap().column != 401
        })
}

#[test]
fn every_row_and_column_mark_stays_in_one_cell() {
    let marks: Vec<_> = all_marks().collect();
    assert_eq!(marks.len(), 297);
    for graphemes in ["", "\x1b[?2027h"] {
        for (n, c) in marks.iter().enumerate() {
            let mut t = term();
            t.feed(graphemes.as_bytes());
            let ch = Placeholder::CHAR;
            t.feed(format!("\x1b[38;2;0;0;9m{ch}{c}{c}{c}x").as_bytes());
            assert_eq!(t.cursor(), (0, 2), "{c:?}");
            assert_eq!(t.cell_text(0, 0), format!("{ch}{c}{c}{c}"));
            let style = t.style_of(t.row_cells(0)[0]);
            let p = Placeholder::read(&t.cell_text(0, 0), &style, None).unwrap();
            assert_eq!((usize::from(p.row), usize::from(p.column)), (n, n));
            assert_eq!(p.image, if n < 256 { (n as u32) << 24 | 9 } else { 9 });
        }
    }
}

#[test]
fn placeholders_scroll_into_history_and_are_copied_as_spaces() {
    let mut t = Terminal::new(8, 3, HistoryConfig::default());
    let row = |r| format!("│{}{}│", cell(r, 0), cell(r, 1));
    t.feed(format!("画像\r\n\x1b[38;2;0;0;9m{}\r\n{}\x1b[m\r\n", row(0), row(1)).as_bytes());
    let end = |t: &mut Terminal| {
        let line = t.end_line_id();
        TextPos { line, cell: 0 }
    };
    let start = TextPos { line: 0, cell: 0 };
    let expected = "画像\n│  │\n│  │\n";
    let last = end(&mut t);
    assert_eq!(t.extract_text(start, last).trim_end(), expected.trim_end());
    t.feed(b"a\r\nb\r\nc\r\nd");
    assert!(t.history().line_count() >= 3);
    let last = end(&mut t);
    assert!(t.extract_text(start, last).starts_with(expected));
    assert!(
        t.extract_text_bounded(start, last, 1000, 100)
            .unwrap()
            .starts_with(expected)
    );
    let block = t.extract_rectangle_bounded(
        TextPos { line: 1, cell: 0 },
        TextPos { line: 2, cell: 0 },
        1..4,
        100,
        10,
    );
    assert_eq!(block.as_deref(), Some("  │\n  │"));
    // 検索と描画に使う元の文字は残る。
    t.with_logical_line(1, |text, ascii, _| {
        assert!(!ascii && text.contains(Placeholder::CHAR));
    })
    .unwrap();
    // 折り返しと、大きさを変えた後の並べ直し。
    let mut t = Terminal::new(4, 3, HistoryConfig::default());
    t.feed(b"\x1b[38;2;0;0;9m");
    for column in 0..6 {
        t.feed(cell(0, column).as_bytes());
    }
    t.resize(6, 3);
    let style = t.style_of(t.row_cells(0)[0]);
    let mut left = None;
    for column in 0..6u16 {
        left = Placeholder::read(&t.cell_text(0, usize::from(column)), &style, left);
        assert_eq!(left.unwrap().column, column);
    }
    let last = end(&mut t);
    assert_eq!(
        t.extract_text(start, last).trim_end_matches('\n'),
        " ".repeat(6)
    );
}

#[test]
fn image_commands_are_recorded_like_other_sequences() {
    let mut t = term();
    t.set_audit(true);
    send(&mut t, "a=T,U=1,q=2,f=100,i=1", &png(4, 4, 50));
    t.feed(b"\x1b_Ga=q,i=31,s=1,v=1,f=24;AAAA\x1b\\\x1b_Xother\x1b\\");
    let outcomes: Vec<_> = t.take_audit().iter().map(|r| r.outcome).collect();
    assert_eq!(
        outcomes,
        [
            Outcome::Executed,
            Outcome::Unsupported,
            Outcome::Unsupported
        ]
    );
}
