use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::error::StoreError;
use crate::schema::MIGRATIONS;

use super::{
    BUSY_TIMEOUT_MS, Command, Inner, READ_POOL_SIZE, READER_CACHE_SIZE_KIB, ReadPool, Store,
    WRITER_CACHE_SIZE_KIB, Writer, now_ms,
};

/// Sidecar lock file path (`<db>.lock`).
pub(super) fn lock_path(path: &Path) -> PathBuf {
    let mut raw = path.as_os_str().to_owned();
    raw.push(".lock");
    PathBuf::from(raw)
}

#[cfg(windows)]
fn acquire_lock(path: &Path) -> Result<std::fs::File, StoreError> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    let lock = lock_path(path);
    let mut file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&lock)
    {
        Ok(file) => file,
        Err(error) if error.raw_os_error() == Some(32) => {
            return Err(StoreError::Conflict(format!(
                "database {} is already in use by another escape-agent server",
                path.display()
            )));
        }
        Err(error) => return Err(StoreError::Io(error)),
    };
    file.set_len(0)?;
    write!(file, "{}", std::process::id())?;
    Ok(file)
}

#[cfg(not(windows))]
fn acquire_lock(path: &Path) -> Result<std::fs::File, StoreError> {
    use std::io::Write;

    let lock = lock_path(path);
    for attempt in 0..2 {
        match std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&lock)
        {
            Ok(mut file) => {
                write!(file, "{}", std::process::id())?;
                return Ok(file);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt == 0 => {
                let alive = std::fs::read_to_string(&lock)
                    .ok()
                    .and_then(|raw| raw.trim().parse::<u32>().ok())
                    .is_some_and(process_alive);
                if alive {
                    return Err(StoreError::Conflict(format!(
                        "database {} is already in use by another escape-agent server",
                        path.display()
                    )));
                }
                // The owner died without cleaning up (hard kill); take it over.
                let _ = std::fs::remove_file(&lock);
            }
            Err(error) => return Err(StoreError::Io(error)),
        }
    }
    Err(StoreError::Conflict(format!(
        "database {} is already in use by another escape-agent server",
        path.display()
    )))
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    // `kill -0` performs the liveness check without unsafe libc calls.
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_or(true, |status| status.success())
}

pub(super) fn open_file(path: PathBuf) -> Result<Store, StoreError> {
    let existed = path.exists();
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let lock = acquire_lock(&path)?;
    let mut writer_connection = Connection::open(&path)?;
    configure(&writer_connection, false, WRITER_CACHE_SIZE_KIB)?;
    migrate(&mut writer_connection)?;
    let _ = writer_connection.execute_batch("PRAGMA shrink_memory;");
    let readers = open_readers(&path)?;
    let writer = spawn_writer(writer_connection);
    if !existed {
        restrict_permissions(&path);
    }
    Ok(Store {
        inner: Arc::new(Inner {
            writer,
            readers: Arc::new(readers),
            path: Some(path),
            _lock: Some(lock),
        }),
    })
}

pub(super) fn open_memory() -> Result<Store, StoreError> {
    static MEMORY_COUNTER: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "file:escape-store-memory-{}-{}?mode=memory&cache=shared",
        std::process::id(),
        MEMORY_COUNTER.fetch_add(1, AtomicOrdering::Relaxed)
    );
    let mut writer_connection = Connection::open(&name)?;
    configure(&writer_connection, true, WRITER_CACHE_SIZE_KIB)?;
    migrate(&mut writer_connection)?;
    let mut connections = Vec::with_capacity(READ_POOL_SIZE);
    for _ in 0..READ_POOL_SIZE {
        let connection = Connection::open(&name)?;
        configure(&connection, true, READER_CACHE_SIZE_KIB)?;
        connections.push(Mutex::new(connection));
    }
    let writer = spawn_writer(writer_connection);
    Ok(Store {
        inner: Arc::new(Inner {
            writer,
            readers: Arc::new(ReadPool {
                connections,
                next: AtomicUsize::new(0),
            }),
            path: None,
            _lock: None,
        }),
    })
}

