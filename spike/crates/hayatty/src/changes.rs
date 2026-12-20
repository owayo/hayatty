//! Only the selected tab requests Git status. Never wait for Git on the UI thread.
use crate::shell::Wake;
#[cfg(windows)]
#[path = "changes/windows.rs"]
mod watch;
#[cfg(target_os = "macos")]
#[path = "changes/macos.rs"]
mod watch;
use std::{
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{ChildStdout, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default, Copy, Clone, Debug, PartialEq)]
pub struct Changes {
    pub added: u64,
    pub removed: u64,
}

// 数値は u64 の最長 20 桁とタブだけを読む。パスは長さにかかわらず保存しない。
fn numstat(mut input: impl BufRead) -> Option<Changes> {
    let mut diff = Changes::default();
    let mut digits = Vec::with_capacity(21);
    while !input.fill_buf().ok()?.is_empty() {
        let mut count = || {
            digits.clear();
            input
                .by_ref()
                .take(21)
                .read_until(b'\t', &mut digits)
                .ok()?;
            match digits.strip_suffix(b"\t")? {
                b"-" => Some(0),
                n => std::str::from_utf8(n).ok()?.parse::<u64>().ok(),
            }
        };
        diff.added = diff.added.saturating_add(count()?);
        diff.removed = diff.removed.saturating_add(count()?);
        // -z で改名を表すレコードだけは、空の名前の後に旧名と新名が続く。
        match input.skip_until(0).ok()? {
            0 => return None,
            1 if input.skip_until(0).ok()? < 2 || input.skip_until(0).ok()? < 2 => return None,
            _ => {}
        }
    }
    Some(diff)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Repository {
    pub name: String,
    pub host: Option<&'static str>,
    pub branch: String,
    pub changes: Option<Changes>,
}

// Only return fixed labels. A remote can contain credentials or a private hostname.
fn remote_host(url: &str) -> Option<&'static str> {
    if url.contains(['\r', '\n', '\\']) {
        return None;
    }
    let (authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !["https", "http", "ssh", "git", "git+ssh", "ssh+git"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
        {
            return None;
        }
        rest.split_once('/')?
    } else {
        // Git also accepts [user@]host:path when no slash precedes the colon.
        url.split_once(':')?
    };
    if path.is_empty() || authority.contains(['/', '?', '#']) {
        return None;
    }
    let host_port = authority.rsplit('@').next()?;
    let host = match host_port.split_once(':') {
        Some((host, port)) => {
            port.parse::<u16>().ok()?;
            host
        }
        None => host_port,
    };
    if host.eq_ignore_ascii_case("github.com") || host.eq_ignore_ascii_case("ssh.github.com") {
        Some("github.com")
    } else if host.eq_ignore_ascii_case("gitlab.com")
        || host.eq_ignore_ascii_case("altssh.gitlab.com")
    {
        Some("gitlab.com")
    } else {
        None
    }
}

#[derive(Debug)]
struct Request {
    path: PathBuf,
    diff: bool,
}

fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return false;
    }
    path.is_absolute()
}

// 読み取りを打ち切った場合も、パイプを閉じてから子プロセスを回収する。
fn run_git<T>(
    path: &Path,
    args: &[&str],
    parse: impl FnOnce(ChildStdout) -> Option<T>,
) -> Option<(bool, T)> {
    if !local_path(path) {
        return None;
    }
    let mut git = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        git.creation_flags(0x08000000);
    }
    let mut child = git
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(path)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    #[cfg(feature = "measure-ui")]
    crate::measure::git_started();
    let result = child.stdout.take().and_then(parse);
    let status = child.wait().ok()?;
    Some((status.success(), result?))
}

fn git_line(path: &Path, args: &[&str]) -> Option<(bool, String)> {
    const LIMIT: u64 = 128 * 1024;
    run_git(path, args, |out| {
        let mut data = Vec::new();
        if out.take(LIMIT + 1).read_to_end(&mut data).ok()? as u64 > LIMIT {
            return None;
        }
        if data.last() == Some(&b'\n') {
            data.pop();
            #[cfg(windows)]
            if data.last() == Some(&b'\r') {
                data.pop();
            }
        }
        Some(
            String::from_utf8(data)
                .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()),
        )
    })
}

