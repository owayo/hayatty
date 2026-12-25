//! 端末の画像を、描く大きさの画素に変えて持つ。
//!
//! 端末コアは届いた形式のまま保管する。ここではセルの大きさと倍率から決まる大きさに復号し、
//! 描画側は 1 画素ずつ写すだけで済むようにする。小さな画像は描くときに復号する。大きな画像は
//! 別のスレッドに任せ、できてから描き直す。
use crate::shell::Wake;
use hayatty_vt::{Image, ImageFormat, Images, Placement, Terminal};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

/// 全部のタブが受け取ったまま持つデータの合計。1 つの端末の上限は端末コアが守る。
const MAX_STORED_BYTES: usize = 128 * 1024 * 1024;
/// 1 回の描画の中で復号してよい量。画素数で数える。
const IMMEDIATE_WORK: usize = 256 * 1024;
/// 画素の合計の上限。5K の画面を画像で埋めても収まる。
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// 見えなくなった画像のうち、画素を残しておく量。
const MAX_HIDDEN_BYTES: usize = 16 * 1024 * 1024;
/// 描く幅と高さの上限。拡大と縮小の計算が 32 ビットに収まる。
const MAX_SIDE: u32 = 16_384;
/// 飛び越し走査の PNG は、画素を並べ直すために全体を一度に持つ。
const MAX_INTERLACED_BYTES: usize = 64 * 1024 * 1024;

/// どのタブの画像も同じ順番に並べ、届いたのが古いものから捨てる。捨てたら true を返す。
pub fn limit_total(terminals: &mut [&mut Terminal]) -> bool {
    let mut total: usize = terminals.iter().map(|t| t.image_bytes()).sum();
    let discards = total > MAX_STORED_BYTES;
    while total > MAX_STORED_BYTES {
        let oldest = terminals
            .iter_mut()
            .filter_map(|t| Some((t.oldest_image()?, t)))
            .min_by_key(|(stamp, _)| *stamp);
        let (before, after) = if let Some((_, terminal)) = oldest {
            let before = terminal.image_bytes();
            terminal.discard_oldest_image();
            (before, terminal.image_bytes())
        } else if let Some(terminal) = terminals.iter_mut().max_by_key(|t| t.image_bytes()) {
            // 残りは受け取っている途中のデータだけ。
            let before = terminal.image_bytes();
            terminal.cancel_image_transfer();
            (before, terminal.image_bytes())
        } else {
            break;
        };
        if before <= after {
            break;
        }
        total -= before - after;
    }
    discards
}

/// 描く大きさに合わせた画素。
pub struct Bitmap {
    pub width: i32,
    pub height: i32,
    /// 透けた画素がない。
    pub opaque: bool,
    /// 1 画素は B・G・R・A の 4 バイト。色にはアルファを掛けてある。
    pub pixels: Box<[u8]>,
}

/// マウス報告を受けたアプリがサムネイルを大きな画像に置き換えるまで追跡する。
#[derive(Debug)]
pub(crate) struct ImageClick {
    image: u32,
    placement: u32,
    thumbnail: Placement,
    version: u64,
    state: PreviewState,
}

#[derive(Debug)]
enum PreviewState {
    Waiting(std::time::Instant),
    Open(u64),
}

impl ImageClick {
    pub(crate) fn new(image: u32, placement: u32, thumbnail: Placement, version: u64) -> Self {
        Self {
            image,
            placement,
            thumbnail,
            version,
            state: PreviewState::Waiting(std::time::Instant::now()),
        }
    }

    pub(crate) fn showing(&self, other: &Self) -> bool {
        self.image == other.image
            && self.placement == other.placement
            && matches!(self.state, PreviewState::Open(_))
    }

    /// 拡大要求を出した後でアプリが同じ番号の枠を広げたときだけ、等倍で表示する。
    /// 解除のためのタイマーは使わず、次にデータが来た時点で古いクリックを捨てる。
    pub(crate) fn update(&mut self, term: &Terminal) -> bool {
        if let PreviewState::Waiting(at) = self.state
            && at.elapsed() > std::time::Duration::from_secs(3)
        {
            return false;
        }
        let Some(images) = term.images() else {
            return false;
        };
        if self.version == images.version() {
            return true;
        }
        self.version = images.version();
        let Some((image, place)) = images.find(self.image, self.placement) else {
            return false;
        };
        if place.columns <= self.thumbnail.columns && place.rows <= self.thumbnail.rows {
            return matches!(self.state, PreviewState::Waiting(_)) && place == self.thumbnail;
        }
        self.state = PreviewState::Open(image.serial());
        true
    }

    pub(crate) fn native(&self, image: &Image, placement: u32, place: Placement) -> bool {
        self.placement == placement
            && place != self.thumbnail
            && matches!(self.state, PreviewState::Open(serial) if serial == image.serial())
    }

    /// `images` を表示すると、クリックした画像が等倍になる。
    pub(crate) fn enlarges(&self, images: &Images) -> bool {
        images
            .find(self.image, self.placement)
            .is_some_and(|(image, place)| self.native(image, self.placement, place))
    }
}

/// 枠の中で画像を描く場所。どちらも画素で数える。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    pub size: (u32, u32),
    /// 枠の左上からのずれ。
    pub offset: (i32, i32),
}

