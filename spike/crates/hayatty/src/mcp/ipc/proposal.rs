//! Only the open panel can invite a proposal. No terminal input is generated.
use super::{Phase, Share, State, valid_id};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const REVIEW_TIME: Duration = Duration::from_secs(120);
pub const COMMAND_LIMIT: usize = 120;
pub const HOST_LIMIT: usize = 40;

#[derive(serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub target_id: String,
    request_id: String,
    pub intended_host: String,
    pub command: String,
}

impl Proposal {
    pub fn valid_destination(&self) -> bool {
        valid_id(&self.target_id)
            && valid_id(&self.request_id)
            && (1..=HOST_LIMIT).contains(&self.intended_host.len())
            && self
                .intended_host
                .bytes()
                .any(|b| b.is_ascii_alphanumeric())
            && self
                .intended_host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:_-".contains(&b))
    }
}

pub(in crate::mcp) fn validate_command(command: &str) -> Result<(), String> {
    if command.is_empty() {
        return Err("Command cannot be empty.".into());
    }
    if command.contains(['\r', '\n']) {
        return Err("Remove line breaks. A command must fit on one line.".into());
    }
    for c in command.chars() {
        match c {
            ' '..='~' | 'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ー' | '々' | '一'..='鿿' => {}
            // Show common punctuation literally. Never echo controls, bidi marks or the command.
            '、' | '。' | '「' | '」' | '・' | '！' | '？' | '〜' => {
                return Err(format!(
                    "Unsupported character '{c}' (U+{:04X}). {COMMAND_CHARS}",
                    c as u32
                ));
            }
            _ => {
                return Err(format!(
                    "Unsupported character U+{:04X}. {COMMAND_CHARS}",
                    c as u32
                ));
            }
        }
    }
    if command.starts_with(' ') || command.ends_with(' ') {
        return Err("Remove leading and trailing spaces from the command.".into());
    }
    if hayatty_vt::width::str_width(command) > COMMAND_LIMIT {
        return Err(format!(
            "Shorten the command to at most {COMMAND_LIMIT} terminal cells."
        ));
    }
    Ok(())
}

pub(in crate::mcp) const COMMAND_CHARS: &str = concat!(
    "Use printable ASCII, hiragana (U+3041–U+3096), katakana (U+30A1–U+30FA), ",
    "U+30FC, U+3005 or basic kanji (U+4E00–U+9FFF)."
);

pub(super) struct Inbox {
    target: String,
    request_id: String,
    pub(super) deadline: Instant,
    proposal: Option<Arc<Proposal>>,
}

pub struct Review {
    pub id: String,
    state: Arc<Mutex<State>>,
}

pub enum ReviewStatus {
    Waiting,
    Ready(Arc<Proposal>),
    Ended,
}

impl Share {
    pub fn invite(&self) -> Option<Review> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).ok()?;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        let mut state = self.state.lock().unwrap();
        if state.phase() != Phase::Connected
            || state.permission == super::Permission::Room
            || state.inbox.is_some()
        {
            return None;
        }
        state.inbox = Some(Box::new(Inbox {
            target: self.target.clone(),
            request_id: id.clone(),
            deadline: state.deadline.min(Instant::now() + REVIEW_TIME),
            proposal: None,
        }));
        drop(state);
        self.interrupt_wait();
        Some(Review {
            id,
            state: Arc::clone(&self.state),
        })
    }
}

impl State {
    pub(super) fn expire_review(&mut self) -> bool {
        if self
            .inbox
            .as_ref()
            .is_some_and(|b| Instant::now() >= b.deadline)
        {
            self.inbox = None;
            self.review_changed = true;
            return true;
        }
        false
    }

    // The first accepted command is immutable. A retry cannot swap the text
    // between the time the panel draws it and the user's click.
    pub(super) fn offer(&mut self, proposal: Proposal) -> Result<bool, ()> {
        if self.phase() != Phase::Connected
            || self.permission == super::Permission::Room
            || !proposal.valid_destination()
            || validate_command(&proposal.command).is_err()
        {
            return Err(());
        }
        let inbox = self.inbox.as_mut().ok_or(())?;
        if Instant::now() >= inbox.deadline
            || proposal.target_id != inbox.target
            || proposal.request_id != inbox.request_id
        {
            return Err(());
        }
        if let Some(previous) = &inbox.proposal {
            return if **previous == proposal {
                Ok(false)
            } else {
                Err(())
            };
        }
        inbox.proposal = Some(Arc::new(proposal));
        self.review_changed = true;
        Ok(true)
    }
}

impl Review {
    pub fn status(&self) -> ReviewStatus {
        let mut state = self.state.lock().unwrap();
        if state.phase() == Phase::Connected
            && let Some(inbox) = &state.inbox
            && inbox.request_id == self.id
            && Instant::now() < inbox.deadline
        {
            return match &inbox.proposal {
                None => ReviewStatus::Waiting,
                Some(proposal) => ReviewStatus::Ready(Arc::clone(proposal)),
            };
        }
        ReviewStatus::Ended
    }
}

impl Drop for Review {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        if state
            .inbox
            .as_ref()
            .is_some_and(|b| b.request_id == self.id)
        {
            state.inbox = None;
        }
    }
}