fn git(path: &Path, args: &[&str]) -> Option<String> {
    let (ok, value) = git_line(path, args)?;
    ok.then_some(value)
}

#[derive(PartialEq)]
struct RemoteKey {
    config: PathBuf,
    modified: Option<(std::time::SystemTime, u64)>,
    branch: String,
}

#[derive(Default)]
struct Monitor {
    target: Option<Arc<Request>>,
    roots: Vec<PathBuf>,
    watches: Vec<watch::Watch>,
    remote: Option<(RemoteKey, Option<&'static str>)>,
}

impl Monitor {
    fn inspect(&mut self, request: &Arc<Request>, shared: &Arc<Shared>) -> Option<Repository> {
        let value = read_status(request, |root, branch| {
            let dot = root.join(".git");
            // A linked worktree stores HEAD and index in the common repo's
            // worktrees directory. Ask Git for the location only in that case.
            let linked = dot.is_file();
            let common = if linked {
                git(
                    &request.path,
                    &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                )
                .map(PathBuf::from)
                .filter(|p| local_path(p))
                .unwrap_or(dot)
            } else {
                dot
            };
            let mut roots = vec![root.to_owned()];
            if !common.starts_with(root) {
                roots.push(common.clone());
            }
            if self.roots != roots
                || self.watches.is_empty()
                || !self
                    .target
                    .as_ref()
                    .is_some_and(|t| Arc::ptr_eq(t, request))
            {
                self.watches.clear();
                self.roots = roots;
                self.target = Some(request.clone());
                self.watches.extend(
                    self.roots
                        .iter()
                        .filter_map(|p| watch::Watch::new(p, shared, request)),
                );
            }
            let config = common.join("config");
            let modified = config
                .metadata()
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            let key = RemoteKey {
                config,
                modified,
                branch: branch.to_owned(),
            };
            if !linked
                && key.modified.is_some()
                && let Some((previous, host)) = &self.remote
                && previous == &key
            {
                return *host;
            }
            // --get-url resolves insteadOf locally and never contacts the server.
            let host = git(&request.path, &["ls-remote", "--get-url"])
                .as_deref()
                .and_then(remote_host);
            self.remote = Some((key, host));
            host
        });
        if value.is_none() {
            *self = Self::default();
        }
        value
    }
}

#[cfg(test)]
fn read(request: &Request) -> Option<Repository> {
    read_status(request, |_, _| {
        git(&request.path, &["ls-remote", "--get-url"])
            .as_deref()
            .and_then(remote_host)
    })
}

fn read_status(
    request: &Request,
    host_for: impl FnOnce(&Path, &str) -> Option<&'static str>,
) -> Option<Repository> {
    let path = &request.path;
    let (committed, info) = git_line(
        path,
        &[
            "rev-parse",
            "--show-toplevel",
            "--symbolic-full-name",
            "--verify",
            "HEAD",
        ],
    )?;
    let (root, branch) = if committed {
        // ルートのパスには改行が入り得る。末尾の参照名だけを切り出す。
        let (root, reference) = info.rsplit_once('\n')?;
        #[cfg(windows)]
        let root = root.strip_suffix('\r').unwrap_or(root);
        let branch = if reference == "HEAD" {
            format!("HEAD · {}", git(path, &["rev-parse", "--short", "HEAD"])?)
        } else {
            reference.strip_prefix("refs/heads/")?.to_owned()
        };
        (root, branch)
    } else {
        // 初回コミット前はルートだけを出力して --verify が失敗する。
        if info.is_empty() {
            return None;
        }
        let reference = git(path, &["symbolic-ref", "--quiet", "HEAD"])?;
        (
            info.as_str(),
            reference.strip_prefix("refs/heads/")?.to_owned(),
        )
    };
    let name = Path::new(root).file_name()?.to_string_lossy().into_owned();
    let host = host_for(Path::new(root), &branch);
    let changes = if request.diff && committed {
        run_git(
            path,
            &[
                "diff",
                "--no-color",
                "--no-relative",
                "--no-ext-diff",
                "--no-textconv",
                "--numstat",
                "-z",
                "HEAD",
                "--",
            ],
            |out| numstat(BufReader::new(out)),
        )
        .and_then(|(ok, counts)| ok.then_some(counts))
    } else {
        None
    };
    Some(Repository {
        name,
        host,
        branch,
        changes,
    })
}

const FILE_INTERVAL: Duration = Duration::from_secs(2);
const MIN_INTERVAL: Duration = Duration::from_millis(250);

// 通知が重なっても、今のタブについて次に調べる時刻と最後の結果だけを持つ。
struct Schedule {
    target: Option<Arc<Request>>,
    due: Option<Instant>,
    earliest: Option<Instant>,
    next_file: Option<Instant>,
    result: Option<Repository>,
    visible: bool,
    focused: bool,
    closed: bool,
}

impl Schedule {
    fn new() -> Self {
        Self {
            target: None,
            due: None,
            earliest: None,
            next_file: None,
            result: None,
            visible: true,
            focused: true,
            closed: false,
        }
    }