impl Fit {
    /// 縦横比を保って枠に収め、中央に置く。枠の桁数や行数がなければ、画像の大きさから決める。
    pub fn new(image: &Image, place: Placement, cell: (f64, f64), native: bool) -> Self {
        let (w, h) = (f64::from(image.width), f64::from(image.height));
        // 倍率の丸め誤差で 1 セル増やさない。
        let cells = |length: f64, cell: f64| (length / cell - 1e-3).ceil().max(1.);
        let (columns, rows) = match (f64::from(place.columns), f64::from(place.rows)) {
            (0., 0.) => (cells(w, cell.0), cells(h, cell.1)),
            (0., rows) => (cells(rows * cell.1 * w / h, cell.0), rows),
            (columns, 0.) => (columns, cells(columns * cell.0 * h / w, cell.1)),
            both => both,
        };
        let (width, height) = ((columns * cell.0).round(), (rows * cell.1).round());
        let scale = (width / w).min(height / h);
        let scale = if native { scale.min(1.) } else { scale };
        let size = |length: f64| (length * scale).round().max(1.);
        let (w, h) = (size(w), size(h));
        let margin = |frame: f64, size: f64| ((frame - size) / 2.).floor() as i32;
        Self {
            size: (w as u32, h as u32),
            offset: (margin(width, w), margin(height, h)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    serial: u64,
    size: (u32, u32),
}

enum State {
    /// 別のスレッドで復号している。
    Waiting,
    Ready(Arc<Bitmap>),
    /// 壊れている。同じ画像を何度も復号しない。
    Failed,
}

impl From<Option<Bitmap>> for State {
    fn from(bitmap: Option<Bitmap>) -> Self {
        bitmap.map_or(Self::Failed, |b| Self::Ready(Arc::new(b)))
    }
}

struct Slot {
    key: Key,
    /// 端末が画像を捨てたら、画素も捨てる。
    image: Weak<Image>,
    state: State,
    /// 最後に描いた回。
    drawn: u64,
}

impl Slot {
    /// 復号を待つ間は、できあがる大きさを先に取っておく。壊れていた画像の分は空ける。
    fn bytes(&self) -> usize {
        match self.state {
            State::Waiting | State::Ready(_) => bytes(self.key.size),
            State::Failed => 0,
        }
    }
}

fn bytes((width, height): (u32, u32)) -> usize {
    width as usize * height as usize * 4
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<(Key, Weak<Image>)>,
    done: Vec<(Key, Option<Bitmap>)>,
    running: bool,
}

#[derive(Default)]
pub struct Cache {
    slots: Vec<Slot>,
    /// 何回目の描画か。
    pass: u64,
    /// この回の中で復号してよい残り。
    work: usize,
    queue: Arc<Mutex<Queue>>,
    /// 別のスレッドに頼み、まだ受け取っていない数。
    waiting: usize,
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Cache {
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty() && self.waiting == 0
    }

    /// 1 回の描画を始める。
    pub fn begin(&mut self) {
        self.pass += 1;
        self.work = IMMEDIATE_WORK;
    }

    /// 描く大きさの画素を返す。まだなければ復号を始める。
    pub fn get(
        &mut self,
        image: &Arc<Image>,
        size: (u32, u32),
        wake: &Wake,
    ) -> Option<Arc<Bitmap>> {
        let key = Key {
            serial: image.serial(),
            size,
        };
        if let Some(slot) = self.slots.iter_mut().find(|s| s.key == key) {
            slot.drawn = self.pass;
            return match &slot.state {
                State::Ready(bitmap) => Some(bitmap.clone()),
                State::Waiting | State::Failed => None,
            };
        }
        if size.0 > MAX_SIDE || size.1 > MAX_SIDE || !self.make_room(bytes(size)) {
            return None;
        }
        // 小さな画像でも、余分なデータが大量に付いていれば読むのに時間がかかる。
        let work =
            (bytes(size) + image.data.len()) / 4 + image.width as usize * image.height as usize;
        let state = if work <= self.work {
            self.work -= work;
            render(image, size).into()
        } else if self.request(key, image, wake) {
            State::Waiting
        } else {
            return None;
        };
        let bitmap = match &state {
            State::Ready(bitmap) => Some(bitmap.clone()),
            State::Waiting | State::Failed => None,
        };
        self.slots.push(Slot {
            key,
            image: Arc::downgrade(image),
            state,
            drawn: self.pass,
        });
        bitmap
    }

    /// 上限に収まるよう、しばらく描いていないものから捨てる。この回で描いた分だけで収まらなければ
    /// 断る。捨てると、次に全体を描くときに復号し直すことを繰り返してしまう。
    fn make_room(&mut self, new: usize) -> bool {
        let pass = self.pass;
        let drawn: usize = self
            .slots
            .iter()
            .filter(|s| s.drawn == pass)
            .map(Slot::bytes)
            .sum();
        if drawn + new > MAX_BYTES {
            return false;
        }
        self.keep_recent(MAX_BYTES - drawn - new);
        true
    }

    /// 画像を持たない画面の全体を描いたら呼ぶ。
    pub fn trim_unseen(&mut self) {
        if !self.is_empty() {
            self.begin();
            self.trim();
        }
    }

    /// この回で描かなかった画素が、見えない画像に残してよい量を超えている。
    pub fn crowded(&self) -> bool {
        let rest = self.slots.iter().filter(|s| s.drawn != self.pass);
        rest.map(Slot::bytes).sum::<usize>() > MAX_HIDDEN_BYTES
    }

    /// 描かなかった行に見えている画像を、この回で描いたものとして数える。
    pub fn keep(&mut self, image: &Image, size: (u32, u32)) {
        let serial = image.serial();
        let shown = Key { serial, size };
        if let Some(slot) = self.slots.iter_mut().find(|s| s.key == shown) {
            slot.drawn = self.pass;
        }
    }

    /// 見えている画像をすべて描くか数え終えたら呼ぶ。見えなくなった画像の画素を減らす。
    pub fn trim(&mut self) {
        let pass = self.pass;
        self.drop_dead();
        self.slots
            .retain(|s| s.drawn == pass || matches!(s.state, State::Ready(_)));
        self.keep_recent(MAX_HIDDEN_BYTES);
        self.slots.shrink_to(16);
    }

    /// この回で描かなかったものを、新しい順に `limit` まで残す。
    fn keep_recent(&mut self, limit: usize) {
        let pass = self.pass;
        self.slots.sort_by_key(|s| std::cmp::Reverse(s.drawn));
        let mut hidden = 0;
        self.slots.retain(|slot| {
            hidden += if slot.drawn == pass { 0 } else { slot.bytes() };
            hidden <= limit
        });
        if self.waiting > 0 {
            let jobs = &mut lock(&self.queue).jobs;
            let before = jobs.len();
            jobs.retain(|(key, _)| self.slots.iter().any(|s| s.key == *key));
            self.waiting -= before - jobs.len();
        }
    }

    /// 端末が捨てた画像の画素を手放す。
    pub fn drop_dead(&mut self) {
        self.slots.retain(|s| s.image.strong_count() > 0);
    }

    fn request(&mut self, key: Key, image: &Arc<Image>, wake: &Wake) -> bool {
        let mut queue = lock(&self.queue);
        if !queue.running {
            let (shared, wake) = (self.queue.clone(), wake.clone());
            queue.running = std::thread::Builder::new()
                .name("images".into())
                .spawn(move || work(&shared, &wake))
                .is_ok();
        }
        if queue.running {
            queue.jobs.push_back((key, Arc::downgrade(image)));
            self.waiting += 1;
        }
        queue.running
    }

    /// 復号の終わった画像を受け取る。描き直しが要れば true を返す。
    pub fn collect(&mut self) -> bool {
        if self.is_empty() {
            return false;
        }
        self.drop_dead();
        if self.waiting == 0 {
            return false;
        }
        let done = std::mem::take(&mut lock(&self.queue).done);
        self.waiting -= done.len();
        let mut ready = false;
        for (key, bitmap) in done {
            if let Some(slot) = self.slots.iter_mut().find(|s| s.key == key) {
                ready |= bitmap.is_some();
                slot.state = bitmap.into();
            }
        }
        ready
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.slots.iter().map(Slot::bytes).sum()
    }

    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        self.waiting
    }
}

/// 頼まれた分を復号したら終わる。待っている間に消えた画像は復号しない。
fn work(queue: &Mutex<Queue>, wake: &Wake) {
    loop {
        let (key, image) = {
            let mut queue = lock(queue);
            let Some(job) = queue.jobs.pop_front() else {
                // 頼む側も同じロックの中で確かめるので、頼まれたまま残ることはない。
                queue.running = false;
                return;
            };
            job
        };
        let bitmap = image.upgrade().and_then(|image| render(&image, key.size));
        lock(queue).done.push((key, bitmap));
        wake();
    }
}

/// 復号して、描く大きさの画素にする。壊れていれば `None` を返す。
fn render(image: &Image, size: (u32, u32)) -> Option<Bitmap> {
    // 端末に届くデータは信頼できない。復号の不具合でアプリを終了させない。
    std::panic::catch_unwind(|| {
        let from = (image.width, image.height);
        let mut scaler = Scaler::new(from, size);
        match image.format {
            ImageFormat::Png => read_png(image, &mut scaler)?,
            ImageFormat::Rgb => read_rows::<3>(&image.data, &mut scaler),
            ImageFormat::Rgba => read_rows::<4>(&image.data, &mut scaler),
        }
        scaler.finish()
    })
    .ok()?
}

/// 色にアルファを掛け、B・G・R・A の順に並べる。
fn premultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if a == 255 {
        return [b, g, r, a];
    }
    let mul = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
    [mul(b), mul(g), mul(r), a]
}

/// N は 1 画素のバイト数。2 は明るさとアルファ、3 は RGB、4 は RGBA。
fn read_row<const N: usize>(row: &[u8], scaler: &mut Scaler) {
    scaler.push(row.as_chunks::<N>().0.iter().map(|px| {
        premultiply(match px[..] {
            [y, a] => [y, y, y, a],
            [r, g, b] => [r, g, b, 255],
            [r, g, b, a] => [r, g, b, a],
            _ => unreachable!(),
        })
    }));
}

fn read_rows<const N: usize>(data: &[u8], scaler: &mut Scaler) {
    for row in data.chunks_exact(scaler.from.0 as usize * N) {
        read_row::<N>(row, scaler);
    }
}

fn read_png(image: &Image, scaler: &mut Scaler) -> Option<()> {
    use png::{ColorType, Transformations};
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&image.data[..]));
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(
        Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    if reader.info().size() != scaler.from {
        return None;
    }
    let (read, pixel): (fn(&[u8], &mut Scaler), usize) = match reader.output_color_type().0 {
        ColorType::GrayscaleAlpha => (read_rows::<2>, 2),
        ColorType::Rgba => (read_rows::<4>, 4),
        _ => return None,
    };
    let line = scaler.from.0 as usize * pixel;
    if reader.info().interlaced {
        let size = reader.output_buffer_size()?;
        if size > MAX_INTERLACED_BYTES {
            return None;
        }
        let mut buffer = vec![0; size];
        reader.next_frame(&mut buffer).ok()?;
        read(&buffer, scaler);
        return Some(());
    }
    while let Some(row) = reader.next_row().ok()? {
        if row.data().len() != line {
            return None;
        }
        read(row.data(), scaler);
    }
    Some(())
}

