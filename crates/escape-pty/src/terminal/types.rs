mod scanner;
mod threads;

use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, MasterPty, PtySize};
use tokio::sync::watch;

use crate::buffer::RingBuffer;
use crate::manager::Shared;
use crate::{PtyError, PtyEvent, PtyInfo, PtyOutput, TERMINATE_GRACE};

const WRITER_QUEUE_CAPACITY: usize = 512;
const WRITER_QUEUE_MAX_BYTES: usize = 4 * 1024 * 1024;
const READER_DRAIN_GRACE: Duration = Duration::from_millis(250);

enum WriterCmd {
    Write(Vec<u8>),
    NudgeRedraw,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy)]
struct Status {
    running: bool,
    exit: Option<i32>,
}

pub(crate) struct Terminal {
    id: String,
    created_ms: i64,
    command: String,
    args: Vec<String>,
    cwd: PathBuf,
    location: Option<PathBuf>,
    pid: Option<u32>,
    title: Mutex<Option<String>>,
    /// Set when a caller supplied or changed the title; OSC reports must not
    /// overwrite an explicit title.
    title_locked: AtomicBool,
    size: Mutex<(u16, u16)>,
    status: Mutex<Status>,
    status_changed: Condvar,
    buffer: Mutex<RingBuffer>,
    output_watch: watch::Sender<(u64, bool)>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer_tx: Mutex<Option<SyncSender<WriterCmd>>>,
    writer_queued_bytes: Arc<AtomicUsize>,
    reader_done: (Mutex<bool>, Condvar),
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    terminating: AtomicBool,
    shared: Weak<Shared>,
}

impl fmt::Debug for Terminal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = *lock(&self.status);
        f.debug_struct("Terminal")
            .field("id", &self.id)
            .field("pid", &self.pid)
            .field("running", &status.running)
            .field("exit", &status.exit)
            .finish_non_exhaustive()
    }
}
