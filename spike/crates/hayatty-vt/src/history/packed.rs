//! 圧縮したブロックを、端末ごとに 1 本の記録へ書き足して持つ。
//!
//! 記録は、同じ大きさの塊に分けて確保する。ブロックは前から詰めて書き、塊の境目もまたぐ。書いた所は
//! 書き換えない。どの塊も 1 つの端末だけが使うので、端末を閉じれば全部が空く。大きさは出力の種類で
//! 変わらないので、捨てた塊の場所は、次の出力が使う（ADR-123）。

use std::collections::VecDeque;
use std::ops::Range;

/// 塊の大きさ。Windows のヒープは 16 KiB 以下の確保を区画にまとめ、中が全部空くまで OS に返さない。
/// それより十分に大きくする。
const CHUNK_BYTES: usize = 64 * 1024;
/// 上限やブロックを小さくした設定で使う、塊の大きさの下限。
const MIN_CHUNK_BYTES: usize = 256;

/// 記録に書いたブロック 1 つの場所。
#[derive(Clone, Copy, Debug)]
pub(super) struct PackedRef {
    start: u64,
    len: u32,
    /// 圧縮する前の長さ。
    pub(super) plain_len: u32,
}

struct Chunk {
    /// 長さは、書き終えた所までである。捨てたブロックの跡も含む。
    data: Vec<u8>,
    /// この塊に触れている、残っているブロックの数。
    blocks: u32,
}

/// 1 つの履歴の、圧縮したブロックの置き場所。
pub(super) struct PackedLog {
    /// 塊 1 つに書くバイト数。2 の累乗。確保量がこれより小さい塊も、位置はこの大きさで数える。
    chunk_bytes: usize,
    /// `chunks[0]` の通し番号。
    first: u64,
    /// 両端は必ず塊で、最後の塊のほかは末尾まで書いてある。
    ///
    /// 圧縮の結果は、ブロックの順に届くとは限らない。後まで残るブロックが先に書かれていると、
    /// 途中の塊が先に空く。空きの数は、そのとき圧縮を待っていたブロックの数を超えない。
    chunks: VecDeque<Option<Chunk>>,
    allocated: usize,
    stored: usize,
    /// 残っているブロックの、圧縮する前の長さの合計。
    plain: usize,
    /// 出力が止まった後か。次のブロックが閉じるまで続く。
    settled: bool,
}

impl PackedLog {
    pub(super) fn new(budget_bytes: usize, block_bytes: usize) -> Self {
        // 使い切っていない塊が上限の多くを占めると、残せる行が減る。ブロックを小さくした設定では、
        // 1 個捨てたときに空く割合が変わらないように、塊も小さくする。
        let size = CHUNK_BYTES
            .min(budget_bytes / 32)
            .min(block_bytes)
            .max(MIN_CHUNK_BYTES);
        PackedLog {
            chunk_bytes: 1 << size.ilog2(),
            first: 0,
            chunks: VecDeque::new(),
            allocated: 0,
            stored: 0,
            plain: 0,
            settled: false,
        }
    }

    /// 塊に確保しているバイト数。
    pub(super) fn allocated_bytes(&self) -> usize {
        self.allocated
    }

    /// 残っているブロックの、圧縮後の長さの合計。塊の余りと、捨てたブロックの跡は含まない。
    pub(super) fn stored_bytes(&self) -> usize {
        self.stored
    }

    /// 圧縮して空いた量。塊の余りと、捨てたブロックの跡の分だけ小さく見積もる。
    pub(super) fn saved_bytes(&self) -> usize {
        self.plain.saturating_sub(self.allocated)
    }

    /// 塊の一覧に確保しているバイト数。
    pub(super) fn index_bytes(&self) -> usize {
        self.chunks.capacity() * size_of::<Option<Chunk>>()
    }

