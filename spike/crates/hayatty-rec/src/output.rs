//! 記録と最後の画面の保存先。

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::PathBuf;

pub enum RecordOutput {
    /// --out で指定されたファイル。既存の内容は上書きする。
    Explicit(PathBuf),
    /// ラベル、バックエンド、UTC 時刻から作った拡張子なしの名前。衝突したら連番を付ける。
    Default { dir: PathBuf, stem: String },
}

pub(crate) struct OutputPaths {
    path: PathBuf,
    reserved_screen: Option<File>,
}

impl RecordOutput {
    pub(crate) fn open(&self) -> io::Result<(File, OutputPaths)> {
        let (dir, stem) = match self {
            Self::Explicit(path) => {
                return Ok((
                    File::create(path)?,
                    OutputPaths {
                        path: path.clone(),
                        reserved_screen: None,
                    },
                ));
            }
            Self::Default { dir, stem } => (dir, stem),
        };
        for n in 0..=u32::MAX {
            let path = if n == 0 {
                dir.join(format!("{stem}.hrec"))
            } else {
                dir.join(format!("{stem}-{n}.hrec"))
            };
            // 存在確認と作成を分けず、どちらも確保したファイルに直接書く。
            let file = match File::create_new(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            match File::create_new(path.with_extension("screen.txt")) {
                Ok(screen) => {
                    return Ok((
                        file,
                        OutputPaths {
                            path,
                            reserved_screen: Some(screen),
                        },
                    ));
                }
                Err(e) => {
                    // 画面だけ残っていた場合も、今作った空の記録だけを取り消す。
                    drop(file);
                    fs::remove_file(&path)?;
                    if e.kind() != ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
            }
        }
        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "記録の連番を使い切った",
        ))
    }
}

impl OutputPaths {
    pub(crate) fn write_screen(mut self, dump: &str) -> io::Result<(PathBuf, PathBuf)> {
        let screen = self.path.with_extension("screen.txt");
        match self.reserved_screen.take() {
            Some(mut file) => file.write_all(dump.as_bytes())?,
            None => fs::write(&screen, dump)?,
        }
        Ok((std::mem::take(&mut self.path), screen))
    }
}

impl Drop for OutputPaths {
    fn drop(&mut self) {
        // 記録の途中で失敗したら、書けた分の記録は残し、画面用の空ファイルだけを消す。
        if let Some(file) = self.reserved_screen.take() {
            drop(file);
            let _ = fs::remove_file(self.path.with_extension("screen.txt"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{EventBody, Header, Recording, Writer};
    use std::sync::Barrier;

    const STEM: &str = "sample-inbox-19700101-000000";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(case: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("hayatty-rec-{}-{case}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn target(&self, stem: &str) -> RecordOutput {
            RecordOutput::Default {
                dir: self.0.clone(),
                stem: stem.to_string(),
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn save(target: &RecordOutput, text: &str) -> PathBuf {
        let (file, paths) = target.open().unwrap();
        let mut header = Header::default();
        header.set("label", "sample").set("backend", "inbox");
        let mut writer = Writer::new(file, &header).unwrap();
        writer
            .write(0, &EventBody::Output(text.as_bytes().to_vec()))
            .unwrap();
        writer.flush().unwrap();
        let (path, screen) = paths.write_screen(text).unwrap();
        assert_eq!(screen, path.with_extension("screen.txt"));
        path
    }

    fn check_pair(path: &std::path::Path, text: &str) {
        let rec = Recording::open(path).unwrap();
        assert!(rec.outputs().eq([(0, text.as_bytes())]));
        assert_eq!(
            fs::read_to_string(path.with_extension("screen.txt")).unwrap(),
            text
        );
    }

    #[test]
    fn same_second_keeps_both_pairs_and_next_second_starts_over() {
        let dir = TempDir::new("sequential");
        let target = dir.target(STEM);
        let first = save(&target, "first");
        let second = save(&target, "second");
        let next = save(&dir.target("sample-inbox-19700101-000001"), "next");
        assert_eq!(first, dir.0.join(format!("{STEM}.hrec")));
        assert_eq!(second, dir.0.join(format!("{STEM}-1.hrec")));
        assert_eq!(next, dir.0.join("sample-inbox-19700101-000001.hrec"));
        check_pair(&first, "first");
        check_pair(&second, "second");
        check_pair(&next, "next");
    }

    #[test]
    fn concurrent_saves_keep_matching_pairs() {
        let dir = TempDir::new("parallel");
        let target = &dir.target(STEM);
        let texts = ["one", "two", "three", "four"];
        let start = &Barrier::new(texts.len());
        let pairs = std::thread::scope(|scope| {
            let threads = texts.map(|text| {
                scope.spawn(move || {
                    start.wait();
                    (save(target, text), text)
                })
            });
            threads.map(|t| t.join().unwrap())
        });
        for (path, text) in pairs {
            check_pair(&path, text);
        }
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), texts.len() * 2);
    }

    #[test]
    fn existing_screen_alone_skips_the_pair() {
        let dir = TempDir::new("screen");
        let screen = dir.0.join(format!("{STEM}.screen.txt"));
        fs::write(&screen, "old").unwrap();
        let path = save(&dir.target(STEM), "new");
        assert_eq!(fs::read_to_string(screen).unwrap(), "old");
        assert!(!dir.0.join(format!("{STEM}.hrec")).exists());
        assert_eq!(path, dir.0.join(format!("{STEM}-1.hrec")));
        check_pair(&path, "new");
    }

    #[test]
    fn interrupted_recording_keeps_partial_data_without_an_empty_screen() {
        let dir = TempDir::new("interrupted");
        let target = dir.target(STEM);
        {
            let (mut file, _paths) = target.open().unwrap();
            assert!(dir.0.join(format!("{STEM}.screen.txt")).is_file());
            file.write_all(b"partial").unwrap();
        }
        let path = save(&target, "retry");
        assert_eq!(
            fs::read(dir.0.join(format!("{STEM}.hrec"))).unwrap(),
            b"partial"
        );
        assert!(!dir.0.join(format!("{STEM}.screen.txt")).exists());
        assert_eq!(path, dir.0.join(format!("{STEM}-1.hrec")));
        check_pair(&path, "retry");
    }

    #[test]
    fn a_missing_directory_is_not_a_name_collision() {
        let dir = TempDir::new("missing");
        let subdir = dir.0.join("recordings");
        let target = RecordOutput::Default {
            dir: subdir.clone(),
            stem: STEM.to_string(),
        };
        assert!(matches!(target.open(), Err(e) if e.kind() == ErrorKind::NotFound));
        fs::create_dir(&subdir).unwrap();
        let path = save(&target, "retry");
        assert_eq!(path, subdir.join(format!("{STEM}.hrec")));
        check_pair(&path, "retry");
    }

    #[test]
    fn explicit_output_overwrites_only_when_written() {
        let dir = TempDir::new("explicit");
        let path = dir.0.join("explicit.data");
        let target = RecordOutput::Explicit(path.clone());
        save(&target, "old");
        drop(target.open().unwrap());
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(
            fs::read_to_string(path.with_extension("screen.txt")).unwrap(),
            "old"
        );
        assert_eq!(save(&target, "new"), path);
        check_pair(&path, "new");
    }
}
