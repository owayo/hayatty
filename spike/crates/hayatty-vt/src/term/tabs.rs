//! HT、CHT、CBT で同じ位置表を使う。桁番号は 0 始まり。
use super::MAX_COLS;

const WORDS: usize = MAX_COLS.div_ceil(64);
const EVERY_EIGHT: u64 = 0x0101_0101_0101_0101;

#[derive(Default)]
pub(super) struct TabStops(Option<Box<Custom>>);

// 全解除後や位置がまばらなときも空の区間を 1 語ずつ走査しない。
struct Custom {
    words: [u64; WORDS],
    occupied: u64,
}

const _: () = assert!(WORDS <= 64);

impl TabStops {
    // 幅を狭めた間も、画面外の指定を残す。全解除後に幅を広げても既定位置は復活しない。
    pub(super) fn set(&mut self, col: usize, enabled: bool) {
        if col == 0 || (self.0.is_none() && enabled == col.is_multiple_of(8)) {
            return;
        }
        let table = self.0.get_or_insert_with(|| {
            Box::new(Custom {
                words: [EVERY_EIGHT; WORDS],
                occupied: u64::MAX >> (64 - WORDS),
            })
        });
        let i = col / 64;
        let bit = 1 << (col % 64);
        if enabled {
            table.words[i] |= bit;
            table.occupied |= 1 << i;
        } else {
            table.words[i] &= !bit;
            if table.words[i] == 0 {
                table.occupied &= !(1 << i);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        match &mut self.0 {
            None => {
                self.0 = Some(Box::new(Custom {
                    words: [0; WORDS],
                    occupied: 0,
                }))
            }
            Some(table) => {
                table.words.fill(0);
                table.occupied = 0;
            }
        }
    }

    #[inline]
    pub(super) fn forward(&self, col: usize, last: usize, n: usize) -> usize {
        let Some(table) = &self.0 else {
            return ((col / 8 + n) * 8).min(last);
        };
        let mut pos = col;
        for _ in 0..n {
            if pos >= last {
                break;
            }
            pos += 1;
            let mut i = pos / 64;
            let mut bits = table.words[i] & (u64::MAX << (pos % 64));
            if bits == 0 {
                let after = table.occupied & !(u64::MAX >> (63 - i));
                if after == 0 {
                    return last;
                }
                i = after.trailing_zeros() as usize;
                bits = table.words[i];
            }
            pos = (i * 64 + bits.trailing_zeros() as usize).min(last);
        }
        pos
    }

    pub(super) fn backward(&self, col: usize, n: usize) -> usize {
        let Some(table) = &self.0 else {
            return col.div_ceil(8).saturating_sub(n) * 8;
        };
        let mut pos = col;
        for _ in 0..n {
            if pos == 0 {
                break;
            }
            pos -= 1;
            let mut i = pos / 64;
            let mut bits = table.words[i] & (u64::MAX >> (63 - pos % 64));
            if bits == 0 {
                let before = table.occupied & ((1u64 << i) - 1);
                if before == 0 {
                    return 0;
                }
                i = 63 - before.leading_zeros() as usize;
                bits = table.words[i];
            }
            pos = i * 64 + 63 - bits.leading_zeros() as usize;
        }
        pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_and_dense_stops_match_column_search() {
        let mut stops = TabStops::default();
        let mut reference: Vec<_> = (8..MAX_COLS).step_by(8).collect();
        for clear in [false, true] {
            if clear {
                stops.clear();
                reference.clear();
            }
            for col in [1, 8, 63, 64, 127, 128, MAX_COLS - 1] {
                stops.set(col, true);
                reference.push(col);
            }
            reference.sort_unstable();
            reference.dedup();
            for col in [8, 64, 128] {
                stops.set(col, false);
                reference.retain(|&x| x != col);
            }
            for col in 0..MAX_COLS {
                let next = reference.partition_point(|&p| p <= col);
                let prior = reference.partition_point(|&p| p < col);
                for n in [1, 3, MAX_COLS] {
                    let forward = reference.get(next + n - 1).copied().unwrap_or(MAX_COLS - 1);
                    let backward = prior.checked_sub(n).map_or(0, |i| reference[i]);
                    assert_eq!(stops.forward(col, MAX_COLS - 1, n), forward);
                    assert_eq!(stops.backward(col, n), backward);
                }
            }
        }
    }

    #[test]
    fn default_and_reset_need_no_heap_table() {
        let mut t = super::super::Terminal::new(MAX_COLS, 1, Default::default());
        t.feed(b"\t\x1bH\x1b[4G\x1b[g");
        assert!(t.tabs.0.is_none());
        t.feed(b"\x1bH");
        assert_eq!(size_of_val(t.tabs.0.as_deref().unwrap()), MAX_COLS / 8 + 8);
        t.feed(b"\x1b[?5W");
        assert!(t.tabs.0.is_none());
        t.feed(b"\x1b[3g\x1bc");
        assert!(t.tabs.0.is_none());
    }
}
