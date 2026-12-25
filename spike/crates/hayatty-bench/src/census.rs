//! 記録の内訳を数える。
//!
//! 記録にある出力を、文字の連なりと制御シーケンスに切り分けて（[`crate::tokens`]）、1 つずつ
//! 端末コアへ流す。コアが返す扱いの記録（[`hayatty_vt::audit`]）と突き合わせるので、「どの
//! シーケンスが何回来て、コアがそれをどう扱ったか」が、指定 1 つの単位まで分かる。
//!
//! 出すのは件数と割合だけで、記録の中身（画面に出た文字）は出さない。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hayatty_rec::format::{EventBody, Recording};
use hayatty_vt::{AuditRecord, HistoryConfig, Outcome, SeqKey, SeqKind, Style, Terminal};

use crate::json::Json;
use crate::legacy::{Legacy, legacy_bytes};
use crate::measure::{fmt_bytes, fmt_int, table};
use crate::tokens::{Param, Token, TokenKind, Tokenizer};

/// 扱いの種類の数。
const OUTCOMES: usize = Outcome::ALL.len();

/// 名前と値の組から、JSON のオブジェクトを作る。
pub(crate) fn obj(items: Vec<(&str, Json)>) -> Json {
    Json::Obj(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// 整数を JSON の値にする。
pub(crate) fn int(n: u64) -> Json {
    Json::Num(n as f64)
}

fn outcome_index(o: Outcome) -> usize {
    Outcome::ALL.iter().position(|&x| x == o).unwrap_or(0)
}

/// 標本の集まり。百分位を出すために、全部を持つ。記録は小さいので、これで足りる。
#[derive(Clone, Debug, Default)]
pub struct Samples(Vec<u64>);

impl Samples {
    pub fn push(&mut self, v: u64) {
        self.0.push(v);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn extend(&mut self, other: &Samples) {
        self.0.extend_from_slice(&other.0);
    }

    /// 百分位（0〜100）。標本が無ければ 0。
    pub fn percentile(&self, p: f64) -> u64 {
        if self.0.is_empty() {
            return 0;
        }
        let mut v = self.0.clone();
        v.sort_unstable();
        let rank = ((p / 100.0) * (v.len() - 1) as f64).round() as usize;
        v[rank.min(v.len() - 1)]
    }

    pub fn max(&self) -> u64 {
        self.0.iter().copied().max().unwrap_or(0)
    }

    pub fn mean(&self) -> f64 {
        if self.0.is_empty() {
            0.0
        } else {
            self.0.iter().sum::<u64>() as f64 / self.0.len() as f64
        }
    }

    fn json(&self) -> Json {
        obj(vec![
            ("n", int(self.len() as u64)),
            ("mean", Json::Num(self.mean())),
            ("p50", int(self.percentile(50.0))),
            ("p90", int(self.percentile(90.0))),
            ("p99", int(self.percentile(99.0))),
            ("max", int(self.max())),
        ])
    }

    fn row(&self, label: &str) -> Vec<String> {
        vec![
            label.to_string(),
            fmt_int(self.len() as u64),
            format!("{:.1}", self.mean()),
            fmt_int(self.percentile(50.0)),
            fmt_int(self.percentile(90.0)),
            fmt_int(self.percentile(99.0)),
            fmt_int(self.max()),
        ]
    }
}

/// シーケンス 1 種類の件数。
#[derive(Clone, Copy, Debug, Default)]
pub struct SeqStat {
    pub count: u64,
    pub bytes: u64,
    /// 扱いごとの件数。並びは [`Outcome::ALL`] と同じ。
    pub outcomes: [u64; OUTCOMES],
    /// この回の変更の前のコアが、何もしなかった件数と、一部だけを実行した件数。
    pub legacy_dropped: u64,
    pub legacy_partly: u64,
}

impl SeqStat {
    fn add(&mut self, bytes: u64, outcome: Outcome) {
        self.count += 1;
        self.bytes += bytes;
        self.outcomes[outcome_index(outcome)] += 1;
    }

    fn merge(&mut self, other: &SeqStat) {
        self.count += other.count;
        self.bytes += other.bytes;
        for (a, b) in self.outcomes.iter_mut().zip(other.outcomes) {
            *a += b;
        }
        self.legacy_dropped += other.legacy_dropped;
        self.legacy_partly += other.legacy_partly;
    }

    /// 前のコアの扱い。
    fn legacy_text(&self) -> String {
        let executed = self.count - self.legacy_dropped - self.legacy_partly;
        if executed == self.count {
            return "実行した".to_string();
        }
        if self.legacy_dropped == self.count {
            return "何もしなかった".to_string();
        }
        let mut parts = Vec::new();
        if executed != 0 {
            parts.push(format!("実行した {}", fmt_int(executed)));
        }
        if self.legacy_partly != 0 {
            parts.push(format!("一部を実行した {}", fmt_int(self.legacy_partly)));
        }
        if self.legacy_dropped != 0 {
            parts.push(format!("何もしなかった {}", fmt_int(self.legacy_dropped)));
        }
        parts.join("、")
    }

    /// 件数の最も多い扱い。
    fn main_outcome(&self) -> Outcome {
        let mut best = 0;
        for i in 1..OUTCOMES {
            if self.outcomes[i] > self.outcomes[best] {
                best = i;
            }
        }
        Outcome::ALL[best]
    }

    /// 扱いの内訳。1 種類だけなら、その名前。複数あれば、件数を付けて並べる。
    fn outcome_text(&self) -> String {
        let parts: Vec<String> = Outcome::ALL
            .iter()
            .zip(self.outcomes)
            .filter(|&(_, n)| n != 0)
            .map(|(o, n)| {
                if n == self.count {
                    o.label().to_string()
                } else {
                    format!("{} {}", o.label(), fmt_int(n))
                }
            })
            .collect();
        parts.join("、")
    }
}

/// 履歴に関する数。記録を、履歴 16 MiB の端末に流して数える。
#[derive(Clone, Debug, Default)]
pub struct HistoryCensus {
    /// 画面から履歴へ移った行（表示上の行）。
    pub pushed_rows: u64,
    /// そのうち、画面の大きさを変えたときに移った行。
    pub pushed_by_resize: u64,
    /// 行を文字列へ直した経路ごとの行数。
    pub empty_rows: u64,
    pub ascii_rows: u64,
    pub bulk_rows: u64,
    pub per_cell_rows: u64,
    pub bulk_fallback_rows: u64,
    /// 履歴にある論理行の数、文字列のバイト数、スタイルの区間の数。
    pub lines: u64,
    pub text_bytes: u64,
    pub spans: u64,
    /// 論理行 1 つあたりの、スタイルの区間の数。
    pub spans_per_line: Samples,
    /// 論理行 1 つあたりの、文字列のバイト数。
    pub bytes_per_line: Samples,
    /// 履歴の確保量。圧縮しない場合、書き終えたブロックを全部圧縮した場合、既定の方針の場合。
    pub raw_total: u64,
    pub packed_total: u64,
    pub default_total: u64,
    /// 圧縮したブロックの、圧縮前と圧縮後の大きさ。
    pub packed_plain_bytes: u64,
    pub packed_bytes: u64,
    /// 圧縮したブロックを書いた塊の確保量。書いていない余りも含む。
    pub packed_chunk_bytes: u64,
    pub blocks: u64,
}

impl HistoryCensus {
    fn merge(&mut self, o: &HistoryCensus) {
        self.pushed_rows += o.pushed_rows;
        self.pushed_by_resize += o.pushed_by_resize;
        self.empty_rows += o.empty_rows;
        self.ascii_rows += o.ascii_rows;
        self.bulk_rows += o.bulk_rows;
        self.per_cell_rows += o.per_cell_rows;
        self.bulk_fallback_rows += o.bulk_fallback_rows;
        self.lines += o.lines;
        self.text_bytes += o.text_bytes;
        self.spans += o.spans;
        self.spans_per_line.extend(&o.spans_per_line);
        self.bytes_per_line.extend(&o.bytes_per_line);
        self.raw_total += o.raw_total;
        self.packed_total += o.packed_total;
        self.default_total += o.default_total;
        self.packed_plain_bytes += o.packed_plain_bytes;
        self.packed_bytes += o.packed_bytes;
        self.packed_chunk_bytes += o.packed_chunk_bytes;
        self.blocks += o.blocks;
    }

    fn json(&self) -> Json {
        obj(vec![
            ("pushed_rows", int(self.pushed_rows)),
            ("pushed_by_resize", int(self.pushed_by_resize)),
            ("empty_rows", int(self.empty_rows)),
            ("ascii_rows", int(self.ascii_rows)),
            ("bulk_rows", int(self.bulk_rows)),
            ("per_cell_rows", int(self.per_cell_rows)),
            ("bulk_fallback_rows", int(self.bulk_fallback_rows)),
            ("lines", int(self.lines)),
            ("text_bytes", int(self.text_bytes)),
            ("spans", int(self.spans)),
            ("spans_per_line", self.spans_per_line.json()),
            ("bytes_per_line", self.bytes_per_line.json()),
            ("raw_total", int(self.raw_total)),
            ("packed_total", int(self.packed_total)),
            ("default_total", int(self.default_total)),
            ("packed_plain_bytes", int(self.packed_plain_bytes)),
            ("packed_bytes", int(self.packed_bytes)),
            ("packed_chunk_bytes", int(self.packed_chunk_bytes)),
            ("blocks", int(self.blocks)),
        ])
    }
}

/// 数えた結果。記録 1 つぶんにも、複数の記録の合計にも使う。
#[derive(Clone, Debug, Default)]
pub struct Census {
    pub recordings: u64,
    /// 出力のバイト数と、読み取りの回数。
    pub bytes: u64,
    pub reads: u64,
    pub resizes: u64,
    pub replies: u64,
    pub duration_ns: u64,

    // ----- 文字 -----
    pub ascii_bytes: u64,
    pub narrow_chars: u64,
    pub narrow_bytes: u64,
    pub wide_chars: u64,
    pub wide_bytes: u64,
    pub zero_chars: u64,
    pub zero_bytes: u64,
    pub c1_chars: u64,
    pub invalid_bytes: u64,
    /// 制御文字に挟まれた、文字の連なりの長さ（セル数）。
    pub run_cells: Samples,

    // ----- 制御 -----
    /// C0 制御文字と DEL。文字コードごとの件数。
    pub controls: BTreeMap<u8, SeqStat>,
    /// エスケープシーケンス。種類ごとの件数。
    pub seqs: BTreeMap<SeqKey, SeqStat>,
    /// SGR の指定の分類ごとの件数（切り分けた側で数える）。
    pub sgr_classes: BTreeMap<&'static str, u64>,
    /// SGR の指定と、モードの指定。コアの記録から数える。
    pub params: BTreeMap<SeqKey, SeqStat>,
    /// 扱いごとの、シーケンスの件数とバイト数。
    pub seq_count: [u64; OUTCOMES],
    pub seq_bytes: [u64; OUTCOMES],
    /// この回の変更の前のコアが、何もしなかったか、一部だけを実行したシーケンスの件数とバイト数。
    pub legacy_not_executed: u64,
    pub legacy_not_executed_bytes: u64,
    /// そのうち、いまのコアが実行するようになったものの件数。
    pub legacy_now_executed: u64,
    /// 前のコアが実行しなかったシーケンスを含む記録の数。
    pub recordings_with_legacy_gap: u64,
    /// 扱えなかったシーケンス（一部、対応していない、形が正しくない、捨てた）を含む記録の数。
    pub recordings_with_unsupported: u64,
    pub recordings_with_partly: u64,
    /// 切り分けた側とコアとで、シーケンスの区切りか種類が合わなかった件数。
    pub mismatches: u64,
    /// コアが、ためておける件数を超えたので捨てた、扱いの記録の数。0 でなければ、上の件数は
    /// 全部を数えたものではない。
    pub audit_dropped: u64,

    // ----- 読み取り -----
    pub read_bytes: Samples,
    /// 読み取りと読み取りの間隔（マイクロ秒）。
    pub read_gap_us: Samples,

    // ----- スタイル -----
    /// SGR のシーケンスの数と、その中の指定の数。
    pub sgr_sequences: u64,
    pub sgr_params: u64,
    /// 文字を書く時点で、表示属性が前の文字から変わっていた回数。
    pub style_changes: u64,

    pub history: HistoryCensus,
}

impl Census {
    pub fn merge(&mut self, o: &Census) {
        self.recordings += o.recordings;
        self.bytes += o.bytes;
        self.reads += o.reads;
        self.resizes += o.resizes;
        self.replies += o.replies;
        self.duration_ns += o.duration_ns;
        self.ascii_bytes += o.ascii_bytes;
        self.narrow_chars += o.narrow_chars;
        self.narrow_bytes += o.narrow_bytes;
        self.wide_chars += o.wide_chars;
        self.wide_bytes += o.wide_bytes;
        self.zero_chars += o.zero_chars;
        self.zero_bytes += o.zero_bytes;
        self.c1_chars += o.c1_chars;
        self.invalid_bytes += o.invalid_bytes;
        self.run_cells.extend(&o.run_cells);
        for (k, v) in &o.controls {
            self.controls.entry(*k).or_default().merge(v);
        }
        for (k, v) in &o.seqs {
            self.seqs.entry(*k).or_default().merge(v);
        }
        for (k, v) in &o.sgr_classes {
            *self.sgr_classes.entry(k).or_insert(0) += v;
        }
        for (k, v) in &o.params {
            self.params.entry(*k).or_default().merge(v);
        }
        for i in 0..OUTCOMES {
            self.seq_count[i] += o.seq_count[i];
            self.seq_bytes[i] += o.seq_bytes[i];
        }
        self.legacy_not_executed += o.legacy_not_executed;
        self.legacy_not_executed_bytes += o.legacy_not_executed_bytes;
        self.legacy_now_executed += o.legacy_now_executed;
        self.recordings_with_legacy_gap += o.recordings_with_legacy_gap;
        self.recordings_with_unsupported += o.recordings_with_unsupported;
        self.recordings_with_partly += o.recordings_with_partly;
        self.mismatches += o.mismatches;
        self.audit_dropped += o.audit_dropped;
        self.read_bytes.extend(&o.read_bytes);
        self.read_gap_us.extend(&o.read_gap_us);
        self.sgr_sequences += o.sgr_sequences;
        self.sgr_params += o.sgr_params;
        self.style_changes += o.style_changes;
        self.history.merge(&o.history);
    }

    /// エスケープシーケンスの件数。
    pub fn sequences(&self) -> u64 {
        self.seq_count.iter().sum()
    }

    /// エスケープシーケンスのバイト数。
    pub fn sequence_bytes(&self) -> u64 {
        self.seq_bytes.iter().sum()
    }

    pub fn control_count(&self) -> u64 {
        self.controls.values().map(|s| s.count).sum()
    }

    fn count_of(&self, o: Outcome) -> u64 {
        self.seq_count[outcome_index(o)]
    }

    fn bytes_of(&self, o: Outcome) -> u64 {
        self.seq_bytes[outcome_index(o)]
    }

    /// 完全には実行しなかったシーケンス（一部、対応していない、形が正しくない、捨てた）の件数。
    pub fn not_handled(&self) -> u64 {
        self.count_of(Outcome::Partly)
            + self.count_of(Outcome::Unsupported)
            + self.count_of(Outcome::Malformed)
            + self.count_of(Outcome::Dropped)
    }

    pub fn not_handled_bytes(&self) -> u64 {
        self.bytes_of(Outcome::Partly)
            + self.bytes_of(Outcome::Unsupported)
            + self.bytes_of(Outcome::Malformed)
            + self.bytes_of(Outcome::Dropped)
    }
}

/// SGR の指定を、分類の名前にする。`rest` は、その指定より後ろのパラメータ。
fn sgr_class(p: &Param, rest: &[Param]) -> (&'static str, usize) {
    // 38、48、58 に続く値の数。コロンでつながる値か、`;5;n` と `;2;r;g;b` の形。
    let ext = |rest: &[Param]| -> (u16, usize) {
        let subs = rest.iter().take_while(|p| p.sub).count();
        if subs > 0 {
            return (rest[0].value, subs);
        }
        match rest.first().map(|p| p.value) {
            Some(5) => (5, 2.min(rest.len())),
            Some(2) => (2, 4.min(rest.len())),
            Some(other) => (other, rest.len()),
            None => (0, 0),
        }
    };
    match p.value {
        0 => ("リセット（0）", 0),
        1..=9 | 21 => {
            // `4:3` のような、下線の種類の指定。
            let subs = rest.iter().take_while(|p| p.sub).count();
            ("属性を付ける（1〜9、21）", subs)
        }
        22..=29 => ("属性を外す（22〜29）", 0),
        30..=37 => ("文字色 基本 8 色（30〜37）", 0),
        90..=97 => ("文字色 明るい 8 色（90〜97）", 0),
        40..=47 => ("背景色 基本 8 色（40〜47）", 0),
        100..=107 => ("背景色 明るい 8 色（100〜107）", 0),
        39 => ("文字色を既定に戻す（39）", 0),
        49 => ("背景色を既定に戻す（49）", 0),
        38 | 48 | 58 => {
            let (form, used) = ext(rest);
            let name = match (p.value, form) {
                (38, 5) => "文字色 256 色（38;5）",
                (38, 2) => "文字色 RGB（38;2）",
                (48, 5) => "背景色 256 色（48;5）",
                (48, 2) => "背景色 RGB（48;2）",
                (58, _) => "下線の色（58）",
                _ => "色の指定（形が正しくない）",
            };
            (name, used)
        }
        59 => ("下線の色を既定に戻す（59）", 0),
        _ => ("そのほか", 0),
    }
}

/// 1 つの記録を数える。
pub fn census_of(rec: &Recording) -> Census {
    let mut c = Census {
        recordings: 1,
        duration_ns: rec.duration_nanos(),
        ..Census::default()
    };
    let cols = usize::from(rec.header.cols());
    let rows = usize::from(rec.header.rows());
    // 履歴を圧縮せずにためる。後で、圧縮した場合の大きさを求める。
    let cfg = HistoryConfig {
        budget_bytes: 256 * 1024 * 1024,
        keep_raw: 0,
        max_pending: usize::MAX,
        cache_blocks: 0,
        ..HistoryConfig::default()
    };
    let mut term = Terminal::new(cols, rows, cfg);
    term.set_audit(true);
    let mut tokenizer = Tokenizer::new();
    let mut tokens: Vec<Token> = Vec::new();
    let mut records: Vec<AuditRecord> = Vec::new();

    // 文字の連なりの長さ。読み取りの区切りをまたぐ連なりは、つなげて 1 つに数える。
    let mut open_run = 0u64;
    // 直前に文字を書いたときの表示属性。
    let mut last_style: Option<Style> = None;
    // 直前の出力の時刻。
    let mut last_output_qpc: Option<i64> = None;
    // 打ち切られたシーケンスの記録が、次のものを流したときに出てくる。
    let mut pending_abort = false;
    let freq = rec.header.qpc_frequency();

    let mut consume = |c: &mut Census,
                       term: &mut Terminal,
                       tokens: &mut Vec<Token>,
                       records: &mut Vec<AuditRecord>| {
        for token in tokens.drain(..) {
            let len = token.bytes.len() as u64;
            let style_before = term.current_style();
            term.feed(&token.bytes);
            records.clear();
            term.drain_audit_into(records);
            // 前のシーケンスが、この ESC で打ち切られた。その記録は、前のものに数えてある。
            let mut recs: &[AuditRecord] = records;
            if pending_abort
                && let Some(first) = recs.first()
                && first.outcome == Outcome::Malformed
                && !first.key.kind.is_parameter()
            {
                recs = &recs[1..];
            }
            pending_abort = false;
            // シーケンスの中の指定（SGR の番号、モードの番号）の記録。
            for r in recs.iter().filter(|r| r.key.kind.is_parameter()) {
                c.params.entry(r.key).or_default().add(0, r.outcome);
            }
            let whole: Vec<&AuditRecord> =
                recs.iter().filter(|r| !r.key.kind.is_parameter()).collect();

            if !matches!(token.kind, TokenKind::Text(_)) && open_run != 0 {
                c.run_cells.push(open_run);
                open_run = 0;
            }
            match &token.kind {
                TokenKind::Text(s) => {
                    c.ascii_bytes += u64::from(s.ascii);
                    c.narrow_chars += u64::from(s.narrow);
                    c.narrow_bytes += u64::from(s.narrow_bytes);
                    c.wide_chars += u64::from(s.wide);
                    c.wide_bytes += u64::from(s.wide_bytes);
                    c.zero_chars += u64::from(s.zero);
                    c.zero_bytes += u64::from(s.zero_bytes);
                    c.c1_chars += u64::from(s.c1);
                    open_run += u64::from(s.cells);
                    if s.cells != 0 && last_style != Some(style_before) {
                        if last_style.is_some() {
                            c.style_changes += 1;
                        }
                        last_style = Some(style_before);
                    }
                    if !whole.is_empty() {
                        c.mismatches += 1;
                    }
                }
                TokenKind::InvalidUtf8 => c.invalid_bytes += len,
                TokenKind::Control(code) => {
                    // 実行しなかった制御文字にだけ、記録がある。
                    let outcome = whole
                        .iter()
                        .find(|r| r.key.kind == SeqKind::C0)
                        .map_or(Outcome::Executed, |r| r.outcome);
                    c.controls.entry(*code).or_default().add(len, outcome);
                }
                kind => {
                    let key = kind.key().unwrap_or_else(SeqKey::utf8);
                    let outcome = if let TokenKind::Aborted(_) = kind {
                        // 打ち切りの記録は、次のバイトが来たときに出ることがある。
                        pending_abort = whole.is_empty();
                        Outcome::Malformed
                    } else {
                        match whole.as_slice() {
                            [r] if r.key == key => r.outcome,
                            other => {
                                c.mismatches += 1;
                                other.last().map_or(Outcome::Malformed, |r| r.outcome)
                            }
                        }
                    };
                    let stat = c.seqs.entry(key).or_default();
                    stat.add(len, outcome);
                    let legacy = legacy_bytes(&token).0;
                    match legacy {
                        Legacy::Executed => {}
                        Legacy::Partly => stat.legacy_partly += 1,
                        Legacy::Dropped => stat.legacy_dropped += 1,
                    }
                    if legacy != Legacy::Executed {
                        c.legacy_not_executed += 1;
                        c.legacy_not_executed_bytes += len;
                        if outcome == Outcome::Executed {
                            c.legacy_now_executed += 1;
                        }
                    }
                    c.seq_count[outcome_index(outcome)] += 1;
                    c.seq_bytes[outcome_index(outcome)] += len;
                    if let TokenKind::Csi {
                        private: 0,
                        ninterm: 0,
                        fin: b'm',
                        params,
                        ..
                    } = kind
                    {
                        c.sgr_sequences += 1;
                        if params.is_empty() {
                            c.sgr_params += 1;
                            *c.sgr_classes.entry("リセット（0）").or_insert(0) += 1;
                        }
                        let mut i = 0;
                        while i < params.len() {
                            let (class, used) = sgr_class(&params[i], &params[i + 1..]);
                            *c.sgr_classes.entry(class).or_insert(0) += 1;
                            c.sgr_params += 1;
                            i += 1 + used;
                        }
                    }
                }
            }
        }
    };

    for event in &rec.events {
        match &event.body {
            EventBody::Output(bytes) => {
                c.bytes += bytes.len() as u64;
                c.reads += 1;
                c.read_bytes.push(bytes.len() as u64);
                if let Some(prev) = last_output_qpc {
                    let ticks = (event.qpc - prev).max(0) as u128;
                    c.read_gap_us
                        .push((ticks * 1_000_000 / freq as u128) as u64);
                }
                last_output_qpc = Some(event.qpc);
                tokenizer.feed(bytes, &mut tokens);
                consume(&mut c, &mut term, &mut tokens, &mut records);
            }
            EventBody::Resize { cols, rows } => {
                c.resizes += 1;
                let before = term.history().stats().pushed_rows;
                term.resize(usize::from(*cols), usize::from(*rows));
                c.history.pushed_by_resize += term.history().stats().pushed_rows - before;
            }
            EventBody::Reply { .. } => c.replies += 1,
            _ => {}
        }
    }
    tokenizer.finish(&mut tokens);
    consume(&mut c, &mut term, &mut tokens, &mut records);
    if open_run != 0 {
        c.run_cells.push(open_run);
    }
    if c.not_handled() != 0 {
        c.recordings_with_unsupported = 1;
    }
    if c.legacy_not_executed != 0 {
        c.recordings_with_legacy_gap = 1;
    }
    if c.count_of(Outcome::Partly) != 0 {
        c.recordings_with_partly = 1;
    }
    // 扱いの記録は、1 つ流すたびに取り出しているので、上限には届かないはずである。届いて捨てた
    // 記録があれば、件数が全部でないことが分かるように、残しておく。
    c.audit_dropped = term.counters().audit_dropped;
    c.history = history_census(&mut term);
    c
}

/// 記録を流し終えた端末から、履歴に関する数を取り出す。
fn history_census(term: &mut Terminal) -> HistoryCensus {
    let mut h = HistoryCensus::default();
    let stats = *term.history().stats();
    let paths = term.history().row_paths();
    h.pushed_rows = stats.pushed_rows;
    h.empty_rows = paths.empty;
    h.ascii_rows = paths.ascii;
    h.bulk_rows = paths.bulk;
    h.bulk_fallback_rows = paths.bulk_fallback + paths.ascii_fallback;
    // 結合文字の表を持つので、初めから 1 セルずつ直した行。
    h.per_cell_rows = paths.per_cell;

    let (first, next) = (term.history().first_id(), term.history().next_id());
    for id in first..next {
        if let Some((text, spans)) = term
            .history_mut()
            .with_line(id, |l| (l.text.len() as u64, l.spans.len() as u64))
        {
            h.lines += 1;
            h.text_bytes += text;
            h.spans += spans;
            h.spans_per_line.push(spans);
            h.bytes_per_line.push(text);
        }
    }
    h.raw_total = term.history().total_bytes() as u64;
    // 既定の方針（直近の 2 ブロックは圧縮しない）と、書き終えたブロックを全部圧縮した場合。
    term.history_mut().compress_pending(2);
    term.history_mut().trim();
    h.default_total = term.history().total_bytes() as u64;
    term.history_mut().compress_pending(0);
    term.history_mut().trim();
    let m = term.history().memory();
    h.packed_total = m.total as u64;
    h.packed_plain_bytes = m.packed_plain_bytes as u64;
    h.packed_bytes = m.packed_data_bytes as u64;
    h.packed_chunk_bytes = m.packed as u64;
    h.blocks = (m.packed_blocks + m.raw_blocks) as u64 + 1;
    h
}

/// 記録 1 つの結果。
pub struct RecordingCensus {
    pub label: String,
    pub backend: String,
    pub program: String,
    pub cols: u16,
    pub rows: u16,
    pub truncated: bool,
    pub census: Census,
}

/// 引数にあるファイルと、ディレクトリの中の `.hrec` を集める。名前の順に並べる。
pub fn collect_recordings(args: &[String]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for a in args {
        let path = PathBuf::from(a);
        if path.is_dir() {
            let entries = std::fs::read_dir(&path).map_err(|e| format!("{a}: {e}"))?;
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|e| e == "hrec") {
                    out.push(p);
                }
            }
        } else if path.is_file() {
            out.push(path);
        } else {
            return Err(format!("記録が見つからない: {a}"));
        }
    }
    out.sort();
    out.dedup();
    if out.is_empty() {
        return Err("記録が 1 つも無い".to_string());
    }
    Ok(out)
}

pub fn load(path: &Path) -> Result<Recording, String> {
    Recording::open(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// 記録の置き場所の既定値。リポジトリの外にある。
pub const DEFAULT_RECORDINGS: &str = r"C:\temp\hayatty-recordings";

/// 記録の組。組ごとに、別々に集計する。
pub struct RecordingGroup {
    pub name: String,
    pub files: Vec<PathBuf>,
}

/// `--group 名前=場所` の値を、名前と場所に分ける。
pub fn parse_group_arg(value: &str) -> Result<(String, String), String> {
    match value.split_once('=') {
        Some((name, path)) if !name.is_empty() && !path.is_empty() => {
            Ok((name.to_string(), path.to_string()))
        }
        _ => Err(format!("--group は 名前=場所 の形で書く: {value}")),
    }
}

/// 引数から、記録の組を作る。
///
/// - `named` は、`--group 名前=場所` で指定した組である
/// - `paths` は、名前を付けずに指定したファイルとディレクトリで、まとめて 1 つの組になる
/// - どちらも無ければ、既定の場所の直下を「基本の操作」、その下の `agent-cli` を
///   「エージェント CLI」という組にする。エージェント CLI の記録は、基本の操作とは混ぜない
pub fn recording_groups(
    paths: &[String],
    named: &[(String, String)],
) -> Result<Vec<RecordingGroup>, String> {
    let mut groups = Vec::new();
    for (name, path) in named {
        groups.push(RecordingGroup {
            name: name.clone(),
            files: collect_recordings(std::slice::from_ref(path))?,
        });
    }
    if !paths.is_empty() {
        groups.push(RecordingGroup {
            name: "指定した記録".to_string(),
            files: collect_recordings(paths)?,
        });
    }
    if groups.is_empty() {
        groups.push(RecordingGroup {
            name: "基本の操作".to_string(),
            files: collect_recordings(&[DEFAULT_RECORDINGS.to_string()])?,
        });
        let agent = Path::new(DEFAULT_RECORDINGS).join("agent-cli");
        if agent.is_dir()
            && let Ok(files) = collect_recordings(&[agent.display().to_string()])
        {
            groups.push(RecordingGroup {
                name: "エージェント CLI".to_string(),
                files,
            });
        }
    }
    Ok(groups)
}

fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        "—".to_string()
    } else {
        format!("{:.2}%", part as f64 * 100.0 / whole as f64)
    }
}

fn ratio(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

fn control_name(code: u8) -> String {
    match code {
        0x7F => "DEL".to_string(),
        _ => SeqKey::c0(code)
            .label()
            .trim_start_matches("C0 ")
            .to_string(),
    }
}

fn seq_json(stat: &SeqStat) -> Json {
    let mut fields = vec![("count", int(stat.count)), ("bytes", int(stat.bytes))];
    for (o, n) in Outcome::ALL.iter().zip(stat.outcomes) {
        if n != 0 {
            fields.push((o.name(), int(n)));
        }
    }
    if stat.legacy_dropped != 0 {
        fields.push(("legacy_dropped", int(stat.legacy_dropped)));
    }
    if stat.legacy_partly != 0 {
        fields.push(("legacy_partly", int(stat.legacy_partly)));
    }
    obj(fields)
}

fn census_json(c: &Census) -> Json {
    let mut outcome_fields = Vec::new();
    for (i, o) in Outcome::ALL.iter().enumerate() {
        outcome_fields.push((
            o.name(),
            obj(vec![
                ("count", int(c.seq_count[i])),
                ("bytes", int(c.seq_bytes[i])),
            ]),
        ));
    }
    obj(vec![
        ("recordings", int(c.recordings)),
        ("bytes", int(c.bytes)),
        ("reads", int(c.reads)),
        ("resizes", int(c.resizes)),
        ("replies", int(c.replies)),
        ("duration_ns", int(c.duration_ns)),
        ("ascii_bytes", int(c.ascii_bytes)),
        ("narrow_chars", int(c.narrow_chars)),
        ("narrow_bytes", int(c.narrow_bytes)),
        ("wide_chars", int(c.wide_chars)),
        ("wide_bytes", int(c.wide_bytes)),
        ("zero_chars", int(c.zero_chars)),
        ("zero_bytes", int(c.zero_bytes)),
        ("c1_chars", int(c.c1_chars)),
        ("invalid_bytes", int(c.invalid_bytes)),
        ("control_count", int(c.control_count())),
        ("sequences", int(c.sequences())),
        ("sequence_bytes", int(c.sequence_bytes())),
        ("by_outcome", obj(outcome_fields)),
        ("not_handled", int(c.not_handled())),
        ("not_handled_bytes", int(c.not_handled_bytes())),
        (
            "not_handled_per_sequence",
            Json::Num(ratio(c.not_handled(), c.sequences())),
        ),
        (
            "not_handled_bytes_per_byte",
            Json::Num(ratio(c.not_handled_bytes(), c.bytes)),
        ),
        (
            "recordings_with_not_handled",
            int(c.recordings_with_unsupported),
        ),
        ("mismatches", int(c.mismatches)),
        ("audit_dropped", int(c.audit_dropped)),
        ("legacy_not_executed", int(c.legacy_not_executed)),
        (
            "legacy_not_executed_bytes",
            int(c.legacy_not_executed_bytes),
        ),
        ("legacy_now_executed", int(c.legacy_now_executed)),
        (
            "recordings_with_legacy_gap",
            int(c.recordings_with_legacy_gap),
        ),
        (
            "controls",
            Json::Arr(
                c.controls
                    .iter()
                    .map(|(code, s)| {
                        obj(vec![
                            ("name", Json::Str(control_name(*code))),
                            ("stat", seq_json(s)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "sequences_by_kind",
            Json::Arr(
                c.seqs
                    .iter()
                    .map(|(k, s)| obj(vec![("name", Json::Str(k.label())), ("stat", seq_json(s))]))
                    .collect(),
            ),
        ),
        (
            "parameters",
            Json::Arr(
                c.params
                    .iter()
                    .map(|(k, s)| obj(vec![("name", Json::Str(k.label())), ("stat", seq_json(s))]))
                    .collect(),
            ),
        ),
        (
            "sgr_classes",
            Json::Arr(
                c.sgr_classes
                    .iter()
                    .map(|(k, n)| {
                        obj(vec![
                            ("name", Json::Str((*k).to_string())),
                            ("count", int(*n)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("run_cells", c.run_cells.json()),
        ("read_bytes", c.read_bytes.json()),
        ("read_gap_us", c.read_gap_us.json()),
        ("sgr_sequences", int(c.sgr_sequences)),
        ("sgr_params", int(c.sgr_params)),
        ("style_changes", int(c.style_changes)),
        ("history", c.history.json()),
    ])
}

/// 記録ごとの表。
fn print_per_recording(list: &[RecordingCensus]) {
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|r| {
            let c = &r.census;
            vec![
                r.label.clone(),
                r.backend.clone(),
                fmt_int(c.bytes),
                fmt_int(c.reads),
                format!("{:.1}", c.duration_ns as f64 / 1e9),
                percent(c.narrow_bytes + c.wide_bytes + c.zero_bytes, c.bytes),
                fmt_int(c.sequences()),
                percent(c.sequence_bytes(), c.bytes),
                fmt_int(c.count_of(Outcome::Partly)),
                fmt_int(c.count_of(Outcome::Ignored)),
                fmt_int(c.count_of(Outcome::Unsupported)),
                fmt_int(c.count_of(Outcome::Malformed) + c.count_of(Outcome::Dropped)),
                percent(c.not_handled(), c.sequences()),
                percent(c.not_handled_bytes(), c.bytes),
                fmt_int(c.history.pushed_rows),
            ]
        })
        .collect();
    println!(
        "{}",
        table(
            &[
                "記録",
                "接続",
                "バイト",
                "読み取り",
                "秒",
                "ASCII 以外",
                "シーケンス",
                "そのバイトの割合",
                "一部",
                "無視",
                "非対応",
                "不正・破棄",
                "扱えなかった件数の割合",
                "同バイトの割合",
                "履歴へ移った行",
            ],
            &rows
        )
    );
}

/// まとめの表。`groups` は、名前と数えた結果の組。左から順に列になる。
fn print_summary(groups: &[(&str, &Census)]) {
    let col = |f: &dyn Fn(&Census) -> String| -> Vec<String> {
        groups.iter().map(|(_, c)| f(c)).collect()
    };
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut push = |name: &str, f: &dyn Fn(&Census) -> String| {
        let mut row = vec![name.to_string()];
        row.extend(col(f));
        rows.push(row);
    };
    push("記録の数", &|c| fmt_int(c.recordings));
    push("出力のバイト数", &|c| fmt_int(c.bytes));
    push("表示できる ASCII", &|c| {
        format!(
            "{}（{}）",
            fmt_int(c.ascii_bytes),
            percent(c.ascii_bytes, c.bytes)
        )
    });
    push("ASCII 以外の文字（幅 1）", &|c| {
        format!(
            "{} 字、{}",
            fmt_int(c.narrow_chars),
            percent(c.narrow_bytes, c.bytes)
        )
    });
    push("ASCII 以外の文字（幅 2）", &|c| {
        format!(
            "{} 字、{}",
            fmt_int(c.wide_chars),
            percent(c.wide_bytes, c.bytes)
        )
    });
    push("幅 0 の文字", &|c| {
        format!(
            "{} 字、{}",
            fmt_int(c.zero_chars),
            percent(c.zero_bytes, c.bytes)
        )
    });
    push("UTF-8 として正しくないバイト", &|c| {
        fmt_int(c.invalid_bytes)
    });
    push("C0 制御文字と DEL", &|c| {
        format!(
            "{}（{}）",
            fmt_int(c.control_count()),
            percent(c.control_count(), c.bytes)
        )
    });
    push("エスケープシーケンス", &|c| {
        format!(
            "{} 個、{}",
            fmt_int(c.sequences()),
            percent(c.sequence_bytes(), c.bytes)
        )
    });
    for o in Outcome::ALL {
        let name = format!("　{}", o.label());
        push(&name, &|c| {
            format!(
                "{} 個（{}）、{} バイト",
                fmt_int(c.count_of(o)),
                percent(c.count_of(o), c.sequences()),
                fmt_int(c.bytes_of(o))
            )
        });
    }
    push("扱えなかった件数 ÷ シーケンスの数", &|c| {
        percent(c.not_handled(), c.sequences())
    });
    push(
        "扱えなかったバイト数 ÷ 出力のバイト数",
        &|c| percent(c.not_handled_bytes(), c.bytes),
    );
    push(
        "扱えなかったシーケンスを含む記録 ÷ 記録の数",
        &|c| format!("{} / {}", c.recordings_with_unsupported, c.recordings),
    );
    push("切り分けとコアの食い違い", &|c| {
        fmt_int(c.mismatches)
    });
    push(
        "コアが上限を超えて捨てた、扱いの記録",
        &|c| fmt_int(c.audit_dropped),
    );
    push(
        "前のコアが実行しなかったシーケンス",
        &|c| {
            format!(
                "{} 個（{}）、{} バイト（{}）",
                fmt_int(c.legacy_not_executed),
                percent(c.legacy_not_executed, c.sequences()),
                fmt_int(c.legacy_not_executed_bytes),
                percent(c.legacy_not_executed_bytes, c.bytes)
            )
        },
    );
    push("　うち、いまのコアが実行するもの", &|c| {
        fmt_int(c.legacy_now_executed)
    });
    push(
        "前のコアが実行しなかったシーケンスを含む記録",
        &|c| format!("{} / {}", c.recordings_with_legacy_gap, c.recordings),
    );
    let mut headers = vec!["項目"];
    headers.extend(groups.iter().map(|(n, _)| *n));
    println!("{}", table(&headers, &rows));
}

fn print_kinds(groups: &[(&str, &Census)]) {
    // 種類ごとの表。列は、まとめごとの件数。
    let mut keys: Vec<SeqKey> = Vec::new();
    for (_, c) in groups {
        for k in c.seqs.keys() {
            if !keys.contains(k) {
                keys.push(*k);
            }
        }
    }
    let total = groups.last().map(|(_, c)| *c);
    keys.sort_by_key(|k| {
        std::cmp::Reverse(total.and_then(|c| c.seqs.get(k)).map_or(0, |s| s.count))
    });
    let rows: Vec<Vec<String>> = keys
        .iter()
        .map(|k| {
            let mut row = vec![format!("`{}`", k.label())];
            for (_, c) in groups {
                row.push(c.seqs.get(k).map_or("0".to_string(), |s| fmt_int(s.count)));
            }
            let all = total
                .and_then(|c| c.seqs.get(k))
                .copied()
                .unwrap_or_default();
            row.push(fmt_int(all.bytes));
            row.push(all.outcome_text());
            row.push(all.legacy_text());
            row
        })
        .collect();
    let mut headers = vec!["シーケンス"];
    headers.extend(groups.iter().map(|(n, _)| *n));
    headers.push("バイト（全体）");
    headers.push("コアの扱い");
    headers.push("前のコアの扱い");
    println!("{}", table(&headers, &rows));
}

fn print_params(groups: &[(&str, &Census)], kind: SeqKind, title: &str) {
    let mut keys: Vec<SeqKey> = Vec::new();
    for (_, c) in groups {
        for k in c.params.keys().filter(|k| k.kind == kind) {
            if !keys.contains(k) {
                keys.push(*k);
            }
        }
    }
    keys.sort();
    let total = groups.last().map(|(_, c)| *c);
    let rows: Vec<Vec<String>> = keys
        .iter()
        .map(|k| {
            let mut row = vec![format!("`{}`", k.label())];
            for (_, c) in groups {
                row.push(
                    c.params
                        .get(k)
                        .map_or("0".to_string(), |s| fmt_int(s.count)),
                );
            }
            let all = total
                .and_then(|c| c.params.get(k))
                .copied()
                .unwrap_or_default();
            row.push(all.outcome_text());
            row
        })
        .collect();
    let mut headers = vec![title];
    headers.extend(groups.iter().map(|(n, _)| *n));
    headers.push("コアの扱い");
    println!("{}", table(&headers, &rows));
}

fn print_controls(groups: &[(&str, &Census)]) {
    let mut codes: Vec<u8> = Vec::new();
    for (_, c) in groups {
        for k in c.controls.keys() {
            if !codes.contains(k) {
                codes.push(*k);
            }
        }
    }
    codes.sort_unstable();
    let total = groups.last().map(|(_, c)| *c);
    let rows: Vec<Vec<String>> = codes
        .iter()
        .map(|code| {
            let mut row = vec![control_name(*code)];
            for (_, c) in groups {
                row.push(
                    c.controls
                        .get(code)
                        .map_or("0".to_string(), |s| fmt_int(s.count)),
                );
            }
            let all = total
                .and_then(|c| c.controls.get(code))
                .copied()
                .unwrap_or_default();
            row.push(all.main_outcome().label().to_string());
            row
        })
        .collect();
    let mut headers = vec!["制御文字"];
    headers.extend(groups.iter().map(|(n, _)| *n));
    headers.push("コアの扱い");
    println!("{}", table(&headers, &rows));
}

fn print_sgr_classes(groups: &[(&str, &Census)]) {
    let mut names: Vec<&'static str> = Vec::new();
    for (_, c) in groups {
        for k in c.sgr_classes.keys() {
            if !names.contains(k) {
                names.push(k);
            }
        }
    }
    let total = groups.last().map(|(_, c)| *c);
    names.sort_by_key(|k| {
        std::cmp::Reverse(
            total
                .and_then(|c| c.sgr_classes.get(k))
                .copied()
                .unwrap_or(0),
        )
    });
    let rows: Vec<Vec<String>> = names
        .iter()
        .map(|name| {
            let mut row = vec![(*name).to_string()];
            for (_, c) in groups {
                row.push(fmt_int(c.sgr_classes.get(name).copied().unwrap_or(0)));
            }
            row
        })
        .collect();
    let mut headers = vec!["SGR の指定"];
    headers.extend(groups.iter().map(|(n, _)| *n));
    println!("{}", table(&headers, &rows));
}

fn print_distributions(groups: &[(&str, &Census)]) {
    let headers = ["分布", "標本", "平均", "p50", "p90", "p99", "最大"];
    let mut rows = Vec::new();
    for (name, c) in groups {
        rows.push(
            c.run_cells
                .row(&format!("文字の連なりの長さ（セル）: {name}")),
        );
    }
    for (name, c) in groups {
        rows.push(
            c.read_bytes
                .row(&format!("1 回の読み取りの大きさ（バイト）: {name}")),
        );
    }
    for (name, c) in groups {
        rows.push(
            c.read_gap_us
                .row(&format!("読み取りの間隔（マイクロ秒）: {name}")),
        );
    }
    for (name, c) in groups {
        rows.push(
            c.history
                .spans_per_line
                .row(&format!("論理行あたりのスタイルの区間: {name}")),
        );
    }
    for (name, c) in groups {
        rows.push(
            c.history
                .bytes_per_line
                .row(&format!("論理行あたりの文字列のバイト数: {name}")),
        );
    }
    println!("{}", table(&headers, &rows));
}

fn print_history(groups: &[(&str, &Census)]) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut push = |name: &str, f: &dyn Fn(&Census) -> String| {
        let mut row = vec![name.to_string()];
        row.extend(groups.iter().map(|(_, c)| f(c)));
        rows.push(row);
    };
    push("履歴へ移った行（表示上の行）", &|c| {
        fmt_int(c.history.pushed_rows)
    });
    push("　うち、大きさの変更で移った行", &|c| {
        fmt_int(c.history.pushed_by_resize)
    });
    push("　空の行", &|c| {
        format!(
            "{}（{}）",
            fmt_int(c.history.empty_rows),
            percent(c.history.empty_rows, c.history.pushed_rows)
        )
    });
    push("　ASCII だけの行", &|c| {
        format!(
            "{}（{}）",
            fmt_int(c.history.ascii_rows),
            percent(c.history.ascii_rows, c.history.pushed_rows)
        )
    });
    push("　まとめて直した行", &|c| {
        format!(
            "{}（{}）",
            fmt_int(c.history.bulk_rows),
            percent(c.history.bulk_rows, c.history.pushed_rows)
        )
    });
    push(
        "　まとめて直せず、1 セルずつ直した行",
        &|c| {
            format!(
                "{}（{}）",
                fmt_int(c.history.bulk_fallback_rows),
                percent(c.history.bulk_fallback_rows, c.history.pushed_rows)
            )
        },
    );
    push(
        "　結合文字を持つ行（1 セルずつ直す）",
        &|c| {
            format!(
                "{}（{}）",
                fmt_int(c.history.per_cell_rows),
                percent(c.history.per_cell_rows, c.history.pushed_rows)
            )
        },
    );
    push("履歴の論理行", &|c| fmt_int(c.history.lines));
    push("文字列のバイト数", &|c| {
        fmt_int(c.history.text_bytes)
    });
    push("確保量（圧縮しない）", &|c| {
        fmt_bytes(c.history.raw_total as f64)
    });
    push("確保量（既定の方針）", &|c| {
        fmt_bytes(c.history.default_total as f64)
    });
    push(
        "確保量（書き終えたブロックを全部圧縮）",
        &|c| fmt_bytes(c.history.packed_total as f64),
    );
    push(
        "圧縮したブロックの、圧縮前 → 圧縮後",
        &|c| {
            format!(
                "{} → {}（{}）",
                fmt_bytes(c.history.packed_plain_bytes as f64),
                fmt_bytes(c.history.packed_bytes as f64),
                percent(c.history.packed_bytes, c.history.packed_plain_bytes)
            )
        },
    );
    push(
        "論理行あたりの確保量（圧縮しない）",
        &|c| {
            if c.history.lines == 0 {
                "—".to_string()
            } else {
                format!(
                    "{:.1} B",
                    c.history.raw_total as f64 / c.history.lines as f64
                )
            }
        },
    );
    push("SGR のシーケンス", &|c| fmt_int(c.sgr_sequences));
    push("SGR の指定", &|c| fmt_int(c.sgr_params));
    push(
        "文字を書く時点で表示属性が変わっていた回数",
        &|c| fmt_int(c.style_changes),
    );
    push("履歴に残ったスタイルの区間", &|c| {
        fmt_int(c.history.spans)
    });
    let mut headers = vec!["項目"];
    headers.extend(groups.iter().map(|(n, _)| *n));
    println!("{}", table(&headers, &rows));
}

/// 1 つの組を数えて、表を書く。返り値は、JSON に書く値。
fn census_group(group: &RecordingGroup) -> Result<Json, String> {
    let mut list = Vec::new();
    for path in &group.files {
        let rec = load(path)?;
        let census = census_of(&rec);
        list.push(RecordingCensus {
            label: rec.header.get("label").unwrap_or("?").to_string(),
            backend: rec.header.get("backend").unwrap_or("?").to_string(),
            program: rec.header.get("program_kind").unwrap_or("?").to_string(),
            cols: rec.header.cols(),
            rows: rec.header.rows(),
            truncated: rec.truncated,
            census,
        });
    }

    // 接続の種類ごとと、全体でまとめる。
    let mut by_backend: BTreeMap<String, Census> = BTreeMap::new();
    let mut total = Census::default();
    for r in &list {
        by_backend
            .entry(r.backend.clone())
            .or_default()
            .merge(&r.census);
        total.merge(&r.census);
    }
    let mut groups: Vec<(&str, &Census)> = by_backend
        .iter()
        .map(|(name, c)| (name.as_str(), c))
        .collect();
    groups.push(("全体", &total));

    println!("## 記録の内訳（{}）\n", group.name);
    println!(
        "記録 {} 個。コアの扱いは、記録を 1 つずつ hayatty-vt に流して調べた。\n",
        list.len()
    );
    println!("### 記録ごと\n");
    print_per_recording(&list);
    println!("### まとめ\n");
    print_summary(&groups);
    println!("### エスケープシーケンスの種類\n");
    print_kinds(&groups);
    println!("### モードの設定と解除\n");
    print_params(&groups, SeqKind::Mode, "モード");
    println!("### SGR の指定（コアの扱い）\n");
    print_params(&groups, SeqKind::Sgr, "SGR");
    println!("### SGR の指定（分類）\n");
    print_sgr_classes(&groups);
    println!("### 制御文字\n");
    print_controls(&groups);
    println!("### 分布\n");
    print_distributions(&groups);
    println!("### 履歴とスタイル\n");
    print_history(&groups);

    Ok(obj(vec![
        ("name", Json::Str(group.name.clone())),
        (
            "recordings",
            Json::Arr(
                list.iter()
                    .map(|r| {
                        obj(vec![
                            ("label", Json::Str(r.label.clone())),
                            ("backend", Json::Str(r.backend.clone())),
                            ("program", Json::Str(r.program.clone())),
                            ("cols", int(u64::from(r.cols))),
                            ("rows", int(u64::from(r.rows))),
                            ("truncated", Json::Bool(r.truncated)),
                            ("census", census_json(&r.census)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "by_backend",
            Json::Arr(
                by_backend
                    .iter()
                    .map(|(name, c)| {
                        obj(vec![
                            ("backend", Json::Str(name.clone())),
                            ("census", census_json(c)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("total", census_json(&total)),
    ]))
}

/// `census` コマンドの入口。
pub fn main(args: &[String]) -> Result<(), String> {
    let mut paths: Vec<String> = Vec::new();
    let mut named: Vec<(String, String)> = Vec::new();
    let mut json_path = PathBuf::from("target/pty-data/census.json");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => {
                json_path = PathBuf::from(it.next().ok_or("--json には場所が要る")?);
            }
            "--group" => named.push(parse_group_arg(
                it.next().ok_or("--group には 名前=場所 が要る")?,
            )?),
            s if s.starts_with("--") => return Err(format!("知らないオプション: {s}")),
            s => paths.push(s.to_string()),
        }
    }
    // 組ごとに、別々に数える。組をまたいだ合計は出さない。
    let groups = recording_groups(&paths, &named)?;
    let mut items = Vec::new();
    for group in &groups {
        items.push(census_group(group)?);
    }
    let json = obj(vec![("groups", Json::Arr(items))]);
    if let Some(dir) = json_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&json_path, json.to_pretty())
        .map_err(|e| format!("{}: {e}", json_path.display()))?;
    println!("JSON: {}", json_path.display());
    Ok(())
}
