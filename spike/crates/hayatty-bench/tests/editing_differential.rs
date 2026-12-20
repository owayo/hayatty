//! この回に足したシーケンスを、ほかの端末コアと比べる。
//!
//! 記録に出てこなかったシーケンスも、決まった入力を作って比べておく。比べる相手は
//! alacritty_terminal で、`ghostty` の機能を有効にしてビルドしたときは libghostty-vt も加える。
//!
//! 端末コアどうしで動きが違う所は、分かっているものとして名前を挙げてある。それ以外の違いが
//! 出たら、この試験は失敗する。

use hayatty_bench::diffcheck::{Alacritty, Diff, Engine, Level, Ours, compare};
use hayatty_vt::{HistoryConfig, Terminal};

const COLS: usize = 20;
const ROWS: usize = 8;

/// 画面を、行ごとに違う文字で埋める。最後に、カーソルを左上へ戻す。
fn filled() -> Vec<u8> {
    let mut out = Vec::new();
    for r in 0..ROWS {
        if r > 0 {
            out.extend_from_slice(b"\r\n");
        }
        let c = char::from(b'A' + r as u8);
        out.extend_from_slice(format!("{c}{c}{c}{c}-row{r}").as_bytes());
    }
    out.extend_from_slice(b"\x1b[H");
    out
}

