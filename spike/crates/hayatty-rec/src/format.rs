//! 記録の形式（`.hrec`）。
//!
//! 端末に届いたバイト列と、その時刻を残す。再生して、解析の速さやメモリを測るのに使う。
//!
//! ```text
//! ファイル   = 見出し 出来事*
//! 見出し     = "HAYAREC\0" 版(u16) 長さ(u32) 本体
//! 本体       = ("名前=値\n")*          UTF-8。値の中の改行は "\n"、`\` は "\\" と書く
//! 出来事     = 長さ(u32) 種類(u8) 通し番号(u64) 時刻(i64) 中身
//! ```
//!
//! 整数は、どれもリトルエンディアンである。出来事の「長さ」は、種類から中身の終わりまでの
//! バイト数である。知らない種類の出来事は、長さのぶんだけ読み飛ばせる。途中で切れたファイルは、
//! 最後まで書けた出来事までを読める。
//!
//! 「時刻」は、高精度カウンタ（Windows の QueryPerformanceCounter）の値である。出力の出来事では、
//! 読み取りが戻った時点の値になる。1 秒あたりの刻みの数（`qpc_frequency`）と、記録を始めた時点の
//! 値（`start_qpc`）は、見出しにある。
//!
//! 入力の中身は記録しない。応答は、端末が決まった形で作るものなので、中身も残す。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;

pub const MAGIC: &[u8; 8] = b"HAYAREC\0";
pub const VERSION: u16 = 1;

/// 見出し。名前と値の組。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub fields: BTreeMap<String, String>,
}

impl Header {
    pub fn set(&mut self, key: &str, value: impl ToString) -> &mut Self {
        self.fields.insert(key.to_string(), value.to_string());
        self
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }

    /// 数として読む。無いか、数でなければ `None`。
    pub fn number<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.get(key)?.parse().ok()
    }

    pub fn cols(&self) -> u16 {
        self.number("cols").unwrap_or(80)
    }

    pub fn rows(&self) -> u16 {
        self.number("rows").unwrap_or(24)
    }

    pub fn qpc_frequency(&self) -> i64 {
        self.number::<i64>("qpc_frequency")
            .unwrap_or(10_000_000)
            .max(1)
    }

    pub fn start_qpc(&self) -> i64 {
        self.number("start_qpc").unwrap_or(0)
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        for (k, v) in &self.fields {
            out.push_str(k);
            out.push('=');
            for c in v.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    c => out.push(c),
                }
            }
            out.push('\n');
        }
        out.into_bytes()
    }

    fn decode(bytes: &[u8]) -> Header {
        let mut header = Header::default();
        for line in String::from_utf8_lossy(bytes).lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let mut value = String::new();
            let mut chars = v.chars();
            while let Some(c) = chars.next() {
                if c != '\\' {
                    value.push(c);
                    continue;
                }
                match chars.next() {
                    Some('n') => value.push('\n'),
                    Some('r') => value.push('\r'),
                    Some(other) => value.push(other),
                    None => value.push('\\'),
                }
            }
            header.fields.insert(k.to_string(), value);
        }
        header
    }
}

/// 応答の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum ReplyKind {
    /// 端末の種類（DA1）。
    PrimaryAttributes = 1,
    /// 端末の版（DA2）。
    SecondaryAttributes = 2,
    /// 状態（DSR 5）。
    Status = 3,
    /// カーソルの位置（CPR、DECXCPR）。
    CursorPosition = 4,
    /// モードの状態（DECRQM）。
    Mode = 5,
    /// 画面の大きさ（文字数、ピクセル数、セルの大きさ）。
    Size = 6,
    /// 色（OSC 4、10、11、12）。
    Color = 7,
    /// 端末の名前と版（XTVERSION）。
    Version = 8,
    /// 配色の明暗（`CSI ? 996 n`）。
    ColorScheme = 9,
    /// 設定の問い合わせへの「無効」の応答（DECRQSS、XTGETTCAP）。
    Invalid = 10,
    /// 上のどれでもない。
    Other = 255,
}