/// 1 行ずつ受け取り、描く大きさにして書き出す。縮小は面積の平均、拡大は線形補間にする。
/// 途中の値は 1 色 16 ビットで、下位 8 ビットを小数に使う。
struct Scaler {
    from: (u32, u32),
    to: (u32, u32),
    /// 受け取った行。
    source: Vec<[u8; 4]>,
    /// 横の大きさだけを合わせた行と、その 1 つ上の行。
    row: Vec<[u16; 4]>,
    above: Vec<[u16; 4]>,
    /// 縦に縮めるときの合計。
    sums: Vec<[u32; 4]>,
    seen: u32,
    written: u32,
    pixels: Vec<u8>,
}

impl Scaler {
    fn new(from: (u32, u32), to: (u32, u32)) -> Self {
        let width = to.0 as usize;
        let row = |used: bool| vec![[0; 4]; if used { width } else { 0 }];
        Self {
            from,
            to,
            source: Vec::with_capacity(from.0 as usize),
            row: row(from != to),
            above: row(from != to && to.1 >= from.1),
            sums: vec![[0; 4]; if to.1 < from.1 { width } else { 0 }],
            seen: 0,
            written: 0,
            pixels: Vec::with_capacity(bytes(to)),
        }
    }

    fn push(&mut self, row: impl Iterator<Item = [u8; 4]>) {
        let y = self.seen;
        self.seen += 1;
        if self.from == self.to {
            self.pixels.extend(row.flatten());
            self.written += 1;
            return;
        }
        self.source.clear();
        self.source.extend(row);
        resize_row(&self.source, &mut self.row);
        if self.to.1 < self.from.1 {
            self.shrink(y);
        } else {
            self.stretch(y);
            std::mem::swap(&mut self.row, &mut self.above);
        }
    }

