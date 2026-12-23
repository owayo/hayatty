//! Terminal operations are performed on the UI thread of the approved tab.
use super::{Phase, Share, State, Wake, proposal::valid_command, valid_id};
use std::{
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    #[default]
    ReadOnly,
    Write,
    WriteAndSend,
    Room,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub target_id: String,
    pub command: String,
    #[serde(default)]
    pub enter: bool,
}

impl Command {
    pub fn valid(&self) -> bool {
        valid_id(&self.target_id) && valid_command(&self.command)
    }
}

pub enum Operation {
    Screen,
    Input(Vec<u8>),
}

pub enum Outcome {
    Screen(String),
    Queued,
}

pub(super) struct Pending {
    operation: Operation,
    deadline: Instant,
    reply: mpsc::Sender<Outcome>,
}

pub(super) fn request(
    shared: &Mutex<State>,
    epoch: u64,
    command: Option<Command>,
    wake: &Wake,
) -> Option<Outcome> {
    let mut state = shared.lock().unwrap();
    if state.phase() != Phase::Connected
        || state.epoch != epoch
        || state.permission == Permission::Room
    {
        return None;
    }
    let operation = if let Some(command) = command {
        if state.permission == Permission::ReadOnly
            || (command.enter && state.permission != Permission::WriteAndSend)
            || !command.valid()
        {
            return None;
        }
        let mut bytes = command.command.into_bytes();
        if command.enter {
            bytes.push(b'\r');
        }
        Operation::Input(bytes)
    } else if state.snapshot.is_none() {
        Operation::Screen
    } else {
        return None;
    };
    // One serial worker per tab. Only that worker waits, never the UI.
    let (reply, rx) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(1);
    state.pending = Some(Pending {
        operation,
        deadline,
        reply,
    });
    drop(state);
    wake();
    let result = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    if result.is_err() {
        shared.lock().unwrap().pending = None;
        // The UI may have completed the operation just as the timeout fired.
        return rx.try_recv().ok();
    }
    result.ok()
}

impl Share {
    pub fn permission(&self) -> Permission {
        self.state.lock().unwrap().permission
    }

    pub fn live(&self) -> bool {
        self.state.lock().unwrap().snapshot.is_none()
    }

    pub fn service(&self, perform: impl FnOnce(Operation) -> Option<Outcome>) {
        let mut state = self.state.lock().unwrap();
        let Some(task) = state.pending.take() else {
            return;
        };
        // Serialize dispatch with revocation, including a rapid pause/resume.
        if state.phase() == Phase::Connected
            && Instant::now() < task.deadline
            && let Some(outcome) = perform(task.operation)
        {
            if matches!(outcome, Outcome::Screen(_)) {
                state.revision += 1;
            }
            let _ = task.reply.send(outcome);
        }
    }
}
