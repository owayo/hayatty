//! hayatty の端末コアの試作。
//!
//! PTY から届くバイト列を解釈し、画面と履歴を保つ。OS には依存せず、スレッドも作らない。
//! 技術検証（M0 の項目 2 と 3）のための試作で、対応するシーケンスは計測に要る範囲に限っている。
//!
//! | 名前 | 内容 |
//! |---|---|
//! | [`Terminal`] | パーサと画面と履歴をまとめたもの。[`Terminal::feed`] にバイト列を渡し、[`Terminal::take_replies`] で応答を取り出す |
//! | [`audit`] | 制御シーケンスを、どう扱ったかの記録 |
//! | [`history::History`] | 論理行をブロックにまとめて圧縮する履歴 |
//! | [`wrap`] | 論理行を、表示のときの幅で折り返す |
//! | [`scan`] | 制御バイトまでの長さを SIMD で数える |
//! | [`bulk`] | ASCII の連なりとセルの列を、まとめて変換する |

pub mod audit;
pub mod bulk;
pub mod cell;
mod clipboard;
pub mod clusters;
mod commands;
mod convert;
mod directory;
mod exit;
mod graphics;
pub mod history;
mod hyperlinks;
mod notification;
mod palette;
mod parser;
mod payload;
mod program;
mod progress;
mod pty_bytes;
pub mod row;
pub mod scan;
pub mod style;
mod term;
mod title;
pub mod width;
pub mod wrap;

pub use audit::{AuditRecord, Outcome, SeqKey, SeqKind, Unhandled};
pub use cell::{Cell, WidthKind};
pub use commands::CommandBlock;
pub use directory::DirectoryReport;
pub use graphics::{Image, ImageFormat, Images, Placeholder, Placement};
pub use history::{Convert, History, HistoryConfig, ViewPos, ViewRows};
pub use notification::Notification;
pub use palette::Palette;
pub use parser::{OSC_MAX_BYTES, REPLY_BUFFER_MAX};
pub use program::{BlockReason, ProgramState, ProgramStatus};
pub use progress::Progress;
pub use pty_bytes::PtyBytes;
pub use row::{RowMeta, row_flag};
pub use style::{Color, Style};
pub use term::{
    Counters, CursorShape, MAX_COLS, MAX_ROWS, MIN_COLS, Modes, ReplyConfig, Terminal, TextPos,
};
pub use term::{MouseEncoding, MouseMode, MouseTracking};
