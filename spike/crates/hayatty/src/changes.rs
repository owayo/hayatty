//! Only the selected tab requests Git status. Never wait for Git on the UI thread.
use crate::shell::{ProcessControl, Wake};
#[cfg(any(target_os = "macos", test))]
mod mac_git;
#[cfg(windows)]
#[path = "changes/windows.rs"]
mod watch;
#[cfg(target_os = "macos")]
#[path = "changes/macos.rs"]
mod watch;
#[cfg(any(windows, test))]
mod windows_git;
use std::{
    cell::{Cell, OnceCell},
    io::{BufRead, BufReader, PipeReader, Read},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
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
    pub host: Option<String>,
    pub branch: String,
    pub changes: Option<Changes>,
}

// Only return the host name or SSH alias. A remote can contain credentials.
fn remote_host(url: &str) -> Option<String> {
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
    } else if let Some(rest) = url.strip_prefix('[') {
        // Git also accepts [user@host:port]:path.
        rest.split_once("]:")?
    } else {
        // Git also accepts [user@]host:path when no slash precedes the colon.
        url.split_once(':')?
    };
    // Two colons select a remote helper, as in ext::command.
    if path.is_empty() || path.starts_with(':') || authority.contains(['/', '?', '#']) {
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
    // A single letter is a drive on Windows.
    if host.len() < 2
        || !host
            .chars()
            .all(|c| c.is_alphanumeric() || ".-_".contains(c))
    {
        return None;
    }
    Some(match host.to_ascii_lowercase().as_str() {
        "github.com" | "ssh.github.com" => "github.com".into(),
        "gitlab.com" | "altssh.gitlab.com" => "gitlab.com".into(),
        _ => host.into(),
    })
}

#[derive(Debug, PartialEq)]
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

// A restored tab may never start a shell. Resolve only the first tabs whose
// names are shown, without running Git or starting watches for those tabs.
struct NameResult {
    previous: Option<Box<str>>,
    resolved: OnceLock<Option<Box<str>>>,
}

impl NameResult {
    fn displayed(&self) -> Option<&str> {
        self.resolved.get().unwrap_or(&self.previous).as_deref()
    }
}

#[derive(Default)]
pub(crate) struct RepositoryName {
    lookup: OnceCell<Arc<NameResult>>,
    previous: Cell<Option<Box<str>>>,
}

impl RepositoryName {
    // Cancel the queued lookup but keep the last label until the new one is known.
    pub fn directory_changed(&mut self) {
        if let Some(slot) = self.lookup.take() {
            self.previous.set(slot.displayed().map(Box::from));
        }
    }

    // Git can discover a new (or removed) repository without a directory change.
    // A branch or diff update alone should not repaint the sidebar.
    pub fn invalidate_if_changed(&mut self, path: &Path, tracker: &Tracker) -> bool {
        let repo = tracker.value.as_ref();
        if let Some(slot) = self.lookup.get()
            && slot.displayed() != repo.map(|r| r.name.as_str())
        {
            self.directory_changed();
            // An empty status can also mean the first check is still pending.
            // The lookup will request a repaint if the label actually changes.
            let _ = self.get(path, tracker);
            return repo.is_some();
        }
        false
    }

    pub fn get(&self, path: &Path, tracker: &Tracker) -> Option<&str> {
        if !local_path(path) {
            return None;
        }
        let result = self.lookup.get_or_init(|| {
            let previous = self.previous.take();
            if tracker.current.as_ref().is_some_and(|r| r.path == path)
                && let Some(repo) = &tracker.value
            {
                return Arc::new(NameResult {
                    previous: None,
                    resolved: OnceLock::from(Some(Box::from(repo.name.as_str()))),
                });
            }
            let result = Arc::new(NameResult {
                previous,
                resolved: OnceLock::new(),
            });
            tracker.look_up(path, &result);
            result
        });
        result.displayed().filter(|name| !name.trim().is_empty())
    }
}

/// Drives with a lookup under way at the same time. Usually there is one, for a few milliseconds.
const MAX_SEARCHES: usize = 4;

/// The drive of a folder, read from its path alone. A drive that does not answer blocks every
/// access to it, but not to the others.
fn drive(path: &Path) -> &Path {
    // `C:\`, `/Volumes/name` or `/`.
    let parts = match path.starts_with("/Volumes") {
        _ if cfg!(windows) => 2,
        true => 3,
        false => 1,
    };
    let below = path.components().count().saturating_sub(parts);
    path.ancestors().nth(below).unwrap_or(path)
}

