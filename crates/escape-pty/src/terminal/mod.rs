//! One terminal: status, bounded output, child control and background threads.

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

impl Terminal {
    #[allow(clippy::too_many_arguments)] // flat constructor mirrors the wire info
    pub(crate) fn new(
        id: String,
        created_ms: i64,
        command: String,
        args: Vec<String>,
        cwd: PathBuf,
        location: Option<PathBuf>,
        pid: Option<u32>,
        size: (u16, u16),
        title: Option<String>,
        buffer_bytes: usize,
        shared: Weak<Shared>,
    ) -> Self {
        let title_locked = title.is_some();
        let (output_watch, _) = watch::channel((0_u64, true));
        Self {
            id,
            created_ms,
            command,
            args,
            cwd,
            location,
            pid,
            title: Mutex::new(title),
            title_locked: AtomicBool::new(title_locked),
            size: Mutex::new(size),
            status: Mutex::new(Status {
                running: true,
                exit: None,
            }),
            status_changed: Condvar::new(),
            buffer: Mutex::new(RingBuffer::new(buffer_bytes)),
            output_watch,
            master: Mutex::new(None),
            writer_tx: Mutex::new(None),
            writer_queued_bytes: Arc::new(AtomicUsize::new(0)),
            reader_done: (Mutex::new(false), Condvar::new()),
            killer: Mutex::new(None),
            threads: Mutex::new(Vec::new()),
            terminating: AtomicBool::new(false),
            shared,
        }
    }

