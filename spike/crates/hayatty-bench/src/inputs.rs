//! 計測に使う入力を作る。
//!
//! 乱数の種を固定しているので、同じ版なら毎回同じバイト列になる。行末は CR LF にする。
//! 端末が PTY（ONLCR）や ConPTY を通して受け取る出力は、LF ではなく CR LF で終わるためである。
//! LF だけの入力をそのまま流すと、行頭へ戻らずに階段状になり、どの行も折り返しの計測になってしまう。

/// 入力の作り方を変えたら上げる。ファイル名に入れて、古い入力を使い回さないようにする。
pub const GEN_VERSION: u32 = 1;

/// SplitMix64。
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }

    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn pick<'a, T: ?Sized>(&mut self, items: &'a [&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

/// 入力の種類。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// ASCII のログ風の行。
    Ascii,
    /// 日本語の行。
    Japanese,
    /// 色指定の多いログ。
    Sgr,
    /// ごく短い行。ほぼ毎回スクロールが起きる。
    Scroll,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Ascii, Kind::Japanese, Kind::Sgr, Kind::Scroll];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Ascii => "ascii",
            Kind::Japanese => "japanese",
            Kind::Sgr => "sgr",
            Kind::Scroll => "scroll",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Ascii => "ASCII のログ",
            Kind::Japanese => "日本語",
            Kind::Sgr => "色指定の多いログ",
            Kind::Scroll => "短い行（スクロール）",
        }
    }

    fn seed(self) -> u64 {
        match self {
            Kind::Ascii => 0x4153_4349_4901,
            Kind::Japanese => 0x4A41_5041_4E02,
            Kind::Sgr => 0x5347_5200_0003,
            Kind::Scroll => 0x5343_524F_4C04,
        }
    }
}

