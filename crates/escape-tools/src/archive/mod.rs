//! Safe pure-Rust archive extraction and digest verification.
//!
//! No shell `tar`/`unzip` subprocesses, no `zip` crate, and no `unsafe_code`:
//! ustar/PAX/GNU `.tar.gz` and ZIP Central Directory archives are parsed
//! directly with strict zip-slip path validation, symlink/hardlink rejection,
//! CRC-32 verification, ZIP64 rejection, and bounded decompression caps.

mod tar;
#[cfg(test)]
mod tests;
mod zip;

use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

/// Maximum single extracted entry size (512 MiB).
pub const MAX_ARCHIVE_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum cumulative extracted archive payload size (512 MiB).
pub const MAX_ARCHIVE_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum entries permitted in one release archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 16_384;

/// Error returned when archive validation, digest checking, or extraction fails.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("{0}")]
    InvalidEntry(String),
    #[error("{0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, ArchiveError>;

/// Supported release payload formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    /// Gzip-compressed POSIX tar archive.
    TarGz,
    /// PKZIP archive (`store` or `deflate`).
    Zip,
    /// Single standalone executable binary.
    Executable,
}

/// Verified cryptographic digest constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedDigest {
    /// Hex-encoded SHA-512 (128 chars).
    Sha512(String),
    /// Hex-encoded SHA-256 (64 chars).
    Sha256(String),
}

impl ExpectedDigest {
    /// Validates a file on disk against the expected digest (lowercase hex).
    pub fn verify_file(&self, path: &Path) -> Result<()> {
        let mut file = File::open(path)?;
        let actual = match self {
            Self::Sha512(expected) => {
                let norm = expected.trim().to_ascii_lowercase();
                if norm.len() != 128 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(ArchiveError::Protocol(
                        "expected SHA-512 digest is malformed (must be 128 hex chars)".to_owned(),
                    ));
                }
                let mut hasher = Sha512::new();
                copy_to_digest(&mut file, &mut hasher)?;
                let got = escape_types::hex::encode(hasher.finalize());
                if got == norm {
                    return Ok(());
                }
                got
            }
            Self::Sha256(expected) => {
                let norm = expected.trim().to_ascii_lowercase();
                if norm.len() != 64 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(ArchiveError::Protocol(
                        "expected SHA-256 digest is malformed (must be 64 hex chars)".to_owned(),
                    ));
                }
                let mut hasher = Sha256::new();
                copy_to_digest(&mut file, &mut hasher)?;
                let got = escape_types::hex::encode(hasher.finalize());
                if got == norm {
                    return Ok(());
                }
                got
            }
        };
        Err(ArchiveError::Protocol(format!(
            "downloaded artifact failed digest verification (got {actual})"
        )))
    }
}

fn copy_to_digest(reader: &mut dyn Read, hasher: &mut impl Digest) -> std::io::Result<()> {
    let mut buf = vec![0_u8; 64 * 1024].into_boxed_slice();
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        hasher.update(&buf[..n]);
    }
}

/// Computes lowercase hex SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    escape_types::hex::encode(Sha256::digest(bytes))
}

/// Computes lowercase hex SHA-512 digest of `bytes`.
#[must_use]
pub fn sha512_hex(bytes: &[u8]) -> String {
    escape_types::hex::encode(Sha512::digest(bytes))
}

/// Verifies `expected` against `archive_path` before extracting into `dest_dir`.
pub fn extract_archive_verified(
    archive_path: &Path,
    dest_dir: &Path,
    format: ArchiveFormat,
    executable_name: &str,
    expected: &ExpectedDigest,
) -> Result<Vec<PathBuf>> {
    expected.verify_file(archive_path)?;
    extract_archive(archive_path, dest_dir, format, executable_name)
}

/// Extracts `archive_path` into `dest_dir` with zip-slip, symlink, and budget enforcement.
pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    format: ArchiveFormat,
    executable_name: &str,
) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dest_dir)?;
    match format {
        ArchiveFormat::TarGz => tar::extract_tar_gz(archive_path, dest_dir),
        ArchiveFormat::Zip => zip::extract_zip(archive_path, dest_dir),
        ArchiveFormat::Executable => {
            copy_single_executable(archive_path, dest_dir, executable_name)
        }
    }
}

