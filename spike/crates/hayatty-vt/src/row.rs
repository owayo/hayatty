//! 画面の 1 行ごとに持つ情報。

use crate::cell::{Cell, WidthKind};

/// 行のうち、文字列として取り出すセルの数を返す。
///
/// 折り返して次の行へ続く行は、右端まで取る（全角文字が入り切らずに空けた 1 セルは除く）。
/// 幅を変えて、行の途中に区切りが来た行は、区切りまでを取る。
/// そうでない行は、最後に書かれたセルまでを取り、右側の何も書かれていないセルは捨てる。
/// 画面からのコピーと、履歴への移動の両方がこの関数を使うので、両者の結果は一致する。
/// 背景色だけがある行末もここでは捨てる。画面の行をそのまま移すときは [`RowMeta::hw`] まで残す。
pub fn row_take_len(cells: &[Cell], meta: &RowMeta) -> usize {
    let cols = cells.len();
    if meta.is_wrapped() {
        if cells.last().is_some_and(|c| c.kind() == WidthKind::WrapPad) {
            cols - 1
        } else {
            cols
        }
    } else if meta.is_split() {
        usize::from(meta.hw).min(cols)
    } else {
        let mut n = usize::from(meta.hw).min(cols);
        while n > 0 && cells[n - 1].is_unwritten() {
            n -= 1;
        }
        n
    }
}

/// 行の印。
pub mod row_flag {
    /// 自動折り返しで次の行へ続いている（ソフトラップ）。
    ///
    /// 折り返しを実行したときに付く。消すのは [`super::RowMeta::cut_wrap`] と、文字を書く経路が使う
    /// [`super::RowMeta::cut_wrap_written`] だけである。
    pub const WRAPPED: u16 = 1 << 0;
    /// 全角文字が右端に入り切らず、最後の 1 セルを空けて折り返した。
    ///
    /// この印があれば、`WRAPPED` もある。右端のセルは、詰め物（`WidthKind::WrapPad`）である。
    pub const WIDE_PAD: u16 = 1 << 1;
    /// 前回の描画から変更があった。
    pub const DIRTY: u16 = 1 << 2;
    /// 全角文字を書いたことがある。上書きのときに、片割れの後始末が要る。
    pub const HAS_WIDE: u16 = 1 << 3;
    /// ASCII 以外の文字を書いたことがある。立っていなければ、行は ASCII だけでできている。
    pub const NON_ASCII: u16 = 1 << 4;
    /// 書記素クラスタの表を持っている。
    pub const HAS_EXTRA: u16 = 1 << 5;
    /// 長すぎる論理行を、この行の後で区切った。文字は改行を挟まずに次の行へ続くが、次の行からは
    /// 新しい論理行として数える。
    ///
    /// 折り返しを実行したときに、`WRAPPED` と一緒に付く。行と一緒に動き、履歴へ移るときも同じ所で
    /// 区切るので、付いた後に行の番号は変わらない。幅を変えて、区切りが行の途中に来たときは、
    /// `WRAPPED` を伴わない。その行の中身は `hw` までである。
    pub const SPLIT: u16 = 1 << 6;
    /// 書き直されても、この行の後では区切らない。画面を送り直してくる相手につないでいるときに、
    /// 次の行へ続いている行に付ける。行が使い回されるまで残る。
    pub(crate) const STAYS_JOINED: u16 = 1 << 7;

    /// 次の行とのつながりを表す印。
    pub(crate) const LINK: u16 = WRAPPED | WIDE_PAD | SPLIT;
    /// 行を消去しても残す印は無い。消去のときは全部を落とす。
    pub const CONTENT: u16 = LINK | HAS_WIDE | NON_ASCII | HAS_EXTRA | STAYS_JOINED;
}

/// 行ごとの情報（6 バイト）。
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct RowMeta {
    /// 中身のあるセルの上限。ここから右は、必ず `Cell::EMPTY` である。
    pub hw: u16,
    /// この行が出力されたときの画面の幅。まだ書かれていなければ 0。
    pub out_width: u16,
    /// `row_flag` の印。
    pub flags: u16,
}

impl RowMeta {
    #[inline]
    pub fn is_wrapped(&self) -> bool {
        self.flags & row_flag::WRAPPED != 0
    }

    /// 長すぎる論理行を、この行の後で区切ったか。
    #[inline]
    pub fn is_split(&self) -> bool {
        self.flags & row_flag::SPLIT != 0
    }

    /// 次の行が、同じ論理行の続きか。論理行の番号を数えるときに使う。
    #[inline]
    pub fn joins_next(&self) -> bool {
        self.flags & (row_flag::WRAPPED | row_flag::SPLIT) == row_flag::WRAPPED
    }

    /// 改行を挟まずに次の行へ続くか。論理行を区切った所も含む。
    #[inline]
    pub fn continues(&self) -> bool {
        self.flags & (row_flag::WRAPPED | row_flag::SPLIT) != 0
    }

    #[inline]
    pub(crate) fn stays_joined(&self) -> bool {
        self.flags & row_flag::STAYS_JOINED != 0
    }

