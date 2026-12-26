//! OSC 7501. 同じ id の報告を置き換え、同じ優先度では最後の報告を選ぶ。
use crate::{Notification, Outcome, Terminal, payload::Decoder};

const LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Error,
    Blocked(Option<BlockReason>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockReason {
    Permission,
    Question,
    Auth,
}

impl ProgramState {
    pub fn priority(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Working => 1,
            Self::Done => 2,
            Self::Error => 3,
            Self::Blocked(_) => 4,
        }
    }

    fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProgramStatus {
    pub state: ProgramState,
    pub progress: Option<u8>,
}

struct Record {
    id: Box<str>,
    status: ProgramStatus,
    app: Option<Box<str>>,
    title: String,
    message: String,
    pending: bool,
}

#[derive(Default)]
pub(crate) struct Programs {
    records: Vec<Record>,
    best: usize,
    pending: bool,
    has_finished: bool,
}

impl Programs {
    fn update(&mut self, mut record: Record) {
        let previous = if let Some(i) = self.records.iter().position(|r| r.id == record.id) {
            Some(self.records.remove(i))
        } else {
            if self.records.len() == LIMIT {
                self.records.remove(0);
            }
            None
        };
        let state = record.status.state;
        record.pending = match previous {
            Some(old) if old.status.state.priority() == state.priority() => old.pending,
            _ => state.finished() || matches!(state, ProgramState::Blocked(_)),
        };
        self.pending |= record.pending;
        self.has_finished |= state.finished();
        self.records.push(record);
        self.choose();
    }

    fn choose(&mut self) {
        self.best = self
            .records
            .iter()
            .enumerate()
            .max_by_key(|(_, r)| r.status.state.priority())
            .map_or(0, |(i, _)| i);
    }
}

fn segment(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

fn decode(value: &str, limit: usize) -> Result<String, Outcome> {
    if value.len() > limit.div_ceil(3) * 4 {
        return Err(Outcome::Dropped);
    }
    let mut out = Vec::new();
    let mut decoder = Decoder::default();
    decoder.push(value.as_bytes(), &mut out, limit)?;
    decoder.finish(&mut out, limit)?;
    let text = String::from_utf8(out).map_err(|_| Outcome::Malformed)?;
    if crate::title::unsafe_label(&text) {
        return Err(Outcome::Malformed);
    }
    Ok(text)
}

enum Change<'a> {
    Clear(&'a str),
    Set(Record),
}

fn parse(bytes: &[u8]) -> Result<Change<'_>, Outcome> {
    use ProgramState::*;
    let text = std::str::from_utf8(bytes).map_err(|_| Outcome::Malformed)?;
    let (mut state, mut id, mut app, mut reason, mut progress) = ("", "", None, None, None);
    let (mut title, mut message) = (String::new(), String::new());
    for pair in text.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim_ascii(), value.trim_ascii());
        if key.len() > 16 {
            return Err(Outcome::Dropped);
        }
        match key {
            "state" => state = value,
            "id" => {
                if value.len() > 128 || value.split('/').count() > 8 {
                    return Err(Outcome::Dropped);
                }
                if !value.split('/').all(segment) {
                    return Err(Outcome::Malformed);
                }
                id = value;
            }
            "app" if value.len() > 32 => return Err(Outcome::Dropped),
            "app" => app = segment(value).then_some(value),
            "kind" => {
                reason = match value {
                    "auth" => Some(BlockReason::Auth),
                    "permission" => Some(BlockReason::Permission),
                    "question" => Some(BlockReason::Question),
                    _ => None,
                }
            }
            "progress" => {
                progress = value
                    .parse::<u8>()
                    .ok()
                    .filter(|n| *n <= 100 && value.bytes().all(|b| b.is_ascii_digit()))
            }
            "title" => title = decode(value, 192)?,
            "msg" => message = decode(value, 2048)?,
            _ => {}
        }
    }
    let state = match state {
        "clear" => return Ok(Change::Clear(id)),
        "idle" => Idle,
        "working" => Working,
        "done" => Done,
        "error" => Error,
        "blocked" => Blocked(reason),
        _ => return Err(Outcome::Ignored),
    };
    if !matches!(state, Working | Blocked(_)) {
        progress = None;
    }
    Ok(Change::Set(Record {
        id: id.into(),
        status: ProgramStatus { state, progress },
        app: app.map(Into::into),
        title,
        message,
        pending: false,
    }))
}

