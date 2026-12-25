//! Kitty graphics protocol の画像。Unicode プレースホルダーで置く静止画だけを扱う。
//!
//! 画像のデータは APC で届き、番号ごとに保管する。置く場所は U+10EEEE の文字で届き、ふつうの
//! セルとして画面と履歴に入る。どのセルに画像のどこを描くかは [`Placeholder`] が読み取る。
//! ここでは画素へ復号しない。PNG は圧縮のまま持ち、描く側が必要な大きさにして使う。
//!
//! プレースホルダーを使わない配置、ファイルや共有メモリでの受け渡し、アニメーションには
//! 対応しない。仕様は <https://sw.kovidgoyal.net/kitty/graphics-protocol/> にある。
use crate::{Cell, Color, Outcome, Style, Terminal, payload::Decoder, row::RowExtra};
use std::{
    borrow::Cow,
    fmt::Write as _,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// 制御部（`;` より前）の長さの上限。仕様のキーを全部並べても収まる。
const MAX_CONTROL_BYTES: usize = 512;
const MAX_SIDE: u32 = 10_000;
/// 8K（3,318 万画素）の画像まで受け取る。
const MAX_PIXELS: u64 = 40_000_000;
const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// 1 つの端末が受け終えた画像の合計。主画面と代替画面を合わせて数える。
const MAX_TERMINAL_BYTES: usize = 64 * 1024 * 1024;
/// 画面と履歴を消した後も残しておく、どこにも見えていない画像の量。
const SPARE_BYTES: usize = 4 * 1024 * 1024;
const MAX_IMAGES: usize = 1024;
const MAX_PLACEMENTS: usize = 64;

/// 画像と表の版に付ける番号。端末をまたいでも重ならない。
fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Rgb,
    Rgba,
}

/// 受け取ったままの画像。
#[derive(Debug)]
pub struct Image {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub data: Box<[u8]>,
    serial: u64,
}

impl Image {
    /// 同じ番号で送り直された別の画像とも区別できる、通し番号。
    pub fn serial(&self) -> u64 {
        self.serial
    }

    fn same_content(&self, other: &Self) -> bool {
        (self.format, self.width, self.height) == (other.format, other.width, other.height)
            && self.data == other.data
    }
}

/// 画像を収める枠。0 は、画像の大きさから決める。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    id: u32,
    pub columns: u16,
    pub rows: u16,
}

impl Placement {
    fn new(keys: &Keys) -> Self {
        // プレースホルダーで指せるのは 297 桁・297 行まで。大きすぎる指定で計算をあふれさせない。
        let cells = |n: u32| n.min(MAX_SIDE) as u16;
        Self {
            id: keys.placement,
            columns: cells(keys.columns),
            rows: cells(keys.rows),
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    id: u32,
    /// 受け取った順。
    stamp: u64,
    image: Arc<Image>,
    placements: Vec<Placement>,
}

impl Entry {
    fn place(&mut self, new: Placement) {
        self.placements.retain(|p| p.id != new.id);
        if self.placements.len() == MAX_PLACEMENTS {
            self.placements.remove(0);
        }
        self.placements.push(new);
    }
}

/// 1 つの画面が持つ画像の表。受け取った順に並ぶ。
#[derive(Clone, Default, Debug)]
pub struct Images {
    entries: Vec<Entry>,
    version: u64,
}

impl Images {
    /// 中身が変わるたびに変わる番号。
    pub fn version(&self) -> u64 {
        self.version
    }

    /// 番号の合う画像と、その枠。`placement` が 0 なら、最後に作った枠を使う。
    pub fn find(&self, image: u32, placement: u32) -> Option<(&Arc<Image>, Placement)> {
        let entry = self.entries.iter().find(|e| e.id == image)?;
        let place = entry
            .placements
            .iter()
            .rfind(|p| placement == 0 || p.id == placement)?;
        Some((&entry.image, *place))
    }

    fn bytes(&self) -> usize {
        self.entries.iter().map(|e| e.image.data.len()).sum()
    }
}

/// 画像の 1 セルぶんの場所を表す文字と、その読み取り結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placeholder {
    pub image: u32,
    pub placement: u32,
    pub row: u16,
    pub column: u16,
}

impl Placeholder {
    pub const CHAR: char = '\u{10eeee}';