    /// 受け取った 1 行の高さを `to`、書き出す 1 行の高さを `from` とみなすと、重なりが整数になる。
    fn shrink(&mut self, y: u32) {
        let (from, to) = (self.from.1, self.to.1);
        let (mut top, end) = (y * to, (y + 1) * to);
        while top < end {
            let edge = (top / from + 1) * from;
            let bottom = edge.min(end);
            for (sum, px) in self.sums.iter_mut().zip(&self.row) {
                for (sum, &value) in sum.iter_mut().zip(px) {
                    *sum += u32::from(value) * (bottom - top);
                }
            }
            if bottom == edge {
                let unit = from << 8;
                for sum in &mut self.sums {
                    self.pixels
                        .extend(std::mem::take(sum).map(|n| ((n + unit / 2) / unit) as u8));
                }
                self.written += 1;
            }
            top = bottom;
        }
    }

    /// 上下の行がそろった分だけ書き出す。
    fn stretch(&mut self, y: u32) {
        let (from, to) = (self.from.1, self.to.1);
        while self.written < to {
            let (top, part) = between(self.written, from, to);
            if top + u32::from(part != 0) > y {
                break;
            }
            let above = if top == y { &self.row } else { &self.above };
            for (a, b) in above.iter().zip(&self.row) {
                let mixed = mix(*a, *b, part, 2 * to);
                self.pixels
                    .extend(mixed.map(|n| ((u32::from(n) + 128) >> 8) as u8));
            }
            self.written += 1;
        }
    }

    fn finish(self) -> Option<Bitmap> {
        // 行が足りなければ、データが途中で切れている。
        if self.seen != self.from.1 || self.written != self.to.1 {
            return None;
        }
        Some(Bitmap {
            width: self.to.0 as i32,
            height: self.to.1 as i32,
            opaque: self.pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
            pixels: self.pixels.into(),
        })
    }
}

/// 広げた後の `i` 番目の中心に当たる、元の位置。小数の部分は `2 * to` を 1 とする。
fn between(i: u32, from: u32, to: u32) -> (u32, u32) {
    let unit = 2 * to;
    let at = ((2 * i + 1) * from).saturating_sub(to);
    let at = at.min(unit * (from - 1));
    (at / unit, at % unit)
}

fn mix(a: [u16; 4], b: [u16; 4], part: u32, unit: u32) -> [u16; 4] {
    std::array::from_fn(|i| {
        ((u32::from(a[i]) * (unit - part) + u32::from(b[i]) * part + unit / 2) / unit) as u16
    })
}