impl Terminal {
    pub fn program_status(&self) -> Option<ProgramStatus> {
        let p = self.pext.programs.as_ref()?;
        Some(p.records[p.best].status)
    }

    /// app は表示名にせず、指定のある一番近い祖先から継承する。
    pub fn program_app(&self) -> Option<&str> {
        let p = self.pext.programs.as_ref()?;
        let mut id = p.records[p.best].id.as_ref();
        loop {
            if let Some(app) = p
                .records
                .iter()
                .find(|r| r.id.as_ref() == id)
                .and_then(|r| r.app.as_deref())
            {
                return Some(app);
            }
            if id.is_empty() {
                return None;
            }
            id = id.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
    }

    /// 一度に届いた変更をまとめる。既に消えた報告からは通知を作らない。
    pub fn take_program_notification(&mut self) -> Option<(ProgramState, Notification)> {
        let p = self.pext.programs.as_mut()?;
        if !std::mem::take(&mut p.pending) {
            return None;
        }
        let r = p
            .records
            .iter_mut()
            .filter_map(|r| std::mem::take(&mut r.pending).then_some(r))
            .max_by_key(|r| r.status.state.priority())?;
        Some((
            r.status.state,
            Notification {
                title: r.title.clone(),
                body: r.message.clone(),
            },
        ))
    }

    fn retain_programs(&mut self, keep: impl Fn(&Record) -> bool) {
        if let Some(p) = self.pext.programs.as_mut() {
            p.records.retain(keep);
            if p.records.is_empty() {
                self.pext.programs = None;
            } else {
                p.choose();
            }
        }
    }

    /// ログの終了時に、完了や失敗を含むすべての OSC 7501 の報告を破棄する。
    pub fn clear_programs(&mut self) {
        self.pext.programs = None;
    }

    pub(crate) fn end_programs(&mut self) {
        self.retain_programs(|r| r.status.state.finished());
    }

    pub fn acknowledge_programs(&mut self) -> bool {
        if !self
            .pext
            .programs
            .as_mut()
            .is_some_and(|p| std::mem::take(&mut p.has_finished))
        {
            return false;
        }
        let before = self.program_status();
        self.retain_programs(|r| !r.status.state.finished());
        self.program_status() != before
    }

    pub(crate) fn osc_program(&mut self, rest: &[u8], bel: bool) -> Outcome {
        // ESC ] 7501 ; 本文 BEL または ESC バックスラッシュ。
        if rest.len() + if bel { 8 } else { 9 } > 4096 {
            return Outcome::Dropped;
        }
        if rest == b"?" {
            return self.reply(if bel {
                b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07"
            } else {
                b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
            });
        }
        match parse(rest) {
            Err(outcome) => return outcome,
            Ok(Change::Clear(id)) => self.retain_programs(|r| {
                !id.is_empty()
                    && r.id.as_ref() != id
                    && !r
                        .id
                        .strip_prefix(id)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            }),
            Ok(Change::Set(record)) => self.pext.programs.get_or_insert_default().update(record),
        }
        self.pext.program_seen = true;
        self.pext.progress = None;
        Outcome::Executed
    }
}

#[cfg(test)]
mod tests {
    use super::{ProgramState::*, *};

    fn report(t: &mut Terminal, text: &str) {
        t.feed(format!("\x1b]7501;{text}\x07").as_bytes());
    }

    #[test]
    fn only_changes_to_an_actionable_state_notify() {
        let input = b"\x1b]7501;state=working:progress=1\x07\x1b]7501;state=blocked:kind=permission:progress=45:title=VGFzaw:msg=5pel5pys\x1b\\";
        for i in 0..=input.len() {
            let mut t = Terminal::new(8, 2, Default::default());
            for part in [&input[..i], &input[i..]] {
                assert!(part.is_empty() || t.is_tab_status_run(part), "{i}");
                t.feed(part);
            }
            let (state, n) = t.take_program_notification().unwrap();
            assert_eq!(state, Blocked(Some(BlockReason::Permission)));
            assert_eq!(n.title, "Task");
            assert_eq!(n.body, "日本");
            assert_eq!(t.program_status().unwrap().progress, Some(45));
            report(&mut t, "state=blocked:progress=50:kind=question");
            assert!(t.take_program_notification().is_none());
            report(&mut t, "state=error");
            let (state, n) = t.take_program_notification().unwrap();
            assert_eq!(state, Error);
            assert_eq!(n, Notification::default());
            assert_eq!(t.program_status().unwrap().progress, None);
        }
    }