    /// セルの文字と書式から読む。省略された番号は、左隣のセル（`left`）から補う。
    /// 画像の番号がなければ `None` を返す。
    pub fn read(text: &str, style: &Style, left: Option<Self>) -> Option<Self> {
        let mut marks = text.strip_prefix(Self::CHAR)?.chars().map(mark_number);
        let mut mark = || marks.next().flatten();
        let (row, column, high) = (mark(), mark(), mark());
        let low = color_number(style.fg);
        let placement = color_number(style.ul);
        let left = left.filter(|l| l.image & 0xff_ffff == low && l.placement == placement);
        let left_high = |l: Self| (l.image >> 24) as u16;
        let (row, column, high) = match (row, column, high, left) {
            (None, _, _, Some(l)) => (l.row, l.column + 1, left_high(l)),
            (Some(row), None, _, Some(l)) if row == l.row => (row, l.column + 1, left_high(l)),
            (Some(row), Some(column), None, Some(l)) if (row, column) == (l.row, l.column + 1) => {
                (row, column, left_high(l))
            }
            _ => (
                row.unwrap_or(0),
                column.unwrap_or(0),
                high.filter(|&n| n < 256).unwrap_or(0),
            ),
        };
        let image = (u32::from(high) << 24) | low;
        (image != 0).then_some(Self {
            image,
            placement,
            row,
            column,
        })
    }

    /// 画面の 1 行にある画像のセルを、左から順に渡す。
    pub fn in_cells(
        cells: &[Cell],
        extra: Option<&RowExtra>,
        styles: &[Style],
        mut visit: impl FnMut(usize, Self),
    ) {
        let mut left: Option<(usize, Self)> = None;
        for (col, cell) in cells.iter().enumerate() {
            let mut buf = [0; 4];
            let text = if cell.is_cluster() {
                extra.map_or("", |e| e.cluster(cell.codepoint()))
            } else if cell.codepoint() == u32::from(Self::CHAR) {
                Self::CHAR.encode_utf8(&mut buf)
            } else {
                continue;
            };
            let style = styles.get(cell.style() as usize).copied();
            // 番号を省いたセルは、すぐ左のセルから補う。
            let before = left.filter(|(at, _)| at + 1 == col).map(|(_, place)| place);
            left = Self::read(text, &style.unwrap_or_default(), before).map(|place| (col, place));
            if let Some((col, place)) = left {
                visit(col, place);
            }
        }
    }