    /// ブロック 1 つを書き足す。入りきらない分は、次の塊へ続ける。
    pub(super) fn push(&mut self, bytes: &[u8], plain_len: u32) -> PackedRef {
        debug_assert!(!bytes.is_empty(), "LZ4 の出力は空にならない");
        let start = self.end();
        let mut rest = bytes;
        while !rest.is_empty() {
            let used = (self.end() % self.chunk_bytes as u64) as usize;
            let (part, later) = rest.split_at(rest.len().min(self.chunk_bytes - used));
            let capacity = self.capacity_for(used, part.len());
            if used == 0 {
                self.chunks.push_back(Some(Chunk {
                    data: Vec::new(),
                    blocks: 0,
                }));
            }
            let last = self.chunks.back_mut().and_then(Option::as_mut);
            let last = last.expect("最後は必ず塊である");
            let before = last.data.capacity();
            if before < used + part.len() {
                last.data = moved(&last.data, capacity);
                self.allocated += last.data.capacity() - before;
            }
            last.data.extend_from_slice(part);
            last.blocks += 1;
            rest = later;
        }
        self.stored += bytes.len();
        self.plain += plain_len as usize;
        PackedRef {
            start,
            len: bytes.len() as u32,
            plain_len,
        }
    }

    /// `used` バイトまで書いた塊に、`more` バイトを足すときの確保量。
    fn capacity_for(&self, used: usize, more: usize) -> usize {
        let full = self.chunk_bytes;
        if used > 0 || self.settled {
            // 縮めた塊に足すときと、出力が止まった後に残りの結果が届いたとき。要る分だけにすれば、
            // 次に止まったときに縮め直さずに済む。
            (used + more).next_multiple_of(full / 8)
        } else if self.chunks.is_empty() && more <= full / 2 {
            // 履歴の短い端末には、塊の全体を確保しない。
            full / 2
        } else {
            full
        }
    }

    /// 次に書く位置。
    fn end(&self) -> u64 {
        let size = self.chunk_bytes as u64;
        match self.chunks.back() {
            Some(Some(last)) => {
                (self.first + self.chunks.len() as u64 - 1) * size + last.data.len() as u64
            }
            _ => self.first * size,
        }
    }

    /// ブロックが触れている塊の、一覧の中の位置。
    fn span(&self, at: &PackedRef) -> Range<usize> {
        let size = self.chunk_bytes as u64;
        let end = (at.start + u64::from(at.len)).div_ceil(size);
        (at.start / size - self.first) as usize..(end - self.first) as usize
    }

    /// ブロックのバイト列を、塊の境目で分けて、前から順に返す。
    pub(super) fn pieces(&self, at: &PackedRef) -> impl Iterator<Item = &[u8]> {
        let size = self.chunk_bytes;
        let mut from = (at.start % size as u64) as usize;
        let mut left = at.len as usize;
        // ブロックが残っている塊は手放さないので、空きには当たらない。
        let chunks = self.chunks.range(self.span(at)).flatten();
        chunks.map(move |chunk| {
            let piece = &chunk.data[from..size.min(from + left)];
            from = 0;
            left -= piece.len();
            piece
        })
    }

    /// ひと続きのバイト列として読む。1 つの塊に収まっていれば、写さずに返す。またいでいれば、
    /// `buf` の先頭につなげて返す。`buf` は使い回せるように、足りないときだけ伸ばす。
    pub(super) fn read<'a>(&'a self, at: &PackedRef, buf: &'a mut Vec<u8>) -> &'a [u8] {
        let len = at.len as usize;
        let mut pieces = self.pieces(at).peekable();
        if let Some(whole) = pieces.next_if(|piece| piece.len() == len) {
            return whole;
        }
        if buf.len() < len {
            buf.resize(len, 0);
        }
        let mut to = 0;
        for piece in pieces {
            buf[to..to + piece.len()].copy_from_slice(piece);
            to += piece.len();
        }
        &buf[..len]
    }

    /// ブロック 1 つを捨てる。残っているブロックが無くなった塊は、すぐに手放す。
    pub(super) fn release(&mut self, at: PackedRef) {
        self.stored -= at.len as usize;
        self.plain -= at.plain_len as usize;
        for i in self.span(&at) {
            let entry = &mut self.chunks[i];
            if let Some(chunk) = entry {
                chunk.blocks -= 1;
                if chunk.blocks == 0 {
                    self.allocated -= chunk.data.capacity();
                    *entry = None;
                }
            }
        }
        while let Some(None) = self.chunks.front() {
            self.chunks.pop_front();
            self.first += 1;
        }
        // 書きかけの塊が空いたら、次は新しい塊の先頭から書く。
        while let Some(None) = self.chunks.back() {
            self.chunks.pop_back();
        }
        if self.chunks.capacity() / 4 > self.chunks.len().max(16) {
            self.chunks.shrink_to(self.chunks.len() * 2);
        }
    }

