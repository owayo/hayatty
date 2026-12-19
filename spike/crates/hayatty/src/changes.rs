//! Only the selected tab requests Git status. Run Git away from the UI, coalescing pending requests.
use crate::shell::Wake;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver, Sender},
    time::Duration,
};

#[derive(Default, Copy, Clone, Debug, PartialEq)]
pub struct Changes {
    pub added: u64,
    pub removed: u64,
}
fn numstat(bytes: &[u8]) -> Changes {
    let mut diff = Changes::default();
    let mut records = bytes.split(|b| *b == 0);
    while let Some(record) = records.next() {
        let mut fields = record.splitn(3, |b| *b == b'\t');
        let (Some(a), Some(b), Some(file)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        // With -z a rename has an empty name and two subsequent NUL-delimited paths.
        if file.is_empty() {
            records.next();
            records.next();
        }
        let count = |n: &[u8]| {
            std::str::from_utf8(n)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        diff.added = diff.added.saturating_add(count(a));
        diff.removed = diff.removed.saturating_add(count(b));
    }
    diff
}
#[derive(Clone, Debug, PartialEq)]
pub struct Repository {
    pub name: String,
    pub branch: String,
    pub changes: Option<Changes>,
}

#[derive(Clone, Debug, PartialEq)]
struct Request {
    path: PathBuf,
    diff: bool,
}

fn git(path: &Path, args: &[&str]) -> Option<Vec<u8>> {
    if !path.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    if !matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return None;
    }
    let mut git = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        git.creation_flags(0x08000000);
    }
    let result = git
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(path)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .ok()?;
    result.status.success().then_some(result.stdout)
}

fn read(request: &Request) -> Option<Repository> {
    let path = &request.path;
    let line = |args: &[&str]| {
        let bytes = git(path, args)?;
        Some(
            String::from_utf8_lossy(&bytes)
                .trim_end_matches(['\r', '\n'])
                .to_owned(),
        )
    };
    let root = line(&["rev-parse", "--show-toplevel"])?;
    let name = Path::new(&root).file_name()?.to_string_lossy().into_owned();
    // symbolic-ref also works before the first commit. Detached HEAD has no branch.
    let branch = match line(&["symbolic-ref", "--quiet", "HEAD"]) {
        Some(reference) => reference.strip_prefix("refs/heads/")?.to_owned(),
        None => format!("HEAD · {}", line(&["rev-parse", "--short", "HEAD"])?),
    };
    let changes = if request.diff {
        git(
            path,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--numstat",
                "-z",
                "HEAD",
                "--",
            ],
        )
        .map(|bytes| numstat(&bytes))
    } else {
        None
    };
    Some(Repository {
        name,
        branch,
        changes,
    })
}

pub struct Tracker {
    tx: Sender<Request>,
    rx: Receiver<(Request, Option<Repository>)>,
    current: Option<Request>,
    pub value: Option<Repository>,
}
impl Tracker {
    pub fn new(wake: Wake) -> Self {
        let (tx, input) = mpsc::channel::<Request>();
        let (output, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut current = None;
            let mut previous = None;
            loop {
                match input.recv_timeout(Duration::from_secs(5)) {
                    Ok(path) => {
                        current = Some(input.try_iter().last().unwrap_or(path));
                        previous = None;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                if let Some(request) = &current {
                    let next = (request.clone(), read(request));
                    if previous.as_ref() != Some(&next) {
                        if output.send(next.clone()).is_err() {
                            return;
                        }
                        previous = Some(next);
                        wake();
                    }
                }
            }
        });
        Self {
            tx,
            rx,
            current: None,
            value: None,
        }
    }
    pub fn switch(&mut self, path: &Path, diff: bool, refresh: bool) -> bool {
        let changed = self
            .current
            .as_ref()
            .is_none_or(|r| r.path != path || r.diff != diff);
        let mut repaint = changed && self.value.is_some();
        if changed || refresh {
            if changed {
                self.value = None;
            }
            let request = Request {
                path: path.to_owned(),
                diff,
            };
            let _ = self.tx.send(request.clone());
            self.current = Some(request);
        }
        for (request, value) in self.rx.try_iter() {
            if Some(&request) == self.current.as_ref() && self.value != value {
                self.value = value;
                repaint = true;
            }
        }
        repaint
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_tracks_subdirectories_unborn_and_detached_head() {
        let root = std::env::temp_dir().join(format!("hayatty-git-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let repo = root.join("テスト project");
        let mut request = Request {
            path: repo.join("nested"),
            diff: true,
        };
        std::fs::create_dir_all(&request.path).unwrap();
        assert!(read(&request).is_none());

        git(&repo, &["init", "-b", "feature/日本語"]).unwrap();
        let unborn = read(&request).unwrap();
        assert_eq!(unborn.name, "テスト project");
        assert_eq!(unborn.branch, "feature/日本語");
        assert_eq!(unborn.changes, None);
        git(
            &repo,
            &[
                "-c",
                "core.hooksPath=.disabled",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--no-gpg-sign",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )
        .unwrap();
        assert_eq!(read(&request).unwrap().changes, Some(Changes::default()));
        request.diff = false;
        assert_eq!(read(&request).unwrap(), unborn);
        git(
            &repo,
            &["-c", "core.hooksPath=.disabled", "checkout", "--detach"],
        )
        .unwrap();
        let hash = git(&repo, &["rev-parse", "--short", "HEAD"]).unwrap();
        assert_eq!(
            read(&request).unwrap().branch,
            format!("HEAD · {}", String::from_utf8_lossy(&hash).trim())
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stats_skip_binary_and_rename_paths() {
        let diff = super::numstat(b"12\t4\tfile\x00-\t-\tbin\x002\t3\t\x0010\t9\told\x00new\x00");
        assert_eq!((diff.added, diff.removed), (14, 7));
    }
}