    /// コピーする文字列では、画像のセルを空白にする。
    pub(crate) fn blank(text: &str) -> Cow<'_, str> {
        // 先頭バイトの 0xF4 は私用面の文字にしか使わない。ふつうの文章は 1 回の走査で済む。
        if !text.as_bytes().contains(&0xf4) || !text.contains(Self::CHAR) {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(text.len());
        for (i, part) in text.split(Self::CHAR).enumerate() {
            if i == 0 {
                out.push_str(part);
            } else {
                out.push(' ');
                out.push_str(part.trim_start_matches(|c| mark_number(c).is_some()));
            }
        }
        Cow::Owned(out)
    }
}

/// 色で表した番号。パレットの色なら 8 ビット、RGB なら 24 ビット。
fn color_number(color: Color) -> u32 {
    match color.0.to_be_bytes() {
        [1, _, _, n] => u32::from(n),
        [2, r, g, b] => u32::from_be_bytes([0, r, g, b]),
        _ => 0,
    }
}

/// 結合文字が表す行や列の番号（0〜296）。
fn mark_number(c: char) -> Option<u16> {
    let c = u32::from(c);
    let i = MARKS
        .partition_point(|&(start, _)| start <= c)
        .checked_sub(1)?;
    let (start, number) = MARKS[i];
    let number = u32::from(number) + (c - start);
    let end = MARKS.get(i + 1).map_or(MARK_COUNT, |&(_, n)| n);
    (number < u32::from(end)).then_some(number as u16)
}

const MARK_COUNT: u16 = 297;

/// 仕様の `rowcolumn-diacritics.txt`。続いた文字は、先頭の文字とその番号だけを持つ。
#[rustfmt::skip]
const MARKS: [(u32, u16); 86] = [
    (0x305, 0), (0x30d, 1), (0x310, 3), (0x312, 4), (0x33d, 5), (0x346, 8), (0x34a, 9),
    (0x350, 12), (0x357, 15), (0x35b, 16), (0x363, 17), (0x483, 30), (0x592, 35), (0x597, 39),
    (0x59c, 42), (0x5a8, 48), (0x5ab, 50), (0x5af, 52), (0x5c4, 53), (0x610, 54), (0x657, 62),
    (0x65d, 67), (0x6d6, 69), (0x6df, 76), (0x6e4, 80), (0x6e7, 81), (0x6eb, 83), (0x730, 85),
    (0x732, 86), (0x735, 88), (0x73a, 90), (0x73d, 91), (0x73f, 92), (0x743, 95), (0x745, 96),
    (0x747, 97), (0x749, 98), (0x7eb, 100), (0x7f3, 107), (0x816, 108), (0x81b, 112), (0x825, 121),
    (0x829, 124), (0x951, 129), (0x953, 130), (0xf82, 132), (0xf86, 134), (0x135d, 136),
    (0x17dd, 139), (0x193a, 140), (0x1a17, 141), (0x1a75, 142), (0x1b6b, 150), (0x1b6d, 151),
    (0x1cd0, 158), (0x1cda, 161), (0x1ce0, 163), (0x1dc0, 164), (0x1dc3, 166), (0x1dcb, 173),
    (0x1dd1, 175), (0x1dfe, 197), (0x20d0, 198), (0x20d4, 200), (0x20db, 204), (0x20e1, 206),
    (0x20e7, 207), (0x20e9, 208), (0x20f0, 209), (0x2cef, 210), (0x2de0, 213), (0xa66f, 245),
    (0xa67c, 246), (0xa6f0, 248), (0xa8e0, 250), (0xaab0, 268), (0xaab2, 269), (0xaab7, 271),
    (0xaabe, 273), (0xaac1, 275), (0xfe20, 276), (0x10a0f, 283), (0x10a38, 284), (0x1d185, 285),
    (0x1d1aa, 290), (0x1d242, 294),
];

/// 制御部のうち、扱うキー。値のないキーは仕様の既定値になる。
#[derive(Clone, Copy)]
struct Keys {
    action: u8,
    /// 1 なら成功の、2 なら失敗の応答も省く。
    quiet: u32,
    id: u32,
    number: u32,
    placement: u32,
    more: bool,
    medium: u8,
    compression: u8,
    format: u32,
    width: u32,
    height: u32,
    columns: u32,
    rows: u32,
    placeholder: bool,
    relative: bool,
    keep_cursor: bool,
    delete: u8,
    first: u32,
    last: u32,
    feature: u8,
}

impl Keys {
    fn parse(control: &[u8]) -> Option<Self> {
        fn letter(value: &[u8]) -> Option<u8> {
            <[u8; 1]>::try_from(value).ok().map(|[b]| b)
        }
        fn number(value: &[u8]) -> Option<u32> {
            if !value.iter().all(u8::is_ascii_digit) {
                return None;
            }
            std::str::from_utf8(value).ok()?.parse().ok()
        }
        let mut keys = Keys {
            action: b't',
            quiet: 0,
            id: 0,
            number: 0,
            placement: 0,
            more: false,
            medium: b'd',
            compression: 0,
            format: 32,
            width: 0,
            height: 0,
            columns: 0,
            rows: 0,
            placeholder: false,
            relative: false,
            keep_cursor: false,
            delete: b'a',
            first: 0,
            last: 0,
            feature: 0,
        };
        for pair in control.split(|&b| b == b',').filter(|p| !p.is_empty()) {
            let [key, b'=', value @ ..] = pair else {
                return None;
            };
            match key {
                b'a' => keys.action = letter(value)?,
                b'q' => keys.quiet = number(value)?,
                b'i' => keys.id = number(value)?,
                b'I' => keys.number = number(value)?,
                b'p' => keys.placement = number(value)?,
                b'm' => keys.more = number(value)? != 0,
                b't' => keys.medium = letter(value)?,
                b'o' => keys.compression = letter(value)?,
                b'f' => keys.format = number(value)?,
                b's' => keys.width = number(value)?,
                b'v' => keys.height = number(value)?,
                b'c' => keys.columns = number(value)?,
                b'r' => keys.rows = number(value)?,
                b'U' => keys.placeholder = number(value)? != 0,
                b'P' | b'Q' => keys.relative = true,
                b'C' => keys.keep_cursor = number(value)? == 1,
                b'd' => keys.delete = letter(value)?,
                b'x' => keys.first = number(value)?,
                b'y' => keys.last = number(value)?,
                b'e' => keys.feature = letter(value)?,
                // 仕様に後から足されたキーと、対応しない配置のキー。
                _ => {}
            }
        }
        Some(keys)
    }