    #[inline]
    pub fn has_wide_pad(&self) -> bool {
        self.flags & row_flag::WIDE_PAD != 0
    }

    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.flags & row_flag::DIRTY != 0
    }

    /// この行と、次の行のつながりを切る。
    ///
    /// 「次の行へ続く印」（`WRAPPED`）は、右端まで書いた続きが次の行にあることを表す。印は、
    /// 折り返しを実行したときに付く。次のどちらかが起きたら、この関数で消す。印を消す所は、
    /// ここだけである。
    ///
    /// - 右端のセルの中身が置き換わった。文字の上書き、行末までの消去、文字の挿入と削除、
    ///   右端にあった全角文字の右半分が空になった場合である
    /// - 行の並びが変わって、下の行が別の行になった。スクロール領域の中だけのスクロールと、
    ///   行の挿入と削除で起きる
    ///
    /// 消した後で実際に折り返せば、印はまた付く。カーソルの移動だけでは、消さない。
    ///
    /// `last` は、この行の右端のセルである。全角文字が入り切らずに空けたセル（詰め物）が残って
    /// いれば、ふつうの空のセルに戻す。詰め物は、次の行へ続く行の右端にだけ置く。
    ///
    /// 右端のセルを書き換えない操作（消去、文字の挿入と削除、行の並びの変更）が使う。文字を書く
    /// 経路は、[`Self::cut_wrap_written`] を使う。
    #[inline(always)]
    pub(crate) fn cut_wrap(&mut self, last: &mut Cell) {
        if self.flags & row_flag::LINK != 0 {
            self.cut_wrap_slow(last);
        }
    }

    /// 印の付いた行は少ないので、判定だけを呼び出し元に残す。
    #[cold]
    #[inline(never)]
    fn cut_wrap_slow(&mut self, last: &mut Cell) {
        if last.kind() == WidthKind::WrapPad {
            *last = Cell::blank(last.style());
        }
        // 下の行は、別の論理行になる。セルが同じでも、コマンドの印は動くことがある。
        self.flags = self.flags & !row_flag::LINK | row_flag::DIRTY;
    }

    /// 右端のセルを書き換えた直後に、この行と次の行のつながりを切る。
    ///
    /// 決まりは [`Self::cut_wrap`] と同じである。違いは、右端のセルを見ないことである。呼び出し元が
    /// 右端のセルを書き換えた後なので、そこに詰め物は残っていない。2 つの印を落とすだけで済む。
    ///
    /// 文字を書く経路（`print_ascii`、`print_three_byte_run`、`print_char`）のためにある。この経路に
    /// 印の判定と関数の呼び出しを置くと、呼び出しをまたいで保つ値が増え、文字を 1 つずつ書く
    /// ループのレジスタの割り当てまで変わる（日本語の入力で 3〜5% 遅くなった）。印を落とすのは、
    /// 行の情報への AND 1 回で、判定も呼び出しも要らない。
    ///
    /// 右端のセルを書き換えていない所から呼んではいけない。詰め物が、印の無い行に残る。
    #[inline(always)]
    pub(crate) fn cut_wrap_written(&mut self) {
        self.flags &= !row_flag::LINK;
    }
}

/// 行ごとの追加の表。結合文字を含むセルの文字列を、1 本のバッファに続けて置く。
/// ほとんどの行は持たない。
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct RowExtra {
    text: String,
    /// それぞれの文字列の終わりの位置。始まりは 1 つ前の終わりである。
    ends: Vec<u32>,
}

impl RowExtra {
    /// 1 セルに結び付ける文字列の長さの上限（バイト）。結合文字を際限なく重ねる入力への備え。
    pub const MAX_CLUSTER_BYTES: usize = 64;

    fn range(&self, index: u32) -> Option<std::ops::Range<usize>> {
        let index = index as usize;
        let end = *self.ends.get(index)?;
        let start = index.checked_sub(1).map_or(0, |i| self.ends[i]);
        Some(start as usize..end as usize)
    }

    #[inline]
    pub fn cluster(&self, index: u32) -> &str {
        self.range(index).map_or("", |range| &self.text[range])
    }

    pub fn clusters(&self) -> impl ExactSizeIterator<Item = &str> {
        (0..self.ends.len()).map(|i| self.cluster(i as u32))
    }

    /// 文字列を足して、セルに入れる番号を返す。
    pub fn push(&mut self, text: &str) -> u32 {
        self.text.push_str(text);
        self.finish()
    }

    /// 単独の文字に、最初の結合文字を付ける。
    pub(crate) fn push_pair(&mut self, base: char, mark: char) -> u32 {
        self.text.push(base);
        self.text.push(mark);
        self.finish()
    }

    fn finish(&mut self) -> u32 {
        self.ends.push(self.text.len() as u32);
        self.ends.len() as u32 - 1
    }

    /// 文字列の終わりに 1 文字を足す。上限を超えるなら捨てる。
    pub(crate) fn append(&mut self, index: u32, c: char) {
        let Some(range) = self.range(index) else {
            return;
        };
        if range.len() + c.len_utf8() > Self::MAX_CLUSTER_BYTES {
            return;
        }
        // 足す相手は、ほぼ必ず最後の文字列である。カーソルを戻した後だけ、後ろがずれる。
        if range.end == self.text.len() {
            self.text.push(c);
        } else {
            self.text.insert(range.end, c);
        }
        for end in &mut self.ends[index as usize..] {
            *end += c.len_utf8() as u32;
        }
    }

    pub(crate) fn truncate(&mut self, count: usize) {
        self.ends.truncate(count);
        self.text
            .truncate(self.ends.last().map_or(0, |&end| end as usize));
    }

    /// 写したときに使うバイト数。
    pub fn stored_bytes(&self) -> usize {
        size_of::<Self>() + self.text.len() + size_of_val(self.ends.as_slice())
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        size_of::<Self>() + self.text.capacity() + self.ends.capacity() * size_of::<u32>()
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.text.shrink_to_fit();
        self.ends.shrink_to_fit();
    }
}