    pub(crate) fn attach_io(
        self: &Arc<Self>,
        master: Box<dyn MasterPty + Send>,
        mut writer: Box<dyn Write + Send>,
        killer: Box<dyn ChildKiller + Send + Sync>,
    ) {
        *lock(&self.master) = Some(master);
        *lock(&self.killer) = Some(killer);
        let (tx, rx) = mpsc::sync_channel::<WriterCmd>(WRITER_QUEUE_CAPACITY);
        *lock(&self.writer_tx) = Some(tx);
        let terminal = Arc::downgrade(self);
        let queued_bytes = Arc::clone(&self.writer_queued_bytes);
        let spawned = thread::Builder::new()
            .name(format!("escape-pty-write-{}", self.id))
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WriterCmd::Write(data) => {
                            let len = data.len();
                            queued_bytes.fetch_sub(len, Ordering::SeqCst);
                            if writer.write_all(&data).is_err() || writer.flush().is_err() {
                                break;
                            }
                        }
                        WriterCmd::NudgeRedraw => {
                            let Some(terminal) = terminal.upgrade() else {
                                break;
                            };
                            if !terminal.is_running() {
                                break;
                            }
                            // Acquire `master` before `size` (matching `resize`) so a
                            // concurrent resize cannot interleave between reading the
                            // dimensions and restoring them.
                            let guard = lock(&terminal.master);
                            let (cols, rows) = *lock(&terminal.size);
                            if cols > 1
                                && let Some(master) = guard.as_ref()
                            {
                                let _ = master.resize(PtySize {
                                    rows,
                                    cols: cols - 1,
                                    pixel_width: 0,
                                    pixel_height: 0,
                                });
                                let _ = master.resize(PtySize {
                                    rows,
                                    cols,
                                    pixel_width: 0,
                                    pixel_height: 0,
                                });
                            }
                        }
                    }
                }
                queued_bytes.store(0, Ordering::SeqCst);
                drop(writer);
            });
        if let Ok(handle) = spawned {
            lock(&self.threads).push(handle);
        }
    }

    pub(crate) fn info(&self) -> PtyInfo {
        let status = *lock(&self.status);
        let (cols, rows) = *lock(&self.size);
        let buffer = lock(&self.buffer);
        PtyInfo {
            id: self.id.clone(),
            title: lock(&self.title).clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            cwd: self.cwd.clone(),
            location: self.location.clone(),
            pid: self.pid,
            cols,
            rows,
            running: status.running,
            exit: status.exit,
            created_ms: self.created_ms,
            output_head: buffer.start_byte(),
            output_bytes: buffer.end_byte(),
        }
    }

    /// Replaces the title with a caller-supplied value (including empty) and
    /// publishes [`PtyEvent::Title`] when it changed. Explicit titles are not
    /// overwritten by later OSC reports.
    pub(crate) fn rename(&self, title: String) {
        self.title_locked.store(true, Ordering::SeqCst);
        let changed = {
            let mut current = lock(&self.title);
            if current.as_deref() == Some(title.as_str()) {
                false
            } else {
                *current = Some(title.clone());
                true
            }
        };
        if changed {
            self.emit(PtyEvent::Title {
                id: self.id.clone(),
                title,
            });
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        lock(&self.status).running
    }

    pub(crate) fn write(&self, data: &[u8]) -> Result<(), PtyError> {
        if !self.is_running() {
            return Err(PtyError::Exited {
                id: self.id.clone(),
            });
        }
        let guard = lock(&self.writer_tx);
        let Some(tx) = guard.as_ref() else {
            return Err(PtyError::Exited {
                id: self.id.clone(),
            });
        };
        let len = data.len();
        let prev = self.writer_queued_bytes.fetch_add(len, Ordering::SeqCst);
        if prev.saturating_add(len) > WRITER_QUEUE_MAX_BYTES {
            self.writer_queued_bytes.fetch_sub(len, Ordering::SeqCst);
            return Err(PtyError::Operation {
                operation: "write",
                message: "writer queue byte budget exceeded".to_string(),
            });
        }
        match tx.try_send(WriterCmd::Write(data.to_vec())) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.writer_queued_bytes.fetch_sub(len, Ordering::SeqCst);
                Err(PtyError::Operation {
                    operation: "write",
                    message: "writer queue full".to_string(),
                })
            }
            Err(TrySendError::Disconnected(_)) => {
                self.writer_queued_bytes.fetch_sub(len, Ordering::SeqCst);
                Err(PtyError::Exited {
                    id: self.id.clone(),
                })
            }
        }
    }

    pub(crate) fn nudge_redraw(&self) {
        if !self.is_running() {
            return;
        }
        let guard = lock(&self.writer_tx);
        if let Some(tx) = guard.as_ref() {
            let _ = tx.try_send(WriterCmd::NudgeRedraw);
        }
    }

    pub(crate) fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError> {
        if !self.is_running() {
            return Err(PtyError::Exited {
                id: self.id.clone(),
            });
        }
        let master = lock(&self.master);
        {
            let Some(master) = master.as_ref() else {
                return Err(PtyError::Exited {
                    id: self.id.clone(),
                });
            };
            master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|error| PtyError::Operation {
                    operation: "resize",
                    message: error.to_string(),
                })?;
        }
        *lock(&self.size) = (cols, rows);
        drop(master);
        Ok(())
    }

    pub(crate) fn snapshot(&self, rows: usize) -> String {
        lock(&self.buffer).snapshot(rows)
    }

    pub(crate) fn rows(&self, start: u64, count: usize) -> Result<Vec<String>, PtyError> {
        let buffer = lock(&self.buffer);
        let oldest = buffer.base_row();
        if start < oldest {
            return Err(PtyError::RowGap {
                requested: start,
                oldest,
            });
        }
        Ok(buffer.rows(start, count))
    }

    pub(crate) fn replay(&self, cursor: Option<u64>) -> PtyOutput {
        let (bytes, cursor, truncated) = lock(&self.buffer).replay(cursor);
        PtyOutput {
            bytes,
            cursor,
            truncated,
        }
    }

    pub(crate) fn watch_output(&self) -> watch::Receiver<(u64, bool)> {
        self.output_watch.subscribe()
    }

    pub(super) fn notify_output(&self, end_byte: u64) {
        self.output_watch.send_modify(|state| state.0 = end_byte);
    }

    pub(super) fn has_event_subscribers(&self) -> bool {
        self.shared
            .upgrade()
            .is_some_and(|shared| shared.events.receiver_count() > 0)
    }

    pub(super) fn emit(&self, event: PtyEvent) {
        if let Some(shared) = self.shared.upgrade() {
            let _ = shared.events.send(event);
        }
    }

    pub(super) fn set_title(&self, title: String) {
        if title.is_empty() || self.title_locked.load(Ordering::SeqCst) {
            return;
        }
        let changed = {
            let mut current = lock(&self.title);
            if current.as_deref() == Some(title.as_str()) {
                false
            } else {
                *current = Some(title.clone());
                true
            }
        };
        if changed {
            self.emit(PtyEvent::Title {
                id: self.id.clone(),
                title,
            });
        }
    }

    /// Marks the terminal exited exactly once and publishes [`PtyEvent::Exited`].
    pub(crate) fn mark_exited(&self, exit: Option<i32>) -> bool {
        {
            let mut status = lock(&self.status);
            if !status.running {
                return false;
            }
            status.running = false;
            status.exit = exit;
        }
        self.status_changed.notify_all();
        // Close the writer channel so the writer thread exits and releases its
        // resources instead of leaking after eviction.
        lock(&self.writer_tx).take();
        self.output_watch.send_modify(|state| state.1 = false);
        if let Some(shared) = self.shared.upgrade() {
            shared.retire(&self.id);
        }
        self.emit(PtyEvent::Exited {
            id: self.id.clone(),
            exit,
        });
        true
    }

    pub(crate) fn wait_exited(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut status = lock(&self.status);
        while status.running {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, outcome) = self
                .status_changed
                .wait_timeout(status, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            status = guard;
            if outcome.timed_out() && status.running {
                return false;
            }
        }
        true
    }

    /// Sends the kill signal and waits asynchronously (bounded by
    /// [`TERMINATE_GRACE`]) for the exit watcher, force-marking on timeout.
    pub(crate) fn request_terminate(self: &Arc<Self>) {
        if !self.is_running() || self.terminating.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut killer = lock(&self.killer);
            if let Some(killer) = killer.as_mut() {
                let _ = killer.kill();
            }
        }
        let terminal = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("escape-pty-terminate-{}", self.id))
            .spawn(move || {
                if !terminal.wait_exited(TERMINATE_GRACE) {
                    terminal.mark_exited(None);
                }
            });
        if let Ok(handle) = spawned {
            lock(&self.threads).push(handle);
        }
    }

    /// Last-resort signal used by `Drop`, without spawning a watcher.
    pub(crate) fn kill_now(&self) {
        let mut killer = lock(&self.killer);
        if let Some(killer) = killer.as_mut() {
            let _ = killer.kill();
        }
    }

    pub(super) fn mark_reader_done(&self) {
        let mut done = lock(&self.reader_done.0);
        *done = true;
        self.reader_done.1.notify_all();
    }

    pub(super) fn wait_reader_done(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut done = lock(&self.reader_done.0);
        while !*done {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, outcome) = self
                .reader_done
                .1
                .wait_timeout(done, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            done = guard;
            if outcome.timed_out() && !*done {
                return false;
            }
        }
        true
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.kill_now();
        if let Ok(writer_tx) = self.writer_tx.get_mut() {
            writer_tx.take();
        }
        if let Ok(master) = self.master.get_mut() {
            master.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Weak};
    use std::time::Duration;

    use portable_pty::{PtySize, native_pty_system};

    use super::{Terminal, WRITER_QUEUE_MAX_BYTES};

    #[test]
    fn mark_exited_breaks_writer_cycle_and_enforces_byte_budget() {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let writer = pair.master.take_writer().expect("writer");
        let child = pair
            .slave
            .spawn_command(portable_pty::CommandBuilder::new("true"))
            .expect("spawn true");
        let killer = child.clone_killer();
        drop(pair.slave);
        let terminal = Arc::new(Terminal::new(
            "pty_test".to_owned(),
            0,
            "true".to_owned(),
            Vec::new(),
            std::path::PathBuf::from("."),
            None,
            None,
            (80, 24),
            None,
            4096,
            Weak::new(),
        ));
        let weak = Arc::downgrade(&terminal);
        terminal.attach_io(pair.master, writer, killer);
        let big = vec![b'x'; WRITER_QUEUE_MAX_BYTES + 1];
        assert!(terminal.write(&big).is_err());
        assert!(terminal.mark_exited(Some(0)));
        drop(child);
        drop(terminal);
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while weak.upgrade().is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            weak.upgrade().is_none(),
            "writer thread must not leak Arc<Terminal>"
        );
    }

    #[test]
    fn reader_done_unblocks_wait_and_reader_drains_before_exit() {
        let terminal = Arc::new(Terminal::new(
            "pty_drain".to_owned(),
            0,
            "sh".to_owned(),
            Vec::new(),
            std::path::PathBuf::from("."),
            None,
            None,
            (80, 24),
            None,
            4096,
            Weak::new(),
        ));
        assert!(!terminal.wait_reader_done(Duration::from_millis(10)));
        let t = Arc::clone(&terminal);
        t.start_reader(Box::new(io::Cursor::new(b"trailing-bytes".to_vec())))
            .expect("reader");
        assert!(terminal.wait_reader_done(Duration::from_secs(1)));
        assert!(terminal.snapshot(5).contains("trailing-bytes"));
    }
}