    fn transmits(&self) -> bool {
        matches!(self.action, b't' | b'T')
    }

    /// 枠を作る指示が、対応している配置か。
    fn check_placement(&self) -> Result<(), Failure> {
        if !self.placeholder {
            Err(PLACEHOLDERS_ONLY)
        } else if self.relative {
            Err(INVALID)
        } else {
            Ok(())
        }
    }
}

/// 記録に残す扱いと、送った側へ返す文。
#[derive(Clone, Copy)]
struct Failure(Outcome, &'static str);

const INVALID: Failure = Failure(Outcome::Malformed, "EINVAL:invalid graphics command");
const BAD_DATA: Failure = Failure(Outcome::Malformed, "EBADMSG:invalid image data");
const TOO_LARGE: Failure = Failure(Outcome::Dropped, "EFBIG:image is too large");
const NOT_FOUND: Failure = Failure(Outcome::Ignored, "ENOENT:image not found");
const NOT_SUPPORTED: Failure = Failure(Outcome::Unsupported, "ENOTSUP:not supported");
const PLACEHOLDERS_ONLY: Failure = Failure(
    Outcome::Unsupported,
    "ENOTSUP:only Unicode placeholders are supported",
);
const DIRECT_ONLY: Failure = Failure(
    Outcome::Unsupported,
    "ENOTSUP:only direct transmission is supported",
);

impl From<Outcome> for Failure {
    /// 本文の復号に失敗した理由。
    fn from(outcome: Outcome) -> Self {
        if outcome == Outcome::Dropped {
            TOO_LARGE
        } else {
            BAD_DATA
        }
    }
}

/// 受け取っている途中の画像。使えないと分かったら本文を捨て、最後の区切りまで読み飛ばす。
struct Transfer {
    keys: Keys,
    decoder: Decoder,
    limit: usize,
    data: Result<Vec<u8>, Failure>,
}

impl Transfer {
    fn new(keys: Keys) -> Self {
        let limit = Self::limit(&keys);
        Self {
            keys,
            decoder: Decoder::default(),
            limit: limit.unwrap_or(0),
            data: limit.map(|_| Vec::new()),
        }
    }

    /// 受け取る本文の上限。画素のままの形式では、必要な大きさと一致する。
    fn limit(keys: &Keys) -> Result<usize, Failure> {
        if keys.id == 0 || keys.number != 0 {
            // 番号のない画像は、プレースホルダーから指せない。
            return Err(NOT_SUPPORTED);
        }
        if keys.action == b'T' {
            keys.check_placement()?;
        }
        if keys.medium != b'd' || keys.compression != 0 {
            return Err(DIRECT_ONLY);
        }
        let bytes = match keys.format {
            100 => return Ok(MAX_IMAGE_BYTES),
            24 => 3,
            32 => 4,
            _ => return Err(INVALID),
        };
        check_size(keys.width, keys.height)?;
        let size = keys.width as usize * keys.height as usize * bytes;
        if size > MAX_IMAGE_BYTES {
            return Err(TOO_LARGE);
        }
        Ok(size)
    }

    fn push(&mut self, bytes: &[u8]) {
        if let Ok(data) = &mut self.data
            && let Err(outcome) = self.decoder.push(bytes, data, self.limit)
        {
            self.data = Err(outcome.into());
        }
    }

    fn end_chunk(&mut self) {
        if let Ok(data) = &mut self.data
            && let Err(outcome) = self.decoder.finish(data, self.limit)
        {
            self.data = Err(outcome.into());
        }
    }

    fn finish(self) -> Result<Image, Failure> {
        let data = self.data?;
        let (format, width, height) = match self.keys.format {
            100 => {
                let (width, height) = png_size(&data).ok_or(BAD_DATA)?;
                check_size(width, height)?;
                (ImageFormat::Png, width, height)
            }
            _ if data.len() != self.limit => return Err(BAD_DATA),
            24 => (ImageFormat::Rgb, self.keys.width, self.keys.height),
            _ => (ImageFormat::Rgba, self.keys.width, self.keys.height),
        };
        Ok(Image {
            format,
            width,
            height,
            data: data.into_boxed_slice(),
            serial: next_number(),
        })
    }
}

fn check_size(width: u32, height: u32) -> Result<(), Failure> {
    if width == 0 || height == 0 {
        Err(INVALID)
    } else if width.max(height) > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        Err(TOO_LARGE)
    } else {
        Ok(())
    }
}

/// PNG の先頭にある大きさ。残りが正しいかは、復号するときに分かる。
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    let header = data.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")?;
    let (width, rest) = header.split_first_chunk()?;
    let (height, _) = rest.split_first_chunk()?;
    Some((u32::from_be_bytes(*width), u32::from_be_bytes(*height)))
}

