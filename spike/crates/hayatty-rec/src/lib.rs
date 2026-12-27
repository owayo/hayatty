//! 端末のセッションを記録する。hayatty の技術検証（M0 の項目 3）のための道具である。
//!
//! | 名前 | 内容 |
//! |---|---|
//! | [`format`] | 記録の形式（`.hrec`）の読み書き |
//! | [`script`] | 入力を自動で送るための台本 |
//! | [`tracker`] | 記録の間、画面の状態を追い、問い合わせに答える端末 |
//! | `record` | コマンドを疑似コンソールの下で動かして記録する（Windows だけ） |

pub mod format;
#[cfg(any(windows, test))]
mod output;
#[cfg(windows)]
pub mod record;
pub mod script;
pub mod tracker;