    /// 出力が止まったときに、最後の塊の余りを手放す。
    ///
    /// プロンプトのたびに呼ばれるので、余りが小さければ何もしない。縮めた塊は要る分だけ広げるので、
    /// 1 つの塊を縮めるのは 1 回だけになる。
    pub(super) fn trim(&mut self) {
        self.settled = true;
        if self.chunks.is_empty() {
            self.chunks = VecDeque::new();
        }
        if let Some(Some(last)) = self.chunks.back_mut() {
            let before = last.data.capacity();
            if before - last.data.len() >= self.chunk_bytes / 8 {
                last.data = moved(&last.data, last.data.len());
                self.allocated -= before - last.data.capacity();
            }
        }
    }

    /// 出力がまた続き始めた。次の塊からは、全体を確保する。
    pub(super) fn resume(&mut self) {
        self.settled = false;
    }

    pub(super) fn is_settled(&self) -> bool {
        self.settled
    }
}

/// `capacity` バイトを新しく確保して写す。
///
/// その場で伸び縮みさせると、Windows のヒープは、切り離した残りや隣の空きを確保したままにする。
fn moved(data: &[u8], capacity: usize) -> Vec<u8> {
    let mut new = Vec::with_capacity(capacity);
    new.extend_from_slice(data);
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: usize = MIN_CHUNK_BYTES;

    fn log() -> PackedLog {
        PackedLog::new(usize::MAX, N)
    }

    /// 残っているブロックの場所と、書いたはずの中身。
    type Live = Vec<(PackedRef, Vec<u8>)>;

    fn push(log: &mut PackedLog, live: &mut Live, len: usize) {
        let seed = live.len() + len;
        let bytes: Vec<u8> = (0..len).map(|i| (i * 7 + seed * 31) as u8).collect();
        live.push((log.push(&bytes, len as u32 * 2), bytes));
    }

    /// 塊が空いている所は `.`、使っている所はブロックの数で表す。
    fn counts(log: &PackedLog) -> String {
        let count = |c: &Option<Chunk>| c.as_ref().map_or(".".into(), |c| c.blocks.to_string());
        log.chunks.iter().map(count).collect()
    }

    fn capacities(log: &PackedLog) -> Vec<usize> {
        let chunks = log.chunks.iter().flatten();
        chunks.map(|c| c.data.capacity()).collect()
    }

    /// 中身と数えた値が、残っているブロックと合っていること。
    fn check(log: &PackedLog, live: &Live) {
        // もっと長い中身が残っているバッファを使い回しても、今の中身だけを返す。
        let mut buf = vec![0xFF; 6 * N];
        let mut touching = vec![0; log.chunks.len()];
        for (at, bytes) in live {
            assert_eq!(log.read(at, &mut buf), bytes);
            assert_eq!(log.pieces(at).collect::<Vec<_>>().concat(), *bytes);
            assert_eq!(at.plain_len as usize, bytes.len() * 2);
            log.span(at).for_each(|i| touching[i] += 1);
        }
        assert_eq!(buf.len(), 6 * N);
        let blocks = |c: &Option<Chunk>| c.as_ref().map_or(0, |c| c.blocks);
        // ブロックが触れていない塊は残っていない。
        assert_eq!(
            log.chunks.iter().map(blocks).collect::<Vec<_>>(),
            touching,
            "{}",
            counts(log)
        );
        assert_eq!(log.allocated_bytes(), capacities(log).iter().sum::<usize>());
        let stored = live.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
        assert_eq!(log.stored_bytes(), stored);
        assert!(log.chunks.front().is_none_or(Option::is_some));
        assert!(log.chunks.back().is_none_or(Option::is_some));
        let written = log.chunks.iter().rev().skip(1).flatten();
        assert!(written.map(|c| c.data.len()).all(|len| len == N));
    }

    #[test]
    fn blocks_of_any_length_read_back_across_chunks() {
        let (mut log, mut live) = (log(), Live::new());
        for len in [1, N - 1, N, 1, N - 1, N + 1, 2 * N, 3 * N + 7, 5, 5 * N] {
            push(&mut log, &mut live, len);
            check(&log, &live);
        }
        // 1 つの塊に収まっていれば、作業用のバッファを使わない。
        for (at, bytes) in &live {
            let mut buf = Vec::new();
            assert_eq!(log.read(at, &mut buf), bytes);
            let joined = if log.span(at).len() > 1 {
                bytes.len()
            } else {
                0
            };
            assert_eq!(buf.len(), joined);
        }
        assert!(live.iter().any(|(at, _)| log.span(at).len() > 5));
        // 書いた順に捨てると、塊も前から順に空く。
        while !live.is_empty() {
            log.release(live.remove(0).0);
            check(&log, &live);
            assert!(!counts(&log).contains('.'));
        }
        assert_eq!((log.allocated_bytes(), log.stored_bytes()), (0, 0));
    }

    #[test]
    fn a_chunk_between_live_ones_is_freed_at_once() {
        // 圧縮の結果が 3、4、1、2、5、6 の順に届き、古いブロックから捨てる。
        let (mut log, mut live) = (log(), Live::new());
        for _ in 0..6 {
            push(&mut log, &mut live, N / 2);
        }
        assert_eq!(counts(&log), "222");
        log.release(live.remove(2).0);
        check(&log, &live);
        assert_eq!(counts(&log), "212");
        log.release(live.remove(2).0);
        check(&log, &live);
        assert_eq!(counts(&log), "2.2");
        assert_eq!(log.allocated_bytes(), 2 * N);
        // 途中が空いていても書き足せる。先頭の塊が空いたら、続く空きも一覧から外す。
        push(&mut log, &mut live, N + 1);
        check(&log, &live);
        assert_eq!(counts(&log), "2.211");
        log.release(live.remove(0).0);
        log.release(live.remove(0).0);
        check(&log, &live);
        assert_eq!(counts(&log), "211");
    }

    #[test]
    fn writing_continues_after_the_newest_chunks_are_freed() {
        // 新しいブロックが先に書かれていると、書きかけの塊のほうが先に空く。
        let (mut log, mut live) = (log(), Live::new());
        push(&mut log, &mut live, N);
        for len in [N / 4, 2 * N + 3, N / 4, N] {
            push(&mut log, &mut live, len);
            log.release(live.pop().unwrap().0);
            check(&log, &live);
            assert_eq!(counts(&log), "1");
        }
        // 全部を捨てた後も、続きから書ける。
        log.release(live.pop().unwrap().0);
        check(&log, &live);
        assert!(log.chunks.is_empty());
        for _ in 0..9 {
            push(&mut log, &mut live, N / 3);
        }
        check(&log, &live);
        assert_eq!(counts(&log), "443");
    }

    #[test]
    fn trim_keeps_everything_written_and_shrinks_a_chunk_once() {
        let step = N / 8;
        let (mut log, mut live) = (log(), Live::new());
        for len in [N, N / 4, N / 4] {
            push(&mut log, &mut live, len);
        }
        assert_eq!(capacities(&log), [N, N]);
        // 前のほうに捨てたブロックの跡があっても、書いた所までは残す。
        log.release(live.remove(1).0);
        log.trim();
        check(&log, &live);
        assert_eq!(capacities(&log), [N, N / 2]);
        // その後は要る分だけ広げるので、次に止まったときに縮め直さない。
        for more in [1, step, step - 1] {
            push(&mut log, &mut live, more);
            let grown = capacities(&log);
            let written = log.chunks.back().unwrap().as_ref().unwrap().data.len();
            assert_eq!(grown, [N, written.next_multiple_of(step)]);
            log.trim();
            check(&log, &live);
            assert_eq!(capacities(&log), grown);
        }
        // 止まっている間に届いた結果は、新しい塊も要る分だけにする。出力が続けば、全体を確保する。
        push(&mut log, &mut live, N / 4 + 1);
        assert_eq!(capacities(&log), [N, N, step]);
        log.resume();
        push(&mut log, &mut live, N);
        assert_eq!(capacities(&log), [N, N, N, N]);
        check(&log, &live);
        // 余りが小さければ、縮めない。
        push(&mut log, &mut live, N - step);
        log.trim();
        check(&log, &live);
        assert_eq!(capacities(&log), [N; 4]);
    }

    #[test]
    fn a_short_history_starts_small_and_an_empty_one_holds_nothing() {
        for (first, more, grown) in [(1, N / 2, 5 * N / 8), (N / 2, 1, 5 * N / 8), (N, 1, N)] {
            let (mut log, mut live) = (log(), Live::new());
            assert_eq!((log.allocated_bytes(), log.index_bytes()), (0, 0));
            push(&mut log, &mut live, first);
            assert_eq!(capacities(&log), [if first > N / 2 { N } else { N / 2 }]);
            push(&mut log, &mut live, more);
            assert_eq!(capacities(&log)[0], grown);
            check(&log, &live);
            live.drain(..).for_each(|(at, _)| log.release(at));
            log.trim();
            check(&log, &live);
            assert_eq!((log.allocated_bytes(), log.index_bytes()), (0, 0));
        }
    }

    #[test]
    fn chunks_fit_the_limits_of_the_history() {
        let size = |budget, block| PackedLog::new(budget, block).chunk_bytes;
        let (kib, mib) = (1 << 10, 1 << 20);
        assert_eq!(size(16 * mib, 64 * kib), 64 * kib);
        assert_eq!(size(usize::MAX, 64 * kib), 64 * kib);
        // Windows のヒープが区画にまとめる大きさ（16 KiB）を、アプリの設定の下限でも超える。
        assert_eq!(size(mib, 64 * kib), 32 * kib);
        assert_eq!(size(300 * kib, 64 * kib), 8 * kib);
        assert_eq!(size(16 * mib, 1000), 512);
        assert_eq!(size(0, 0), N);
    }

    #[test]
    fn results_in_any_order_leave_no_chunk_behind() {
        let mut state = 0x5EED_u64;
        let mut below = |n: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as usize % n
        };
        let (mut log, mut live) = (log(), Vec::<(usize, PackedRef, Vec<u8>)>::new());
        // 圧縮を待っているブロックの通し番号。
        let (mut waiting, mut next, mut oldest) = (Vec::new(), 0, 0);
        let mut gaps = 0;
        for step in 0..20_000 {
            while waiting.len() < 12 {
                waiting.push(next);
                next += 1;
            }
            let seq = waiting.swap_remove(below(12));
            let len = 1 + below(if step % 50 == 0 { 4 * N } else { N / 2 });
            let bytes: Vec<u8> = (0..len).map(|i| (i ^ seq) as u8).collect();
            live.push((seq, log.push(&bytes, 0), bytes));
            // 残す数を大きく変えながら、古いブロックから捨てる。
            while next - oldest > 20 + step / 100 % 5 * 40 {
                waiting.retain(|&seq| seq != oldest);
                if let Some(i) = live.iter().position(|(seq, ..)| *seq == oldest) {
                    log.release(live.swap_remove(i).1);
                }
                oldest += 1;
            }
            match below(10) {
                0 => log.trim(),
                1 => log.resume(),
                _ => {}
            }
            let mut buf = Vec::new();
            if let Some((_, at, bytes)) = live.get(below(live.len().max(1))) {
                assert_eq!(log.read(at, &mut buf), bytes);
            }
            let used = log.chunks.iter().flatten().count();
            gaps = gaps.max(log.chunks.len() - used);
            assert!(log.chunks.iter().flatten().all(|c| c.blocks > 0));
            assert_eq!(
                log.allocated_bytes(),
                capacities(&log).iter().sum::<usize>()
            );
        }
        // 途中の塊は先に空くが、空きは圧縮を待つブロックの数だけで決まり、増え続けない。
        assert!((1..=12).contains(&gaps), "{gaps}");
        live.drain(..).for_each(|(_, at, _)| log.release(at));
        assert_eq!((log.allocated_bytes(), log.stored_bytes()), (0, 0));
        assert!(log.chunks.is_empty());
    }
}