enum Reading {
    Control,
    /// 制御部を読み終えた。読めない制御部なら `None`。
    Payload(Option<Keys>),
}

/// 端末が持つ画像。画像の列を受け取ったことのない端末は、これを作らない。
pub(crate) struct Graphics {
    /// 主画面と代替画面。同期出力の間は、描く側も同じ表を持つ。
    screens: [Arc<Images>; 2],
    control: Vec<u8>,
    reading: Reading,
    transfer: Option<Transfer>,
    /// 主画面の履歴が消された時点の番号。これより前に届いた画像は、もう見えないかもしれない。
    erased: Option<u64>,
}

impl Graphics {
    fn new() -> Self {
        Self {
            screens: Default::default(),
            control: Vec::new(),
            reading: Reading::Control,
            transfer: None,
            erased: None,
        }
    }

    fn push(&mut self, mut bytes: &[u8]) {
        if let Reading::Control = self.reading {
            let end = bytes.iter().position(|&b| b == b';');
            let part = &bytes[..end.unwrap_or(bytes.len())];
            let room = MAX_CONTROL_BYTES - self.control.len();
            self.control
                .extend_from_slice(&part[..part.len().min(room)]);
            let Some(end) = end else { return };
            self.open();
            bytes = &bytes[end + 1..];
        }
        if let Reading::Payload(Some(keys)) = &self.reading
            && keys.transmits()
            && let Some(t) = &mut self.transfer
        {
            t.push(bytes);
        }
    }

    /// 制御部を読む。画像のデータなら、受け取る先を用意する。
    fn open(&mut self) -> Option<Keys> {
        let keys = (self.control.len() < MAX_CONTROL_BYTES)
            .then(|| Keys::parse(&self.control))
            .flatten();
        self.reading = Reading::Payload(keys);
        if let Some(keys) = keys.filter(Keys::transmits) {
            match &mut self.transfer {
                // 分割した画像の続き。続きの制御部には `m` と `q` だけがあればよい。
                Some(t) if keys.id == 0 || keys.id == t.keys.id => {
                    if keys.quiet != 0 {
                        t.keys.quiet = keys.quiet;
                    }
                    t.keys.more = keys.more;
                }
                // 番号が違えば、前の画像は途中で終わっている。
                transfer => *transfer = Some(Transfer::new(keys)),
            }
        }
        keys
    }