    fn refresh(&mut self, now: Instant) {
        self.due =
            (self.visible && self.target.is_some()).then(|| self.earliest.unwrap_or(now).max(now));
    }

    fn retarget(&mut self, target: Option<Arc<Request>>, now: Instant) {
        self.target = target;
        self.result = None;
        self.earliest = None;
        self.next_file = None;
        self.refresh(now);
    }

    fn focus(&mut self, focused: bool, now: Instant) {
        self.focused = focused;
        if focused {
            self.refresh(now);
        }
    }

    fn files_changed(&mut self, request: &Arc<Request>, now: Instant) {
        if self.visible
            && !self.closed
            && self.due.is_none()
            && self
                .target
                .as_ref()
                .is_some_and(|t| Arc::ptr_eq(t, request))
        {
            let due = now + MIN_INTERVAL;
            self.due = Some(self.next_file.unwrap_or(due).max(due));
        }
    }

    fn complete(
        &mut self,
        request: &Arc<Request>,
        value: Option<Repository>,
        now: Instant,
    ) -> bool {
        // 同じパスへ戻っても、その間にタブが入れ替われば古い結果を捨てる。
        if self.closed
            || !self.visible
            || !self
                .target
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, request))
        {
            return false;
        }
        self.earliest = Some(now + MIN_INTERVAL);
        self.next_file = Some(now + FILE_INTERVAL);
        // Keep one pending notification received while Git was running.
        self.due = self.due.map(|due| due.max(now + MIN_INTERVAL));
        if self.result == value {
            return false;
        }
        self.result = value;
        true
    }
}

struct Shared {
    #[cfg(windows)]
    signal: Option<std::os::windows::io::OwnedHandle>,
    state: Mutex<Schedule>,
    changed: Condvar,
    ready: AtomicBool,
}

impl Shared {
    fn notify(&self) {
        self.changed.notify_one();
        #[cfg(windows)]
        watch::signal(self);
    }

    fn monitor(self: Arc<Self>, wake: Wake) {
        let mut monitor = Monitor::default();
        let mut state = self.state.lock().unwrap();
        while !state.closed {
            if monitor.target.is_some() && (!state.visible || state.target.is_none()) {
                drop(state);
                monitor = Monitor::default();
                state = self.state.lock().unwrap();
                continue;
            }
            let Some(due) = state.due else {
                #[cfg(windows)]
                if let Some(event) = &self.signal
                    && !monitor.watches.is_empty()
                {
                    drop(state);
                    let changed = watch::wait(event, &mut monitor.watches);
                    state = self.state.lock().unwrap();
                    if changed && let Some(target) = &monitor.target {
                        state.files_changed(target, Instant::now());
                    }
                    continue;
                }
                state = self.changed.wait(state).unwrap();
                continue;
            };
            let delay = due.saturating_duration_since(Instant::now());
            if !delay.is_zero() {
                state = self.changed.wait_timeout(state, delay).unwrap().0;
                continue;
            }
            state.due = None;
            let Some(request) = state.target.clone() else {
                continue;
            };
            drop(state);
            #[cfg(windows)]
            watch::rearm(&mut monitor.watches);
            let value = monitor.inspect(&request, &self);
            state = self.state.lock().unwrap();
            if state.complete(&request, value, Instant::now()) {
                self.ready.store(true, Ordering::Release);
                drop(state);
                wake();
                state = self.state.lock().unwrap();
            }
        }
    }
}

pub struct Tracker {
    shared: Arc<Shared>,
    wake: Option<Wake>,
    current: Option<Arc<Request>>,
    pub value: Option<Repository>,
}