/// 横の大きさを合わせる。
fn resize_row(source: &[[u8; 4]], out: &mut [[u16; 4]]) {
    let (from, to) = (source.len() as u32, out.len() as u32);
    let wide = |px: [u8; 4]| px.map(|n| u16::from(n) << 8);
    if from == to {
        for (out, &px) in out.iter_mut().zip(source) {
            *out = wide(px);
        }
    } else if from < to {
        for (i, out) in out.iter_mut().enumerate() {
            let (left, part) = between(i as u32, from, to);
            let right = (left + 1).min(from - 1);
            let [a, b] = [left, right].map(|i| wide(source[i as usize]));
            *out = mix(a, b, part, 2 * to);
        }
    } else {
        // 元の 1 画素の幅を `to`、書き出す 1 画素の幅を `from` とみなす。
        for (i, out) in out.iter_mut().enumerate() {
            let (start, end) = (i as u32 * from, (i as u32 + 1) * from);
            let mut sum = [0; 4];
            for j in start / to..end.div_ceil(to) {
                let width = ((j + 1) * to).min(end) - (j * to).max(start);
                for (sum, value) in sum.iter_mut().zip(source[j as usize]) {
                    *sum += u32::from(value) * width;
                }
            }
            *out = sum.map(|n| (((n << 8) + from / 2) / from) as u16);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hayatty_vt::Placeholder;
    use std::{fmt::Write as _, sync::mpsc, time::Duration};

    /// プレースホルダーの行と列に使う結合文字の、先頭の 20 個。
    const MARKS: [char; 20] = [
        '\u{305}', '\u{30d}', '\u{30e}', '\u{310}', '\u{312}', '\u{33d}', '\u{33e}', '\u{33f}',
        '\u{346}', '\u{34a}', '\u{34b}', '\u{34c}', '\u{350}', '\u{351}', '\u{352}', '\u{357}',
        '\u{35b}', '\u{363}', '\u{364}', '\u{365}',
    ];

    fn base64(data: &[u8]) -> String {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let word =
                chunk.iter().fold(0, |n, &b| (n << 8) | u32::from(b)) << (24 - 8 * chunk.len());
            for i in 0..4 {
                out.push(if i <= chunk.len() {
                    DIGITS[(word >> (18 - 6 * i)) as usize & 63] as char
                } else {
                    '='
                });
            }
        }
        out
    }

    /// 画像を送り、枠を作る指示。`keys` に形式と大きさを書く。
    pub(crate) fn transmit(keys: &str, data: &[u8]) -> Vec<u8> {
        format!("\x1b_Ga=T,U=1,q=2,{keys};{}\x1b\\", base64(data)).into_bytes()
    }

    /// 画像の番号 `id` を、カーソルの位置から `cols` 桁 `rows` 行に置く文字。
    pub(crate) fn placeholders(id: u8, cols: usize, rows: usize) -> String {
        let mut out = format!("\x1b[38;5;{id}m");
        for row in &MARKS[..rows] {
            for col in MARKS.iter().take(cols) {
                out.extend([Placeholder::CHAR, *row, *col]);
            }
            // 残りの列は左隣からの補完も試す。
            out.extend(std::iter::repeat_n(
                Placeholder::CHAR,
                cols.saturating_sub(MARKS.len()),
            ));
            let _ = write!(out, "\x1b[{cols}D\x1b[B");
        }
        out + "\x1b[39m"
    }

    fn crc(data: &[u8]) -> u32 {
        !data.iter().fold(!0, |crc, &b| {
            (0..8).fold(crc ^ u32::from(b), |c, _| {
                (c >> 1) ^ (0xedb88320 & (c & 1).wrapping_neg())
            })
        })
    }

    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let body = [&name[..], data].concat();
        let length = (data.len() as u32).to_be_bytes();
        [&length[..], &body, &crc(&body).to_be_bytes()].concat()
    }

    /// 圧縮せずに包んだ PNG。`rows` は、行ごとのフィルターの番号を含む。
    fn png(size: (u32, u32), depth: u8, color: u8, interlaced: bool, rows: &[u8]) -> Vec<u8> {
        png_with(size, depth, color, interlaced, rows, &[])
    }

    fn png_with(
        (width, height): (u32, u32),
        depth: u8,
        color: u8,
        interlaced: bool,
        rows: &[u8],
        extra: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
        header.extend([depth, color, 0, 0, u8::from(interlaced)]);
        let mut data = vec![0x78, 1];
        let blocks = rows.len().div_ceil(65535).max(1);
        for i in 0..blocks {
            let block = &rows[i * 65535..((i + 1) * 65535).min(rows.len())];
            let n = block.len() as u16;
            data.push(u8::from(i + 1 == blocks));
            data.extend(n.to_le_bytes());
            data.extend((!n).to_le_bytes());
            data.extend(block);
        }
        let (a, b) = rows.iter().fold((1u32, 0u32), |(a, b), &n| {
            let a = (a + u32::from(n)) % 65521;
            (a, (b + a) % 65521)
        });
        data.extend(((b << 16) | a).to_be_bytes());
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend(chunk(b"IHDR", &header));
        out.extend(extra.concat());
        out.extend(chunk(b"IDAT", &data));
        out.extend(chunk(b"IEND", b""));
        out
    }

    /// 1 行ずつ、フィルターなしの印を付ける。
    fn unfiltered(data: &[u8], line: usize) -> Vec<u8> {
        data.chunks(line)
            .flat_map(|row| [&[0], row].concat())
            .collect()
    }

    fn image(keys: &str, data: &[u8]) -> Arc<Image> {
        let mut term = Terminal::new(20, 5, Default::default());
        term.feed(&transmit(&format!("i=1,{keys}"), data));
        term.images()
            .expect("端末が受け取る")
            .find(1, 0)
            .unwrap()
            .0
            .clone()
    }

    fn rgba(width: u32, height: u32, data: &[u8]) -> Arc<Image> {
        image(&format!("f=32,s={width},v={height}"), data)
    }

    fn noise(seed: u64) -> impl FnMut() -> u64 {
        let mut state = seed;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        }
    }

    fn pixels(bitmap: &Bitmap) -> &[[u8; 4]] {
        assert_eq!(
            bitmap.pixels.len(),
            bytes((bitmap.width as u32, bitmap.height as u32))
        );
        bitmap.pixels.as_chunks().0
    }

    fn wake() -> (Wake, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let wake = move || {
            let _ = tx.lock().unwrap().send(());
        };
        (Arc::new(wake), rx)
    }

    #[test]
    fn frames_keep_the_aspect_ratio_and_centre_the_image() {
        let fit = |size: (u32, u32), cells: (u16, u16), cell: (f64, f64)| {
            let data = vec![0; bytes(size)];
            let keys = format!("f=32,s={},v={},c={},r={}", size.0, size.1, cells.0, cells.1);
            let mut term = Terminal::new(20, 5, Default::default());
            term.feed(&transmit(&format!("i=1,{keys}"), &data));
            let (image, place) = term.images().unwrap().find(1, 0).unwrap();
            let fit = Fit::new(image, place, cell, false);
            (fit.size, fit.offset)
        };
        // Claude Code が送る大きさ。横に 3 画素余る。
        assert_eq!(fit((205, 128), (26, 8), (8., 16.)), ((205, 128), (1, 0)));
        // 枠より大きければ縮め、小さければ広げる。
        assert_eq!(fit((400, 100), (10, 10), (8., 16.)), ((80, 20), (0, 70)));
        assert_eq!(fit((10, 10), (10, 10), (8., 16.)), ((80, 80), (0, 40)));
        // 枠の大きさがなければ、画像が入るだけのセルを使う。
        assert_eq!(fit((80, 32), (0, 0), (8., 16.)), ((80, 32), (0, 0)));
        assert_eq!(fit((81, 32), (0, 0), (8., 16.)), ((81, 32), (3, 0)));
        assert_eq!(fit((80, 32), (20, 0), (8., 16.)), ((160, 64), (0, 0)));
        assert_eq!(fit((80, 32), (0, 1), (8., 16.)), ((40, 16), (0, 0)));
        // 端数のある倍率でも、ちょうど入る画像の枠を 1 セル広げない。
        let scale = f64::from(1.15_f32);
        assert_eq!(
            fit((92, 184), (0, 0), (8. * scale, 16. * scale)),
            ((92, 184), (0, 0))
        );
        assert_eq!(fit((1, 256), (1, 1), (8., 16.)), ((1, 16), (3, 0)));
    }

    /// 同じ計算を実数で行う。
    fn reference(data: &[u8], (w, h): (usize, usize), (tw, th): (usize, usize)) -> Vec<[f64; 4]> {
        let weights = |from: usize, to: usize, i: usize| -> Vec<(usize, f64)> {
            let ratio = from as f64 / to as f64;
            if to < from {
                let (start, end) = (i as f64 * ratio, (i + 1) as f64 * ratio);
                (0..from)
                    .map(|j| {
                        (
                            j,
                            (end.min(j as f64 + 1.) - start.max(j as f64)).max(0.) / ratio,
                        )
                    })
                    .collect()
            } else {
                let at = ((i as f64 + 0.5) * ratio - 0.5).clamp(0., from as f64 - 1.);
                let left = at.floor();
                let right = (left as usize + 1).min(from - 1);
                vec![(left as usize, 1. - (at - left)), (right, at - left)]
            }
        };
        let source: Vec<_> = data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&px| premultiply(px).map(f64::from))
            .collect();
        let mut out = Vec::new();
        for y in 0..th {
            let rows = weights(h, th, y);
            for x in 0..tw {
                let mut sum = [0.; 4];
                for &(j, a) in &rows {
                    for &(i, b) in &weights(w, tw, x) {
                        for (sum, value) in sum.iter_mut().zip(source[j * w + i]) {
                            *sum += a * b * value;
                        }
                    }
                }
                out.push(sum);
            }
        }
        out
    }

    #[test]
    fn resizing_matches_the_same_calculation_in_real_numbers() {
        let mut next = noise(0x9e37);
        for (from, to) in [
            ((7, 5), (7, 5)),
            ((8, 6), (4, 3)),
            ((7, 5), (3, 2)),
            ((13, 9), (12, 8)),
            ((5, 4), (17, 13)),
            ((9, 9), (9, 4)),
            ((9, 9), (20, 9)),
            ((6, 30), (11, 7)),
            ((1, 1), (5, 6)),
            ((40, 1), (3, 1)),
            ((1, 33), (1, 2)),
        ] {
            let size = |(w, h): (usize, usize)| (w as u32, h as u32);
            let data: Vec<u8> = (0..from.0 * from.1 * 4).map(|_| next() as u8).collect();
            let image = rgba(from.0 as u32, from.1 as u32, &data);
            let bitmap = render(&image, size(to)).unwrap();
            assert!(!bitmap.opaque || from == (1, 1));
            for (got, want) in pixels(&bitmap).iter().zip(reference(&data, from, to)) {
                for (got, want) in got.iter().zip(want) {
                    assert!((f64::from(*got) - want).abs() < 1.01, "{from:?} → {to:?}");
                }
                // 掛けた後の色がアルファを超えると、合成したときに色があふれる。
                assert!(got[..3].iter().all(|c| c <= &got[3]), "{got:?}");
            }
        }
        // 大きさの同じ画像は、色を変えずに写す。
        let data = [10, 20, 30, 255, 40, 50, 60, 0, 200, 100, 0, 128];
        let bitmap = render(&rgba(3, 1, &data), (3, 1)).unwrap();
        assert_eq!(
            pixels(&bitmap),
            [[30, 20, 10, 255], [0; 4], [0, 50, 100, 128]]
        );
        // 計算の途中の値が最も大きくなる形でも、あふれない。
        let white = vec![255; 10_000 * 4];
        for (image, size) in [
            (rgba(10_000, 1, &white), (9_999, 1)),
            (rgba(1, 10_000, &white), (1, 9_999)),
            (rgba(2, 1, &white[..8]), (MAX_SIDE, 1)),
            (rgba(1, 2, &white[..8]), (1, MAX_SIDE)),
        ] {
            let bitmap = render(&image, size).unwrap();
            assert!(bitmap.opaque && bitmap.pixels.iter().all(|&n| n == 255));
        }
    }

    #[test]
    fn every_png_format_becomes_the_same_pixels() {
        let draw = |data: &[u8], size| render(&image("f=100", data), size).unwrap();
        let size = (2, 2);
        let line = |n| move |data: &[u8]| unfiltered(data, n);
        let gray = [[7; 3], [80; 3], [160; 3], [255; 3]].map(|[b, g, r]| [b, g, r, 255]);
        let check = |data: Vec<u8>, want: &[[u8; 4]]| {
            let bitmap = draw(&data, size);
            assert_eq!(pixels(&bitmap), want);
            assert_eq!(bitmap.opaque, want.iter().all(|px| px[3] == 255));
        };
        check(png(size, 8, 0, false, &line(2)(&[7, 80, 160, 255])), &gray);
        check(
            png(
                size,
                16,
                0,
                false,
                &line(4)(&[7, 7, 80, 80, 160, 160, 255, 255]),
            ),
            &gray,
        );
        check(
            png(
                size,
                8,
                4,
                false,
                &line(4)(&[7, 255, 80, 255, 160, 0, 255, 255]),
            ),
            &[gray[0], gray[1], [0; 4], gray[3]],
        );
        let rgb = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let bgr = [
            [3, 2, 1, 255],
            [6, 5, 4, 255],
            [9, 8, 7, 255],
            [12, 11, 10, 255],
        ];
        check(png(size, 8, 2, false, &line(6)(&rgb)), &bgr);
        // 透明な色の指定と、色の表に付けた透明度。
        let clear = chunk(b"tRNS", &[0, 4, 0, 5, 0, 6]);
        check(
            png_with(size, 8, 2, false, &line(6)(&rgb), &[clear]),
            &[bgr[0], [0; 4], bgr[2], bgr[3]],
        );
        let palette = [chunk(b"PLTE", &rgb), chunk(b"tRNS", &[255, 0])];
        check(
            png_with(
                size,
                2,
                3,
                false,
                &line(1)(&[0b0001_0000, 0b1011_0000]),
                &palette,
            ),
            &[bgr[0], [0; 4], bgr[2], bgr[3]],
        );
        // 1 ビットの白黒。
        check(
            png(size, 1, 0, false, &line(1)(&[0b0100_0000, 0b1000_0000])),
            &[[0, 0, 0, 255], [255; 4], [255; 4], [0, 0, 0, 255]],
        );
    }

    /// Adam7 の順に並べ直す。
    fn interlace(data: &[u8], (width, height): (usize, usize), pixel: usize) -> Vec<u8> {
        let passes = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let mut out = Vec::new();
        for (left, top, dx, dy) in passes {
            for y in (top..height).step_by(dy) {
                if left < width {
                    out.push(0);
                }
                for x in (left..width).step_by(dx) {
                    out.extend(&data[(y * width + x) * pixel..][..pixel]);
                }
            }
        }
        out
    }

    #[test]
    fn interlaced_png_is_put_in_order_before_resizing() {
        let mut next = noise(77);
        for size in [(1, 1), (5, 3), (13, 11)] {
            let data: Vec<u8> = (0..size.0 * size.1 * 3).map(|_| next() as u8).collect();
            let of = |interlaced, rows: &[u8]| {
                image(
                    "f=100",
                    &png((size.0 as u32, size.1 as u32), 8, 2, interlaced, rows),
                )
            };
            let plain = of(false, &unfiltered(&data, size.0 * 3));
            let woven = of(true, &interlace(&data, size, 3));
            for to in [(size.0 as u32, size.1 as u32), (4, 4), (20, 9)] {
                let [a, b] = [&plain, &woven].map(|image| render(image, to).unwrap());
                assert!(a.pixels == b.pixels, "{size:?} → {to:?}");
            }
        }
    }

    #[test]
    fn broken_png_fails_without_partial_pixels() {
        let rows = unfiltered(&[9; 60], 15);
        let good = png((5, 4), 8, 2, false, &rows);
        assert!(render(&image("f=100", &good), (5, 4)).is_some());
        for end in [33, 40, 60, good.len() - 20] {
            assert!(
                render(&image("f=100", &good[..end]), (5, 4)).is_none(),
                "{end}"
            );
        }
        // 行が足りない。
        assert!(
            render(
                &image("f=100", &png((5, 4), 8, 2, false, &rows[..40])),
                (5, 4)
            )
            .is_none()
        );
        // 途中の 1 バイトを変えると、検査に通らない。
        let mut broken = good.clone();
        broken[50] ^= 1;
        assert!(render(&image("f=100", &broken), (5, 4)).is_none());
        // 色の種類とビット数の組み合わせが正しくない。
        assert!(render(&image("f=100", &png((5, 4), 3, 2, false, &rows)), (5, 4)).is_none());
        // どこを壊しても、結果は画素か失敗のどちらかになる。
        let mut next = noise(3);
        for _ in 0..500 {
            let mut data = good.clone();
            for _ in 0..1 + next() % 4 {
                let at = 33 + next() as usize % (data.len() - 33);
                data[at] = next() as u8;
            }
            if let Some(bitmap) = render(&image("f=100", &data), (7, 3)) {
                assert_eq!(pixels(&bitmap).len(), 21);
            }
        }
    }

    #[test]
    fn small_images_are_ready_at_once_and_large_ones_arrive_later() {
        let (wake, woken) = wake();
        let mut cache = Cache::default();
        assert!(cache.is_empty() && !cache.collect());
        cache.begin();
        let small = rgba(4, 4, &[255; 64]);
        assert!(cache.get(&small, (8, 8), &wake).is_some());
        assert_eq!(cache.waiting(), 0);

        let large = rgba(800, 600, &vec![200; 800 * 600 * 4]);
        for _ in 0..3 {
            assert!(cache.get(&large, (400, 300), &wake).is_none());
        }
        // 頼むのは 1 回だけ。
        assert_eq!(cache.waiting(), 1);
        woken.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(cache.collect());
        assert!(!cache.collect());
        assert_eq!(cache.waiting(), 0);
        let bitmap = cache.get(&large, (400, 300), &wake).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (400, 300));

        // 前のスレッドが終わった後でも、続けて頼める。壊れた画像では描き直さない。
        let mut data = png(
            (600, 600),
            8,
            2,
            false,
            &unfiltered(&vec![1; 600 * 600 * 3], 1800),
        );
        data.truncate(500_000);
        let broken = image("f=100", &data);
        assert!(cache.get(&broken, (10, 10), &wake).is_none());
        woken.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(!cache.collect());
        assert_eq!(cache.waiting(), 0);
        assert!(cache.get(&broken, (10, 10), &wake).is_none());
        assert_eq!(cache.waiting(), 0);
        assert!(woken.try_recv().is_err());
    }

    #[test]
    fn a_burst_of_small_images_does_not_stall_one_frame() {
        let (wake, woken) = wake();
        let mut cache = Cache::default();
        cache.begin();
        let images: Vec<_> = (0..40)
            .map(|n| rgba(128, 128, &[n; 128 * 128 * 4]))
            .collect();
        let ready = images
            .iter()
            .filter(|image| cache.get(image, (128, 128), &wake).is_some())
            .count();
        assert!((1..=8).contains(&ready), "{ready}");
        while cache.waiting() > 0 {
            woken.recv_timeout(Duration::from_secs(30)).unwrap();
            cache.collect();
        }
        cache.begin();
        assert!(
            images
                .iter()
                .all(|image| cache.get(image, (128, 128), &wake).is_some())
        );
    }

    #[test]
    fn unseen_pixels_are_released_and_dead_images_first() {
        let (wake, _woken) = wake();
        let mut cache = Cache::default();
        let images: Vec<_> = (0..12).map(|n| rgba(1, 1, &[n; 4])).collect();
        // 1 枚 4 MiB。1 枚ずつ画面に出して、次へ移る。
        let size = (1024, 1024);
        let bitmap = render(&images[0], size).map(Arc::new).unwrap();
        for image in &images {
            cache.begin();
            cache.slots.push(Slot {
                key: Key {
                    serial: image.serial(),
                    size,
                },
                image: Arc::downgrade(image),
                state: State::Ready(bitmap.clone()),
                drawn: cache.pass,
            });
            cache.trim();
            assert!(cache.bytes() <= MAX_HIDDEN_BYTES + bytes(size));
        }
        assert_eq!(cache.slots.len(), 5);
        // 新しいものから残す。
        cache.begin();
        assert!(cache.get(&images[8], size, &wake).is_some());
        cache.trim();
        assert_eq!(cache.slots.len(), 5);
        drop(images);
        cache.trim_unseen();
        assert!(cache.is_empty());
    }

    #[test]
    fn pixels_kept_for_other_rows_survive_a_partial_paint() {
        let (wake, _woken) = wake();
        let mut cache = Cache::default();
        let images: Vec<_> = (0..7).map(|n| rgba(1, 1, &[n; 4])).collect();
        // 1 枚 4 MiB。
        let size = (1024, 1024);
        let bitmap = render(&images[0], size).map(Arc::new).unwrap();
        cache.begin();
        cache.slots.extend(images.iter().map(|image| Slot {
            key: Key {
                serial: image.serial(),
                size,
            },
            image: Arc::downgrade(image),
            state: State::Ready(bitmap.clone()),
            drawn: cache.pass,
        }));
        assert!(!cache.crowded());
        // 1 枚だけを描いた。ほかの 6 枚は 24 MiB ある。
        cache.begin();
        assert!(cache.get(&images[6], size, &wake).is_some());
        assert!(cache.crowded());
        // ほかの行に見えている 1 枚を残し、見えない分を 16 MiB まで減らす。
        cache.keep(&images[0], size);
        assert!(cache.crowded());
        cache.keep(&images[0], (1, 1));
        cache.trim();
        assert!(!cache.crowded());
        assert_eq!(cache.slots.len(), 6);
        assert!(
            cache
                .slots
                .iter()
                .any(|s| s.key.serial == images[0].serial())
        );
    }

    #[test]
    fn one_frame_never_exceeds_the_pixel_limit() {
        let (wake, _woken) = wake();
        let mut cache = Cache::default();
        let images: Vec<_> = (0..6).map(|n| rgba(1, 1, &[n; 4])).collect();
        let size = (2048, 2048);
        for _ in 0..3 {
            cache.begin();
            for image in &images {
                cache.get(image, size, &wake);
            }
            // 入らない画像を頼んでは捨てることを、描くたびに繰り返さない。
            assert_eq!(cache.slots.len(), 4);
            assert_eq!(cache.bytes(), MAX_BYTES);
            assert!(cache.waiting() <= 4);
        }
        assert!(cache.get(&images[0], (MAX_SIDE + 1, 1), &wake).is_none());
        // 一部だけを描く回でも、前に描いたものを捨てて場所を空ける。
        cache.begin();
        cache.get(&images[5], size, &wake);
        assert_eq!(cache.slots.len(), 4);
        assert_eq!(
            cache.slots.iter().filter(|s| s.drawn == cache.pass).count(),
            1
        );
        // 壊れていると分かった画像の分は、別の画像に使える。
        cache.slots[0].state = State::Failed;
        assert_eq!(cache.bytes(), MAX_BYTES - bytes(size));
        cache.begin();
        cache.trim();
        assert!(cache.bytes() <= MAX_HIDDEN_BYTES);
    }

    #[test]
    fn the_total_limit_discards_the_oldest_image_of_any_tab() {
        let mut terms: Vec<_> = (0..3)
            .map(|_| Terminal::new(20, 5, Default::default()))
            .collect();
        let data = vec![1; 16 * 1024 * 1024];
        let mut sent = Vec::new();
        for id in 1..=4 {
            for (n, term) in terms.iter_mut().enumerate() {
                term.feed(&transmit(&format!("i={id},f=32,s=2048,v=2048"), &data));
                sent.push((n, id));
            }
            limit_total(&mut terms.iter_mut().collect::<Vec<_>>());
            let total: usize = terms.iter().map(|t| t.image_bytes()).sum();
            assert_eq!(total, (sent.len() * data.len()).min(MAX_STORED_BYTES));
        }
        let kept: Vec<_> = sent
            .iter()
            .copied()
            .filter(|&(n, id)| terms[n].images().is_some_and(|i| i.find(id, 0).is_some()))
            .collect();
        assert_eq!(kept, sent[4..]);

        // 受け取りかけのデータだけで超えたときも、必ず上限に戻す。
        let mut terms: Vec<_> = (0..5)
            .map(|_| Terminal::new(20, 5, Default::default()))
            .collect();
        let part = base64(&vec![0; 30 * 1024 * 1024]);
        for term in &mut terms {
            term.feed(format!("\x1b_Ga=T,U=1,i=1,f=100,m=1;{part}\x1b\\").as_bytes());
        }
        limit_total(&mut terms.iter_mut().collect::<Vec<_>>());
        let total: usize = terms.iter().map(|t| t.image_bytes()).sum();
        assert!(total > 0 && total <= MAX_STORED_BYTES);
    }
}
