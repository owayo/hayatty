//! hayatty の端末コアの計測。
//!
//! 実行のしかたは、ワークスペースの `RESULTS.md` の先頭に書いてある。

pub mod affinity;
pub mod census;
pub mod diffcheck;
pub mod engines;
pub mod inputs;
pub mod json;
pub mod legacy;
pub mod measure;
pub mod paths;
#[cfg(windows)]
pub mod ptyloss;
#[cfg(windows)]
pub mod ptystage;
pub mod rain;
pub mod replay;
pub mod suite;
pub mod tokens;
