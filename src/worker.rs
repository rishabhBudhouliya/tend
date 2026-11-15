//! Fetches in the background: what the store holds at once, then what's new
//! from Cursor every minute, or sooner when asked.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use crate::chats::Chats;
use crate::clock;
use crate::cursor::{Event, Limits, Usage};

const EVERY: Duration = Duration::from_secs(60);

pub enum Status {
    Fetching { done: u64, total: u64 },
    Done,
    Failed(String),
}

pub struct Snapshot {
    /// Oldest first.
    pub events: Arc<Vec<Event>>,
    pub chats: Arc<Chats>,
    pub limits: Option<Limits>,
    pub status: Status,
    /// Unix seconds of the last fetch that worked, this run.
    pub fetched: Option<u64>,
}

/// Runs until the receiver is dropped, which happens when the popup closes.
/// Anything sent on `wake` starts a fetch now.
pub fn spawn(tx: Sender<Snapshot>, wake: Receiver<()>) {
    thread::spawn(move || {
        let mut usage = Usage::load();
        let mut events = Arc::new(usage.events());
        let mut chats = Arc::new(Chats::scan());
        let mut fetched = None;
        let snapshot = |events: &Arc<Vec<Event>>, chats: &Arc<Chats>, limits: &Option<Limits>, status, fetched| Snapshot {
            events: events.clone(),
            chats: chats.clone(),
            limits: limits.clone(),
            status,
            fetched,
        };
        let starting = Status::Fetching { done: 0, total: 0 };
        if tx.send(snapshot(&events, &chats, &usage.limits, starting, fetched)).is_err() {
            return;
        }
        loop {
            let limits = usage.limits.clone();
            let result = usage.refresh(clock::now(), |done, total| {
                let _ = tx.send(snapshot(&events, &chats, &limits, Status::Fetching { done, total }, fetched));
            });
            chats = Arc::new(Chats::scan());
            let status = match result {
                Ok(()) => {
                    events = Arc::new(usage.events());
                    fetched = Some(clock::now());
                    Status::Done
                }
                Err(e) => Status::Failed(e),
            };
            if tx.send(snapshot(&events, &chats, &usage.limits, status, fetched)).is_err() {
                return;
            }
            match wake.recv_timeout(EVERY) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
}