    /// 1 つの区切りを読み終えた。続きがあれば `None` を返す。
    fn finish_chunk(&mut self, screen: usize) -> Option<(Keys, Result<(), Failure>)> {
        let t = self.transfer.as_mut()?;
        t.end_chunk();
        if t.keys.more {
            return None;
        }
        let t = self.transfer.take()?;
        let keys = t.keys;
        Some((
            keys,
            t.finish().map(|image| self.store(screen, &keys, image)),
        ))
    }

    /// 受け終えた画像を入れる。同じ番号の画像は、ここで初めて置き換わる。
    fn store(&mut self, screen: usize, keys: &Keys, image: Image) {
        let images = Arc::make_mut(&mut self.screens[screen]);
        let old = images.entries.iter().position(|e| e.id == keys.id);
        let image = match old.map(|i| images.entries.remove(i).image) {
            // 送り直された同じ画像は、復号した結果もそのまま使える。
            Some(old) if old.same_content(&image) => old,
            _ => Arc::new(image),
        };
        let mut entry = Entry {
            id: keys.id,
            stamp: next_number(),
            image,
            placements: Vec::new(),
        };
        if keys.action == b'T' {
            entry.place(Placement::new(keys));
        }
        images.entries.push(entry);
        images.version = next_number();
        while self.screens.iter().map(|s| s.entries.len()).sum::<usize>() > MAX_IMAGES
            || self.stored_bytes() > MAX_TERMINAL_BYTES
        {
            self.discard_oldest();
        }
    }

    fn place(&mut self, screen: usize, keys: &Keys) -> Result<(), Failure> {
        keys.check_placement()?;
        let index = self.screens[screen]
            .entries
            .iter()
            .position(|e| e.id == keys.id)
            .ok_or(NOT_FOUND)?;
        let images = Arc::make_mut(&mut self.screens[screen]);
        images.entries[index].place(Placement::new(keys));
        images.version = next_number();
        Ok(())
    }

    /// 番号を指定した削除だけが、プレースホルダーの画像に効く。受け取っている途中の画像は、
    /// 仕様のとおり、どの削除でも取り消す。
    fn delete(&mut self, screen: usize, keys: &Keys) -> Outcome {
        self.transfer = None;
        let (ids, placement) = match keys.delete.to_ascii_lowercase() {
            b'i' if keys.id != 0 => (keys.id..=keys.id, keys.placement),
            b'r' => (keys.first..=keys.last, 0),
            _ => return Outcome::Ignored,
        };
        // 大文字なら、枠のなくなった画像のデータも捨てる。
        let free = keys.delete.is_ascii_uppercase();
        if self.screens[screen]
            .entries
            .iter()
            .any(|e| ids.contains(&e.id))
        {
            let images = Arc::make_mut(&mut self.screens[screen]);
            images.entries.retain_mut(|e| {
                if !ids.contains(&e.id) {
                    return true;
                }
                e.placements.retain(|p| placement != 0 && p.id != placement);
                !free || !e.placements.is_empty()
            });
            images.version = next_number();
        }
        Outcome::Executed
    }

    /// 試験用。受け取った順の番号を除いて、持っているものを全部書く。
    pub(crate) fn dump(&self, out: &mut String) {
        for (screen, images) in self.screens.iter().enumerate() {
            for e in &images.entries {
                let Image {
                    format,
                    width,
                    height,
                    data,
                    ..
                } = &*e.image;
                let _ = writeln!(
                    out,
                    "image {screen}/{} {format:?} {width}x{height} {data:02x?} {:?}",
                    e.id, e.placements
                );
            }
        }
        let receiving = self.transfer.as_ref().map(|t| t.data.as_ref().ok());
        let _ = writeln!(out, "receiving={receiving:02x?}");
    }

    fn stored_bytes(&self) -> usize {
        self.screens.iter().map(|s| s.bytes()).sum()
    }

    /// 最も古い画像の画面と、受け取った順の番号。
    fn oldest(&self) -> Option<(usize, u64)> {
        self.screens
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i, s.entries.first()?.stamp)))
            .min_by_key(|&(_, stamp)| stamp)
    }

    fn discard_oldest(&mut self) -> bool {
        let Some((screen, _)) = self.oldest() else {
            return self.transfer.take().is_some();
        };
        let images = Arc::make_mut(&mut self.screens[screen]);
        images.entries.remove(0);
        images.version = next_number();
        true
    }
}