    #[test]
    fn invalid_input_never_replaces_a_record() {
        let mut t = Terminal::new(8, 2, Default::default());
        report(&mut t, "state=idle");
        for bad in [
            "id=",
            "id=/a",
            "id=a//b",
            "id=a/b/c/d/e/f/g/h/i",
            "msg=Cg==",
            "msg=8A==",
            "title=4oCu",
            "title=???",
            "msg=QU\nJD",
            "msg=QQ==:msg=AAAA",
            &format!("msg={}", "A".repeat(2732)),
            &format!("title={}", "A".repeat(257)),
            &format!("app={}", "a".repeat(33)),
            &format!("x={}", "a".repeat(4076)),
        ] {
            report(&mut t, &format!("state=done:{bad}"));
            assert_eq!(t.program_status().unwrap().state, Idle, "{bad}");
            assert!(t.take_program_notification().is_none());
        }
        t.feed(b"\x1b]7501;state=done:msg=\xff\x07\x1b]7501;state=clear:title=YQ==\x18");
        assert_eq!(t.program_status().unwrap().state, Idle);
        assert!(t.take_replies().is_empty());
        report(&mut t, &format!("state=done:x={}", "a".repeat(4075)));
        assert_eq!(t.program_status().unwrap().state, Done);
    }

    #[test]
    fn priority_lifetime_and_hierarchical_clear() {
        let mut t = Terminal::new(8, 2, Default::default());
        report(&mut t, "state=idle:app=root");
        report(&mut t, "state=working:id=a:app=build");
        report(&mut t, "state=blocked:kind=auth:id=a/b/test");
        report(&mut t, "state=error:id=ab");
        report(&mut t, "state=done:id=c");
        assert_eq!(t.program_app(), Some("build"));
        assert_eq!(
            t.take_program_notification().unwrap().0,
            Blocked(Some(BlockReason::Auth))
        );
        t.feed(b"\x1b[!p\x1b[?1049h\x1b[?1049l");
        assert_eq!(t.program_app(), Some("build"));
        report(&mut t, "state=clear:id=a");
        assert_eq!(t.program_app(), Some("root"));
        assert_eq!(t.program_status().unwrap().state, Error);
        report(&mut t, "state=clear:id=ab");
        report(&mut t, "state=blocked");
        t.feed(b"\x1b]133;A\x07");
        assert!(t.take_program_notification().is_none());
        assert_eq!(t.program_status().unwrap().state, Done);
        assert!(t.acknowledge_programs());
        assert!(t.pext.programs.is_none());
        report(&mut t, "state=working");
        t.finish_shell(Some(0), "Exit", crate::Color::rgb(0, 0, 0));
        assert!(t.pext.programs.is_none());
    }

    #[test]
    fn bounded_records_evict_the_least_recently_updated_and_release_on_reset() {
        let mut t = Terminal::new(8, 2, Default::default());
        report(&mut t, "state=clear");
        assert!(t.pext.programs.is_none());
        for i in 0..LIMIT {
            report(&mut t, &format!("state=working:id={i}"));
        }
        report(&mut t, "state=done:id=0");
        report(&mut t, "state=working:id=extra");
        let records = &t.pext.programs.as_ref().unwrap().records;
        assert_eq!(records.len(), LIMIT);
        assert!(!records.iter().any(|r| r.id.as_ref() == "1"));
        assert_eq!(t.program_status().unwrap().state, Done);
        report(&mut t, "state=clear");
        t.feed(b"\x1b]9;4;1;20\x07");
        assert!(t.pext.programs.is_none());
        assert!(t.progress().is_none());
        report(&mut t, "state=error");
        t.feed(b"\x1bc\x1b]9;4;1;20\x07");
        assert!(t.pext.programs.is_none());
        assert!(t.progress().is_some());
    }
}
