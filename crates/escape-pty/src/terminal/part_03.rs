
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