fn copy_single_executable(
    source_path: &Path,
    dest_dir: &Path,
    executable_name: &str,
) -> Result<Vec<PathBuf>> {
    let dest = safe_dest_path(dest_dir, executable_name)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let meta = fs::symlink_metadata(source_path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ArchiveError::InvalidEntry(
            "downloaded executable source is not a regular file".to_owned(),
        ));
    }
    if meta.len() > MAX_ARCHIVE_ENTRY_BYTES {
        return Err(ArchiveError::Protocol(format!(
            "executable exceeds {MAX_ARCHIVE_ENTRY_BYTES} byte limit"
        )));
    }
    fs::copy(source_path, &dest)?;
    set_executable_mode(&dest, true)?;
    Ok(vec![dest])
}

/// Resolves a relative archive member path inside `dest_dir`, rejecting traversal,
/// absolute paths, drive prefixes, NUL bytes, and Windows reserved device names.
pub fn safe_dest_path(dest_dir: &Path, raw_rel: &str) -> Result<PathBuf> {
    if raw_rel.contains('\0') {
        return Err(ArchiveError::InvalidEntry(
            "archive entry contains NUL byte".to_owned(),
        ));
    }
    if raw_rel.starts_with('/') || raw_rel.starts_with('\\') {
        return Err(ArchiveError::InvalidEntry(format!(
            "archive entry must be relative: {raw_rel}"
        )));
    }
    let trimmed = raw_rel.trim_start_matches("./");
    let mut clean = PathBuf::new();
    for segment in trimmed.replace('\\', "/").split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains(':') || is_windows_reserved_name(segment) {
            return Err(ArchiveError::InvalidEntry(format!(
                "archive entry escapes destination: {raw_rel}"
            )));
        }
        clean.push(segment);
    }
    if clean.as_os_str().is_empty() {
        return Err(ArchiveError::InvalidEntry(format!(
            "archive entry resolves to empty path: {raw_rel}"
        )));
    }
    for comp in clean.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(ArchiveError::InvalidEntry(format!(
                "archive entry uses unsafe component: {raw_rel}"
            )));
        }
    }
    Ok(dest_dir.join(clean))
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment).trim_end();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(super) fn looks_like_unix_executable(norm_name: &str, extracted_path: &Path) -> bool {
    let base = norm_name.rsplit('/').next().unwrap_or(norm_name);
    let has_exec_ext = Path::new(base)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sh") || ext.eq_ignore_ascii_case("exe"));
    if has_exec_ext || !base.contains('.') {
        return true;
    }
    let Ok(mut file) = File::open(extracted_path) else {
        return false;
    };
    let mut magic = [0_u8; 4];
    let Ok(n) = file.read(&mut magic) else {
        return false;
    };
    (n >= 2 && &magic[..2] == b"#!")
        || (n == 4 && &magic == b"\x7fELF")
        || (n == 4
            && matches!(
                magic,
                [0xFE, 0xED, 0xFA, 0xCE | 0xCF]
                    | [0xCE | 0xCF, 0xFA, 0xED, 0xFE]
                    | [0xCA, 0xFE, 0xBA, 0xBE]
            ))
}

pub(super) fn validate_size_budget(size: u64, total_bytes: &mut u64) -> Result<()> {
    if size > MAX_ARCHIVE_ENTRY_BYTES {
        return Err(ArchiveError::Protocol(format!(
            "archive entry exceeds {MAX_ARCHIVE_ENTRY_BYTES} bytes"
        )));
    }
    *total_bytes = total_bytes
        .checked_add(size)
        .filter(|total| *total <= MAX_ARCHIVE_TOTAL_BYTES)
        .ok_or_else(|| {
            ArchiveError::Protocol(format!(
                "archive payload exceeds {MAX_ARCHIVE_TOTAL_BYTES} byte budget"
            ))
        })?;
    Ok(())
}

/// Sets Unix mode `0o755` (executable) or `0o644` (non-executable). No-op on non-Unix targets.
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
pub fn set_executable_mode(path: &Path, executable: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}
