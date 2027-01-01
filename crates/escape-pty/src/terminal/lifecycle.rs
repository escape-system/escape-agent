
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