fn open_readers(path: &Path) -> Result<ReadPool, StoreError> {
    let mut connections = Vec::with_capacity(READ_POOL_SIZE);
    for _ in 0..READ_POOL_SIZE {
        let connection = Connection::open(path)?;
        configure(&connection, false, READER_CACHE_SIZE_KIB)?;
        connections.push(Mutex::new(connection));
    }
    Ok(ReadPool {
        connections,
        next: AtomicUsize::new(0),
    })
}

fn configure(connection: &Connection, memory: bool, cache_kib: i32) -> Result<(), StoreError> {
    connection.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
    let journal_mode = if memory { "MEMORY" } else { "WAL" };
    let extras = if memory {
        ""
    } else {
        // Memory-mapped reads avoid redundant page-cache copies without inflating
        // anonymous RSS; bound WAL size and checkpoint frequency for tight RAM.
        "PRAGMA mmap_size=268435456;\nPRAGMA journal_size_limit=67108864;\nPRAGMA wal_autocheckpoint=1000;\n"
    };
    connection.execute_batch(&format!(
        "PRAGMA journal_mode={journal_mode};\n\
         PRAGMA synchronous=NORMAL;\n\
         PRAGMA cache_size={cache_kib};\n\
         PRAGMA temp_store=MEMORY;\n\
         PRAGMA foreign_keys=ON;\n\
         {extras}"
    ))?;
    Ok(())
}

fn spawn_writer(mut connection: Connection) -> Writer {
    let (commands, receiver) = std::sync::mpsc::channel::<Command>();
    let handle = std::thread::Builder::new()
        .name("escape-store-writer".to_owned())
        .spawn(move || {
            while let Ok(command) = receiver.recv() {
                match command {
                    Command::Run(job) => {
                        let outcome = catch_unwind(AssertUnwindSafe(|| job(&mut connection)));
                        if outcome.is_err() {
                            let _ = connection.execute_batch("ROLLBACK;");
                        }
                    }
                    Command::Shutdown => {
                        let _ = connection.execute_batch("PRAGMA optimize;");
                        break;
                    }
                }
            }
        });
    Writer {
        commands: Mutex::new(commands),
        thread: Mutex::new(handle.ok()),
    }
}

fn migrate(connection: &mut Connection) -> Result<(), StoreError> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS migration (
            id TEXT PRIMARY KEY,
            time_completed INTEGER,
            checksum TEXT
         );",
    )?;
    for migration in MIGRATIONS {
        let checksum = checksum(migration.sql);
        let recorded: Option<String> = connection
            .query_row(
                "SELECT checksum FROM migration WHERE id = ?1",
                [migration.id],
                |row| row.get(0),
            )
            .optional()?;
        match recorded {
            Some(found) if found != checksum => {
                return Err(StoreError::MigrationChecksum(migration.id.to_owned()));
            }
            Some(_) => {}
            None => {
                if let Some((table, column)) = migration.column_guard
                    && column_exists(connection, table, column)?
                {
                    connection.execute(
                        "INSERT INTO migration (id, time_completed, checksum)
                             VALUES (?1, ?2, ?3)",
                        params![migration.id, now_ms(), checksum],
                    )?;
                    continue;
                }
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                transaction.execute_batch(migration.sql)?;
                transaction.execute(
                    "INSERT INTO migration (id, time_completed, checksum) VALUES (?1, ?2, ?3)",
                    params![migration.id, now_ms(), checksum],
                )?;
                transaction.commit()?;
            }
        }
    }
    Ok(())
}

fn checksum(sql: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(sql.as_bytes());
    escape_types::hex::encode(hasher.finalize())
}

fn column_exists(connection: &Connection, table: &str, column: &str) -> Result<bool, StoreError> {
    let count: i64 = connection.query_row(
        "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
        params![table, column],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for candidate in [
        path.to_path_buf(),
        sidecar(path, "-wal"),
        sidecar(path, "-shm"),
    ] {
        if let Ok(metadata) = std::fs::metadata(&candidate) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = std::fs::set_permissions(&candidate, permissions);
        }
    }
}

#[cfg(unix)]
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}