/// 入力の一覧。名前と、流すバイト列。
fn cases() -> Vec<(&'static str, Vec<u8>)> {
    let f = filled();
    let with = |tail: &str| -> Vec<u8> {
        let mut v = f.clone();
        v.extend_from_slice(tail.as_bytes());
        v
    };
    vec![
        ("ich", with("\x1b[3;4H\x1b[2@x")),
        ("ich-many", with("\x1b[3;4H\x1b[99@x")),
        ("ich-bg", with("\x1b[3;4H\x1b[44m\x1b[3@\x1b[0mx")),
        ("ich-wide", with("\x1b[2;1H日本語日本語\x1b[2;2H\x1b[1@x")),
        (
            "ich-edge-wide",
            with("\x1b[2;1H0123456789abcdefgh日\x1b[2;3H\x1b[1@"),
        ),
        ("dch", with("\x1b[3;2H\x1b[3Px")),
        ("dch-many", with("\x1b[3;2H\x1b[99Px")),
        ("dch-bg", with("\x1b[3;2H\x1b[41m\x1b[2P\x1b[0mx")),
        ("dch-wide", with("\x1b[2;1Ha日本b\x1b[2;3H\x1b[1Px")),
        ("dch-wide2", with("\x1b[2;1Ha日本b\x1b[2;3H\x1b[2Px")),
        ("il", with("\x1b[3;5H\x1b[2L")),
        ("il-text", with("\x1b[3;5H\x1b[2Lx")),
        ("il-region", with("\x1b[2;5r\x1b[3;5H\x1b[1Lx")),
        ("il-outside", with("\x1b[2;5r\x1b[7;5H\x1b[1Lx")),
        ("il-many", with("\x1b[3;5H\x1b[99Lx")),
        ("dl", with("\x1b[3;5H\x1b[2M")),
        ("dl-text", with("\x1b[3;5H\x1b[2Mx")),
        ("dl-region", with("\x1b[2;5r\x1b[3;5H\x1b[1Mx")),
        ("dl-outside", with("\x1b[2;5r\x1b[7;5H\x1b[1Mx")),
        ("dl-top", with("\x1b[1;5H\x1b[2Mx")),
        ("rep", with("\x1b[3;1Hab\x1b[5b")),
        ("rep-wrap", with("\x1b[3;15Hab\x1b[9b")),
        ("rep-wide", with("\x1b[3;1H日\x1b[3b")),
        ("rep-after-move", with("\x1b[3;1Hab\x1b[5;5H\x1b[3b")),
        ("cht-cbt", with("\x1b[3;1H\x1b[2Ix\x1b[Zy\x1b[5Zz")),
        (
            "alt-1049",
            with("\x1b[3;4H\x1b[?1049hALT\x1b[5;5Hmore\x1b[?1049lback"),
        ),
        (
            "alt-1049-inside",
            with("\x1b[3;4H\x1b[?1049hALT\x1b[5;5Hmore"),
        ),
        ("alt-1049-scroll", {
            let mut v = with("\x1b[3;4H\x1b[?1049h");
            for i in 0..30 {
                v.extend_from_slice(format!("alt line {i}\r\n").as_bytes());
            }
            v.extend_from_slice(b"\x1b[?1049lback");
            v
        }),
        (
            "alt-47",
            with("\x1b[3;4H\x1b[?47hALT\x1b[?47lback\x1b[?47h"),
        ),
        (
            "alt-1047",
            with("\x1b[3;4H\x1b[?1047hALT\x1b[?1047lback\x1b[?1047h"),
        ),
        (
            "alt-1048",
            with("\x1b[3;4H\x1b[?1048h\x1b[6;6Hx\x1b[?1048ly"),
        ),
        (
            "save-restore",
            with("\x1b[3;4H\x1b[31m\x1b7\x1b[6;6H\x1b[0mx\x1b8y"),
        ),
        ("scosc-scorc", with("\x1b[3;4H\x1b[s\x1b[6;6Hx\x1b[uy")),
        ("reverse-index", with("\x1bM\x1bMtop")),
        ("reverse-index-region", with("\x1b[3;6r\x1b[3;1H\x1bMx")),
        ("cursor-hide", with("\x1b[?25lx")),
        ("erase-display-2", with("\x1b[4;4H\x1b[2Jx")),
        ("ris", with("\x1b[4;4H\x1b[31m\x1b[2;5r\x1bcx")),
        // 履歴がある状態での、消去と初期化。
        ("erase-history", scrolled("\x1b[3Jx")),
        ("erase-display-2-history", scrolled("\x1b[2Jx")),
        ("ris-history", scrolled("\x1bcx")),
        ("rep-no-autowrap", with("\x1b[?7l\x1b[3;19Hab\x1b[3b")),
        // ----- 行が次の行へ続く印 -----
        // 3 行目を右端まで書いて、4 行目へ折り返す。3 行目に、次の行へ続く印が付く。その後に、
        // 3 行目へ何かをして、印が残るかを見る。エージェント CLI の記録（OS 標準の疑似コンソール）で、
        // 相手ごとに扱いが違った所である。hayatty-vt の決まりは、crates/hayatty-vt/tests/soft_wrap.rs
        // で確かめている。ここでは、ほかの端末コアと比べる。
        ("wrap-baseline", wrapped("")),
        ("wrap-rewrite-edge", wrapped("\x1b[3;20Hx\x1b[6;1H")),
        (
            "wrap-rewrite-row",
            wrapped("\x1b[3;1Habcdefghijklmnopqrst\x1b[6;1H"),
        ),
        ("wrap-el0", wrapped("\x1b[3;10H\x1b[K")),
        ("wrap-el0-at-edge", wrapped("\x1b[3;20H\x1b[K")),
        ("wrap-el1", wrapped("\x1b[3;10H\x1b[1K")),
        ("wrap-el2", wrapped("\x1b[3;10H\x1b[2K")),
        ("wrap-ech-middle", wrapped("\x1b[3;5H\x1b[3X")),
        ("wrap-ech-to-edge", wrapped("\x1b[3;15H\x1b[6X")),
        ("wrap-ech-past-edge", wrapped("\x1b[3;15H\x1b[99X")),
        ("wrap-dch", wrapped("\x1b[3;5H\x1b[2P")),
        ("wrap-ich", wrapped("\x1b[3;5H\x1b[2@")),
        ("wrap-ed0-from-next-row", wrapped("\x1b[4;1H\x1b[J")),
        ("wrap-el0-on-next-row", wrapped("\x1b[4;1H\x1b[K")),
        ("wrap-print-on-next-row", wrapped("\x1b[4;1Hxyz")),
        (
            "wrap-fill-then-move",
            with("\x1b[3;1Habcdefghijklmnopqrst\x1b[6;1H"),
        ),
        // 書き直した後に、続けて書いて、もう一度折り返す。
        (
            "wrap-rewrite-and-wrap-again",
            wrapped("\x1b[3;1HabcdefghijklmnopqrstUV"),
        ),
        // 続きの行が、スクロール領域の中のスクロールで、別の行に替わる。
        ("wrap-region-scroll-up", wrapped("\x1b[4;6r\x1b[S")),
        ("wrap-region-scroll-down", wrapped("\x1b[4;6r\x1b[T")),
        ("wrap-insert-line-below", wrapped("\x1b[4;1H\x1b[L")),
        ("wrap-delete-line-below", wrapped("\x1b[4;1H\x1b[M")),
        // 折り返した 2 つの行が、一緒に動く。
        ("wrap-scroll-together", wrapped("\x1b[2;7r\x1b[S")),
        // ----- 全角文字が割れたときの、残る半分 -----
        // 色を付けた全角文字の片方を、半角の文字で上書きする。残る半分は空白になる。
        (
            "wide-split-left-fg",
            with("\x1b[2;1H\x1b[32m日本\x1b[0m\x1b[2;1Hx"),
        ),
        (
            "wide-split-right-fg",
            with("\x1b[2;1H\x1b[32m日本\x1b[0m\x1b[2;2Hx"),
        ),
        (
            "wide-split-left-bg",
            with("\x1b[2;1H\x1b[42m日本\x1b[0m\x1b[2;1Hx"),
        ),
        (
            "wide-split-right-bg",
            with("\x1b[2;1H\x1b[42m日本\x1b[0m\x1b[2;2Hx"),
        ),
        (
            "wide-split-by-wide",
            with("\x1b[2;1H\x1b[32m日本語\x1b[0m\x1b[2;2H漢"),
        ),
        // ----- 折り返しの保留 -----
        // 3 行目を右端まで書くと、カーソルは右端に残り、次の文字で折り返す保留が付く。その後の
        // 操作で、保留が解除されるかを見る。最後に書く X が、カーソルのあるセルに入れば、解除されて
        // いる。次の行の先頭に入れば、残っている。hayatty-vt の決まりは、xterm に合わせてあり、
        // crates/hayatty-vt/tests/pending_wrap.rs で確かめている。
        ("pending-baseline", edge("X")),
        ("pending-lf", edge("\nX")),
        ("pending-vt", edge("\x0bX")),
        ("pending-ff", edge("\x0cX")),
        ("pending-ind", edge("\x1bDX")),
        ("pending-nel", edge("\x1bEX")),
        ("pending-ri", edge("\x1bMX")),
        ("pending-cuu", edge("\x1b[AX")),
        ("pending-cud", edge("\x1b[BX")),
        (
            "pending-lf-at-bottom",
            with("\x1b[8;1H0123456789abcdefghij\nX"),
        ),
        ("pending-el0", edge("\x1b[KX")),
        ("pending-el1", edge("\x1b[1KX")),
        ("pending-el2", edge("\x1b[2KX")),
        ("pending-ed0", edge("\x1b[JX")),
        ("pending-ed1", edge("\x1b[1JX")),
        ("pending-ech", edge("\x1b[XX")),
        ("pending-alt-enter", edge("\x1b[?1049hX")),
        (
            "pending-alt-leave",
            with("\x1b[?1049h\x1b[3;1H0123456789abcdefghij\x1b[?1049lX"),
        ),
        ("pending-decrc", edge("\x1b7\x1b[6;1H\x1b8X")),
        ("pending-decrc-no-autowrap", edge("\x1b7\x1b[?7l\x1b8X")),
        // ----- 直前の文字の繰り返し -----
        // 繰り返す文字は、端末が覚えている。カーソルを動かしても、画面を消しても、変わらない。
        ("rep-after-erase", with("\x1b[3;1Hab\x1b[2K\x1b[3b")),
        ("rep-at-line-start", with("\x1b[3;1Hab\r\n\x1b[3b")),
        ("rep-combining", with("\x1b[3;1He\u{301}\x1b[2b")),
        ("rep-edge-no-autowrap", with("\x1b[?7l\x1b[3;17Habc\x1b[b")),
        // ----- 形の正しくない CSI -----
        // パラメータが 33 個以上ある指示と、表示属性のほかの指示の副引数。hayatty-vt は、指示の全体を
        // 捨てる。実行すると、x の位置が変わる。
        (
            "csi-too-many-params",
            with(&format!("\x1b[4;4H\x1b[6;6;{}Hx", vec!["9"; 31].join(";"))),
        ),
        ("csi-colon-cup", with("\x1b[4;4H\x1b[6:6Hx")),
        ("csi-colon-mode", with("\x1b[4;4H\x1b[?25:7lx")),
        // 上下が逆か同じになる、スクロール領域の指定。領域もカーソルも変えない。
        ("stbm-reversed", with("\x1b[2;5r\x1b[4;4H\x1b[5;2rx\n\n\ny")),
        ("stbm-same", with("\x1b[2;5r\x1b[4;4H\x1b[3;3rx\n\n\ny")),
        // ----- 代替画面の古いモード -----
        // 47 で書いた代替画面へ、1047 で入り直す。1047 は、入るときには消さない。
        (
            "alt-47-then-1047",
            with("\x1b[3;4H\x1b[?47hALT\x1b[?47l\x1b[?1047h"),
        ),
    ]
}

