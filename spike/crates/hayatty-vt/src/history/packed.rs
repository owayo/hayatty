//! 圧縮後のバイト列を、同じ大きさの小片に分けて持つ。
//!
//! 圧縮後の長さは、出力の種類で決まる。その長さのまま確保すると、種類が変わったときに、
//! 捨てたブロックの場所が使い回されずに残る。大きさをそろえれば、どの種類の出力でも使い回せる。

/// 小片の大きさ。小さいほど一覧が増えて残る行が減り、大きいほど空きが増える。
const PIECE_BYTES: usize = 1024;

/// 小片に分けた、圧縮後のバイト列。
pub struct PackedBytes {
    full: Box<[Box<[u8; PIECE_BYTES]>]>,
    /// 小片に満たない残り。同じ出力の繰り返しでは、ブロックの全体がここに収まるほど縮む。
    /// 余りで履歴の行を減らさないように、ちょうどの長さで持つ。
    tail: Box<[u8]>,
}

impl PackedBytes {
    pub(super) fn new(bytes: &[u8]) -> Self {
        let (full, tail) = bytes.as_chunks();
        PackedBytes {
            full: full.iter().map(|piece| Box::new(*piece)).collect(),
            tail: tail.into(),
        }
    }

    fn len(&self) -> usize {
        self.full.len() * PIECE_BYTES + self.tail.len()
    }

    /// 小片とその一覧のために確保しているバイト数。
    pub(super) fn allocated_bytes(&self) -> usize {
        size_of_val(&*self.full) + self.len()
    }

    /// 元の並びの順に返す。
    pub(super) fn pieces(&self) -> impl Iterator<Item = &[u8]> {
        self.full
            .iter()
            .map(|piece| piece.as_slice())
            .chain([&*self.tail])
    }

    /// `buf` の先頭につなげて返す。`buf` は使い回せるように、足りないときだけ伸ばす。
    pub(super) fn join<'a>(&self, buf: &'a mut Vec<u8>) -> &'a [u8] {
        let len = self.len();
        if buf.len() < len {
            buf.resize(len, 0);
        }
        let mut at = 0;
        for piece in self.pieces() {
            buf[at..at + piece.len()].copy_from_slice(piece);
            at += piece.len();
        }
        &buf[..len]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_joins_at_every_boundary() {
        const N: usize = PIECE_BYTES;
        let source: Vec<u8> = (0..4 * N + 7).map(|i| (i % 251) as u8).collect();
        // もっと長い中身が残っているバッファを使い回しても、今の中身だけを返す。
        let mut buf = vec![0xFF; 5 * N];
        for (len, pieces) in [
            (0, 0),
            (1, 0),
            (N - 1, 0),
            (N, 1),
            (N + 1, 1),
            (2 * N, 2),
            (4 * N + 7, 4),
        ] {
            let bytes = &source[..len];
            let packed = PackedBytes::new(bytes);
            assert_eq!(packed.join(&mut buf), bytes, "{len}");
            assert_eq!(packed.join(&mut Vec::new()), bytes, "{len}");
            assert_eq!(packed.pieces().collect::<Vec<_>>().concat(), bytes, "{len}");
            assert_eq!(packed.full.len(), pieces, "{len}");
            assert_eq!(
                packed.allocated_bytes(),
                len + pieces * size_of::<usize>(),
                "{len}"
            );
        }
        assert_eq!(buf.len(), 5 * N);
    }
}
