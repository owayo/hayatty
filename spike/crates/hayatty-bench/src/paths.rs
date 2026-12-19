//! 入力の置き場所と、入力の用意。
//!
//! 作った入力と取り込んだビルドログは、すべて `target/bench-data/` の下に置く。
//! ここは Git の管理の外で、`cargo clean` で消える。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::inputs::{self, GEN_VERSION, Kind};

/// 計測で使うディレクトリ。
pub struct Dirs {
    /// ワークスペースの直下（`Cargo.toml` と `crates/` がある所）。
    pub root: PathBuf,
    /// 入力を置く所（`target/bench-data`）。
    pub data: PathBuf,
}

fn is_workspace_root(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file()
        && dir
            .join("crates")
            .join("hayatty-vt")
            .join("Cargo.toml")
            .is_file()
}

/// ワークスペースの場所を探す。実行ファイルの場所と、いまのディレクトリから上へたどる。
pub fn locate() -> Result<Dirs, String> {
    let mut starts = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        starts.push(exe);
    }
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    for start in &starts {
        for dir in start.ancestors() {
            if is_workspace_root(dir) {
                return Ok(Dirs {
                    root: dir.to_path_buf(),
                    data: dir.join("target").join("bench-data"),
                });
            }
        }
    }
    Err("ワークスペースが見つからない。Cargo.toml のあるディレクトリで実行すること".to_string())
}

/// 入力を読む。無ければ作って `target/bench-data/` に置く。
pub fn load_input(dirs: &Dirs, kind: Kind, min_bytes: usize) -> Result<Vec<u8>, String> {
    let path = dirs
        .data
        .join(format!("{}-v{GEN_VERSION}-{min_bytes}.bin", kind.name()));
    if let Ok(data) = fs::read(&path)
        && data.len() >= min_bytes
    {
        return Ok(data);
    }
    let data = inputs::generate(kind, min_bytes);
    fs::create_dir_all(&dirs.data)
        .map_err(|e| format!("{} を作れない: {e}", dirs.data.display()))?;
    fs::write(&path, &data).map_err(|e| format!("{} に書けない: {e}", path.display()))?;
    Ok(data)
}

/// ビルドログの置き場所。
pub fn build_log_path(dirs: &Dirs) -> PathBuf {
    dirs.data.join("buildlog-v1.bin")
}

/// ビルドログを読む。無ければ、このワークスペースを実際にビルドして取り込む。
///
/// 取り込むのは、`cargo build -vv`（専用の出力先へ最初からビルドする）と `cargo tree` の出力である。
/// 色の指定を付けたまま取り、行末を CR LF に直す。中身には、この機械のパスが入る。
/// `target/bench-data/` の外へは書かない。
pub fn load_build_log(dirs: &Dirs, refresh: bool) -> Result<Vec<u8>, String> {
    let path = build_log_path(dirs);
    if !refresh
        && let Ok(data) = fs::read(&path)
        && !data.is_empty()
    {
        return Ok(data);
    }
    let data = capture_build_log(dirs)?;
    fs::create_dir_all(&dirs.data)
        .map_err(|e| format!("{} を作れない: {e}", dirs.data.display()))?;
    fs::write(&path, &data).map_err(|e| format!("{} に書けない: {e}", path.display()))?;
    Ok(data)
}

fn capture_build_log(dirs: &Dirs) -> Result<Vec<u8>, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let scratch = dirs.data.join("buildlog-target");
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&dirs.data)
        .map_err(|e| format!("{} を作れない: {e}", dirs.data.display()))?;

    let mut raw = Vec::new();
    let mut run = |args: &[&str]| -> Result<(), String> {
        let output = Command::new(&cargo)
            .current_dir(&dirs.root)
            .args(args)
            .env("CARGO_TERM_COLOR", "always")
            // 取り込み用のビルドは、出力を小さく速くする。
            .env("CARGO_INCREMENTAL", "0")
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .output()
            .map_err(|e| format!("cargo を起動できない: {e}"))?;
        if !output.status.success() {
            let tail = String::from_utf8_lossy(&output.stderr);
            let tail: Vec<&str> = tail.lines().rev().take(5).collect();
            return Err(format!(
                "cargo {} が失敗した: {}",
                args.join(" "),
                tail.join(" / ")
            ));
        }
        // cargo build は標準エラーに、cargo tree は標準出力に書く。
        raw.extend_from_slice(&output.stderr);
        raw.extend_from_slice(&output.stdout);
        Ok(())
    };

    let scratch_arg = scratch.to_string_lossy().into_owned();
    run(&["build", "-vv", "--workspace", "--target-dir", &scratch_arg])?;
    run(&["tree", "--workspace", "-e", "all"])?;
    run(&[
        "tree",
        "--workspace",
        "--no-dedupe",
        "--prefix",
        "depth",
        "--format",
        "{p} {f}",
    ])?;
    run(&["tree", "--workspace", "-e", "features"])?;
    let _ = fs::remove_dir_all(&scratch);

    // 端末が受け取る形（CR LF）に直す。
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 32);
    let mut prev = 0u8;
    for &b in &raw {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    Ok(out)
}