/// 3 行目を右端まで書いて 4 行目へ折り返してから、`tail` を流す。
fn wrapped(tail: &str) -> Vec<u8> {
    let mut v = filled();
    v.extend_from_slice(b"\x1b[3;1H0123456789abcdefghijWRAP");
    v.extend_from_slice(tail.as_bytes());
    v
}

/// 3 行目を右端ちょうどまで書いてから、`tail` を流す。カーソルは右端にあり、折り返しを保留している。
fn edge(tail: &str) -> Vec<u8> {
    let mut v = filled();
    v.extend_from_slice(b"\x1b[3;1H0123456789abcdefghij");
    v.extend_from_slice(tail.as_bytes());
    v
}

/// 20 行を流して履歴を作ってから、`tail` を流す。
fn scrolled(tail: &str) -> Vec<u8> {
    let mut v = Vec::new();
    for i in 0..20 {
        v.extend_from_slice(format!("history line {i}\r\n").as_bytes());
    }
    v.extend_from_slice(tail.as_bytes());
    v
}

fn run(
    engine: &mut dyn Engine,
    input: &[u8],
) -> (hayatty_bench::diffcheck::Snapshot, Vec<(String, bool)>) {
    engine.feed(input);
    (engine.snapshot(), engine.history_tail(1000))
}