impl ReplyKind {
    pub fn from_u8(v: u8) -> ReplyKind {
        match v {
            1 => ReplyKind::PrimaryAttributes,
            2 => ReplyKind::SecondaryAttributes,
            3 => ReplyKind::Status,
            4 => ReplyKind::CursorPosition,
            5 => ReplyKind::Mode,
            6 => ReplyKind::Size,
            7 => ReplyKind::Color,
            8 => ReplyKind::Version,
            9 => ReplyKind::ColorScheme,
            10 => ReplyKind::Invalid,
            _ => ReplyKind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ReplyKind::PrimaryAttributes => "DA1",
            ReplyKind::SecondaryAttributes => "DA2",
            ReplyKind::Status => "DSR",
            ReplyKind::CursorPosition => "CPR",
            ReplyKind::Mode => "DECRQM",
            ReplyKind::Size => "size",
            ReplyKind::Color => "color",
            ReplyKind::Version => "XTVERSION",
            ReplyKind::ColorScheme => "color-scheme",
            ReplyKind::Invalid => "invalid",
            ReplyKind::Other => "other",
        }
    }
}

/// 記録を終えた理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitReason {
    /// 子プロセスが終わった。
    ChildExited = 1,
    /// 出力が途切れたまま、決めた時間が過ぎた。
    IdleTimeout = 2,
    /// 決めた最長の時間が過ぎた。
    MaxDuration = 3,
    /// 台本が終わりを指示した。
    ScriptStop = 4,
    /// 記録する側の失敗。
    RecorderError = 5,
    /// 台本が、想定と違う画面を見つけて打ち切った（`expect` の時間切れか、`forbid` の文字列）。
    ScriptAbort = 6,
}

impl ExitReason {
    pub fn from_u8(v: u8) -> ExitReason {
        match v {
            1 => ExitReason::ChildExited,
            2 => ExitReason::IdleTimeout,
            3 => ExitReason::MaxDuration,
            4 => ExitReason::ScriptStop,
            6 => ExitReason::ScriptAbort,
            _ => ExitReason::RecorderError,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ExitReason::ChildExited => "child-exited",
            ExitReason::IdleTimeout => "idle-timeout",
            ExitReason::MaxDuration => "max-duration",
            ExitReason::ScriptStop => "script-stop",
            ExitReason::RecorderError => "recorder-error",
            ExitReason::ScriptAbort => "script-abort",
        }
    }
}

/// 終わったときの、記録の完全さ。ビットの組み合わせ。
pub mod completeness {
    /// 出力を、パイプが閉じるまで読み切った。
    pub const OUTPUT_DRAINED: u8 = 1;
    /// 子プロセスを強制的に終わらせた。
    pub const CHILD_KILLED: u8 = 2;
    /// 残りのクライアントが終わるのを待った（待たずに閉じたときは立たない）。
    pub const CLIENTS_WAITED: u8 = 4;
    /// 書き込みの遅れか、終了時の出力の上限で、記録から抜けた出来事がある。
    pub const HAD_GAP: u8 = 8;
}

/// 出来事の中身。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventBody {
    /// 端末に届いた出力。
    Output(Vec<u8>),
    /// 画面の大きさの変更。
    Resize { cols: u16, rows: u16 },
    /// 端末が返した応答。`queued_qpc` は応答を作った時点、`written_qpc` は書き終えた時点。
    Reply {
        kind: ReplyKind,
        queued_qpc: i64,
        written_qpc: i64,
        bytes: Vec<u8>,
    },
    /// 台本の進み具合などの印。`step` は台本の何番目か（台本と関係が無ければ `u32::MAX`）。
    Marker { step: u32, text: String },
    /// 記録から抜けた区間。from_qpc は、最初に落とした出来事の時刻。
    Gap {
        dropped_events: u32,
        dropped_bytes: u64,
        from_qpc: i64,
    },
    /// 入力があった印。中身は記録しない。`source` は 0 が利用者、1 が台本。
    Input { source: u8, bytes: u32 },
    /// 記録の終わり。`exit_code` は、子プロセスの終了コード（分からなければ `u32::MAX`）。
    Exit {
        reason: ExitReason,
        exit_code: u32,
        completeness: u8,
    },
    /// この版が知らない種類。
    Unknown { kind: u8, payload: Vec<u8> },
}