/// `min_bytes` 以上になるまで行を足したバイト列を作る。最後は必ず行末で終わる。
pub fn generate(kind: Kind, min_bytes: usize) -> Vec<u8> {
    let mut rng = Rng::new(kind.seed());
    let mut out = Vec::with_capacity(min_bytes + 4096);
    let mut clock = Clock::new();
    while out.len() < min_bytes {
        match kind {
            Kind::Ascii => ascii_line(&mut rng, &mut clock, &mut out),
            Kind::Japanese => japanese_line(&mut rng, &mut clock, &mut out),
            Kind::Sgr => sgr_line(&mut rng, &mut clock, &mut out),
            Kind::Scroll => scroll_line(&mut rng, &mut out),
        }
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// ログの時刻。行ごとに少しずつ進む。
struct Clock {
    ms: u64,
}

impl Clock {
    fn new() -> Self {
        // 2026-12-18 09:00:00 を 0 とする。
        Clock { ms: 0 }
    }

    fn tick(&mut self, rng: &mut Rng) -> (u64, u64, u64, u64) {
        self.ms += rng.below(40) as u64;
        let total = 9 * 3_600_000 + self.ms;
        let h = (total / 3_600_000) % 24;
        let m = (total / 60_000) % 60;
        let s = (total / 1000) % 60;
        (h, m, s, total % 1000)
    }
}

fn push(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

fn push_num(out: &mut Vec<u8>, n: u64) {
    push(out, &n.to_string());
}

const MODULES: &[&str] = &[
    "server::http",
    "server::router",
    "server::tls",
    "db::pool",
    "db::query",
    "db::migrate",
    "cache::lru",
    "cache::redis",
    "auth::session",
    "auth::token",
    "queue::worker",
    "queue::scheduler",
    "storage::blob",
    "storage::index",
    "metrics::export",
    "config::loader",
    "net::dns",
    "net::proxy",
    "rpc::client",
    "rpc::codec",
    "build::graph",
    "build::cache",
    "fs::watch",
    "task::runtime",
];

const VERBS: &[&str] = &[
    "request completed",
    "request started",
    "connection accepted",
    "connection closed",
    "cache hit",
    "cache miss",
    "retrying",
    "flushed buffer",
    "acquired lock",
    "released lock",
    "scheduled job",
    "job finished",
    "loaded config",
    "resolved host",
    "wrote chunk",
    "read chunk",
    "evicted entries",
    "refreshed token",
    "validated session",
    "compacted segment",
    "opened file",
    "synced index",
    "spawned task",
    "task yielded",
];

const KEYS: &[&str] = &[
    "id", "user", "status", "dur_ms", "bytes", "path", "peer", "attempt", "shard", "items", "ttl",
    "offset", "len", "queue", "worker", "code",
];

const PATHS: &[&str] = &[
    "/api/v1/items",
    "/api/v1/users",
    "/api/v2/search",
    "/healthz",
    "/static/app.js",
    "/metrics",
    "src/main.rs",
    "src/server/http.rs",
    "config/app.toml",
    "/var/log/app/current.log",
    "target/release/deps",
    "/tmp/build-cache",
];

const METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"];
const LEVELS: &[&str] = &[
    "INFO ", "INFO ", "INFO ", "DEBUG", "DEBUG", "WARN ", "ERROR", "TRACE",
];
const WORDS: &[&str] = &[
    "the", "request", "was", "handled", "by", "worker", "after", "waiting", "for", "a", "lock",
    "on", "shard", "while", "another", "task", "held", "it", "longer", "than", "expected", "retry",
    "with", "backoff", "until", "upstream", "responds", "or", "deadline", "expires", "buffer",
    "pool", "is", "nearly", "full", "consider", "raising", "limit", "in", "config",
];

/// キーに合った値を 1 つ書く。
fn push_value(rng: &mut Rng, key: &str, out: &mut Vec<u8>) {
    match key {
        "id" => push(out, &format!("{:08x}", rng.next_u64() as u32)),
        "user" => push_num(out, 10_000 + rng.below(90_000) as u64),
        "status" => push(
            out,
            rng.pick(&[
                "200", "200", "200", "201", "204", "304", "400", "404", "500", "503",
            ]),
        ),
        "dur_ms" => push_num(out, rng.below(2000) as u64),
        "bytes" | "len" | "offset" => push_num(out, rng.below(1 << 20) as u64),
        "path" => {
            push(out, rng.pick(PATHS));
            if rng.chance(40) {
                out.push(b'/');
                push_num(out, rng.below(100_000) as u64);
            }
        }
        "peer" => push(
            out,
            &format!(
                "10.{}.{}.{}:{}",
                rng.below(8),
                rng.below(256),
                rng.below(256),
                1024 + rng.below(60_000)
            ),
        ),
        "attempt" | "shard" | "worker" => push_num(out, rng.below(16) as u64),
        "items" | "ttl" | "queue" => push_num(out, rng.below(600) as u64),
        _ => push_num(out, rng.below(256) as u64),
    }
}

/// 長い行の中身。折り返しを起こすために、たまに混ぜる。
fn push_long_tail(rng: &mut Rng, out: &mut Vec<u8>, min_len: usize) {
    let start = out.len();
    if rng.chance(50) {
        // JSON 風のかたまり。
        push(out, " payload={");
        while out.len() - start < min_len {
            push(out, &format!("\"{}\":", rng.pick(KEYS)));
            let key = rng.pick(KEYS);
            out.push(b'"');
            push_value(rng, key, out);
            push(out, "\",");
        }
        push(out, "\"end\":true}");
    } else {
        // 文章風の説明。
        push(out, " detail:");
        while out.len() - start < min_len {
            out.push(b' ');
            push(out, rng.pick(WORDS));
        }
    }
}

fn ascii_line(rng: &mut Rng, clock: &mut Clock, out: &mut Vec<u8>) {
    let roll = rng.below(100);
    if roll < 6 {
        // 時刻の無い、短い続きの行。
        match rng.below(4) {
            0 => push(
                out,
                &format!(
                    "    at {}::run ({}:{})",
                    rng.pick(MODULES),
                    rng.pick(PATHS),
                    rng.range(1, 900)
                ),
            ),
            1 => push(out, &format!("  -> {} ok", rng.pick(VERBS))),
            2 => push(out, "    ..."),
            _ => {}
        }
        return;
    }
    let (h, m, s, ms) = clock.tick(rng);
    push(out, &format!("{h:02}:{m:02}:{s:02}.{ms:03} "));
    push(out, rng.pick(LEVELS));
    out.push(b' ');
    if rng.chance(60) {
        push(out, rng.pick(MODULES));
        push(out, ": ");
    }
    push(out, rng.pick(VERBS));
    if rng.chance(25) {
        out.push(b' ');
        push(out, rng.pick(METHODS));
    }
    for _ in 0..rng.below(3) {
        let key = rng.pick(KEYS);
        out.push(b' ');
        push(out, key);
        out.push(b'=');
        push_value(rng, key, out);
    }
    if roll >= 96 {
        // 4% の行は、120 桁を超えて折り返す。
        let extra = rng.range(120, 300);
        push_long_tail(rng, out, extra);
    }
}

const JA_SUBJECTS: &[&str] = &[
    "設定ファイル",
    "接続",
    "キャッシュ",
    "ワーカー",
    "リクエスト",
    "セッション",
    "データベース",
    "インデックス",
    "ジョブ",
    "ログ",
    "バッファ",
    "証明書",
    "タイムアウト",
    "再試行",
    "履歴",
    "端末",
    "画面",
    "文字列",
    "ブロック",
    "圧縮",
];

const JA_PARTICLES: &[&str] = &[
    "を", "が", "は", "に", "の", "で", "から", "まで", "へ", "と",
];

const JA_PREDICATES: &[&str] = &[
    "読み込みました",
    "開始しました",
    "完了しました",
    "失敗しました",
    "確認しています",
    "待っています",
    "破棄しました",
    "更新しました",
    "見つかりません",
    "書き込みました",
    "切り替えました",
    "再接続します",
    "検証しました",
    "折り返しました",
    "展開しました",
];

const JA_LEVELS: &[&str] = &["情報", "情報", "情報", "警告", "エラー", "デバッグ"];

const JA_FILLER: &[&str] = &[
    "処理の途中で",
    "しばらくしてから",
    "上限に達したため",
    "古いものから順に",
    "幅が変わっても",
    "日本語の文章は",
    "全角文字が右端に入り切らないときは",
    "次の行へ送って",
    "あとで確かめられるように",
    "結果をそのまま",
    "もう一度",
    "カタカナやひらがなを含む",
    "長い説明の行を",
];

fn japanese_line(rng: &mut Rng, clock: &mut Clock, out: &mut Vec<u8>) {
    let roll = rng.below(100);
    if roll < 5 {
        // 短い続きの行。
        push(out, "  └ ");
        push(out, rng.pick(JA_SUBJECTS));
        push(out, rng.pick(JA_PARTICLES));
        push(out, rng.pick(JA_PREDICATES));
        return;
    }
    let (h, m, s, _) = clock.tick(rng);
    push(out, &format!("{h:02}:{m:02}:{s:02} ["));
    push(out, rng.pick(JA_LEVELS));
    push(out, "] ");
    let clauses = if roll >= 95 {
        rng.range(6, 16)
    } else if rng.chance(30) {
        2
    } else {
        1
    };
    for i in 0..clauses {
        if i > 0 {
            push(out, "、");
            push(out, rng.pick(JA_FILLER));
        }
        push(out, rng.pick(JA_SUBJECTS));
        push(out, rng.pick(JA_PARTICLES));
        if rng.chance(35) {
            push(out, rng.pick(JA_SUBJECTS));
            push(out, rng.pick(JA_PARTICLES));
        }
        push(out, rng.pick(JA_PREDICATES));
    }
    push(out, "。");
    if rng.chance(45) {
        // ASCII を少し混ぜる。
        match rng.below(3) {
            0 => push(out, &format!(" ({} 件)", rng.below(5000))),
            1 => {
                out.push(b' ');
                push(out, rng.pick(PATHS));
            }
            _ => push(out, &format!(" id={:08x}", rng.next_u64() as u32)),
        }
    }
}

/// 色の指定。256 色とトゥルーカラーを混ぜる。配色は、テーマの色のように決まった組から選ぶ。
const SGR_DIM: &str = "\x1b[38;5;244m";
const SGR_RESET: &str = "\x1b[0m";
const SGR_KEY: &str = "\x1b[38;5;180m";
const SGR_PUNCT: &str = "\x1b[38;5;240m";
const SGR_MODULE: &str = "\x1b[38;2;97;175;239m";
const SGR_STRING: &str = "\x1b[38;2;152;195;121m";
const SGR_NUMBER: &str = "\x1b[38;2;209;154;102m";
const SGR_PATH: &str = "\x1b[4;38;2;86;182;194m";
const SGR_LEVELS: &[(&str, &str)] = &[
    ("INFO ", "\x1b[1;32m"),
    ("INFO ", "\x1b[1;32m"),
    ("DEBUG", "\x1b[36m"),
    ("WARN ", "\x1b[1;33m"),
    ("ERROR", "\x1b[1;37;41m"),
    ("TRACE", "\x1b[2;38;5;245m"),
];

fn sgr_line(rng: &mut Rng, clock: &mut Clock, out: &mut Vec<u8>) {
    let (h, m, s, ms) = clock.tick(rng);
    push(out, SGR_DIM);
    push(out, &format!("2026-12-18T{h:02}:{m:02}:{s:02}.{ms:03}Z"));
    push(out, SGR_RESET);
    out.push(b' ');
    let (level, color) = SGR_LEVELS[rng.below(SGR_LEVELS.len())];
    push(out, color);
    push(out, level);
    push(out, SGR_RESET);
    out.push(b' ');
    push(out, SGR_MODULE);
    push(out, rng.pick(MODULES));
    push(out, SGR_RESET);
    push(out, SGR_PUNCT);
    out.push(b':');
    push(out, SGR_RESET);
    out.push(b' ');
    push(out, rng.pick(VERBS));
    let pairs = if rng.chance(4) {
        rng.range(8, 24)
    } else {
        rng.below(4)
    };
    for _ in 0..pairs {
        let key = rng.pick(KEYS);
        out.push(b' ');
        push(out, SGR_KEY);
        push(out, key);
        push(out, SGR_PUNCT);
        out.push(b'=');
        push(
            out,
            match key {
                "path" => SGR_PATH,
                "id" | "peer" => SGR_STRING,
                _ => SGR_NUMBER,
            },
        );
        push_value(rng, key, out);
        push(out, SGR_RESET);
    }
}

const SHORT_WORDS: &[&str] = &[
    "y", "y", "y", "ok", "n", ".", "..", "+", "-", "pass", "0", "1",
];

fn scroll_line(rng: &mut Rng, out: &mut Vec<u8>) {
    match rng.below(4) {
        0 => push_num(out, rng.below(100_000) as u64),
        1 => {}
        _ => push(out, rng.pick(SHORT_WORDS)),
    }
}

/// 入力の性質。報告に載せる。
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub bytes: usize,
    pub lines: usize,
    /// 1 行あたりの平均のバイト数（行末の CR LF を除く）。
    pub avg_line_bytes: f64,
    /// 120 桁を超える行の割合（表示幅で数える。エスケープシーケンスは除かないので、色つきの入力では目安）。
    pub long_line_ratio: f64,
}

pub fn shape_of(data: &[u8]) -> Shape {
    let mut lines = 0usize;
    let mut long = 0usize;
    let mut content = 0usize;
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        lines += 1;
        content += line.len();
        let width = match std::str::from_utf8(line) {
            Ok(s) => hayatty_vt::width::str_width(s),
            Err(_) => line.len(),
        };
        if width > 120 {
            long += 1;
        }
    }
    // 空行も 1 行に数える。
    let total_lines = data.iter().filter(|&&b| b == b'\n').count();
    Shape {
        bytes: data.len(),
        lines: total_lines,
        avg_line_bytes: content as f64 / total_lines.max(1) as f64,
        long_line_ratio: long as f64 / lines.max(1) as f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_is_deterministic() {
        for kind in Kind::ALL {
            let a = generate(kind, 200_000);
            let b = generate(kind, 200_000);
            assert_eq!(a, b, "{kind:?}");
            assert!(a.len() >= 200_000);
            assert!(a.ends_with(b"\r\n"));
        }
    }

    #[test]
    fn inputs_have_the_intended_shape() {
        let ascii = shape_of(&generate(Kind::Ascii, 2_000_000));
        assert!((50.0..70.0).contains(&ascii.avg_line_bytes), "{ascii:?}");
        assert!(ascii.long_line_ratio > 0.02, "{ascii:?}");
        assert!(generate(Kind::Ascii, 500_000).is_ascii());

        let ja = generate(Kind::Japanese, 2_000_000);
        assert!(std::str::from_utf8(&ja).is_ok());
        let ja_shape = shape_of(&ja);
        assert!(ja_shape.long_line_ratio > 0.02, "{ja_shape:?}");

        let sgr = generate(Kind::Sgr, 1_000_000);
        let escapes = sgr.iter().filter(|&&b| b == 0x1B).count();
        let lines = sgr.iter().filter(|&&b| b == b'\n').count();
        assert!(
            escapes / lines >= 8,
            "1 行あたりの SGR が少ない: {}",
            escapes / lines
        );

        let scroll = shape_of(&generate(Kind::Scroll, 500_000));
        assert!(scroll.avg_line_bytes < 4.0, "{scroll:?}");
    }
}