fn ours() -> Ours {
    Ours(Terminal::new(COLS, ROWS, HistoryConfig::default()))
}

fn against(reference: &mut dyn Engine, input: &[u8]) -> Diff {
    let mut mine = ours();
    let (a, ha) = run(&mut mine, input);
    let (b, hb) = run(reference, input);
    compare(&a, &b, &ha, &hb)
}

/// 相手と比べて、分かっている違いだけが出ることを確かめる。
fn check_against(make: &dyn Fn() -> Box<dyn Engine>, known: &[&str]) {
    let mut unexpected = Vec::new();
    let mut matched_known = Vec::new();
    for (name, input) in cases() {
        let mut reference = make();
        let d = against(reference.as_mut(), &input);
        match (d.level(), known.contains(&name)) {
            (Level::Same, false) => {}
            (Level::Same, true) => matched_known.push(name),
            (_, true) => {}
            (level, false) => {
                unexpected.push(format!("{name}: {} {:?}", level.label(), d.first));
            }
        }
    }
    assert!(unexpected.is_empty(), "分かっていない違い: {unexpected:#?}");
    assert!(
        matched_known.is_empty(),
        "違うはずの入力が一致した: {matched_known:?}"
    );
}

#[test]
fn editing_sequences_match_alacritty_except_where_it_is_known_to_differ() {
    // alacritty_terminal と動きが違うと分かっているもの。
    let known: &[&str] = &[
        // 行の挿入と削除の後、hayatty-vt はカーソルを行の先頭へ移す（libghostty-vt と同じ）。
        // alacritty_terminal は動かさない。
        "il",
        "il-text",
        "il-region",
        "il-many",
        "dl",
        "dl-text",
        "dl-region",
        "dl-top",
        // alacritty_terminal は、古い代替画面のモード（47、1047、1048）を知らない。
        "alt-47",
        "alt-1047",
        "alt-1048",
        // alacritty_terminal は、主画面で画面の全体を消すと、消す前の中身を履歴へ送る。
        "erase-display-2",
        "erase-display-2-history",
        // alacritty_terminal は、文字の挿入と削除で全角文字が割れても、残る半分をそのまま置く。
        "ich-wide",
        "ich-edge-wide",
        "dch-wide",
        // alacritty_terminal は、行末までより多く消すように言われると、カーソルの左も消す。
        "dch-many",
        // 折り返さないモードで右端に書いた後、相手は「折り返しの保留」を立てたままにする
        // （立っていても折り返さない）。hayatty-vt は立てない。
        "rep-no-autowrap",
        // 折り返した行の続きの行が、スクロール領域の中のスクロールや、行の挿入と削除で、別の行に
        // 替わる。hayatty-vt は、上の行の「次の行へ続く印」を消す。alacritty_terminal は残す
        // （印が、つながっていない行を指したままになる）。
        "wrap-region-scroll-up",
        "wrap-region-scroll-down",
        "wrap-insert-line-below",
        "wrap-delete-line-below",
        // ----- 折り返しの保留。意図して変えた点である -----
        // hayatty-vt は、xterm に合わせて、次の操作で保留を解除する。alacritty_terminal は、解除
        // しない。右端まで書いた後に、これらの操作が来て、続けて文字が来ると、alacritty_terminal は
        // もう一度折り返して、次の行の先頭に書く。hayatty-vt は、カーソルのあるセルに書く。
        //
        // カーソルを 1 行下へ、または上へ動かす制御（LF、VT、FF、IND、RI）。行頭へ戻るもの（NEL）と、
        // カーソルの位置を指定するもの（CUU、CUD）は、alacritty_terminal も解除するので、一致する。
        "pending-lf",
        "pending-vt",
        "pending-ff",
        "pending-ind",
        "pending-ri",
        "pending-lf-at-bottom",
        // 行と画面の消去（EL、ED、ECH）。
        "pending-el0",
        "pending-el1",
        "pending-el2",
        "pending-ed0",
        "pending-ed1",
        "pending-ech",
        // 代替画面へ入る。alacritty_terminal は、主画面のカーソルの状態を、保留ごと引き継ぐ。
        "pending-alt-enter",
        // 自動折り返しを無効にした後の、カーソルの復元。alacritty_terminal は、保存した保留を、
        // そのまま戻す。hayatty-vt は、自動折り返しが無効なら戻さない。
        "pending-decrc-no-autowrap",
        // ----- 直前の文字の繰り返し -----
        // 結合文字の付いた文字の後の繰り返し。alacritty_terminal は、最後に受け取った文字（結合
        // 文字）を繰り返して、同じセルに重ねる。hayatty-vt は、基底の 1 文字を繰り返す。
        "rep-combining",
        // `rep-no-autowrap` と同じ。違うのは、折り返しの保留の印だけである。
        "rep-edge-no-autowrap",
        // ----- 形の正しくない CSI -----
        // 表示属性のほかの指示の、コロンの副引数。alacritty_terminal は、副引数を捨てて、先頭の
        // 値だけで実行する。hayatty-vt は、xterm と同じく、指示の全体を捨てる。
        "csi-colon-cup",
        "csi-colon-mode",
        // alacritty_terminal は、古い代替画面のモード（47、1047）を知らない。
        "alt-47-then-1047",
    ];
    check_against(
        &|| Box::new(Alacritty::new(COLS, ROWS, false)) as Box<dyn Engine>,
        known,
    );
}