impl Tracker {
    pub fn new(wake: Wake) -> Self {
        Self {
            shared: Arc::new(Shared {
                #[cfg(windows)]
                signal: watch::new_signal(),
                state: Mutex::new(Schedule::new()),
                changed: Condvar::new(),
                ready: AtomicBool::new(false),
            }),
            wake: Some(wake),
            current: None,
            value: None,
        }
    }

    fn schedule(&mut self, update: impl FnOnce(&mut Schedule)) {
        let mut state = self.shared.state.lock().unwrap();
        let previous = state.due;
        update(&mut state);
        let due = state.due;
        drop(state);
        // 初めて表示中のタブに有効なパスが来るまでスレッドを作らない。
        if due.is_some()
            && let Some(wake) = self.wake.as_ref()
        {
            let shared = self.shared.clone();
            let notify = wake.clone();
            if std::thread::Builder::new()
                .name("git-status".into())
                .spawn(move || shared.monitor(notify))
                .is_ok()
            {
                self.wake = None;
            }
        } else if previous != due || due.is_none() {
            self.shared.notify();
        }
    }

    pub fn set_window_focus(&mut self, focused: bool) {
        self.schedule(|state| {
            if state.focused != focused {
                state.focus(focused, Instant::now());
            }
        });
    }

    pub fn set_window_visible(&mut self, visible: bool) {
        self.schedule(|state| {
            if state.visible != visible {
                state.visible = visible;
                state.refresh(Instant::now());
            }
        });
    }

    pub fn switch(&mut self, path: &Path, diff: bool, refresh: bool) -> bool {
        let changed = self
            .current
            .as_ref()
            .is_none_or(|r| r.path != path || r.diff != diff);
        let mut repaint = false;
        if changed {
            repaint = self.value.take().is_some();
            let request = Arc::new(Request {
                path: path.to_owned(),
                diff,
            });
            self.current = Some(request.clone());
            let target = local_path(path).then_some(request);
            self.shared.ready.store(false, Ordering::Relaxed);
            self.schedule(|state| state.retarget(target, Instant::now()));
        } else if refresh {
            self.schedule(|state| {
                let now = Instant::now();
                if state.visible && state.due.is_none_or(|due| due > now) {
                    state.refresh(now);
                }
            });
        }
        // 通常の PTY 通知はロックを取らない。
        if self.shared.ready.load(Ordering::Acquire) {
            let state = self.shared.state.lock().unwrap();
            self.shared.ready.store(false, Ordering::Relaxed);
            if self.value != state.result {
                self.value.clone_from(&state.result);
                repaint = true;
            }
        }
        repaint
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().closed = true;
        self.shared.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_labels_use_only_known_hosts() {
        for url in [
            "https://user:example@GitHub.COM:443/team/project.git",
            "git@github.com:team/project",
            "ssh://git@ssh.github.com:443/team/project",
        ] {
            assert_eq!(remote_host(url), Some("github.com"));
        }
        for url in [
            "https://gitlab.com/group/subgroup/project",
            "gitlab.com:group/project.git",
            "ssh://git@altssh.gitlab.com:443/group/project",
        ] {
            assert_eq!(remote_host(url), Some("gitlab.com"));
        }
        for url in [
            "https://github.com.example.org/team/project",
            "https://github.com@example.org/team/project",
            "https://example.org?user=@github.com/team/project",
            "https://example.org/gitlab.com/project",
            "git@gitlab.example.org:group/project",
            "file://github.com/share/project",
            "/tmp/git@github.com:team/project",
            r"C:\gitlab.com\project",
            ".",
            "https://github.com:bad/project",
            "github.com:",
            "git@github.com:team/project\nextra",
        ] {
            assert_eq!(remote_host(url), None, "{url:?}");
        }
    }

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
        std::fs::write(request.path.join("HEAD"), "untracked").unwrap();
        let unborn = read(&request).unwrap();
        assert_eq!(unborn.name, "テスト project");
        assert_eq!(unborn.host, None);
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
            &["remote", "add", "origin", "https://github.com/team/project"],
        )
        .unwrap();
        assert_eq!(read(&request).unwrap().host, Some("github.com"));
        git(&repo, &["remote", "add", "source", "sample:group/project"]).unwrap();
        git(&repo, &["config", "branch.feature/日本語.remote", "source"]).unwrap();
        assert_eq!(read(&request).unwrap().host, None);
        git(
            &repo,
            &["config", "url.git@gitlab.com:.insteadOf", "sample:"],
        )
        .unwrap();
        assert_eq!(read(&request).unwrap().host, Some("gitlab.com"));
        git(
            &repo,
            &["-c", "core.hooksPath=.disabled", "checkout", "--detach"],
        )
        .unwrap();
        let hash = git(&repo, &["rev-parse", "--short", "HEAD"]).unwrap();
        assert_eq!(read(&request).unwrap().branch, format!("HEAD · {hash}"));

