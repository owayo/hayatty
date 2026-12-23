//! 制御列で届く Base64 を、受信の区切りに関係なく順に復号する。
//!
//! 4 文字に満たない端数だけを次の受信まで持ち越し、符号化されたままの本文はためない。
use crate::Outcome;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};

#[derive(Default)]
pub(crate) struct Decoder {
    tail: [u8; 4],
    used: usize,
    padded: bool,
}

impl Decoder {
    /// まだ復号していない端数。
    pub fn pending(&self) -> &[u8] {
        &self.tail[..self.used]
    }

    /// 復号した結果を `out` に足す。`limit` バイトを超えたら `Dropped`、
    /// Base64 でなければ `Malformed` を返す。
    pub fn push(
        &mut self,
        mut data: &[u8],
        out: &mut Vec<u8>,
        limit: usize,
    ) -> Result<(), Outcome> {
        if self.used != 0 {
            let n = (4 - self.used).min(data.len());
            self.tail[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            if self.used < 4 {
                return Ok(());
            }
            let block = self.tail;
            self.used = 0;
            self.decode(&block, out, limit)?;
            data = &data[n..];
        }
        let (whole, tail) = data.split_at(data.len() / 4 * 4);
        if !whole.is_empty() {
            self.decode(whole, out, limit)?;
        }
        self.tail[..tail.len()].copy_from_slice(tail);
        self.used = tail.len();
        Ok(())
    }

    /// 1 つの区切りを終える。末尾の `=` は省略されていてもよい。次の区切りは新しく始まる。
    pub fn finish(&mut self, out: &mut Vec<u8>, limit: usize) -> Result<(), Outcome> {
        let tail = std::mem::take(self);
        if tail.used == 0 {
            return Ok(());
        }
        if tail.padded {
            return Err(Outcome::Malformed);
        }
        STANDARD_NO_PAD
            .decode_vec(tail.pending(), out)
            .map_err(|_| Outcome::Malformed)?;
        if out.len() > limit {
            return Err(Outcome::Dropped);
        }
        Ok(())
    }

    fn decode(&mut self, block: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<(), Outcome> {
        if self.padded {
            return Err(Outcome::Malformed);
        }
        // 最後の 4 文字は、詰め物を 2 つまで含む。
        let estimate = block.len() / 4 * 3;
        if estimate > limit + 2 - out.len() {
            return Err(Outcome::Dropped);
        }
        // 倍々に広げると、上限の近くで上限の 2 倍まで確保してしまう。
        if out.len() + estimate > out.capacity() && out.capacity() > limit / 2 {
            out.reserve_exact(limit + 2 - out.len());
        }
        STANDARD
            .decode_vec(block, out)
            .map_err(|_| Outcome::Malformed)?;
        self.padded = block.last() == Some(&b'=');
        if out.len() > limit {
            return Err(Outcome::Dropped);
        }
        Ok(())
    }
}