/// The name of the canonical folder of a repository, as `Checkout::read` gives it.
fn root_name(root: &Path) -> Option<Box<str>> {
    if let Some(name) = root.file_name() {
        return Some(name.to_string_lossy().into());
    }
    // The repository is a whole drive. A network share is left without a name.
    let root = root.to_str()?;
    #[cfg(windows)]
    let root = root.strip_prefix(r"\\?\")?.strip_suffix('\\')?;
    (!root.starts_with("UNC")).then(|| root.into())
}

fn repository_name(path: &Path) -> Option<Box<str>> {
    // Resolve directory symlinks before walking up, as Git does.
    let path = path.canonicalize().ok()?;
    for root in path.ancestors() {
        let dot = root.join(".git");
        let Ok(meta) = dot.metadata() else { continue };
        // Linked worktrees and submodules use a gitfile. Do not follow its target.
        let mut header = [0; 8];
        if (meta.is_dir() && dot.join("HEAD").is_file())
            || (meta.is_file()
                && std::fs::File::open(dot)
                    .and_then(|mut f| f.read_exact(&mut header))
                    .is_ok()
                && &header == b"gitdir: ")
        {
            return root_name(root);
        }
    }
    None
}

// 読み取りを打ち切った場合も、パイプを閉じてから子プロセスを回収する。
fn run_git<T>(
    shared: &Shared,
    path: &Path,
    args: &[&str],
    parse: impl FnOnce(PipeReader) -> Option<T>,
) -> Option<(bool, T)> {
    if !local_path(path) {
        return None;
    }
    #[cfg(target_os = "macos")]
    let mut git = mac_git::command()?;
    #[cfg(windows)]
    let mut git = windows_git::command();
    // `git diff` は --no-optional-locks を付けても、更新時刻だけが変わったファイルを見つけると
    // 索引を書き直す。その間は index.lock を取り、利用者の `git add` などを失敗させる。
    git.args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(["-c", "diff.autoRefreshIndex=false", "-C"])
        .arg(path)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    shared.capture(git, |out| {
        #[cfg(feature = "measure-ui")]
        crate::measure::git_started();
        #[cfg(test)]
        tests::GIT_STARTS.set(tests::GIT_STARTS.get() + 1);
        parse(out)
    })
}

fn git_line(shared: &Shared, path: &Path, args: &[&str]) -> Option<(bool, String)> {
    const LIMIT: u64 = 128 * 1024;
    run_git(shared, path, args, |out| {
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

fn git(shared: &Shared, path: &Path, args: &[&str]) -> Option<String> {
    let (ok, value) = git_line(shared, path, args)?;
    ok.then_some(value)
}

type Stamp = (std::time::SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = path.metadata().ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

#[derive(PartialEq)]
struct RemoteKey {
    config: PathBuf,
    modified: Option<Stamp>,
    // extensions.worktreeConfig lets each worktree override the shared file.
    worktree: Option<Stamp>,
    branch: String,
}

// The `.git` file of a linked worktree names its directory in the common repository.
// Moving or repairing a worktree changes either the root or this text.
struct Link {
    root: PathBuf,
    text: String,
    common: PathBuf,
}

impl Link {
    fn read(root: &Path) -> Option<String> {
        std::fs::read_to_string(root.join(".git")).ok()
    }

    // Git resolves a relative path against the folder that holds the file.
    fn directory(root: &Path, text: &str) -> Option<PathBuf> {
        Some(root.join(text.strip_prefix("gitdir:")?.trim()))
    }
}

#[derive(Debug, PartialEq)]
enum Inspection {
    Skipped,
    Read(Option<Repository>),
}

#[derive(Default)]
struct Monitor {
    target: Option<Arc<Request>>,
    roots: Vec<PathBuf>,
    watches: Vec<watch::Watch>,
    // The last check found every directory to watch and did not fail to count changes.
    read_all: bool,
    last: Option<Repository>,
    links: Vec<Link>,
    remotes: Vec<(RemoteKey, Option<String>)>,
}

// Git follows directory links before walking up. An ambiguous path must go
// through Git, including a bare repository or a directory we cannot inspect.
enum Location {
    Outside,
    Worktree(PathBuf),
    Unknown,
}

fn locate(path: &Path) -> Location {
    if !local_path(path) || std::env::var_os("GIT_COMMON_DIR").is_some() {
        return Location::Unknown;
    }
    let Ok(path) = path.canonicalize() else {
        return Location::Unknown;
    };
    for root in path.ancestors() {
        match root.join(".git").try_exists() {
            Ok(true) => return Location::Worktree(root.to_owned()),
            Ok(false) => {}
            Err(_) => return Location::Unknown,
        }
        // A bare repository or the administrative directory of a worktree.
        if !matches!(root.join("HEAD").try_exists(), Ok(false))
            && !matches!(root.join("objects").try_exists(), Ok(false))
        {
            return Location::Unknown;
        }
    }
    Location::Outside
}

impl Monitor {
    // FindFirstChangeNotification may not report deletion of the watched root.
    // Keep these metadata checks on the Git thread, outside the shared lock.
    fn can_skip_prompt(&self, request: &Arc<Request>) -> bool {
        self.read_all
            && self
                .target
                .as_ref()
                .is_some_and(|t| Arc::ptr_eq(t, request))
            && self.watches.iter().all(watch::Watch::quiet)
            && request.path.is_dir()
            && self
                .roots
                .iter()
                .all(|root| *root == request.path || root.is_dir())
            && self.watching(&self.roots)
    }

    /// Whether each watch belongs to the folder that has the name now.
    fn watching(&self, roots: &[PathBuf]) -> bool {
        self.roots == roots
            && self.watches.len() == roots.len()
            && self
                .watches
                .iter()
                .zip(roots)
                .all(|(watch, root)| watch.is_on(root))
    }

    /// The common repository of a linked worktree. Ask Git only when the link changed.
    fn common_dir(
        &mut self,
        shared: &Shared,
        root: &Path,
        text: &str,
        path: &Path,
    ) -> Option<PathBuf> {
        if let Some(link) = self.links.iter().find(|l| l.root == root && l.text == text) {
            return Some(link.common.clone());
        }
        let common = git(
            shared,
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .map(PathBuf::from)
        .filter(|p| local_path(p))?;
        self.links.retain(|link| link.root != root);
        remember(
            &mut self.links,
            Link {
                root: root.to_owned(),
                text: text.to_owned(),
                common: common.clone(),
            },
        );
        Some(common)
    }

    fn inspect(
        &mut self,
        request: &Arc<Request>,
        shared: &Arc<Shared>,
        trigger: Trigger,
    ) -> Inspection {
        if trigger == Trigger::Prompt && self.can_skip_prompt(request) {
            return Inspection::Skipped;
        }
        if self
            .target
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, request))
        {
            match locate(&request.path) {
                Location::Outside => {
                    self.clear_target();
                    return Inspection::Read(None);
                }
                Location::Worktree(root) if self.can_reuse(request, &root) => {
                    self.target = Some(request.clone());
                    return Inspection::Read(self.last.clone());
                }
                _ => {}
            }
        }
        let (mut found, outdated) = self.check(request, shared, false);
        if outdated {
            // The watches are there by now, and report the next change.
            found = self.check(request, shared, true).0;
        }
        if let Inspection::Read(value) = &found {
            self.last.clone_from(value);
        }
        found
    }

    fn clear_target(&mut self) {
        *self = Self {
            links: std::mem::take(&mut self.links),
            remotes: std::mem::take(&mut self.remotes),
            ..Self::default()
        };
    }

    fn can_reuse(&self, request: &Arc<Request>, root: &Path) -> bool {
        let Some(old) = &self.target else {
            return false;
        };
        if !self.read_all
            || old.diff != request.diff
            || old.path == request.path
            || self
                .roots
                .first()
                .and_then(|p| p.canonicalize().ok())
                .as_deref()
                != Some(root)
            || !self.watching(&self.roots)
        {
            return false;
        }
        // Attach the stream to the new request before flushing. Notifications
        // arriving after this point must schedule work for the new directory.
        #[cfg(target_os = "macos")]
        if !self.watches.iter().all(|watch| watch.retarget(request)) {
            return false;
        }
        self.watches.iter().all(watch::Watch::quiet)
    }

    /// Also returns whether the branch changed after Git had read it, but before the watches started.
    /// The first check then stops, and `again` goes on with what it has.
    fn check(
        &mut self,
        request: &Arc<Request>,
        shared: &Arc<Shared>,
        again: bool,
    ) -> (Inspection, bool) {
        watch::rearm(&mut self.watches);
        let Some(found) = Checkout::read(shared, &request.path) else {
            self.clear_target();
            return (Inspection::Read(None), false);
        };
        let (key, git_dir, outdated) = self.follow(request, shared, &found);
        if outdated && !again {
            return (Inspection::Read(None), true);
        }
        let count = request.diff && found.committed;
        let known = self.known_host(&key);
        let mut value = Repository {
            name: found.name,
            host: known.clone().flatten(),
            branch: found.branch,
            changes: None,
        };
        // Each command takes a while. Show what is known before the next one.
        if count {
            shared.report(request, &value);
            value.changes = count_changes(shared, &request.path);
            // Git can fail if a file is written while it reads. Let the next prompt try again.
            self.read_all &= value.changes.is_some();
        }
        // The host rarely changes and is usually known. It can wait for the counts.
        if known.is_none() {
            if !count || value.changes.is_some() {
                shared.report(request, &value);
            }
            value.host = self.ask_host(shared, &request.path, &git_dir, key);
        }
        (Inspection::Read(Some(value)), outdated)
    }

    /// Watch the folders of the repository. Returns what its host depends on, the folder with `HEAD`,
    /// and whether the branch is another one by now.
    fn follow(
        &mut self,
        request: &Arc<Request>,
        shared: &Arc<Shared>,
        found: &Checkout,
    ) -> (RemoteKey, PathBuf, bool) {
        #[cfg(test)]
        if let Some(change) = tests::BEFORE_WATCHES.take() {
            change();
        }
        let mut outdated = false;
        let root = found.root.as_path();
        let dot = root.join(".git");
        // A linked worktree stores HEAD and index in the common repo's
        // worktrees directory. Ask Git for the location only in that case.
        let (own, common) = if dot.is_file() {
            let text = Link::read(root).unwrap_or_default();
            let common = self.common_dir(shared, root, &text, &request.path);
            (Link::directory(root, &text), common)
        } else {
            // 作業ツリーの監視だけでは、リンクやジャンクションの先にある
            // HEAD や index の変更が届かない。解決できなければ次のプロンプトで再確認する。
            let common = match dot.symlink_metadata() {
                Ok(meta) if meta.is_dir() => Some(dot.clone()),
                Ok(meta) if meta.is_symlink() => dot.canonicalize().ok().filter(|p| p.is_dir()),
                _ => None,
            };
            (None, common)
        };
        self.read_all = common.is_some();
        let own = own.as_deref().unwrap_or(&dot);
        let common = common.as_deref().unwrap_or(&dot);
        // Every program writes somewhere on a drive. If all of it is the repository, watch only
        // the data of Git, and count the changes at each prompt.
        let drive = root.parent().is_none();
        self.read_all &= !drive;
        let mut roots = Vec::with_capacity(2);
        if !drive {
            roots.push(root.to_owned());
        }
        if drive || !common.starts_with(root) {
            roots.push(common.to_owned());
        }
        if !self.watching(&roots)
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
            match head_is(own, &found.branch) {
                Some(same) => outdated = !same,
                // Compare again at the next prompt.
                None => self.read_all = false,
            }
        }
        let config = common.join("config");
        let key = RemoteKey {
            modified: stamp(&config),
            config,
            worktree: stamp(&own.join("config.worktree")),
            branch: found.branch.clone(),
        };
        (key, own.to_owned(), outdated)
    }

    /// The host found before with the same settings. It can be absent.
    fn known_host(&self, key: &RemoteKey) -> Option<Option<String>> {
        key.modified?;
        let (_, host) = self.remotes.iter().find(|(known, _)| known == key)?;
        Some(host.clone())
    }

    fn ask_host(
        &mut self,
        shared: &Shared,
        path: &Path,
        git_dir: &Path,
        key: RemoteKey,
    ) -> Option<String> {
        // --get-url resolves insteadOf locally and never contacts the server.
        // A cancelled command tells us nothing about the configured remote.
        let (ok, url) = git_line(shared, path, &["ls-remote", "--get-url"])?;
        let host = if ok { remote_host(&url) } else { None };
        // Git answers for the branch of this moment, which can have another remote. The watches
        // report the switch.
        if head_is(git_dir, &key.branch) == Some(false) {
            return None;
        }
        // An older entry for this branch can never match again.
        self.remotes
            .retain(|(known, _)| known.config != key.config || known.branch != key.branch);
        if key.modified.is_some() {
            remember(&mut self.remotes, (key, host.clone()));
        }
        host
    }
}

const DETACHED: &str = "HEAD · ";

/// Whether `HEAD` still points at what Git reported. The `reftable` format keeps the branch in another
/// file, and the answer is `None`.
fn head_is(dir: &Path, branch: &str) -> Option<bool> {
    let text = std::fs::read_to_string(dir.join("HEAD")).ok()?;
    let head = text.trim_end();
    let Some(reference) = head.strip_prefix("ref: ") else {
        let commit = branch.strip_prefix(DETACHED);
        return Some(commit.is_some_and(|short| head.starts_with(short)));
    };
    (reference != "refs/heads/.invalid")
        .then(|| reference.strip_prefix("refs/heads/") == Some(branch))
}

/// The working tree and its branch, which the first command tells.
struct Checkout {
    root: PathBuf,
    name: String,
    branch: String,
    /// The branch has a commit to compare with.
    committed: bool,
}

impl Checkout {
    fn read(shared: &Shared, path: &Path) -> Option<Self> {
        let (committed, info) = git_line(
            shared,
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
                DETACHED.to_owned() + &git(shared, path, &["rev-parse", "--short", "HEAD"])?
            } else {
                reference.strip_prefix("refs/heads/")?.to_owned()
            };
            (root, branch)
        } else {
            // 初回コミット前はルートだけを出力して --verify が失敗する。
            if info.is_empty() {
                return None;
            }
            let reference = git(shared, path, &["symbolic-ref", "--quiet", "HEAD"])?;
            (
                info.as_str(),
                reference.strip_prefix("refs/heads/")?.to_owned(),
            )
        };
        let name = match Path::new(root).file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            // The repository is a whole drive, such as `D:/`.
            None if root.len() > 1 => root.trim_end_matches('/').to_owned(),
            None => root.to_owned(),
        };
        Some(Self {
            root: root.into(),
            name,
            branch,
            committed,
        })
    }
}

/// `None` if Git failed.
fn count_changes(shared: &Shared, path: &Path) -> Option<Changes> {
    let (ok, counts) = run_git(
        shared,
        path,
        &[
            "diff",
            "--no-color",
            "--no-relative",
            "--no-ext-diff",
            "--no-textconv",
            // Edits inside a submodule never add to the counts. Looking for them
            // starts one more Git process per submodule. A new commit still counts.
            "--ignore-submodules=dirty",
            "--numstat",
            "-z",
            "HEAD",
            "--",
        ],
        |out| numstat(BufReader::new(out)),
    )?;
    ok.then_some(counts)
}

/// How many folders to remember results for, so that returning to one starts from them.
const RECENT: usize = 8;

/// Put `item` first in a short list, and drop the oldest entry when it is full.
fn remember<T>(recent: &mut Vec<T>, item: T) {
    recent.truncate(RECENT - 1);
    recent.insert(0, item);
}

const FILE_INTERVAL: Duration = Duration::from_secs(2);
const MAX_FILE_INTERVAL: Duration = Duration::from_secs(30);
const MIN_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    Refresh,
    Prompt,
    // FSEvents reported a write next to a prompt. The command probably made it.
    PromptFiles,
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Check {
    at: Instant,
    trigger: Trigger,
}

// 通知が重なっても、今のタブについて次に調べる時刻と最後の結果だけを持つ。
struct Schedule {
    names: Vec<(PathBuf, Weak<NameResult>)>,
    /// The drives that a thread is reading for `names`.
    searching: Vec<PathBuf>,
    target: Option<Arc<Request>>,
    // The one status worker can be between commands when the user leaves.
    // Keep cancellation in effect until it starts the next check.
    cancelled: bool,
    git: Option<ProcessControl>,
    due: Option<Check>,
    file_interval: Duration,
    earliest: Option<Instant>,
    next_file: Option<Instant>,
    late_until: Option<Instant>,
    /// What the check under way has found so far. Only for a target that has nothing else to show.
    partial: Option<Repository>,
    result: Option<Repository>,
    worktree: Option<PathBuf>,
    visible: bool,
    focused: bool,
    #[cfg(target_os = "macos")]
    retry_git: bool,
    closed: bool,
}

impl Schedule {
    fn new() -> Self {
        Self {
            names: Vec::new(),
            searching: Vec::new(),
            target: None,
            cancelled: false,
            git: None,
            due: None,
            file_interval: FILE_INTERVAL,
            earliest: None,
            next_file: None,
            late_until: None,
            partial: None,
            result: None,
            worktree: None,
            visible: true,
            focused: true,
            #[cfg(target_os = "macos")]
            retry_git: false,
            closed: false,
        }
    }

    /// Reserve a drive that has a lookup waiting and no thread yet.
    fn next_drive(&mut self) -> Option<PathBuf> {
        if !self.visible || self.closed || self.searching.len() >= MAX_SEARCHES {
            return None;
        }
        let mut waiting = self.names.iter().map(|(path, _)| drive(path));
        let free = waiting.find(|drive| !self.searching.iter().any(|busy| busy == drive))?;
        let free = free.to_owned();
        self.searching.push(free.clone());
        Some(free)
    }

    /// The name that Git gave this folder. What a new target shows before its check does not count.
    fn checked_name(&self, path: &Path) -> Option<Box<str>> {
        self.target.as_ref().filter(|t| t.path == path)?;
        let result = self.result.as_ref().filter(|_| self.earliest.is_some());
        let repo = self.partial.as_ref().or(result)?;
        Some(repo.name.as_str().into())
    }

    /// What the window displays for the target.
    fn shown(&self) -> Option<&Repository> {
        self.partial.as_ref().or(self.result.as_ref())
    }

    /// 同じパスへ戻っても、その間にタブが入れ替われば別の要求になる。
    fn wants(&self, request: &Arc<Request>) -> bool {
        !self.closed
            && self.visible
            && self
                .target
                .as_ref()
                .is_some_and(|t| Arc::ptr_eq(t, request))
    }

    fn refresh(&mut self, now: Instant) {
        self.due = (self.visible && self.target.is_some()).then(|| Check {
            at: self.earliest.unwrap_or(now).max(now),
            trigger: Trigger::Refresh,
        });
    }

    fn prompt(&mut self, now: Instant) {
        // The watch may not know about the command's last writes yet.
        let at = self
            .earliest
            .map_or(now, |earliest| earliest.max(now + watch::SETTLE));
        if let Some(check) = &mut self.due {
            if check.trigger == Trigger::Files {
                check.trigger = Trigger::Refresh;
                check.at = check.at.min(at);
            }
            return;
        }
        self.refresh(now);
        if let Some(check) = &mut self.due
            && self.earliest.is_some()
        {
            check.at = at;
            check.trigger = Trigger::Prompt;
            self.next_file = None;
        }
    }

    fn start(&mut self, check: Check, now: Instant) {
        self.cancelled = false;
        self.due = None;
        // If this prompt is skipped, a notification about its command can still arrive.
        // The command has ended, so that needs no grouping delay.
        self.late_until = (check.trigger == Trigger::Prompt).then(|| now + watch::LATE_LIMIT);
    }

    /// `shown` is what the window displays for this target until the check completes.
    fn retarget(&mut self, target: Option<Arc<Request>>, shown: Option<Repository>, now: Instant) {
        self.cancelled = true;
        self.target = target;
        self.partial = None;
        self.result = shown;
        self.earliest = None;
        self.next_file = None;
        self.late_until = None;
        self.file_interval = FILE_INTERVAL;
        self.refresh(now);
    }

    fn focus(&mut self, focused: bool, now: Instant) {
        self.focused = focused;
        if focused {
            #[cfg(target_os = "macos")]
            {
                self.retry_git = true;
            }
            // The watches report every change, as they do between two prompts.
            self.prompt(now);
        }
    }

    fn files_changed(&mut self, request: &Arc<Request>, now: Instant) {
        if self.wants(request) {
            if let Some(check) = &mut self.due {
                if check.trigger == Trigger::Prompt {
                    // Windows reports writes at once and keeps its usual intervals.
                    check.trigger = if cfg!(windows) {
                        Trigger::Refresh
                    } else {
                        Trigger::PromptFiles
                    };
                }
                return;
            }
            let (at, trigger) = if self.late_until.take().is_some_and(|until| now < until) {
                let at = self.earliest.unwrap_or(now).max(now);
                (at, Trigger::PromptFiles)
            } else {
                let due = now + MIN_INTERVAL;
                (self.next_file.unwrap_or(due).max(due), Trigger::Files)
            };
            self.due = Some(Check { at, trigger });
        }
    }

    /// Returns whether to show `value` before the check completes. A status that is already shown
    /// stays whole until then.
    fn progress(&mut self, request: &Arc<Request>, value: &Repository) -> bool {
        if self.cancelled || !self.wants(request) || self.result.is_some() {
            return false;
        }
        self.partial = Some(value.clone());
        true
    }

    fn complete(
        &mut self,
        request: &Arc<Request>,
        value: Option<Repository>,
        trigger: Trigger,
        now: Instant,
    ) -> bool {
        if !self.wants(request) {
            return false;
        }
        let changed = self.result != value;
        // The command may have left work in the background. Look again early, but once.
        let early = trigger == Trigger::PromptFiles && changed;
        self.file_interval = if early {
            // If that check finds no change, this doubles to the usual interval.
            FILE_INTERVAL / 2
        } else if matches!(trigger, Trigger::Files | Trigger::PromptFiles) && !changed {
            (self.file_interval * 2).min(MAX_FILE_INTERVAL)
        } else {
            FILE_INTERVAL
        };
        let next_file = if early {
            MIN_INTERVAL
        } else {
            self.file_interval
        };
        self.earliest = Some(now + MIN_INTERVAL);
        self.next_file = Some(now + next_file);
        self.late_until = None;
        // Apply the new interval to a file event received while Git was running.
        if let Some(check) = &mut self.due {
            check.at = now
                + match check.trigger {
                    Trigger::Files => next_file,
                    Trigger::Prompt | Trigger::PromptFiles => {
                        self.next_file = None;
                        MIN_INTERVAL
                    }
                    Trigger::Refresh => MIN_INTERVAL,
                };
        }
        if changed {
            self.result = value;
        }
        // The window still shows the partial status, and has to remember this one.
        self.partial.take().is_some() || changed
    }
}

struct Shared {
    wake: Wake,
    #[cfg(windows)]
    signal: Option<std::os::windows::io::OwnedHandle>,
    state: Mutex<Schedule>,
    changed: Condvar,
    ready: AtomicBool,
    name_ready: AtomicBool,
    /// Stands in for a drive that does not answer.
    #[cfg(test)]
    before_lookup: OnceLock<tests::BeforeLookup>,
}

impl Shared {
    fn capture<T>(
        &self,
        command: Command,
        parse: impl FnOnce(PipeReader) -> Option<T>,
    ) -> Option<(bool, T)> {
        let control = ProcessControl::new();
        {
            let mut state = self.state.lock().unwrap();
            if state.cancelled {
                return None;
            }
            // Register before spawn, so a switch during spawn also stops the child.
            state.git = Some(control.clone());
        }
        let result = control.capture(command, parse);
        self.state.lock().unwrap().git = None;
        result
    }

    fn notify(&self) {
        self.changed.notify_one();
        #[cfg(windows)]
        watch::signal(self);
    }

    fn report(&self, request: &Arc<Request>, value: &Repository) {
        let mut state = self.state.lock().unwrap();
        if state.progress(request, value) {
            self.ready.store(true, Ordering::Release);
            drop(state);
            (self.wake)();
        }
    }

    fn next_drive(&self) -> Option<PathBuf> {
        self.state.lock().unwrap().next_drive()
    }

    /// Read the queued names of `drive`, then those of any drive that has no thread. It takes no
    /// lock while it reads, and Git never waits for it.
    fn search(&self, mut drive: PathBuf) {
        let mut state = self.state.lock().unwrap();
        loop {
            let next = state
                .names
                .iter()
                .position(|(path, _)| self::drive(path) == drive)
                .filter(|_| state.visible && !state.closed);
            let Some(next) = next else {
                state.searching.retain(|busy| *busy != drive);
                let Some(other) = state.next_drive() else {
                    return;
                };
                drive = other;
                continue;
            };
            let (path, slot) = state.names.remove(next);
            if slot.strong_count() == 0 {
                continue;
            }
            drop(state);
            #[cfg(test)]
            if let Some(wait) = self.before_lookup.get() {
                wait(&path);
            }
            let found = repository_name(&path);
            state = self.state.lock().unwrap();
            let Some(slot) = slot.upgrade() else {
                continue;
            };
            // Git may have read the same folder in the meantime, and its answer counts.
            let name = state.checked_name(&path).or(found);
            let folder = path.file_name().and_then(|s| s.to_str());
            let changed = slot.previous.as_deref().or(folder) != name.as_deref().or(folder);
            let _ = slot.resolved.set(name);
            // One request to repaint covers every name found before the window gets to it.
            if changed && !self.name_ready.swap(true, Ordering::AcqRel) {
                drop(state);
                (self.wake)();
                state = self.state.lock().unwrap();
            }
        }
    }

    fn monitor(self: Arc<Self>) {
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
            let now = Instant::now();
            let delay = due.at.saturating_duration_since(now);
            if !delay.is_zero() {
                state = self.changed.wait_timeout(state, delay).unwrap().0;
                continue;
            }
            state.start(due, now);
            let Some(request) = state.target.clone() else {
                continue;
            };
            #[cfg(target_os = "macos")]
            let retry_git = std::mem::take(&mut state.retry_git);
            drop(state);
            #[cfg(target_os = "macos")]
            if retry_git {
                mac_git::retry_if_missing();
            }
            let inspection = monitor.inspect(&request, &self, due.trigger);
            state = self.state.lock().unwrap();
            if state.cancelled {
                monitor.read_all = false;
                continue;
            }
            if let Inspection::Read(value) = inspection {
                state.worktree = monitor.roots.first().filter(|_| monitor.read_all).cloned();
                if !state.complete(&request, value, due.trigger, Instant::now()) {
                    continue;
                }
                self.ready.store(true, Ordering::Release);
                drop(state);
                (self.wake)();
                state = self.state.lock().unwrap();
            }
        }
    }
}

