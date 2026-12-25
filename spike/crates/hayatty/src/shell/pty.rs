//! Shells on the shared PTY thread. No tab owns a thread, so a program that stopped
//! reading its input or a shell that ignores hangups delays only its own tab.
mod hub;
mod launch;
mod process;
mod reader;
mod tab;
#[cfg(test)]
mod tests;

use super::{
    Input, Launch, Output, Wake,
    mailbox::Mailbox,
    query::{Prefix, Seen},
};
use hub::{Handle, Hub};
use launch::Started;
use std::{
    io,
    sync::{Arc, OnceLock, mpsc::Receiver},
    time::Duration,
};

/// The most that reaches the UI in one piece.
pub(super) const BATCH: usize = 64 * 1024;
/// Stop reading a tab when this much waits for the UI. Go on when half of it is left.
pub(super) const LIMIT: usize = 2 * BATCH;
/// Look for a question at the end of a longer batch. This much holds any of them.
const QUESTION: usize = 1024;
/// Only the header of a background tab is visible. Collect its output for a fraction of a
/// frame, so that many busy tabs together wake the UI a few hundred times a second.
const BACKGROUND: Duration = Duration::from_millis(4);

static HUB: OnceLock<Hub> = OnceLock::new();

/// What the tabs share starts with the first one. If that fails, the next tab tries again.
fn hub() -> io::Result<&'static Hub> {
    match HUB.get() {
        Some(hub) => Ok(hub),
        None => {
            let hub = Hub::new()?;
            Ok(HUB.get_or_init(|| hub))
        }
    }
}

/// The tab's side of a live terminal. Dropping it closes the terminal.
pub(super) struct Console {
    output: Arc<Mailbox>,
    /// `None` if the terminal could not be opened.
    handle: Option<Handle>,
}

impl Console {
    pub(super) fn take(&self) -> Option<Output> {
        let taken = self.output.take()?;
        if taken.resume
            && let Some(handle) = &self.handle
        {
            handle.resume();
        }
        Some(taken.event)
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub(super) fn wait(&self, timeout: Duration) -> Option<Output> {
        self.output.wait(timeout);
        self.take()
    }

    #[cfg(test)]
    pub(super) fn stopped(&self) -> bool {
        self.output.full()
    }

    pub(super) fn notify(&self) {
        if let Some(handle) = &self.handle {
            handle.notify();
        }
    }

    pub(super) fn set_foreground(&self, foreground: bool) {
        self.output.set_foreground(foreground);
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            handle.close();
        }
    }
}

pub(super) fn open(
    launch: Launch,
    cols: u16,
    rows: u16,
    input: Receiver<Input>,
    wake: Wake,
) -> Console {
    start(hub(), input, wake, move || {
        launch::launch(launch, cols, rows)
    })
}

/// `connect` runs on a helper thread. A slow disk or an unreachable folder never stops the
/// UI or another tab.
fn start(
    hub: io::Result<&Hub>,
    input: Receiver<Input>,
    wake: Wake,
    connect: impl FnOnce() -> io::Result<Started> + Send + 'static,
) -> Console {
    let output = Arc::new(Mailbox::new(true));
    let outbox = || Outbox::new(output.clone(), wake.clone());
    let handle = hub
        .and_then(|hub| hub.open(input, outbox(), connect))
        .map_err(|err| outbox().send(Output::End(err.to_string())))
        .ok();
    Console { output, handle }
}

/// Puts output into the mailbox and decides when to tell the UI.
struct Outbox {
    mailbox: Arc<Mailbox>,
    wake: Wake,
    /// A question can be split between two batches.
    prefix: Prefix,
    /// Do not read on before the UI says that it has caught up.
    full: bool,
    /// Tell the UI within this time.
    flush: Option<Duration>,
}

impl Outbox {
    fn new(mailbox: Arc<Mailbox>, wake: Wake) -> Self {
        Self {
            mailbox,
            wake,
            prefix: Prefix::default(),
            full: false,
            flush: None,
        }
    }

    fn receive(&mut self, bytes: &[u8]) {
        #[cfg(feature = "measure-ui")]
        if crate::measure::pipeline::active() {
            crate::measure::pipeline::queued(bytes.len());
        }
        let delay = if self.mailbox.foreground() {
            // The batch has waited for more output already.
            None
        } else {
            // A program that asks something waits for the answer, so nothing follows it.
            let end = &bytes[bytes.len().saturating_sub(QUESTION)..];
            if end.len() < bytes.len() {
                self.prefix = Prefix::default();
            }
            (self.prefix.scan(end) != Seen::Query).then_some(BACKGROUND)
        };
        self.full = self.mailbox.push(bytes);
        match delay {
            Some(delay) if !self.full => self.flush = Some(delay),
            _ => self.tell(),
        }
    }

    /// Tell the UI, unless it has been told and has not emptied the mailbox since.
    fn tell(&mut self) {
        self.flush = None;
        if self.mailbox.claim() {
            (self.wake)();
        }
    }

    fn send(&mut self, event: Output) {
        self.mailbox.send(event);
        self.flush = None;
        self.mailbox.claim();
        (self.wake)();
    }

    /// Whether the UI has nothing left to show for the selected tab.
    fn starving(&self) -> bool {
        self.mailbox.foreground() && self.mailbox.room() == LIMIT
    }
}