impl Terminal {
    /// 表示中の画面の画像。1 枚もなければ `None`。
    pub fn images(&self) -> Option<&Arc<Images>> {
        let images = &self.graphics.as_ref()?.screens[usize::from(self.alternate_screen())];
        (!images.entries.is_empty()).then_some(images)
    }

    /// 画像のために持っているバイト数。受け取っている途中のものを含む。
    pub fn image_bytes(&self) -> usize {
        self.graphics.as_ref().map_or(0, |g| {
            let receiving = g.transfer.as_ref().and_then(|t| t.data.as_ref().ok());
            g.stored_bytes() + receiving.map_or(0, Vec::capacity)
        })
    }

    /// 最も古い画像を受け取った順の番号。端末をまたいで比べられる。
    pub fn oldest_image(&self) -> Option<u64> {
        Some(self.graphics.as_ref()?.oldest()?.1)
    }

    /// 最も古い画像を捨てる。画像がなければ、受け取っている途中のものを捨てる。
    pub fn discard_oldest_image(&mut self) -> bool {
        self.graphics.as_mut().is_some_and(|g| g.discard_oldest())
    }

    /// 主画面の履歴が消された。
    pub(crate) fn history_erased(&mut self) {
        if let Some(g) = &mut self.graphics {
            g.erased = Some(next_number());
        }
    }

    /// 履歴が消されてから、見えなくなった画像をまだ減らしていないか。
    pub(crate) fn holds_erased_images(&self) -> bool {
        // 主画面の内容は、代替画面から戻った後で調べる。
        !self.alternate_screen() && self.graphics.as_ref().is_some_and(|g| g.erased.is_some())
    }

    /// 履歴と一緒に見えなくなった画像を、新しい順に少しだけ残して捨てる。
    ///
    /// アプリは、画面を消した後も、画像を送り直さずに同じ番号を置き直せる。端末が捨ててよいのは
    /// 上限を超えた分だけなので、もう見えない分には小さな上限を使う。
    pub(crate) fn discard_erased_images(&mut self) {
        if !self.holds_erased_images() {
            return;
        }
        let Some(g) = &mut self.graphics else { return };
        // 消した後に流れた行が指しているかは、履歴を全部読まないと分からない。
        let Some(erased) = g.erased.take().filter(|_| self.hist.line_count() == 0) else {
            return;
        };
        if g.screens[0].bytes() <= SPARE_BYTES {
            return;
        }
        let mut shown = Vec::new();
        for row in 0..self.rows() {
            let (cells, extra) = (self.row_cells(row), self.row_extra(row));
            Placeholder::in_cells(cells, extra, self.styles().entries(), |_, place| {
                if !shown.contains(&place.image) {
                    shown.push(place.image);
                }
            });
        }
        let Some(g) = &mut self.graphics else { return };
        let mut spare = 0;
        let mut hidden = |e: &Entry| {
            // 枠のない画像は、後で置くために先に届いたもの。
            if e.stamp > erased || e.placements.is_empty() || shown.contains(&e.id) {
                return false;
            }
            spare += e.image.data.len();
            spare > SPARE_BYTES
        };
        let entries = &g.screens[0].entries;
        let discarded: Vec<u32> = entries
            .iter()
            .rev()
            .filter_map(|e| hidden(e).then_some(e.id))
            .collect();
        if !discarded.is_empty() {
            let images = Arc::make_mut(&mut g.screens[0]);
            images.entries.retain(|e| !discarded.contains(&e.id));
            images.version = next_number();
        }
    }

    /// 続きの届かない画像を捨てる。
    pub fn cancel_image_transfer(&mut self) {
        if let Some(g) = &mut self.graphics {
            g.transfer = None;
        }
    }