pub struct Tracker {
    shared: Arc<Shared>,
    /// The status thread has started.
    monitoring: Cell<bool>,
    current: Option<Arc<Request>>,
    // The last results of the folders shown before.
    recent: Vec<(Arc<Request>, Repository)>,
    pub value: Option<Repository>,
}

impl Tracker {
    pub fn new(wake: Wake) -> Self {
        Self {
            shared: Arc::new(Shared {
                wake,
                #[cfg(windows)]
                signal: watch::new_signal(),
                state: Mutex::new(Schedule::new()),
                changed: Condvar::new(),
                ready: AtomicBool::new(false),
                name_ready: AtomicBool::new(false),
                #[cfg(test)]
                before_lookup: OnceLock::new(),
            }),
            monitoring: Cell::new(false),
            current: None,
            recent: Vec::new(),
            value: None,
        }
    }

    pub fn take_name_change(&self) -> bool {
        self.shared.name_ready.load(Ordering::Acquire)
            && self.shared.name_ready.swap(false, Ordering::AcqRel)
    }

    fn schedule(&self, update: impl FnOnce(&mut Schedule)) {
        let mut state = self.shared.state.lock().unwrap();
        let previous = state.due;
        update(&mut state);
        let due = state.due;
        let stop = if state.cancelled {
            state.git.take()
        } else {
            None
        };
        drop(state);
        if let Some(control) = stop {
            control.cancel();
        }
        // 初めて表示中のタブに有効なパスが来るまでスレッドを作らない。
        if due.is_some() && !self.monitoring.get() {
            let shared = self.shared.clone();
            let started = std::thread::Builder::new()
                .name("git-status".into())
                .spawn(move || shared.monitor());
            self.monitoring.set(started.is_ok());
        } else if previous != due || due.is_none() {
            self.shared.notify();
        }
    }

    fn look_up(&self, path: &Path, result: &Arc<NameResult>) {
        let mut state = self.shared.state.lock().unwrap();
        // Dropping or changing a tab also cancels its queued lookup.
        state.names.retain(|(_, slot)| slot.strong_count() != 0);
        state.names.push((path.to_owned(), Arc::downgrade(result)));
        drop(state);
        self.start_searches();
    }

