//! 試験で共有する道具。乱数は種を固定するので、失敗は必ず再現できる。
#![allow(dead_code)]

use hayatty_vt::{HistoryConfig, Terminal};

/// SplitMix64。試験の入力を作るための、種を固定できる乱数。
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

    /// 0 以上 n 未満。
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }

    /// lo 以上 hi 以下。
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// 履歴の上限を十分に大きくした端末。ブロックを小さくして、少ない入力でも圧縮まで通す。
pub fn term_with_small_blocks(cols: usize, rows: usize) -> Terminal {
    let cfg = HistoryConfig {
        budget_bytes: 64 * 1024 * 1024,
        block_bytes: 2048,
        keep_raw: 1,
        max_pending: 0,
        cache_blocks: 2,
        spare_blocks: 2,
        ..HistoryConfig::default()
    };
    Terminal::new(cols, rows, cfg)
}

/// 履歴にある論理行の文字列を、古い順に全部集める。開いた行は含めない。
pub fn closed_history_lines(term: &mut Terminal) -> Vec<String> {
    let first = term.history().first_id();
    let end = term
        .history()
        .open_line_id()
        .unwrap_or_else(|| term.history().next_id());
    (first..end)
        .map(|id| term.history_mut().line_text(id).unwrap())
        .collect()
}

const HIRAGANA: &[char] = &[
    'あ', 'い', 'う', 'え', 'お', 'か', 'き', 'く', 'け', 'こ', 'さ', 'し', 'す', 'せ', 'そ', 'た',
    'ち', 'つ', 'て', 'と', 'な', 'に', 'の', 'は', 'ま', 'み', 'も', 'や', 'よ', 'ら', 'り', 'る',
    'れ', 'ろ', 'わ', 'を', 'ん', 'が', 'で', 'っ', 'ゃ', '、', '。',
];
const KATAKANA: &[char] = &[
    'ア', 'イ', 'ウ', 'エ', 'オ', 'カ', 'ク', 'コ', 'サ', 'ス', 'タ', 'ト', 'ド', 'ル', 'ン', 'ー',
];
const KANJI: &[char] = &[
    '日', '本', '語', '端', '末', '履', '歴', '行', '幅', '折', '返', '表', '示', '文', '字', '列',
    '出', '力', '速', '軽', '量', '圧', '縮', '確', '認', '試', '験',
];
const NARROW_NON_ASCII: &[char] = &['é', 'ü', 'α', 'β', '─', '│', '├', '└', 'ｱ', 'ｶ', '±', '…'];
const COMBINING: &[char] = &[
    '\u{0301}', '\u{0308}', '\u{3099}', '\u{309A}', '\u{FE0F}', '\u{200D}',
];
const EMOJI: &[char] = &['😀', '🚀', '🍣', '👍', '🎉'];

/// 表示幅が 1 以上の文字を 1 つ返す。種類は割合で決める。
pub fn random_char(rng: &mut Rng, ascii_percent: usize) -> char {
    if rng.chance(ascii_percent) {
        return (b' ' + rng.below(95) as u8) as char;
    }
    match rng.below(10) {
        0..=3 => *rng.pick(HIRAGANA),
        4..=5 => *rng.pick(KATAKANA),
        6..=7 => *rng.pick(KANJI),
        8 => *rng.pick(NARROW_NON_ASCII),
        _ => *rng.pick(EMOJI),
    }
}

/// 改行を含まない文字列を作る。`combining` が真なら、結合文字なども混ぜる。
pub fn random_text(rng: &mut Rng, chars: usize, ascii_percent: usize, combining: bool) -> String {
    let mut s = String::new();
    for i in 0..chars {
        s.push(random_char(rng, ascii_percent));
        if combining && i > 0 && rng.chance(8) {
            s.push(*rng.pick(COMBINING));
        }
    }
    s
}