impl EventBody {
    fn kind(&self) -> u8 {
        match self {
            EventBody::Output(_) => 1,
            EventBody::Resize { .. } => 2,
            EventBody::Reply { .. } => 3,
            EventBody::Marker { .. } => 4,
            EventBody::Gap { .. } => 5,
            EventBody::Input { .. } => 6,
            EventBody::Exit { .. } => 7,
            EventBody::Unknown { kind, .. } => *kind,
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            EventBody::Output(bytes) => out.extend_from_slice(bytes),
            EventBody::Resize { cols, rows } => {
                out.extend_from_slice(&cols.to_le_bytes());
                out.extend_from_slice(&rows.to_le_bytes());
            }
            EventBody::Reply {
                kind,
                queued_qpc,
                written_qpc,
                bytes,
            } => {
                out.push(*kind as u8);
                out.extend_from_slice(&queued_qpc.to_le_bytes());
                out.extend_from_slice(&written_qpc.to_le_bytes());
                out.extend_from_slice(bytes);
            }
            EventBody::Marker { step, text } => {
                out.extend_from_slice(&step.to_le_bytes());
                out.extend_from_slice(text.as_bytes());
            }
            EventBody::Gap {
                dropped_events,
                dropped_bytes,
                from_qpc,
            } => {
                out.extend_from_slice(&dropped_events.to_le_bytes());
                out.extend_from_slice(&dropped_bytes.to_le_bytes());
                out.extend_from_slice(&from_qpc.to_le_bytes());
            }
            EventBody::Input { source, bytes } => {
                out.push(*source);
                out.extend_from_slice(&bytes.to_le_bytes());
            }
            EventBody::Exit {
                reason,
                exit_code,
                completeness,
            } => {
                out.push(*reason as u8);
                out.extend_from_slice(&exit_code.to_le_bytes());
                out.push(*completeness);
            }
            EventBody::Unknown { payload, .. } => out.extend_from_slice(payload),
        }
    }