#[cfg(feature = "ghostty")]
#[test]
fn editing_sequences_match_libghostty_vt_except_where_it_is_known_to_differ() {
    use hayatty_bench::diffcheck::ghostty_engine::Ghostty;
    let known: &[&str] = &[
        // 画面の先頭の行での行の削除。hayatty-vt と alacritty_terminal は、消した行を履歴へ送る。
        // libghostty-vt は送らない。
        "dl-top",
        // alacritty_terminal の場合と同じ。折り返さないモードで右端に書いた後の、折り返しの保留の印。
        "rep-no-autowrap",
        "rep-edge-no-autowrap",
        // 折り返しの保留。カーソルを上下に動かす操作と、行と画面の消去では、libghostty-vt も、
        // hayatty-vt と同じく、保留を解除する。違うのは、次の 2 つである。
        //
        // 代替画面へ入る（1049）。libghostty-vt は、保留を残す。入った後の最初の文字が、次の行の
        // 先頭に入る。hayatty-vt は、解除する。
        "pending-alt-enter",
        // 自動折り返しを無効にした後の、カーソルの復元。libghostty-vt は、保存した保留を、そのまま
        // 戻す（alacritty_terminal も同じ）。hayatty-vt は、自動折り返しが無効なら戻さない。
        "pending-decrc-no-autowrap",
        // 次の行へ続く印のある行の、右端のセルを書き直す。hayatty-vt と alacritty_terminal は、
        // 書き直した時点で印を消す。libghostty-vt は残す。
        "wrap-rewrite-edge",
        "wrap-rewrite-row",
        // 印のある行に、空白を挿入する。右端のセルの中身が入れ替わるので、hayatty-vt と
        // alacritty_terminal は印を消す。libghostty-vt は残す。
        "wrap-ich",
        // 次の行へ続く印のある行の途中を、行末まで届かない範囲で消す（ECH）。libghostty-vt は、
        // 範囲によらず印を消す。hayatty-vt と alacritty_terminal は、行末まで届いたときだけ消す。
        "wrap-ech-middle",
        // 折り返した行の続きの行が、スクロール領域の中のスクロールや、行の挿入と削除で、別の行に
        // 替わる。hayatty-vt は、上の行の印を消す。libghostty-vt は残す（alacritty_terminal も残す）。
        "wrap-region-scroll-up",
        "wrap-region-scroll-down",
        "wrap-insert-line-below",
        "wrap-delete-line-below",
        // 折り返した 2 つの行が、スクロール領域の中で一緒に動く。hayatty-vt と alacritty_terminal は
        // 印を残す。libghostty-vt は、動いた行の印を消す。
        "wrap-scroll-together",
        // 全角文字の片方を上書きしたとき、残る半分は空白になる。libghostty-vt は、その空白の色も
        // 既定に戻す。hayatty-vt と alacritty_terminal は、元の文字の色を残す。
        "wide-split-left-fg",
        "wide-split-right-fg",
        "wide-split-left-bg",
        "wide-split-right-bg",
        "wide-split-by-wide",
    ];
    check_against(
        &|| Box::new(Ghostty::new(COLS, ROWS)) as Box<dyn Engine>,
        known,
    );
}