    /// A lookup takes far less time than the first check of Git, so it does not wait for one. The
    /// threads end with the queue. If a drive does not answer, its own thread is the only one held.
    fn start_searches(&self) {
        while let Some(drive) = self.shared.next_drive() {
            let shared = self.shared.clone();
            let reserved = drive.clone();
            let started = std::thread::Builder::new()
                .name("repository-names".into())
                .stack_size(128 * 1024)
                .spawn(move || shared.search(drive));
            if started.is_err() {
                // The names stay in the queue for the next request.
                let mut state = self.shared.state.lock().unwrap();
                state.searching.retain(|busy| *busy != reserved);
                return;
            }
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
                if !visible {
                    state.cancelled = true;
                }
                state.refresh(Instant::now());
            }
        });
        self.start_searches();
    }

    pub fn switch(&mut self, path: &Path, diff: bool, refresh: bool) -> bool {
        let changed = self
            .current
            .as_ref()
            .is_none_or(|r| r.path != path || r.diff != diff);
        let mut repaint = false;
        if changed {
            let previous = self.value.take();
            let request = Arc::new(Request {
                path: path.to_owned(),
                diff,
            });
            let known = self.recent.iter().find(|(r, _)| **r == *request);
            let mut shown = known.map(|(_, value)| value.clone());
            self.current = Some(request.clone());
            let target = local_path(path).then_some(request);
            self.schedule(|state| {
                // Keep the status visible while the worker checks for nested
                // repositories. Path comparisons here must not touch the disk.
                if target.is_some()
                    && state.target.as_ref().is_some_and(|old| old.diff == diff)
                    && state
                        .worktree
                        .as_ref()
                        .is_some_and(|root| path.starts_with(root))
                {
                    shown.clone_from(&state.result);
                } else {
                    state.worktree = None;
                }
                self.shared.ready.store(false, Ordering::Relaxed);
                state.retarget(target, shown.clone(), Instant::now());
            });
            repaint = shown != previous;
            self.value = shown;
        } else if refresh {
            self.schedule(|state| state.prompt(Instant::now()));
        }
        // 通常の PTY 通知はロックを取らない。
        if self.shared.ready.load(Ordering::Acquire) {
            let state = self.shared.state.lock().unwrap();
            self.shared.ready.store(false, Ordering::Relaxed);
            // Never cache a provisional result for a directory left mid-check.
            if state.partial.is_none()
                && let Some(request) = &self.current
            {
                self.recent.retain(|(r, _)| **r != **request);
                if let Some(value) = state.result.clone() {
                    remember(&mut self.recent, (request.clone(), value));
                }
            }
            if self.value.as_ref() != state.shown() {
                self.value = state.shown().cloned();
                repaint = true;
            }
        }
        repaint
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        self.schedule(|state| {
            state.closed = true;
            state.cancelled = true;
            state.due = None;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(path: &Path, args: &[&str]) -> Option<String> {
        let tracker = Tracker::new(Arc::new(|| {}));
        super::git(&tracker.shared, path, args)
    }

    fn read(request: &Request) -> Option<Repository> {
        let tracker = Tracker::new(Arc::new(|| {}));
        let (shared, path) = (&tracker.shared, &request.path);
        let found = Checkout::read(shared, path)?;
        let count = request.diff && found.committed;
        Some(Repository {
            name: found.name,
            host: git(path, &["ls-remote", "--get-url"])
                .as_deref()
                .and_then(remote_host),
            branch: found.branch,
            changes: count.then(|| count_changes(shared, path)).flatten(),
        })
    }

    pub(super) type BeforeLookup = Box<dyn Fn(&Path) + Send + Sync>;

    // Count actual process starts only on the thread running the synthetic check.
    thread_local! {
        pub(super) static GIT_STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Runs once after Git has read the branch, before the watches start.
        pub(super) static BEFORE_WATCHES: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
    }

    /// A repository with one commit of `lines` in the file `a`.
    fn repository(path: &Path, branch: &str, lines: &str) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("a"), lines).unwrap();
        git(path, &["init", "-b", branch]).unwrap();
        git(path, &["add", "a"]).unwrap();
        let config = [
            "core.hooksPath=.disabled",
            "user.name=Test",
            "user.email=test@example.invalid",
        ];
        let mut args: Vec<_> = config.iter().flat_map(|value| ["-c", *value]).collect();
        args.extend(["commit", "--no-gpg-sign", "-m", "initial"]);
        git(path, &args).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hayatty-{name}-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        root
    }

    fn branch_of(found: Inspection) -> String {
        let Inspection::Read(Some(repository)) = found else {
            panic!("{found:?}");
        };
        repository.branch
    }

    #[test]
    fn workspace_names_resolve_on_demand_for_unselected_tabs() {
        let root = scratch("workspace-names");
        let project = root.join("project");
        let child = project.join("src");
        let other = root.join("other");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join(".git"), "ordinary file").unwrap();
        assert_eq!(repository_name(&other), None);
        git(&project, &["init", "-b", "main"]).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut tracker = Tracker::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        tracker.set_window_visible(false);
        let name = RepositoryName::default();
        for _ in 0..10 {
            assert_eq!(name.get(&child, &tracker), None);
        }
        assert_eq!(tracker.shared.state.lock().unwrap().names.len(), 1);
        tracker.set_window_visible(true);
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(tracker.take_name_change());
        assert!(!tracker.take_name_change());
        assert_eq!(name.get(&child, &tracker), Some("project"));
        assert!(!tracker.monitoring.get());
        assert!(tracker.current.is_none());
        assert!(tracker.value.is_none());
        std::fs::write(child.join(".git"), "gitdir: ../.git/modules/src\n").unwrap();
        assert_eq!(repository_name(&child).as_deref(), Some("src"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// `count` repositories, each with a subfolder. The folders of the restored workspaces.
    fn subfolders(root: &Path, count: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|i| {
                let project = root.join(format!("project-{i}"));
                let git = project.join(".git");
                for folder in [
                    &git.join("objects"),
                    &git.join("refs"),
                    &project.join("src"),
                ] {
                    std::fs::create_dir_all(folder).unwrap();
                }
                std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
                project.join("src")
            })
            .collect()
    }

    #[test]
    fn names_appear_while_git_is_still_reading_the_selected_tab() {
        const TIMEOUT: Duration = Duration::from_secs(10);
        let root = scratch("names-first");
        let folders = subfolders(&root, 20);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut tracker = Tracker::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        // This test runs the status thread itself, to hold its first check halfway.
        tracker.monitoring.set(true);
        tracker.switch(&folders[0], true, false);
        let (reached, held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let worker = tracker.shared.clone();
        let git = std::thread::spawn(move || {
            BEFORE_WATCHES.set(Some(Box::new(move || {
                reached.send(()).unwrap();
                let _ = released.recv();
            })));
            worker.monitor();
        });
        held.recv_timeout(TIMEOUT).unwrap();

        let names: Vec<_> = folders.iter().map(|_| RepositoryName::default()).collect();
        let known = || {
            let known = folders.iter().zip(&names).enumerate();
            known
                .filter(|(i, (path, name))| {
                    name.get(path, &tracker) == Some(&*format!("project-{i}"))
                })
                .count()
        };
        while known() < folders.len() {
            // Twenty names on one drive need one thread.
            assert!(tracker.shared.state.lock().unwrap().searching.len() <= 1);
            rx.recv_timeout(TIMEOUT)
                .expect("the names wait for the check of the selected tab");
            assert!(tracker.take_name_change());
        }
        // The selected tab still waits for Git, which was asked for nothing more.
        assert!(!tracker.shared.ready.load(Ordering::Acquire));
        drop(release);
        while !tracker.shared.ready.load(Ordering::Acquire) {
            rx.recv_timeout(TIMEOUT).unwrap();
        }
        assert!(tracker.switch(&folders[0], true, false));
        assert_eq!(tracker.value.as_ref().unwrap().name, "project-0");
        drop(tracker);
        git.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_drive_that_does_not_answer_holds_up_only_its_own_names() {
        const TIMEOUT: Duration = Duration::from_secs(10);
        let root = scratch("names-dead");
        let folders = subfolders(&root, 3);
        let dead = |name: &str| {
            if cfg!(windows) {
                PathBuf::from(format!(r"{name}:\src"))
            } else {
                PathBuf::from(format!("/Volumes/hayatty-test-{name}/src"))
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut tracker = Tracker::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let (reached, held) = std::sync::mpsc::channel();
        let live = root.clone();
        let hook = tracker.shared.before_lookup.set(Box::new(move |path| {
            if !path.starts_with(&live) {
                reached.send(path.to_owned()).unwrap();
                let _ = released.lock().unwrap().recv();
            }
        }));
        assert!(hook.is_ok());
        let searching = |tracker: &Tracker| tracker.shared.state.lock().unwrap().searching.len();

        // However many folders of the drive are shown, they hold one thread.
        let stuck: Vec<_> = (0..20).map(|_| RepositoryName::default()).collect();
        for name in &stuck {
            assert_eq!(name.get(&dead("Q"), &tracker), None);
        }
        assert_eq!(held.recv_timeout(TIMEOUT).unwrap(), dead("Q"));
        assert_eq!(searching(&tracker), 1);

        // The names on another drive and the status of the selected tab still arrive.
        tracker.switch(&folders[0], true, false);
        let names: Vec<_> = folders.iter().map(|_| RepositoryName::default()).collect();
        let known = |tracker: &Tracker| {
            let mut all = folders.iter().zip(&names);
            all.all(|(path, name)| name.get(path, tracker).is_some())
        };
        while !known(&tracker) || tracker.value.is_none() {
            rx.recv_timeout(TIMEOUT).unwrap();
            tracker.take_name_change();
            tracker.switch(&folders[0], true, false);
        }
        assert!(
            stuck
                .iter()
                .all(|name| name.get(&dead("Q"), &tracker).is_none())
        );

        // More such drives add threads only up to the limit.
        let more: Vec<_> = ["R", "S", "T", "U", "V"].map(dead).into();
        let waiting: Vec<_> = more.iter().map(|_| RepositoryName::default()).collect();
        for (path, name) in more.iter().zip(&waiting) {
            assert_eq!(name.get(path, &tracker), None);
        }
        for _ in 1..MAX_SEARCHES {
            held.recv_timeout(TIMEOUT).unwrap();
        }
        assert_eq!(searching(&tracker), MAX_SEARCHES);
        assert!(held.try_recv().is_err());

        // Closing does not wait for the drives, and the threads end once they answer.
        let shared = tracker.shared.clone();
        drop(tracker);
        drop(release);
        let start = Instant::now();
        while !shared.state.lock().unwrap().searching.is_empty() {
            assert!(start.elapsed() < TIMEOUT);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(held.try_recv().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_name_that_git_reads_replaces_a_quick_lookup() {
        let root = scratch("names-git");
        let (project, elsewhere) = (root.join("project"), root.join("elsewhere"));
        repository(&project, "main", "one\n");
        std::fs::create_dir(&elsewhere).unwrap();
        let setting = ["config", "core.worktree", elsewhere.to_str().unwrap()];
        git(&project, &setting).unwrap();
        assert_eq!(repository_name(&project).as_deref(), Some("project"));

        let mut tracker = Tracker::new(Arc::new(|| {}));
        tracker.monitoring.set(true);
        tracker.switch(&project, false, false);
        let mut name = RepositoryName::default();
        assert_eq!(name.get(&project, &tracker), None);
        while name.get(&project, &tracker).is_none() {
            std::thread::yield_now();
        }
        assert_eq!(name.get(&project, &tracker), Some("project"));
        let value = read(tracker.current.as_ref().unwrap());
        assert!(finish(&mut tracker, value));
        // A lookup that ends after the check already uses its answer.
        let late = RepositoryName::default();
        assert_eq!(late.get(&project, &tracker), None);
        while late.get(&project, &tracker).is_none() {
            std::thread::yield_now();
        }
        assert_eq!(late.get(&project, &tracker), Some("elsewhere"));
        assert!(tracker.switch(&project, false, false));
        assert!(name.invalidate_if_changed(&project, &tracker));
        assert_eq!(name.get(&project, &tracker), Some("elsewhere"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_repository_that_is_a_whole_drive_keeps_its_branch() {
        let root = scratch("drive");
        repository(&root, "main", "one\n");
        let (drive, name) = if cfg!(windows) {
            ("C:/", "C:")
        } else {
            ("/", "/")
        };
        git(&root, &["config", "core.worktree", drive]).unwrap();
        let mut request = Request {
            path: root.clone(),
            diff: false,
        };
        let found = read(&request).unwrap();
        assert_eq!((&*found.name, &*found.branch), (name, "main"));
        request.diff = true;
        assert!(read(&request).unwrap().changes.is_some());
        std::fs::remove_dir_all(root).unwrap();
        // A lookup finds a repository in the root of a drive under the same name.
        let top = std::env::temp_dir().canonicalize().unwrap();
        assert_eq!(
            root_name(top.ancestors().last().unwrap()).as_deref(),
            Some(name)
        );
    }

    #[test]
    fn a_branch_switched_before_the_watches_start_is_read_again() {
        let root = scratch("early");
        let (main, linked) = (root.join("main"), root.join("linked"));
        repository(&main, "old", "one\n");
        git(&main, &["branch", "new"]).unwrap();
        git(
            &main,
            &["worktree", "add", "-b", "other", linked.to_str().unwrap()],
        )
        .unwrap();
        git(&main, &["branch", "next"]).unwrap();
        let tracker = Tracker::new(Arc::new(|| {}));
        for (path, before, switched) in [(&main, "old", "new"), (&linked, "other", "next")] {
            let request = Arc::new(Request {
                path: path.clone(),
                diff: false,
            });
            let mut monitor = Monitor::default();
            let start = |monitor: &mut Monitor, trigger| {
                branch_of(monitor.inspect(&request, &tracker.shared, trigger))
            };
            let folder = path.clone();
            BEFORE_WATCHES.set(Some(Box::new(move || {
                git(
                    &folder,
                    &["symbolic-ref", "HEAD", &format!("refs/heads/{switched}")],
                )
                .unwrap();
            })));
            assert_eq!(start(&mut monitor, Trigger::Refresh), switched, "{before}");
            // The watches report the next one. A prompt without a change is skipped as before.
            let starts = GIT_STARTS.get();
            let again = monitor.inspect(&request, &tracker.shared, Trigger::Prompt);
            if again == Inspection::Skipped {
                assert_eq!(GIT_STARTS.get(), starts);
            } else {
                assert_eq!(branch_of(again), switched);
            }
            // Without a change in between, Git starts once for each value.
            let starts = GIT_STARTS.get();
            start(&mut Monitor::default(), Trigger::Refresh);
            let once = GIT_STARTS.get() - starts;
            BEFORE_WATCHES.set(Some(Box::new(|| {})));
            start(&mut Monitor::default(), Trigger::Refresh);
            assert_eq!(GIT_STARTS.get() - starts, once * 2, "{before}");
        }
        for (text, branch, same) in [
            ("ref: refs/heads/a/b\n", "a/b", Some(true)),
            ("ref: refs/heads/a/b\n", "a", Some(false)),
            ("0123456789abcdef\n", "HEAD · 0123456", Some(true)),
            ("0123456789abcdef\n", "main", Some(false)),
            ("ref: refs/heads/main\n", "HEAD · 0123456", Some(false)),
            ("ref: refs/heads/.invalid\n", "main", None),
        ] {
            std::fs::write(root.join("HEAD"), text).unwrap();
            assert_eq!(head_is(&root, branch), same, "{text:?} {branch}");
        }
        assert_eq!(head_is(&main, "main"), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A watch follows its folder to a new name, and reports nothing when another takes the old one.
    #[cfg(windows)]
    #[test]
    fn a_folder_that_takes_the_place_of_another_is_read_again() {
        let root = scratch("swap");
        let (current, next) = (root.join("current"), root.join("next"));
        repository(&current, "old", "one\n");
        repository(&next, "new", "one\n");
        let request = Arc::new(Request {
            path: current.clone(),
            diff: true,
        });
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let mut inspect = |trigger| monitor.inspect(&request, &tracker.shared, trigger);
        assert_eq!(branch_of(inspect(Trigger::Refresh)), "old");
        // The reads of Git itself can wake the watch once.
        while inspect(Trigger::Prompt) != Inspection::Skipped {}
        std::fs::rename(&current, root.join("previous")).unwrap();
        std::fs::rename(&next, &current).unwrap();
        assert_eq!(branch_of(inspect(Trigger::Prompt)), "new");
        while inspect(Trigger::Prompt) != Inspection::Skipped {}
        // The new folder is watched, too.
        std::fs::write(current.join("a"), "one\ntwo\nthree\n").unwrap();
        let Inspection::Read(Some(edited)) = inspect(Trigger::Prompt) else {
            panic!("the edit was missed");
        };
        let counts = Changes {
            added: 2,
            removed: 0,
        };
        assert_eq!((&*edited.branch, edited.changes), ("new", Some(counts)));
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remote_host_drops_credentials_ports_and_paths() {
        for (url, host) in [
            (
                "https://user:xxxx@GitHub.COM:443/team/project.git",
                "github.com",
            ),
            ("git@github.com:team/project", "github.com"),
            ("ssh://git@ssh.github.com:443/team/project", "github.com"),
            ("https://gitlab.com/group/subgroup/project", "gitlab.com"),
            ("gitlab.com:group/project.git", "gitlab.com"),
            (
                "ssh://git@altssh.gitlab.com:443/group/project",
                "gitlab.com",
            ),
            (
                "https://user:xxxx@gitlab.example.org:8443/group/project.git",
                "gitlab.example.org",
            ),
            (
                "git@gitlab.example.org:group/project.git",
                "gitlab.example.org",
            ),
            (
                "ssh://git@gitlab.example.org:2222/group/project",
                "gitlab.example.org",
            ),
            (
                "[git@gitlab.example.org:2222]:group/project",
                "gitlab.example.org",
            ),
            ("http://192.0.2.1/group/project", "192.0.2.1"),
            // SSH aliases keep the name from the user's configuration.
            ("GitLab-Work:group/project", "GitLab-Work"),
            ("git@社内:group/project", "社内"),
            // Another host in the credentials or path must not win.
            ("https://github.com@example.org/team/project", "example.org"),
            ("https://example.org/gitlab.com/project", "example.org"),
        ] {
            assert_eq!(remote_host(url).as_deref(), Some(host), "{url:?}");
        }
        for url in [
            "https://example.org?user=@github.com/team/project",
            "file://github.com/share/project",
            "/tmp/git@github.com:team/project",
            "../github.com:team/project",
            r"C:\gitlab.com\project",
            "C:/gitlab.com/project",
            "ext::github.com",
            "git@[2001:db8::1]:group/project",
            "[2001:db8::1]:group/project",
            "ssh://git@[2001:db8::1]:2222/group/project",
            ".",
            "",
            "https://github.com:bad/project",
            "github.com:",
            "git@github.com:team/project\nextra",
            "git@github.com\u{202e}:team/project",
        ] {
            assert_eq!(remote_host(url), None, "{url:?}");
        }
    }

    #[test]
    fn counting_lines_leaves_the_index_to_the_user() {
        let root = std::env::temp_dir().join(format!("hayatty-index-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = |name: &str, text: &str, age: u64| {
            let path = root.join(name);
            std::fs::write(&path, text).unwrap();
            let time = std::time::SystemTime::now() - Duration::from_secs(age);
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        file("kept", "one\n", 60);
        file("edited", "one\n", 60);
        git(&root, &["init"]).unwrap();
        git(&root, &["add", "."]).unwrap();
        let commit = ["commit", "--no-gpg-sign", "-m", "initial"];
        let user = [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ];
        let hooks = ["-c", "core.hooksPath=.disabled"];
        git(&root, &[&user[..], &hooks, &commit].concat()).unwrap();
        // 整形ツールや上書き保存は、同じ内容のまま更新時刻だけを変える。
        file("kept", "one\n", 30);
        file("edited", "one\ntwo\n", 30);
        let index = root.join(".git/index");
        let state = || {
            let time = std::fs::metadata(&index).unwrap().modified().unwrap();
            (std::fs::read(&index).unwrap(), time)
        };
        let before = state();
        let request = Request {
            path: root.clone(),
            diff: true,
        };
        let counts = Changes {
            added: 1,
            removed: 0,
        };
        assert_eq!(read(&request).unwrap().changes, Some(counts));
        assert!(state() == before, "the index was rewritten");
        assert!(!root.join(".git/index.lock").exists());
        git(&root, &["-c", "core.hooksPath=.disabled", "add", "edited"]).unwrap();
        std::fs::remove_dir_all(root).unwrap();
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
        let mut monitor = Monitor::default();
        let tracker = Tracker::new(Arc::new(|| {}));
        let initial = Arc::new(Request {
            path: request.path.clone(),
            diff: request.diff,
        });
        assert_eq!(
            monitor.inspect(&initial, &tracker.shared, Trigger::Refresh),
            Inspection::Read(None)
        );

        git(&repo, &["init", "-b", "feature/日本語"]).unwrap();
        std::fs::write(request.path.join("HEAD"), "untracked").unwrap();
        let Inspection::Read(Some(unborn)) =
            monitor.inspect(&initial, &tracker.shared, Trigger::Prompt)
        else {
            panic!("the prompt after git init must find the new repository");
        };
        drop(monitor);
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
        assert_eq!(read(&request).unwrap().host.as_deref(), Some("github.com"));
        git(&repo, &["remote", "add", "source", "sample:group/project"]).unwrap();
        git(&repo, &["config", "branch.feature/日本語.remote", "source"]).unwrap();
        assert_eq!(read(&request).unwrap().host.as_deref(), Some("sample"));
        git(
            &repo,
            &["config", "url.git@gitlab.com:.insteadOf", "sample:"],
        )
        .unwrap();
        assert_eq!(read(&request).unwrap().host.as_deref(), Some("gitlab.com"));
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
        assert_eq!(detached.host.as_deref(), Some("github.com"));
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
        assert_eq!(linked.host.as_deref(), Some("github.com"));
        assert_eq!(linked.changes, Some(Changes::default()));
        check_linked_worktree_reuse(&repo, &request.path, &root.join("Moved"));
        request.path = root.join("Moved");
        let linked = read(&request).unwrap();
        check_linked_worktree_prompts(request, linked);
        std::fs::remove_dir_all(root).unwrap();
    }

    // The expected number of processes is rev-parse and diff, plus the lookups that ran.
    fn check_linked_worktree_reuse(repo: &Path, other: &Path, moved: &Path) {
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let mut check = |path: &Path, processes: usize| {
            let request = Arc::new(Request {
                path: path.into(),
                diff: true,
            });
            let starts = GIT_STARTS.get();
            let Inspection::Read(Some(value)) =
                monitor.inspect(&request, &tracker.shared, Trigger::Refresh)
            else {
                panic!("{path:?}");
            };
            assert_eq!(GIT_STARTS.get() - starts, processes, "{value:?}");
            // Windows cannot rename a folder that is being watched.
            monitor.watches.clear();
            (value.branch, value.host.unwrap())
        };
        let expected = |branch: &str, host: &str| (branch.to_owned(), host.to_owned());
        let other_branch = "feature/other";
        assert_eq!(check(other, 4), expected(other_branch, "github.com"));
        for _ in 0..3 {
            assert_eq!(check(other, 2), expected(other_branch, "github.com"));
        }
        let url = "https://gitlab.example.org/team/project";
        git(repo, &["remote", "set-url", "origin", url]).unwrap();
        assert_eq!(
            check(other, 3),
            expected(other_branch, "gitlab.example.org")
        );
        git(repo, &["config", "extensions.worktreeConfig", "true"]).unwrap();
        check(other, 3);
        let own = ["config", "--worktree", "branch.feature/other.remote"];
        git(other, &[own.as_slice(), &["source"]].concat()).unwrap();
        assert_eq!(check(other, 3), expected(other_branch, "gitlab.com"));
        check(other, 2);
        let next = ["-c", "core.hooksPath=.disabled", "checkout", "-b", "next"];
        git(other, &next).unwrap();
        assert_eq!(check(other, 3), expected("next", "gitlab.example.org"));
        check(other, 2);
        let paths = [other.to_str().unwrap(), moved.to_str().unwrap()];
        git(repo, &["worktree", "move", paths[0], paths[1]]).unwrap();
        assert_eq!(check(moved, 3), expected("next", "gitlab.example.org"));
        check(moved, 2);
    }

    #[test]
    fn submodule_edits_change_the_counts_only_after_a_new_commit() {
        let root = std::env::temp_dir().join(format!("hayatty-submodule-{}", std::process::id()));
        let (source, repo) = (root.join("source"), root.join("project"));
        for path in [&source, &repo] {
            std::fs::create_dir_all(path).unwrap();
            git(path, &["init", "-b", "main"]).unwrap();
        }
        let run = |path: &Path, args: &[&str]| {
            let config = [
                "-c",
                "core.hooksPath=.disabled",
                "-c",
                "protocol.file.allow=always",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ];
            git(path, &[&config, args].concat()).unwrap();
        };
        let commit = ["commit", "--no-gpg-sign", "--allow-empty", "-m", "change"];
        std::fs::write(source.join("file.txt"), "one\n").unwrap();
        run(&source, &["add", "-f", "file.txt"]);
        run(&source, &commit);
        for name in ["edited", "advanced"] {
            run(&repo, &["submodule", "add", source.to_str().unwrap(), name]);
        }
        run(&repo, &commit);
        let request = Request {
            path: repo.clone(),
            diff: true,
        };
        let counts = || read(&request).unwrap().changes.unwrap();
        assert_eq!(counts(), Changes::default());
        std::fs::write(repo.join("edited/file.txt"), "one\ntwo\n").unwrap();
        assert_eq!(counts(), Changes::default());
        run(&repo.join("advanced"), &commit);
        assert_eq!(
            counts(),
            Changes {
                added: 1,
                removed: 1
            }
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn check_linked_worktree_prompts(request: Request, linked: Repository) {
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let linked_dir = Arc::new(request);
        assert!(!monitor.can_skip_prompt(&linked_dir));
        let mut s = Schedule::new();
        let now = Instant::now();
        s.retarget(Some(linked_dir.clone()), None, now);
        let first = s.due.take().unwrap();
        let initial = monitor.inspect(&linked_dir, &tracker.shared, first.trigger);
        assert_eq!(initial, Inspection::Read(Some(linked.clone())));
        assert_eq!(monitor.roots.len(), 2);
        s.complete(&linked_dir, Some(linked), first.trigger, now);
        let starts = GIT_STARTS.get();
        for i in 1..=10 {
            s.prompt(now + Duration::from_secs(i));
            let check = s.due.take().unwrap();
            assert_eq!(
                monitor.inspect(&linked_dir, &tracker.shared, check.trigger),
                Inspection::Skipped
            );
        }
        assert_eq!(GIT_STARTS.get(), starts);
        assert!(!monitor.can_skip_prompt(&Arc::new(Request {
            path: linked_dir.path.clone(),
            diff: false,
        })));
        // A partial watch must not suppress a prompt, even if the worktree is healthy.
        monitor.watches.pop();
        assert!(!monitor.can_skip_prompt(&linked_dir));
        assert!(matches!(
            monitor.inspect(&linked_dir, &tracker.shared, Trigger::Prompt),
            Inspection::Read(Some(_))
        ));
        assert!(GIT_STARTS.get() > starts);
        assert!(monitor.can_skip_prompt(&linked_dir));
        std::fs::remove_dir_all(&linked_dir.path).unwrap();
        assert_eq!(
            monitor.inspect(&linked_dir, &tracker.shared, Trigger::Prompt),
            Inspection::Read(None)
        );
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

    fn slow_git() -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([
            "--ignored",
            "--exact",
            "--nocapture",
            "changes::tests::git_wrapper",
        ]);
        command
    }

    // Git for Windows starts the real executable with the same output pipe.
    #[test]
    #[ignore = "subprocess fixture for obsolete_checks_release_the_git_worker"]
    fn git_wrapper() {
        const CHILD: &str = "HAYATTY_TEST_GIT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("READY");
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        assert!(slow_git().env(CHILD, "1").status().unwrap().success());
    }

    #[test]
    fn obsolete_checks_release_the_git_worker() {
        const TIMEOUT: Duration = Duration::from_secs(8);
        let root = std::env::temp_dir().join(format!("hayatty-cancel-{}", std::process::id()));
        let one = root.join("one");
        let two = root.join("two");
        std::fs::create_dir_all(&two).unwrap();
        std::fs::write(commit_one_line(&two), "one\ntwo\n").unwrap();
        for action in ["switch", "hide", "close"] {
            let (wake, woke) = std::sync::mpsc::channel();
            let mut tracker = Tracker::new(Arc::new(move || {
                let _ = wake.send(());
            }));
            tracker.monitoring.set(true);
            tracker.switch(&one, true, true);
            let shared = tracker.shared.clone();
            {
                let mut state = shared.state.lock().unwrap();
                let due = state.due.unwrap();
                state.start(due, Instant::now());
            }
            let (ready, started) = std::sync::mpsc::channel();
            let (done, finished) = std::sync::mpsc::channel();
            let worker = shared.clone();
            let thread = std::thread::spawn(move || {
                let result = worker.capture(slow_git(), |out| {
                    let mut lines = BufReader::new(out).lines();
                    assert!(lines.any(|line| line.unwrap().contains("READY")));
                    ready.send(()).unwrap();
                    // EOF requires both generations to release the pipe.
                    Some(lines.count())
                });
                // Even a quick restore must not let the old check start another command.
                assert!(worker.capture(slow_git(), |_| Some(())).is_none());
                done.send(result).unwrap();
                if action == "switch" {
                    worker.monitor();
                }
            });
            started.recv_timeout(TIMEOUT).unwrap();
            tracker.switch(&one, true, true);
            tracker.set_window_focus(false);
            tracker.set_window_focus(true);
            assert!(!shared.state.lock().unwrap().cancelled);
            let next = match action {
                "switch" => {
                    tracker.switch(&two, true, true);
                    Some(tracker)
                }
                "hide" => {
                    tracker.set_window_visible(false);
                    tracker.set_window_visible(true);
                    Some(tracker)
                }
                _ => {
                    drop(tracker);
                    None
                }
            };
            assert_eq!(finished.recv_timeout(TIMEOUT).unwrap(), None);
            if let Some(mut tracker) = next
                && action == "switch"
            {
                wait_for(&mut tracker, &woke, |v| {
                    assert_eq!(v.branch, "main");
                    v.changes.is_some_and(|c| c.added == 1)
                });
            }
            thread.join().unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changing_targets_rejects_old_work_even_after_returning_to_the_same_path() {
        let mut s = Schedule::new();
        let now = Instant::now();
        let old = request("Work");
        let latest = request("Work");
        s.retarget(Some(old.clone()), None, now);
        s.due.take();
        s.retarget(Some(request("Home")), None, now);
        s.retarget(Some(latest.clone()), None, now);
        assert!(!s.complete(&old, Some(sample()), Trigger::Refresh, now));
        assert!(s.result.is_none());
        assert_eq!(s.due.take().unwrap().at, now);
        assert!(s.complete(&latest, Some(sample()), Trigger::Refresh, now));
        assert_eq!(s.due, None);
        s.files_changed(&old, now);
        assert_eq!(s.due, None);
        assert!(!s.complete(&latest, Some(sample()), Trigger::Files, now + FILE_INTERVAL));
        s.retarget(None, None, now);
        assert_eq!(s.file_interval, FILE_INTERVAL);
        assert_eq!(s.due, None);
        assert!(s.result.is_none());
    }

    // Stand in for the status thread, which would ask Git.
    fn finish(tracker: &mut Tracker, value: Option<Repository>) -> bool {
        let request = tracker.current.clone().unwrap();
        let mut state = tracker.shared.state.lock().unwrap();
        let changed = state.complete(&request, value, Trigger::Refresh, Instant::now());
        tracker.shared.ready.store(changed, Ordering::Release);
        changed
    }

    type Steps = Arc<Mutex<Vec<(usize, Option<Repository>)>>>;

    /// A tracker whose checks run on the thread of the test. Each wake records how many commands
    /// have started by then, and what the window shows.
    fn recorded() -> (Tracker, Steps) {
        let (steps, source) = (Steps::default(), Arc::new(OnceLock::<Weak<Shared>>::new()));
        let (log, shared) = (steps.clone(), source.clone());
        let tracker = Tracker::new(Arc::new(move || {
            let shared = shared.get().unwrap().upgrade().unwrap();
            let shown = shared.state.lock().unwrap().shown().cloned();
            log.lock().unwrap().push((GIT_STARTS.get(), shown));
        }));
        assert!(source.set(Arc::downgrade(&tracker.shared)).is_ok());
        tracker.monitoring.set(true);
        (tracker, steps)
    }

    /// Begin the check that is due, as the status thread does.
    fn begin(tracker: &Tracker) -> Arc<Request> {
        let mut state = tracker.shared.state.lock().unwrap();
        let due = state.due.unwrap();
        state.start(due, Instant::now());
        tracker.current.clone().unwrap()
    }

    #[test]
    fn a_new_folder_shows_what_each_command_adds() {
        let root = scratch("steps");
        let names = ["main", "linked", "empty"];
        let [main, linked, empty] = names.map(|name| root.join(name));
        repository(&main, "topic", "one\n");
        let url = "https://example.org/project";
        git(&main, &["remote", "add", "origin", url]).unwrap();
        let add = ["worktree", "add", "-b", "other", linked.to_str().unwrap()];
        git(&main, &add).unwrap();
        std::fs::write(main.join("a"), "one\ntwo\n").unwrap();
        std::fs::create_dir(&empty).unwrap();
        git(&empty, &["init", "-b", "new"]).unwrap();
        let status = |name: &str, branch: &str, host: bool, added: Option<u64>| {
            Some(Repository {
                name: name.into(),
                host: host.then(|| "example.org".into()),
                branch: branch.into(),
                changes: added.map(|added| Changes { added, removed: 0 }),
            })
        };
        let mut monitor = Monitor::default();
        let mut check = |(tracker, steps): &mut (Tracker, Steps), path: &Path, diff: bool| {
            tracker.switch(path, diff, true);
            let request = begin(tracker);
            let before = GIT_STARTS.get();
            let found = monitor.inspect(&request, &tracker.shared, Trigger::Refresh);
            let Inspection::Read(value) = found else {
                panic!("{path:?} was skipped");
            };
            let mut steps: Vec<_> = steps.lock().unwrap().drain(..).collect();
            steps.push((GIT_STARTS.get(), value.clone()));
            for (starts, _) in &mut steps {
                *starts -= before;
            }
            finish(tracker, value.clone());
            tracker.switch(path, diff, false);
            assert_eq!(tracker.value, value);
            steps
        };
        let mut window = recorded();
        assert_eq!(
            check(&mut window, &main, true),
            [
                (1, status("main", "topic", false, None)),
                (2, status("main", "topic", false, Some(1))),
                (3, status("main", "topic", true, Some(1))),
            ]
        );
        // The second command finds the common folder of the worktree.
        assert_eq!(
            check(&mut window, &linked, true),
            [
                (2, status("linked", "other", false, None)),
                (3, status("linked", "other", false, Some(0))),
                (4, status("linked", "other", true, Some(0))),
            ]
        );
        // A folder shown before keeps its last status until the check completes.
        std::fs::write(main.join("a"), "one\ntwo\nthree\n").unwrap();
        assert_eq!(
            check(&mut window, &main, true),
            [(2, status("main", "topic", true, Some(2)))]
        );
        // With a known host and no counts, there is nothing to wait for.
        assert_eq!(
            check(&mut window, &main, false),
            [(1, status("main", "topic", true, None))]
        );
        // A known host comes with the branch.
        assert_eq!(
            check(&mut recorded(), &main, true),
            [
                (1, status("main", "topic", true, None)),
                (2, status("main", "topic", true, Some(2))),
            ]
        );
        // Before the first commit, Git tells the branch with one more command.
        let new = status("empty", "new", false, None);
        assert_eq!(
            check(&mut window, &empty, true),
            [(2, new.clone()), (3, new)]
        );
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_branch_switched_during_a_check_does_not_pass_its_host_to_the_other_one() {
        let root = scratch("switched");
        repository(&root, "one", "one\n");
        git(&root, &["branch", "two"]).unwrap();
        for name in ["one", "two"] {
            let url = format!("https://{name}.example.org/project");
            git(&root, &["remote", "add", name, &url]).unwrap();
            git(&root, &["config", &format!("branch.{name}.remote"), name]).unwrap();
        }
        let head = |name: &str| {
            let branch = format!("refs/heads/{name}");
            git(&root, &["symbolic-ref", "HEAD", &branch]).unwrap();
        };
        // The branch changes when the window gets the name, right before Git looks for the remote.
        let next = Arc::new(Mutex::new(Some(root.clone())));
        let mut tracker = Tracker::new(Arc::new(move || {
            if let Some(root) = next.lock().unwrap().take() {
                git(&root, &["symbolic-ref", "HEAD", "refs/heads/two"]).unwrap();
            }
        }));
        tracker.monitoring.set(true);
        tracker.switch(&root, false, true);
        let request = begin(&tracker);
        let mut monitor = Monitor::default();
        let mut check = || {
            let found = monitor.inspect(&request, &tracker.shared, Trigger::Refresh);
            let Inspection::Read(Some(value)) = found else {
                panic!("{found:?}");
            };
            (value.branch, value.host)
        };
        let status = |name: &str| (name.to_owned(), Some(format!("{name}.example.org")));
        assert_eq!(check(), ("one".to_owned(), None));
        assert_eq!(check(), status("two"));
        head("one");
        assert_eq!(check(), status("one"));
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_status_still_being_read_is_shown_but_never_kept() {
        let (mut tracker, _) = recorded();
        let [one, two] = ["one", "two"].map(|name| std::env::temp_dir().join(name));
        let report = |tracker: &Tracker, request: &Arc<Request>, branch: &str| {
            let value = Repository {
                branch: branch.into(),
                ..sample()
            };
            tracker.shared.report(request, &value);
            tracker.shared.ready.load(Ordering::Acquire)
        };
        let branch = |tracker: &Tracker| tracker.value.as_ref().map(|v| v.branch.clone());
        tracker.switch(&one, true, true);
        let left = tracker.current.clone().unwrap();
        // The worker has not seen the new target yet.
        assert!(!report(&tracker, &left, "a"));
        begin(&tracker);
        assert!(report(&tracker, &left, "a"));
        assert!(tracker.switch(&one, true, false));
        assert_eq!(branch(&tracker).as_deref(), Some("a"));
        // Its name is the one that Git gave.
        let name = |path: &Path| tracker.shared.state.lock().unwrap().checked_name(path);
        assert_eq!((name(&one).as_deref(), name(&two)), (Some("Work"), None));

        // Leaving before the check completes forgets it, also after returning to the folder.
        assert!(tracker.switch(&two, true, true));
        assert_eq!(tracker.value, None);
        begin(&tracker);
        assert!(!report(&tracker, &left, "a"));
        tracker.switch(&one, true, true);
        assert_eq!(tracker.value, None);
        let request = begin(&tracker);
        assert!(!report(&tracker, &left, "a"));

        // The repository was removed in the meantime.
        assert!(report(&tracker, &request, "a"));
        assert!(tracker.switch(&one, true, false));
        assert!(finish(&mut tracker, None));
        assert!(tracker.switch(&one, true, false));
        assert_eq!((branch(&tracker), tracker.recent.len()), (None, 0));

        // The rest of the check found nothing more. Keep the status without another repaint.
        assert!(report(&tracker, &request, "main"));
        assert!(tracker.switch(&one, true, false));
        assert!(finish(&mut tracker, Some(sample())));
        assert!(!tracker.switch(&one, true, false));
        assert_eq!(
            (tracker.value.clone(), tracker.recent.len()),
            (Some(sample()), 1)
        );
        let interval = tracker.shared.state.lock().unwrap().file_interval;
        assert_eq!(interval, FILE_INTERVAL);
        // A complete status is not replaced by a part of the next one.
        assert!(!report(&tracker, &request, "b"));
        tracker.switch(&two, true, true);
        tracker.switch(&one, true, true);
        assert_eq!(tracker.value, Some(sample()));
        let request = begin(&tracker);
        assert!(!report(&tracker, &request, "b"));

        // A check cut short by hiding the window leaves its status until the next one completes.
        tracker.switch(&two, true, true);
        let request = begin(&tracker);
        assert!(report(&tracker, &request, "b"));
        assert!(tracker.switch(&two, true, false));
        tracker.set_window_visible(false);
        tracker.set_window_visible(true);
        assert_eq!(branch(&tracker).as_deref(), Some("b"));
        begin(&tracker);
        assert!(finish(&mut tracker, None));
        assert!(tracker.switch(&two, true, false));
        assert_eq!(tracker.value, None);
        tracker.switch(&one, true, true);

        // A hidden window gets nothing.
        tracker.switch(&two, true, true);
        let request = begin(&tracker);
        tracker.set_window_visible(false);
        assert!(!report(&tracker, &request, "b"));
        tracker.set_window_visible(true);
        assert!(!report(&tracker, &request, "b"));
        begin(&tracker);
        assert!(report(&tracker, &request, "b"));
    }

    #[test]
    fn folders_shown_before_start_from_their_last_result() {
        let mut tracker = Tracker::new(Arc::new(|| {}));
        tracker.monitoring.set(true);
        let dir = |name: &str| std::env::temp_dir().join(name);
        let on = |branch: &str| {
            Some(Repository {
                branch: branch.into(),
                ..sample()
            })
        };
        let (one, two) = (dir("one"), dir("two"));
        for (path, value) in [(&one, on("a")), (&two, on("b"))] {
            // Nothing is known on the first visit.
            tracker.switch(path, true, true);
            assert_eq!(tracker.value, None);
            assert!(finish(&mut tracker, value.clone()));
            assert!(tracker.switch(path, true, false));
            assert_eq!(tracker.value, value);
        }
        for _ in 0..3 {
            for (path, value) in [(&one, on("a")), (&two, on("b"))] {
                assert!(tracker.switch(path, true, true));
                assert_eq!(tracker.value, value);
                // The check still runs. The same result needs no repaint.
                assert!(tracker.shared.state.lock().unwrap().due.take().is_some());
                assert!(!finish(&mut tracker, value));
                assert!(!tracker.switch(path, true, false));
            }
        }
        // The branch changed while the other folder was open.
        tracker.switch(&one, true, true);
        assert!(finish(&mut tracker, on("c")));
        assert!(tracker.switch(&one, true, false));
        assert_eq!(tracker.value, on("c"));
        // Leaving before the check completes keeps the last result.
        tracker.switch(&two, true, true);
        tracker.switch(&one, true, true);
        assert_eq!(tracker.value, on("c"));
        // The line count setting has results of its own.
        tracker.switch(&one, false, true);
        assert_eq!(tracker.value, None);
        // A folder that is no longer a repository does not come back.
        tracker.switch(&one, true, true);
        assert!(finish(&mut tracker, None));
        assert!(tracker.switch(&one, true, false));
        tracker.switch(&two, true, true);
        assert_eq!(tracker.value, on("b"));
        tracker.switch(&one, true, true);
        assert_eq!(tracker.value, None);
        // Only a few folders are remembered.
        for i in 0..2 * RECENT {
            tracker.switch(&dir(&format!("other{i}")), true, true);
            finish(&mut tracker, on("d"));
            tracker.switch(&dir(&format!("other{i}")), true, false);
        }
        assert!(tracker.recent.len() <= RECENT);
        tracker.switch(&two, true, true);
        assert_eq!(tracker.value, None);
    }

    #[test]
    fn returning_to_the_window_asks_git_only_after_a_change() {
        let mut s = Schedule::new();
        let dir = request("Work");
        let now = Instant::now();
        s.retarget(Some(dir.clone()), None, now);
        // The first check has not run yet.
        s.focus(true, now);
        #[cfg(target_os = "macos")]
        assert!(std::mem::take(&mut s.retry_git));
        assert_eq!(s.due.take().unwrap().trigger, Trigger::Refresh);
        assert!(s.complete(&dir, Some(sample()), Trigger::Refresh, now));
        let later = now + Duration::from_secs(5);
        s.focus(false, later);
        assert_eq!(s.due, None);
        #[cfg(target_os = "macos")]
        assert!(!s.retry_git);
        // `Monitor::inspect` skips this trigger while its watches are quiet.
        s.focus(true, later);
        #[cfg(target_os = "macos")]
        assert!(s.retry_git);
        let check = s.due.take().unwrap();
        assert_eq!(check.at, later + watch::SETTLE);
        assert_eq!(check.trigger, Trigger::Prompt);
        // A change that arrives before the check makes it read again.
        s.focus(true, later);
        s.files_changed(&dir, later);
        assert_ne!(s.due.take().unwrap().trigger, Trigger::Prompt);
    }

    #[test]
    fn checking_an_untracked_folder_starts_no_git_and_notices_a_new_parent_repository() {
        let root = scratch("outside");
        let path = root.join("nested");
        std::fs::create_dir(&path).unwrap();
        let request = Arc::new(Request { path, diff: false });
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let starts = GIT_STARTS.get();
        for trigger in [Trigger::Refresh, Trigger::Prompt, Trigger::Prompt] {
            assert_eq!(
                monitor.inspect(&request, &tracker.shared, trigger),
                Inspection::Read(None)
            );
        }
        assert_eq!(GIT_STARTS.get(), starts);
        git(&root, &["init", "-b", "new"]).unwrap();
        assert_eq!(
            branch_of(monitor.inspect(&request, &tracker.shared, Trigger::Prompt)),
            "new"
        );
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_quiet_worktree_keeps_its_status_across_directories_but_an_edit_is_read() {
        let root = scratch("inside");
        let make = |name: &str| {
            let path = root.join(name);
            std::fs::create_dir(&path).unwrap();
            Arc::new(Request { path, diff: true })
        };
        let (src, docs, child) = (make("src"), make("docs"), make("child"));
        repository(&root, "outer", "one\n");
        repository(&child.path, "inner", "other\n");
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let earlier = monitor.inspect(&src, &tracker.shared, Trigger::Refresh);
        assert_eq!(branch_of(earlier), "outer");
        // Flush the notifications from the setup and Git's reads.
        let limit = Instant::now() + Duration::from_secs(10);
        while monitor.inspect(&src, &tracker.shared, Trigger::Prompt) != Inspection::Skipped {
            assert!(Instant::now() < limit);
        }
        let starts = GIT_STARTS.get();
        let later = monitor.inspect(&docs, &tracker.shared, Trigger::Refresh);
        assert_eq!(branch_of(later), "outer");
        assert_eq!(GIT_STARTS.get(), starts);
        assert!(monitor.can_skip_prompt(&docs));
        std::fs::write(root.join("a"), "one\ntwo\n").unwrap();
        let Inspection::Read(Some(value)) =
            monitor.inspect(&src, &tracker.shared, Trigger::Refresh)
        else {
            panic!("expected an updated count");
        };
        assert_eq!(value.changes.unwrap().added, 1);
        assert_eq!(
            branch_of(monitor.inspect(&child, &tracker.shared, Trigger::Refresh)),
            "inner"
        );
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn switching_inside_a_known_worktree_keeps_the_status_while_git_checks() {
        let mut tracker = Tracker::new(Arc::new(|| {}));
        tracker.monitoring.set(true);
        let root = std::env::temp_dir().join("Work");
        let src = root.join("src");
        let docs = root.join("docs");
        tracker.switch(&src, false, true);
        finish(&mut tracker, Some(sample()));
        tracker.shared.state.lock().unwrap().worktree = Some(root.clone());
        tracker.switch(&src, false, false);
        assert!(!tracker.switch(&docs, false, true));
        assert_eq!(tracker.value, Some(sample()));
        // A nested repository can still be returned by the worker.
        let inner = Repository {
            name: "docs".into(),
            ..sample()
        };
        assert!(finish(&mut tracker, Some(inner.clone())));
        assert!(tracker.switch(&docs, false, false));
        assert_eq!(tracker.value, Some(inner));
    }

    #[test]
    fn moving_between_repositories_looks_up_each_remote_once() {
        let root = std::env::temp_dir().join(format!("hayatty-remotes-{}", std::process::id()));
        let names = ["one", "two", "tree"];
        let [one, two, tree] = names.map(|name| root.join(name));
        for repo in [&one, &two] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "-b", "main"]).unwrap();
            let url = format!(
                "https://{}.example.org/project",
                names[usize::from(repo == &two)]
            );
            git(repo, &["remote", "add", "origin", &url]).unwrap();
            let commit = "-c core.hooksPath=.disabled -c user.name=Test \
                -c user.email=test@example.invalid commit --no-gpg-sign --allow-empty -m initial";
            git(repo, &commit.split_ascii_whitespace().collect::<Vec<_>>()).unwrap();
        }
        let add = [
            "-c",
            "core.hooksPath=.disabled",
            "worktree",
            "add",
            "-b",
            "next",
        ];
        git(&one, &[add.as_slice(), &[tree.to_str().unwrap()]].concat()).unwrap();
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let mut check = |path: &Path, processes: usize| {
            let request = Arc::new(Request {
                path: path.into(),
                diff: true,
            });
            let starts = GIT_STARTS.get();
            let value = monitor.inspect(&request, &tracker.shared, Trigger::Refresh);
            assert_eq!(GIT_STARTS.get() - starts, processes, "{path:?}");
            match value {
                Inspection::Read(value) => value.map(|v| v.host.unwrap()),
                Inspection::Skipped => panic!("{path:?}"),
            }
        };
        let host = |name: &str| Some(format!("{name}.example.org"));
        // rev-parse and diff, then the remote and the common folder of the worktree.
        assert_eq!(check(&one, 3), host("one"));
        assert_eq!(check(&two, 3), host("two"));
        assert_eq!(check(&tree, 4), host("one"));
        for _ in 0..2 {
            // A folder outside any repository does not forget them.
            assert_eq!(check(&root, 0), None);
            assert_eq!(check(&one, 2), host("one"));
            assert_eq!(check(&two, 2), host("two"));
            assert_eq!(check(&tree, 2), host("one"));
        }
        let url = "https://new.example.org/project";
        git(&two, &["remote", "set-url", "origin", url]).unwrap();
        assert_eq!(check(&one, 2), host("one"));
        assert_eq!(check(&two, 3), host("new"));
        assert_eq!(check(&two, 2), host("new"));
        assert_eq!((monitor.links.len(), monitor.remotes.len()), (1, 3));
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn prompts_coalesce_and_idle_windows_do_not_poll() {
        let mut s = Schedule::new();
        let now = Instant::now();
        let dir = request("Work");
        s.retarget(Some(dir.clone()), None, now);
        s.due.take();
        for _ in 0..1000 {
            s.prompt(now);
        }
        assert!(s.complete(&dir, Some(sample()), Trigger::Refresh, now));
        for ms in 1..250 {
            s.prompt(now + Duration::from_millis(ms));
            assert_eq!(s.due.unwrap().at, now + MIN_INTERVAL);
        }
        s.focus(false, now);
        let check = s.due.take().unwrap();
        assert_eq!(check.at, now + MIN_INTERVAL);
        assert!(!s.complete(&dir, Some(sample()), check.trigger, check.at));
        assert_eq!(s.due, None);
        for _ in 0..100 {
            s.files_changed(&dir, now + MIN_INTERVAL);
        }
        assert_eq!(s.due.take().unwrap().at, now + MIN_INTERVAL + FILE_INTERVAL);
        let later = now + FILE_INTERVAL + Duration::from_secs(1);
        s.focus(true, later);
        assert_eq!(s.due.take().unwrap().at, later + watch::SETTLE);
        assert!(s.complete(&dir, None, Trigger::Refresh, later));
        assert_eq!(s.due, None);
    }

    #[test]
    fn unchanged_notifications_back_off_but_never_start_an_idle_poll() {
        let mut s = Schedule::new();
        let dir = request("Work");
        let mut now = Instant::now();
        s.retarget(Some(dir.clone()), None, now);
        let first = s.due.take().unwrap();
        assert!(s.complete(&dir, Some(sample()), first.trigger, now));
        for seconds in [2, 4, 8, 16, 30, 30] {
            assert_eq!(s.due, None);
            for ms in (0..seconds * 1000).step_by(50) {
                s.files_changed(&dir, now + Duration::from_millis(ms));
            }
            let check = s.due.take().unwrap();
            now += Duration::from_secs(seconds);
            assert_eq!(check.at, now);
            assert_eq!(check.trigger, Trigger::Files);
            // macOS can report another change before the Git process exits.
            s.files_changed(&dir, now);
            assert!(!s.complete(&dir, Some(sample()), check.trigger, now));
            assert_eq!(s.due.take().unwrap().at, now + s.file_interval);
        }
        let changed = Repository {
            branch: "other".into(),
            ..sample()
        };
        s.files_changed(&dir, now);
        let check = s.due.take().unwrap();
        assert!(s.complete(&dir, Some(changed), check.trigger, check.at));
        assert_eq!(s.file_interval, FILE_INTERVAL);
        assert_eq!(s.due, None);
    }

    #[test]
    fn prompt_and_focus_expedite_a_pending_change_and_reset_the_delay() {
        let mut s = Schedule::new();
        let dir = request("Work");
        let mut now = Instant::now();
        s.retarget(Some(dir.clone()), None, now);
        s.due.take();
        assert!(s.complete(&dir, Some(sample()), Trigger::Refresh, now));
        for prompt in [true, false] {
            s.files_changed(&dir, now);
            let check = s.due.take().unwrap();
            now = check.at;
            assert!(!s.complete(&dir, Some(sample()), check.trigger, now));
            assert_eq!(s.file_interval, FILE_INTERVAL * 2);
            s.files_changed(&dir, now);
            if prompt {
                s.prompt(now);
                s.prompt(now);
            } else {
                s.focus(false, now);
                s.focus(true, now);
            }
            let expedited = s.due.take().unwrap();
            assert_eq!(expedited.at, now + MIN_INTERVAL);
            assert_eq!(expedited.trigger, Trigger::Refresh);
            now = expedited.at;
            assert!(!s.complete(&dir, Some(sample()), expedited.trigger, now));
            assert_eq!(s.file_interval, FILE_INTERVAL);
            assert_eq!(s.due, None);
        }
    }

    #[test]
    fn a_notification_after_a_skipped_prompt_starts_one_early_check() {
        let mut s = Schedule::new();
        let dir = request("Work");
        let mut now = Instant::now();
        s.retarget(Some(dir.clone()), None, now);
        let start = |s: &mut Schedule| {
            let check = s.due.unwrap();
            s.start(check, check.at);
            assert_eq!(s.due, None);
            check
        };
        start(&mut s);
        assert!(s.complete(&dir, Some(sample()), Trigger::Refresh, now));

        // Windows reports writes at once and keeps its usual delay.
        let early = if cfg!(windows) {
            MIN_INTERVAL
        } else {
            Duration::ZERO
        };
        for (delay, wait) in [
            (Duration::ZERO, early),
            (Duration::from_millis(200), early),
            (Duration::from_secs(1), MIN_INTERVAL),
        ] {
            now += Duration::from_secs(60);
            s.prompt(now);
            let prompt = start(&mut s);
            assert_eq!(prompt.at, now + watch::SETTLE);
            assert_eq!(prompt.trigger, Trigger::Prompt);
            let notified = prompt.at + delay;
            for wait in [wait, MIN_INTERVAL] {
                s.files_changed(&dir, notified);
                assert_eq!(start(&mut s).at, notified + wait, "{delay:?}");
            }
        }

        // If the prompt was not skipped, Git has read everything written so far.
        now += Duration::from_secs(60);
        s.prompt(now);
        let prompt = start(&mut s);
        assert!(!s.complete(&dir, Some(sample()), prompt.trigger, now));
        s.files_changed(&dir, now + MIN_INTERVAL);
        assert_eq!(start(&mut s).at, now + FILE_INTERVAL);

        // The next command can end while Git is still reading.
        s.prompt(now);
        assert!(!s.complete(&dir, Some(sample()), Trigger::Files, now));
        let prompt = start(&mut s);
        assert_eq!(prompt.at, now + MIN_INTERVAL);
        assert_eq!(prompt.trigger, Trigger::Prompt);

        // Another folder has no finished command to wait for.
        s.retarget(Some(dir.clone()), None, now);
        start(&mut s);
        s.files_changed(&dir, now);
        assert_eq!(start(&mut s).at, now + MIN_INTERVAL);
    }

    #[test]
    fn work_left_in_the_background_gets_one_early_check() {
        let mut s = Schedule::new();
        let dir = request("Work");
        let now = Instant::now();
        s.retarget(Some(dir.clone()), None, now);
        s.due = None;
        assert!(s.complete(&dir, Some(sample()), Trigger::Refresh, now));
        let counts = |added| {
            let mut value = sample();
            value.changes = Some(Changes { added, removed: 0 });
            Some(value)
        };
        let next = |s: &mut Schedule| {
            s.files_changed(&dir, now);
            s.due.take().unwrap().at - now
        };
        let twice = 2 * FILE_INTERVAL;
        let (trigger, follow_up, unchanged, after_follow_up) = if cfg!(windows) {
            (Trigger::Refresh, FILE_INTERVAL, FILE_INTERVAL, twice)
        } else {
            (Trigger::PromptFiles, MIN_INTERVAL, twice, FILE_INTERVAL)
        };

        // A notification makes the waiting prompt read, but does not move it.
        s.prompt(now);
        let at = s.due.unwrap().at;
        s.files_changed(&dir, now);
        assert_eq!(s.due.take(), Some(Check { at, trigger }));

        // The next one can arrive while Git is running or after that.
        s.files_changed(&dir, now);
        assert!(s.complete(&dir, counts(11), trigger, now));
        assert_eq!(s.due.take().unwrap().at - now, follow_up);
        assert_eq!(next(&mut s), follow_up);
        assert!(s.complete(&dir, counts(12), Trigger::Files, now));
        assert_eq!(next(&mut s), FILE_INTERVAL);

        // Writes to ignored files back off as they do without a prompt.
        assert!(!s.complete(&dir, counts(12), trigger, now));
        assert_eq!(next(&mut s), unchanged);

        // An early check that finds nothing does not make the next one wait longer.
        assert!(s.complete(&dir, counts(13), trigger, now));
        for wait in [after_follow_up, 2 * after_follow_up] {
            assert!(!s.complete(&dir, counts(13), Trigger::Files, now));
            assert_eq!(next(&mut s), wait);
        }
    }

    /// Take each status that arrives until `done` accepts it at the end of a check. A check can report
    /// more than once.
    fn wait_for(
        tracker: &mut Tracker,
        woke: &std::sync::mpsc::Receiver<()>,
        done: impl Fn(&Repository) -> bool,
    ) {
        let request = tracker.current.clone().unwrap();
        let reading = |tracker: &Tracker| tracker.shared.state.lock().unwrap().partial.is_some();
        while reading(tracker) || !tracker.value.as_ref().is_some_and(&done) {
            woke.recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("no more changes after {:?}", tracker.value));
            tracker.switch(&request.path, request.diff, false);
        }
    }

    fn commit_one_line(root: &Path) -> PathBuf {
        git(root, &["init", "-b", "main"]).unwrap();
        let file = root.join("file.txt");
        std::fs::write(&file, "one\n").unwrap();
        git(
            root,
            &["-c", "core.hooksPath=.disabled", "add", "-f", "file.txt"],
        )
        .unwrap();
        git(
            root,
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
        file
    }

    #[test]
    fn a_failed_count_is_tried_again_at_the_next_prompt() {
        let root = std::env::temp_dir().join(format!("hayatty-failed-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        commit_one_line(&root);
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let request = Arc::new(Request {
            path: root.clone(),
            diff: true,
        });
        let mut check = |trigger| {
            let Inspection::Read(Some(value)) = monitor.inspect(&request, &tracker.shared, trigger)
            else {
                panic!("{trigger:?}");
            };
            (value.changes, monitor.read_all)
        };
        let index = root.join(".git").join("index");
        let saved = std::fs::read(&index).unwrap();
        std::fs::write(&index, "broken").unwrap();
        assert_eq!(check(Trigger::Refresh), (None, false));
        std::fs::write(&index, saved).unwrap();
        assert_eq!(check(Trigger::Prompt), (Some(Changes::default()), true));
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_write_that_git_misses_is_always_reported() {
        let root = std::env::temp_dir().join(format!("hayatty-missed-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = commit_one_line(&root);
        // Git reads this file next. That gives a write enough time to get its number.
        std::fs::write(root.join("large.txt"), "one\n".repeat(2_000_000)).unwrap();
        let add = ["-c", "core.hooksPath=.disabled", "add", "-f", "large.txt"];
        git(&root, &add).unwrap();
        let tracker = Tracker::new(Arc::new(|| {}));
        let mut monitor = Monitor::default();
        let request = Arc::new(Request {
            path: root.clone(),
            diff: true,
        });
        let state = || tracker.shared.state.lock().unwrap();
        state().target = Some(request.clone());
        monitor.inspect(&request, &tracker.shared, Trigger::Refresh);
        let start = Instant::now();
        monitor.inspect(&request, &tracker.shared, Trigger::Refresh);
        let length = start.elapsed();
        for added in 1..=6 {
            // Let the previous write get its number, so that only this one can be newer.
            std::thread::sleep(Duration::from_millis(50));
            state().due = None;
            let inspection = std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(length * added / 6);
                    std::fs::write(&file, "one\n".repeat(added as usize + 1)).unwrap();
                });
                monitor.inspect(&request, &tracker.shared, Trigger::Refresh)
            });
            let Inspection::Read(Some(value)) = inspection else {
                panic!("{added}");
            };
            let expected = 2_000_000 + u64::from(added);
            let seen = value.changes.is_some_and(|c| c.added == expected);
            let start = Instant::now();
            while !seen && state().due.is_none() {
                assert!(start.elapsed() < Duration::from_secs(10), "{added}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        drop(monitor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_linked_git_directory_reports_commits_and_branch_changes() {
        let root = std::env::temp_dir().join(format!("hayatty-git-link-{}", std::process::id()));
        let repo = root.join("work");
        std::fs::create_dir_all(&repo).unwrap();
        let file = commit_one_line(&repo);
        std::fs::write(file, "one\ntwo\n").unwrap();
        let dot = repo.join(".git");
        let metadata = root.join("metadata");
        std::fs::rename(&dot, &metadata).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("powershell.exe")
                .current_dir(&repo)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    r"New-Item -ItemType Junction -Path .git -Target (Resolve-Path -LiteralPath ..\metadata).Path -ErrorAction Stop | Out-Null",
                ])
                .status()
                .unwrap()
                .success()
        );
        #[cfg(target_os = "macos")]
        std::os::unix::fs::symlink("../metadata", &dot).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let mut tracker = Tracker::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        tracker.switch(&repo, true, true);
        wait_for(&mut tracker, &rx, |v| {
            v.changes.is_some_and(|c| c.added == 1)
        });

        let hooks = ["-c", "core.hooksPath=.disabled"];
        let user = [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ];
        let commit = ["commit", "--no-gpg-sign", "-am", "second"];
        git(&repo, &[&hooks[..], &user, &commit].concat()).unwrap();
        tracker.switch(&repo, true, true);
        wait_for(&mut tracker, &rx, |v| v.changes == Some(Changes::default()));

        // No prompt this time. Only the external Git directory changes.
        git(&repo, &[&hooks[..], &["checkout", "-b", "topic"]].concat()).unwrap();
        wait_for(&mut tracker, &rx, |v| v.branch == "topic");
        drop(tracker);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn external_edits_and_ref_changes_wake_the_selected_repo() {
        let root = std::env::temp_dir().join(format!("hayatty-events-{}", std::process::id()));
        let sub = root.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        let file = commit_one_line(&root);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut tracker = Tracker::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        tracker.switch(&sub, true, true);
        wait_for(&mut tracker, &rx, |v| {
            v.branch == "main" && v.changes == Some(Changes::default())
        });
        tracker.set_window_focus(false);
        std::fs::write(&file, "one\ntwo\n").unwrap();
        wait_for(&mut tracker, &rx, |v| {
            v.changes.is_some_and(|c| c.added == 1)
        });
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
        wait_for(&mut tracker, &rx, |v| v.branch == "external");
        git(
            &root,
            &["remote", "add", "origin", "https://github.com/team/example"],
        )
        .unwrap();
        wait_for(&mut tracker, &rx, |v| {
            v.host.as_deref() == Some("github.com")
        });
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
        assert!(!tracker.monitoring.get());
        tracker.set_window_visible(false);
        tracker.switch(&root.join("other"), true, true);
        tracker.switch(&root, false, true);
        tracker.set_window_focus(false);
        tracker.set_window_focus(true);
        assert!(tracker.shared.state.lock().unwrap().due.is_none());
        assert!(!tracker.monitoring.get());
        assert!(rx.try_recv().is_err());
        tracker.set_window_visible(true);
        assert!(tracker.monitoring.get());
        wait_for(&mut tracker, &rx, |v| v.branch == "feature/visible");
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