    /// 中身を読む。形が合わなければ、知らない種類として残す。
    fn decode(kind: u8, p: &[u8]) -> EventBody {
        let unknown = || EventBody::Unknown {
            kind,
            payload: p.to_vec(),
        };
        let u16_at = |i: usize| p.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let u32_at = |i: usize| {
            p.get(i..i + 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let u64_at = |i: usize| {
            p.get(i..i + 8).map(|b| {
                let mut a = [0u8; 8];
                a.copy_from_slice(b);
                u64::from_le_bytes(a)
            })
        };
        let i64_at = |i: usize| u64_at(i).map(|v| v as i64);
        match kind {
            1 => EventBody::Output(p.to_vec()),
            2 => match (u16_at(0), u16_at(2)) {
                (Some(cols), Some(rows)) => EventBody::Resize { cols, rows },
                _ => unknown(),
            },
            3 => match (p.first(), i64_at(1), i64_at(9)) {
                (Some(&k), Some(queued_qpc), Some(written_qpc)) => EventBody::Reply {
                    kind: ReplyKind::from_u8(k),
                    queued_qpc,
                    written_qpc,
                    bytes: p[17..].to_vec(),
                },
                _ => unknown(),
            },
            4 => match u32_at(0) {
                Some(step) => EventBody::Marker {
                    step,
                    text: String::from_utf8_lossy(&p[4..]).into_owned(),
                },
                None => unknown(),
            },
            5 => match (u32_at(0), u64_at(4), i64_at(12)) {
                (Some(dropped_events), Some(dropped_bytes), Some(from_qpc)) => EventBody::Gap {
                    dropped_events,
                    dropped_bytes,
                    from_qpc,
                },
                _ => unknown(),
            },
            6 => match (p.first(), u32_at(1)) {
                (Some(&source), Some(bytes)) => EventBody::Input { source, bytes },
                _ => unknown(),
            },
            7 => match (p.first(), u32_at(1), p.get(5)) {
                (Some(&r), Some(exit_code), Some(&completeness)) => EventBody::Exit {
                    reason: ExitReason::from_u8(r),
                    exit_code,
                    completeness,
                },
                _ => unknown(),
            },
            _ => unknown(),
        }
    }
}

/// 出来事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// 通し番号。0 から始まり、1 ずつ増える。
    pub seq: u64,
    /// 高精度カウンタの値。
    pub qpc: i64,
    pub body: EventBody,
}

/// 出来事の見出し（種類、通し番号、時刻）のバイト数。
const EVENT_FIXED: usize = 1 + 8 + 8;

/// 記録を書く。
pub struct Writer<W: Write> {
    out: W,
    next_seq: u64,
    scratch: Vec<u8>,
}

impl Writer<BufWriter<File>> {
    /// ファイルを作って、見出しを書く。
    pub fn create(path: &Path, header: &Header) -> io::Result<Self> {
        Writer::new(BufWriter::new(File::create(path)?), header)
    }
}

impl<W: Write> Writer<W> {
    pub fn new(mut out: W, header: &Header) -> io::Result<Self> {
        let body = header.encode();
        out.write_all(MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        out.write_all(&(body.len() as u32).to_le_bytes())?;
        out.write_all(&body)?;
        Ok(Writer {
            out,
            next_seq: 0,
            scratch: Vec::new(),
        })
    }

    /// 見出しを書かずに、出来事の続きから書く書き手を作る。`next_seq` は、次に振る通し番号。
    ///
    /// 見出しを別の所で書き終えている場合に使う。
    pub fn resume(out: W, next_seq: u64) -> Self {
        Writer {
            out,
            next_seq,
            scratch: Vec::new(),
        }
    }

    /// 出来事を 1 つ書く。通し番号は、ここで振る。返り値は、振った番号。
    pub fn write(&mut self, qpc: i64, body: &EventBody) -> io::Result<u64> {
        let seq = self.next_seq;
        self.scratch.clear();
        body.encode(&mut self.scratch);
        let len = (EVENT_FIXED + self.scratch.len()) as u32;
        self.out.write_all(&len.to_le_bytes())?;
        self.out.write_all(&[body.kind()])?;
        self.out.write_all(&seq.to_le_bytes())?;
        self.out.write_all(&qpc.to_le_bytes())?;
        self.out.write_all(&self.scratch)?;
        self.next_seq += 1;
        Ok(seq)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    pub fn into_inner(self) -> W {
        self.out
    }
}

/// 読み込んだ記録。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub version: u16,
    pub header: Header,
    pub events: Vec<Event>,
    /// 最後の出来事が、途中で切れていた。切れた出来事は `events` に入っていない。
    pub truncated: bool,
}

impl Recording {
    pub fn open(path: &Path) -> io::Result<Recording> {
        let mut bytes = Vec::new();
        File::open(path)?.read_to_end(&mut bytes)?;
        Recording::parse(&bytes)
    }