    /// 代替画面を抜けるときに呼ぶ。大きさを変えるときの一時的な切り替えでは呼ばない。
    ///
    /// アプリは、画像を消さずに終わることがある。代替画面へ戻ったアプリは、画像を送り直す。
    pub(crate) fn discard_alternate_images(&mut self) {
        if self.alternate_screen()
            && let Some(g) = &mut self.graphics
        {
            g.screens[1] = Default::default();
            g.transfer = None;
        }
    }

    pub(crate) fn graphics_begin(&mut self) {
        let g = self
            .graphics
            .get_or_insert_with(|| Box::new(Graphics::new()));
        g.control.clear();
        g.reading = Reading::Control;
    }

    pub(crate) fn graphics_push(&mut self, bytes: &[u8]) {
        if let Some(g) = &mut self.graphics {
            g.push(bytes);
        }
    }

    /// 画像の列を読み終えた。`complete` は、正しい終端（ST）で終わったか。
    pub(crate) fn graphics_end(&mut self, complete: bool) -> Outcome {
        let screen = usize::from(self.alternate_screen());
        let Some(g) = &mut self.graphics else {
            return Outcome::Malformed;
        };
        if !complete {
            g.transfer = None;
            return Outcome::Malformed;
        }
        let keys = match g.reading {
            Reading::Control => g.open(),
            Reading::Payload(keys) => keys,
        };
        let Some(keys) = keys else {
            // 続きの 1 つを読めなければ、残りが届いても元の画像にはならない。
            g.transfer = None;
            return Outcome::Malformed;
        };
        let (keys, result) = match keys.action {
            b't' | b'T' => match g.finish_chunk(screen) {
                Some(done) => done,
                None => return Outcome::Executed,
            },
            b'p' => (keys, g.place(screen, &keys)),
            b'd' => return g.delete(screen, &keys),
            b'q' => return self.reply_graphics_features(&keys),
            _ => (keys, Err(NOT_SUPPORTED)),
        };
        self.reply_graphics(&keys, result)
    }

    fn reply_graphics(&mut self, keys: &Keys, result: Result<(), Failure>) -> Outcome {
        let (outcome, message, quiet) = match result {
            Ok(()) => (Outcome::Executed, "OK", 1),
            Err(Failure(outcome, message)) => (outcome, message, 2),
        };
        if keys.quiet >= quiet || (keys.id, keys.number) == (0, 0) {
            return outcome;
        }
        let mut text = String::from("\x1b_G");
        for (key, value) in [('i', keys.id), ('I', keys.number), ('p', keys.placement)] {
            if value != 0 {
                let _ = write!(text, "{key}={value},");
            }
        }
        text.pop();
        let _ = write!(text, ";{message}\x1b\\");
        match self.reply(text.as_bytes()) {
            Outcome::Executed => outcome,
            other => other,
        }
    }

    /// `a=q` のうち、機能ごとの問い合わせ（`e`）にだけ答える。
    ///
    /// ふつうの問い合わせに答えると、エラーを返しても画像の規約に対応しているとみなされ、
    /// 対応していない配置を使われる。
    fn reply_graphics_features(&mut self, keys: &Keys) -> Outcome {
        let feature = keys.feature;
        if keys.id == 0 || !matches!(feature, b'T' | b'p') || keys.check_placement().is_err() {
            return Outcome::Unsupported;
        }
        if keys.quiet >= 1 {
            return Outcome::Executed;
        }
        let sends = feature == b'T';
        let side = |n| sends && (1..=MAX_SIDE).contains(&n);
        let mut text = format!("\x1b_Gi={},e={},U=1", keys.id, char::from(feature));
        for (key, value, supported) in [
            ('f', keys.format, sends && matches!(keys.format, 24 | 100)),
            ('s', keys.width, side(keys.width)),
            ('v', keys.height, side(keys.height)),
            ('c', keys.columns, keys.columns != 0),
            ('r', keys.rows, keys.rows != 0),
            ('p', keys.placement, keys.placement != 0),
            // プレースホルダーの枠を作っても、カーソルは動かない。
            ('C', 1, keys.keep_cursor),
        ] {
            if supported {
                let _ = write!(text, ",{key}={value}");
            }
        }
        text.push_str(";OK\x1b\\");
        self.reply(text.as_bytes())
    }
}
