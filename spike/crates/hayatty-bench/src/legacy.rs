//! この回の変更を入れる前の端末コア（コミット d407bd6 の時点）が、何を実行していたか。
//!
//! 前のコアは、知らないシーケンスを読み捨てていた。だから、前のコアが実行しなかったものを入力から
//! 取り除いて、いまのコアへ流せば、前のコアの動きを再現できる。記録を流して「前のコアでは画面が
//! どこで合わなくなるか」を調べるのに使う。前のコアそのものを動かしているのではない。
//!
//! 前のコアが実行していたのは、次のものである（`parser.rs` の、その時点の実装による）。
//!
//! - 文字、C0 制御文字（BS、HT、LF、VT、FF、CR）
//! - `ESC D`、`ESC M`、`ESC E`、`ESC 7`、`ESC 8`、`ESC c`
//! - 印と中間バイトの無い CSI のうち、`m H f A B e C a D E F G `` ` `` d J K X S T r`
//! - `CSI 20 h` と `CSI 20 l`、`CSI ? 7 h` と `CSI ? 7 l`

use crate::tokens::{Token, TokenKind};

/// 前のコアの扱い。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Legacy {
    /// そのまま実行した。
    Executed,
    /// 並んだ指定のうち、一部だけを実行した。
    Partly,
    /// 何もしなかった。
    Dropped,
}

/// 前のコアが実行するぶんのバイト列。何もしないものは `None`。
pub fn legacy_bytes(token: &Token) -> (Legacy, Option<Vec<u8>>) {
    let same = || (Legacy::Executed, Some(token.bytes.clone()));
    let dropped = (Legacy::Dropped, None);
    match &token.kind {
        TokenKind::Text(_) | TokenKind::InvalidUtf8 | TokenKind::Control(_) => same(),
        TokenKind::Esc {
            ninterm: 0, fin, ..
        } => {
            if matches!(fin, b'D' | b'M' | b'E' | b'7' | b'8' | b'c') {
                same()
            } else {
                dropped
            }
        }
        TokenKind::Csi {
            private,
            ninterm: 0,
            fin,
            params,
            malformed: false,
            ..
        } => match (private, fin) {
            (
                0,
                b'm' | b'H' | b'f' | b'A' | b'B' | b'e' | b'C' | b'a' | b'D' | b'E' | b'F' | b'G'
                | b'`' | b'd' | b'J' | b'K' | b'X' | b'S' | b'T' | b'r',
            ) => same(),
            (0, b'h' | b'l') | (b'?', b'h' | b'l') => {
                // 知っているモードは、1 つだけだった。
                let known: u16 = if *private == 0 { 20 } else { 7 };
                let has_known = params.iter().any(|p| p.value == known);
                if !has_known {
                    dropped
                } else if params.len() == 1 {
                    same()
                } else {
                    let mark = if *private == 0 { "" } else { "?" };
                    (
                        Legacy::Partly,
                        Some(format!("\x1b[{mark}{known}{}", char::from(*fin)).into_bytes()),
                    )
                }
            }
            _ => dropped,
        },
        _ => dropped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::tokenize;

    fn through(input: &[u8]) -> Vec<u8> {
        tokenize(input)
            .iter()
            .filter_map(|t| legacy_bytes(t).1)
            .flatten()
            .collect()
    }

    #[test]
    fn only_what_the_old_core_executed_is_kept() {
        assert_eq!(
            through(b"ab\r\n\x1b[1;31mx\x1b[0m"),
            b"ab\r\n\x1b[1;31mx\x1b[0m"
        );
        assert_eq!(through(b"\x1b[?1049h\x1b[2J\x1b[?25l"), b"\x1b[2J");
        assert_eq!(through(b"\x1b[?25;7;1049l"), b"\x1b[?7l");
        assert_eq!(
            through(b"\x1b[?7h\x1b[20h\x1b[4;20l"),
            b"\x1b[?7h\x1b[20h\x1b[20l"
        );
        assert_eq!(through(b"\x1b[3L\x1b[2@\x1b[6n\x1b[2 q\x1b[c"), b"");
        assert_eq!(
            through(b"\x1bM\x1b=\x1b7\x1b(B\x1b]0;t\x07\x1bP$qm\x1b\\"),
            b"\x1bM\x1b7"
        );
        let kinds: Vec<Legacy> = tokenize(b"a\x1b[?7;25h\x1b[6n")
            .iter()
            .map(|t| legacy_bytes(t).0)
            .collect();
        assert_eq!(kinds, [Legacy::Executed, Legacy::Partly, Legacy::Dropped]);
    }
}