    /// バイト列から読む。見出しが壊れていれば誤りを返す。出来事の途中で切れていれば、そこまでを返す。
    pub fn parse(bytes: &[u8]) -> io::Result<Recording> {
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
        if bytes.len() < 14 || &bytes[..8] != MAGIC {
            return Err(bad("記録のファイルではない（先頭の印が違う）"));
        }
        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        let header_len = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
        let Some(header_bytes) = bytes.get(14..14 + header_len) else {
            return Err(bad("見出しが途中で切れている"));
        };
        let header = Header::decode(header_bytes);
        let mut events = Vec::new();
        let mut at = 14 + header_len;
        let mut truncated = false;
        while at < bytes.len() {
            let Some(len_bytes) = bytes.get(at..at + 4) else {
                truncated = true;
                break;
            };
            let len = u32::from_le_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]])
                as usize;
            let Some(body) = bytes.get(at + 4..at + 4 + len) else {
                truncated = true;
                break;
            };
            if len < EVENT_FIXED {
                // 長さが見出しより短い。ここから先は信用できない。
                truncated = true;
                break;
            }
            let mut seq = [0u8; 8];
            seq.copy_from_slice(&body[1..9]);
            let mut qpc = [0u8; 8];
            qpc.copy_from_slice(&body[9..17]);
            events.push(Event {
                seq: u64::from_le_bytes(seq),
                qpc: i64::from_le_bytes(qpc),
                body: EventBody::decode(body[0], &body[EVENT_FIXED..]),
            });
            at += 4 + len;
        }
        Ok(Recording {
            version,
            header,
            events,
            truncated,
        })
    }

    /// 出来事の時刻を、記録を始めてからのナノ秒に直す。
    pub fn nanos_since_start(&self, qpc: i64) -> u64 {
        let ticks = (qpc - self.header.start_qpc()).max(0) as u128;
        (ticks * 1_000_000_000 / self.header.qpc_frequency() as u128) as u64
    }

    /// 出力の出来事を、届いた順に返す。（時刻, バイト列）。
    pub fn outputs(&self) -> impl Iterator<Item = (i64, &[u8])> {
        self.events.iter().filter_map(|e| match &e.body {
            EventBody::Output(bytes) => Some((e.qpc, bytes.as_slice())),
            _ => None,
        })
    }

    /// 出力のバイト数の合計。
    pub fn output_bytes(&self) -> u64 {
        self.outputs().map(|(_, b)| b.len() as u64).sum()
    }

    /// 記録の長さ（最初の出来事から最後の出来事まで）のナノ秒。
    pub fn duration_nanos(&self) -> u64 {
        self.events
            .last()
            .map_or(0, |e| self.nanos_since_start(e.qpc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_header() -> Header {
        let mut h = Header::default();
        h.set("cols", 120)
            .set("rows", 40)
            .set("qpc_frequency", 10_000_000)
            .set("start_qpc", 1_000)
            .set("label", "試験 の記録\n2 行目 \\ と =")
            .set("program", "cargo.exe");
        h
    }

    fn sample_events() -> Vec<(i64, EventBody)> {
        vec![
            (
                1_000,
                EventBody::Marker {
                    step: u32::MAX,
                    text: "start".to_string(),
                },
            ),
            (
                1_500,
                EventBody::Output(b"hello \x1b[31mworld\x1b[0m\r\n".to_vec()),
            ),
            (2_000, EventBody::Output("日本語の出力".as_bytes().to_vec())),
            (2_100, EventBody::Output(Vec::new())),
            (
                2_500,
                EventBody::Reply {
                    kind: ReplyKind::CursorPosition,
                    queued_qpc: 2_400,
                    written_qpc: 2_450,
                    bytes: b"\x1b[3;7R".to_vec(),
                },
            ),
            (
                3_000,
                EventBody::Resize {
                    cols: 100,
                    rows: 30,
                },
            ),
            (
                3_500,
                EventBody::Input {
                    source: 1,
                    bytes: 12,
                },
            ),
            (
                4_000,
                EventBody::Gap {
                    dropped_events: 3,
                    dropped_bytes: 4096,
                    from_qpc: 3_900,
                },
            ),
            (
                4_200,
                EventBody::Marker {
                    step: 4,
                    text: "wait-text 一致".to_string(),
                },
            ),
            (
                5_000,
                EventBody::Exit {
                    reason: ExitReason::ChildExited,
                    exit_code: 0,
                    completeness: completeness::OUTPUT_DRAINED | completeness::CLIENTS_WAITED,
                },
            ),
        ]
    }

    fn write_sample() -> Vec<u8> {
        let mut w = Writer::new(Vec::new(), &sample_header()).unwrap();
        for (i, (qpc, body)) in sample_events().iter().enumerate() {
            assert_eq!(w.write(*qpc, body).unwrap(), i as u64);
        }
        w.into_inner()
    }

    #[test]
    fn a_recording_reads_back_as_written() {
        let bytes = write_sample();
        let rec = Recording::parse(&bytes).unwrap();
        assert_eq!(rec.version, VERSION);
        assert_eq!(rec.header, sample_header());
        assert!(!rec.truncated);
        let expected = sample_events();
        assert_eq!(rec.events.len(), expected.len());
        for (i, (event, (qpc, body))) in rec.events.iter().zip(&expected).enumerate() {
            assert_eq!(event.seq, i as u64);
            assert_eq!(event.qpc, *qpc);
            assert_eq!(&event.body, body, "event {i}");
        }
        assert_eq!(rec.output_bytes(), 22 + 18);
        assert_eq!(rec.header.cols(), 120);
        assert_eq!(rec.header.rows(), 40);
        // 4,000 刻み = 0.4 ms。
        assert_eq!(rec.nanos_since_start(5_000), 400_000);
        assert_eq!(rec.duration_nanos(), 400_000);
    }

    #[test]
    fn a_file_cut_anywhere_reads_up_to_the_last_complete_event() {
        let bytes = write_sample();
        let whole = Recording::parse(&bytes).unwrap();
        let header_end = 14 + sample_header().encode().len();
        // 出来事の終わりの位置を求めておく。
        let mut ends = vec![header_end];
        let mut at = header_end;
        while at < bytes.len() {
            let len = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
            at += 4 + len as usize;
            ends.push(at);
        }
        for cut in header_end..=bytes.len() {
            let rec = Recording::parse(&bytes[..cut]).unwrap();
            let complete = ends.iter().filter(|&&e| e <= cut).count() - 1;
            assert_eq!(rec.events.len(), complete, "cut={cut}");
            assert_eq!(rec.events[..], whole.events[..complete], "cut={cut}");
            assert_eq!(rec.truncated, !ends.contains(&cut), "cut={cut}");
        }
        // 見出しの途中で切れたファイルは、読めない。
        for cut in 0..header_end {
            assert!(Recording::parse(&bytes[..cut]).is_err(), "cut={cut}");
        }
    }

    #[test]
    fn unknown_kinds_are_skipped_without_losing_what_follows() {
        let mut w = Writer::new(Vec::new(), &sample_header()).unwrap();
        w.write(10, &EventBody::Output(b"a".to_vec())).unwrap();
        w.write(
            20,
            &EventBody::Unknown {
                kind: 200,
                payload: vec![1, 2, 3, 4, 5],
            },
        )
        .unwrap();
        // 種類は知っているが、中身が短すぎる出来事。
        w.write(
            25,
            &EventBody::Unknown {
                kind: 2,
                payload: vec![9],
            },
        )
        .unwrap();
        w.write(30, &EventBody::Output(b"b".to_vec())).unwrap();
        let rec = Recording::parse(&w.into_inner()).unwrap();
        assert_eq!(rec.events.len(), 4);
        assert_eq!(
            rec.events[1].body,
            EventBody::Unknown {
                kind: 200,
                payload: vec![1, 2, 3, 4, 5]
            }
        );
        assert_eq!(
            rec.events[2].body,
            EventBody::Unknown {
                kind: 2,
                payload: vec![9]
            }
        );
        assert_eq!(rec.events[3].body, EventBody::Output(b"b".to_vec()));
        assert_eq!(rec.events[3].seq, 3);
    }

    #[test]
    fn a_file_that_is_not_a_recording_is_rejected() {
        assert!(Recording::parse(b"").is_err());
        assert!(Recording::parse(b"not a recording at all").is_err());
        let mut bytes = write_sample();
        bytes[0] = b'X';
        assert!(Recording::parse(&bytes).is_err());
    }
}
