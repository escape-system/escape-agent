//! Terminal background watcher, reader threads, and bounded close.

use std::io::Read;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bytes::Bytes;
use portable_pty::Child;

use crate::PtyEvent;

#[cfg(windows)]
use super::scanner::ConPtyStartup;
use super::scanner::TitleScanner;
use super::{READER_DRAIN_GRACE, Terminal, lock};

struct ReaderDoneGuard(Arc<Terminal>);
impl Drop for ReaderDoneGuard {
    fn drop(&mut self) {
        self.0.mark_reader_done();
    }
}

impl Terminal {
    pub(crate) fn start_watcher(
        self: &Arc<Self>,
        mut child: Box<dyn Child + Send + Sync>,
    ) -> std::io::Result<()> {
        let terminal = Arc::clone(self);
        let handle = thread::Builder::new()
            .name(format!("escape-pty-wait-{}", self.id))
            .spawn(move || {
                let exit = child
                    .wait()
                    .ok()
                    .map(|status| i32::try_from(status.exit_code()).unwrap_or(-1));
                drop(child);
                // Wait briefly for the reader thread to drain trailing PTY output
                // before emitting `Exited`, without hanging on grandchildren that
                // still hold the slave FD open.
                terminal.wait_reader_done(READER_DRAIN_GRACE);
                terminal.mark_exited(exit);
            })?;
        lock(&self.threads).push(handle);
        Ok(())
    }

    pub(crate) fn start_reader(
        self: &Arc<Self>,
        mut reader: Box<dyn Read + Send>,
    ) -> std::io::Result<()> {
        let terminal = Arc::clone(self);
        let handle = thread::Builder::new()
            .name(format!("escape-pty-read-{}", self.id))
            .spawn(move || {
                let _done_guard = ReaderDoneGuard(Arc::clone(&terminal));
                let mut chunk = vec![0_u8; 32 * 1024].into_boxed_slice();
                let mut titles = TitleScanner::default();
                #[cfg(windows)]
                let mut startup = ConPtyStartup::default();
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(count) => {
                            let bytes = &chunk[..count];
                            #[cfg(windows)]
                            let (output, answer_cursor) = startup.process(bytes);
                            #[cfg(windows)]
                            let bytes: &[u8] = output.as_deref().unwrap_or(bytes);
                            let end_byte = {
                                let mut buffer = lock(&terminal.buffer);
                                buffer.append(bytes);
                                buffer.end_byte()
                            };
                            terminal.notify_output(end_byte);
                            if terminal.has_event_subscribers() {
                                terminal.emit(PtyEvent::Output {
                                    id: terminal.id.clone(),
                                    bytes: Bytes::copy_from_slice(bytes),
                                });
                            }
                            #[cfg(windows)]
                            if answer_cursor {
                                // ConPTY with INHERIT_CURSOR blocks the child
                                // until the attached terminal reports a cursor
                                // position; we are the attached terminal here.
                                let _ = terminal.write(b"\x1b[1;1R");
                            }
                            for title in titles.feed(bytes) {
                                terminal.set_title(title);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            })?;
        lock(&self.threads).push(handle);
        Ok(())
    }

    /// Drops OS handles (EOF for the child) and joins helper threads with a
    /// bound so a stuck reader cannot hang the caller.
    pub(crate) fn close(&self, timeout: Duration) {
        lock(&self.killer).take();
        lock(&self.writer_tx).take();
        lock(&self.master).take();
        let handles = std::mem::take(&mut *lock(&self.threads));
        join_bounded(handles, timeout);
    }
}

fn join_bounded(handles: Vec<JoinHandle<()>>, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    for handle in handles {
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
}