        // サブディレクトリからでもリポジトリ全体を数え、未追跡ファイルは含めない。
        git(&repo, &["config", "diff.relative", "true"]).unwrap();
        git(&repo, &["config", "color.ui", "always"]).unwrap();
        let file = repo.join("outside.txt");
        std::fs::write(&file, "one\ntwo\n").unwrap();
        git(
            &repo,
            &[
                "-c",
                "core.hooksPath=.disabled",
                "add",
                "-f",
                "--",
                "outside.txt",
            ],
        )
        .unwrap();
        std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
        request.diff = true;
        let detached = read(&request).unwrap();
        assert_eq!(
            detached.changes,
            Some(Changes {
                added: 3,
                removed: 0
            })
        );
        assert_eq!(detached.branch, format!("HEAD · {hash}"));
        assert_eq!(detached.host, Some("github.com"));
        let other = root.join("Work");
        git(
            &repo,
            &[
                "-c",
                "core.hooksPath=.disabled",
                "worktree",
                "add",
                "-b",
                "feature/other",
                other.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        request.path = other;
        let linked = read(&request).unwrap();
        assert_eq!(linked.branch, "feature/other");
        assert_eq!(linked.name, "Work");
        assert_eq!(linked.host, Some("github.com"));
        assert_eq!(linked.changes, Some(Changes::default()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths_do_not_have_to_fit_in_a_buffer_or_be_utf8() {
        let mut data = b"1\t2\t".to_vec();
        data.extend(std::iter::repeat_n(0xff, 64 * 1024));
        data.extend_from_slice(b"\0-\t-\tbin\0");
        data.extend_from_slice(b"4\t5\t\0old\nname\x0099\t88\tnew\x007\t8\tlast\0");
        for size in [1, 2, 3, 7, 48, 8192] {
            let input = BufReader::with_capacity(size, data.as_slice());
            assert_eq!(
                numstat(input),
                Some(Changes {
                    added: 12,
                    removed: 15
                })
            );
        }
        assert_eq!(numstat(&b"1\t2\t\0old\0"[..]), None);
        assert_eq!(numstat(&b"123456789012345678901\t0\tpath\0"[..]), None);
        let large = format!("{}\t3\tone\0{}\t4\ttwo\0", u64::MAX, u64::MAX);
        assert_eq!(
            numstat(large.as_bytes()),
            Some(Changes {
                added: u64::MAX,
                removed: 7
            })
        );
    }

    fn request(path: &str) -> Arc<Request> {
        Arc::new(Request {
            path: path.into(),
            diff: false,
        })
    }

    fn sample() -> Repository {
        Repository {
            name: "Work".into(),
            host: None,
            branch: "main".into(),
            changes: None,
        }
    }

    #[test]
    fn changing_targets_rejects_old_work_even_after_returning_to_the_same_path() {
        let mut s = Schedule::new();
        let now = Instant::now();
        let old = request("Work");
        let latest = request("Work");
        s.retarget(Some(old.clone()), now);
        s.due.take();
        s.retarget(Some(request("Home")), now);
        s.retarget(Some(latest.clone()), now);
        assert!(!s.complete(&old, Some(sample()), now));
        assert!(s.result.is_none());
        assert_eq!(s.due.take(), Some(now));
        assert!(s.complete(&latest, Some(sample()), now));
        assert_eq!(s.due, None);
        s.files_changed(&old, now);
        assert_eq!(s.due, None);
        assert!(!s.complete(&latest, Some(sample()), now + FILE_INTERVAL));
        s.retarget(None, now);
        assert_eq!(s.due, None);
        assert!(s.result.is_none());
    }

    #[test]
    fn prompts_coalesce_and_idle_windows_do_not_poll() {
        let mut s = Schedule::new();
        let now = Instant::now();
        let dir = request("Work");
        s.retarget(Some(dir.clone()), now);
        s.due.take();
        for _ in 0..1000 {
            s.refresh(now);
        }
        assert!(s.complete(&dir, Some(sample()), now));
        for ms in 1..250 {
            s.refresh(now + Duration::from_millis(ms));
            assert_eq!(s.due, Some(now + MIN_INTERVAL));
        }
        s.focus(false, now);
        assert_eq!(s.due.take(), Some(now + MIN_INTERVAL));
        assert!(!s.complete(&dir, Some(sample()), now + MIN_INTERVAL));
        assert_eq!(s.due, None);
        for _ in 0..100 {
            s.files_changed(&dir, now + MIN_INTERVAL);
        }
        assert_eq!(s.due.take(), Some(now + MIN_INTERVAL + FILE_INTERVAL));
        let later = now + FILE_INTERVAL + Duration::from_secs(1);
        s.focus(true, later);
        assert_eq!(s.due.take(), Some(later));
        assert!(s.complete(&dir, None, later));
        assert_eq!(s.due, None);
    }

    #[test]
    fn external_edits_and_ref_changes_wake_the_selected_repo() {
        let root = std::env::temp_dir().join(format!("hayatty-events-{}", std::process::id()));
        let sub = root.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        git(&root, &["init", "-b", "main"]).unwrap();
        let file = root.join("file.txt");
        std::fs::write(&file, "one\n").unwrap();
        git(
            &root,
            &["-c", "core.hooksPath=.disabled", "add", "-f", "file.txt"],
        )
        .unwrap();
        git(
            &root,
            &[
                "-c",
                "core.hooksPath=.disabled",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--no-gpg-sign",
                "-m",
                "initial",
            ],
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut tracker = Tracker::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        tracker.switch(&sub, true, true);
        let next = |tracker: &mut Tracker| {
            rx.recv_timeout(Duration::from_secs(10))
                .expect("change notification");
            assert!(tracker.switch(&sub, true, false));
            tracker.value.clone().unwrap()
        };
        assert_eq!(next(&mut tracker).branch, "main");
        tracker.set_window_focus(false);
        std::fs::write(&file, "one\ntwo\n").unwrap();
        assert_eq!(next(&mut tracker).changes.unwrap().added, 1);
        git(
            &root,
            &[
                "-c",
                "core.hooksPath=.disabled",
                "checkout",
                "-b",
                "external",
            ],
        )
        .unwrap();
        assert_eq!(next(&mut tracker).branch, "external");
        git(
            &root,
            &["remote", "add", "origin", "https://github.com/team/example"],
        )
        .unwrap();
        assert_eq!(next(&mut tracker).host, Some("github.com"));
        drop(tracker);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hidden_window_defers_git_until_its_latest_directory_is_visible() {
        use std::sync::mpsc;
        let root = std::env::temp_dir().join(format!("hayatty-watch-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "feature/visible"]).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut tracker = Tracker::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        tracker.switch(Path::new("relative"), false, true);
        assert!(tracker.wake.is_some());
        tracker.set_window_visible(false);
        tracker.switch(&root.join("other"), true, true);
        tracker.switch(&root, false, true);
        tracker.set_window_focus(false);
        tracker.set_window_focus(true);
        assert!(tracker.shared.state.lock().unwrap().due.is_none());
        assert!(tracker.wake.is_some());
        assert!(rx.try_recv().is_err());
        tracker.set_window_visible(true);
        assert!(tracker.wake.is_none());
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(tracker.switch(&root, false, false));
        assert_eq!(tracker.value.as_ref().unwrap().branch, "feature/visible");
        tracker.set_window_visible(false);
        tracker.switch(&root, false, true);
        assert!(tracker.shared.state.lock().unwrap().due.is_none());
        drop(tracker);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stats_skip_binary_and_rename_paths() {
        let diff =
            super::numstat(&b"12\t4\tfile\x00-\t-\tbin\x002\t3\t\x0010\t9\told\x00new\x00"[..])
                .unwrap();
        assert_eq!((diff.added, diff.removed), (14, 7));
    }
}
