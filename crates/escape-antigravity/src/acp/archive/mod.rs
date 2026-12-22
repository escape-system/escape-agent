//! Safe pure-Rust archive extraction and digest verification for ACP installs.
//!
//! Delegates directly to [`escape_tools::archive`], which parses ustar/PAX/GNU
//! `.tar.gz` and ZIP Central Directory archives without shell subprocesses or
//! `unsafe_code`, enforcing zip-slip validation, symlink/hardlink rejection,
//! CRC-32 verification, ZIP64 rejection, and bounded decompression caps.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use escape_tools::archive as tools_archive;

use super::error::{AcpError, Result};

pub use escape_tools::archive::{
    ArchiveFormat, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES, MAX_ARCHIVE_TOTAL_BYTES,
    sha256_hex, sha512_hex,
};

/// Verified cryptographic digest constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedDigest {
    /// Hex-encoded SHA-512 (128 chars).
    Sha512(String),
    /// Hex-encoded SHA-256 (64 chars).
    Sha256(String),
}

impl ExpectedDigest {
    /// Validates a file on disk against the expected digest (constant-length lowercase hex).
    pub fn verify_file(&self, path: &Path) -> Result<()> {
        let digest = match self {
            Self::Sha512(expected) => tools_archive::ExpectedDigest::Sha512(expected.clone()),
            Self::Sha256(expected) => tools_archive::ExpectedDigest::Sha256(expected.clone()),
        };
        digest.verify_file(path).map_err(map_archive_error)
    }
}

/// Extracts `archive_path` into `dest_dir` with zip-slip, symlink, and budget enforcement.
pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    format: ArchiveFormat,
    executable_name: &str,
) -> Result<Vec<PathBuf>> {
    tools_archive::extract_archive(archive_path, dest_dir, format, executable_name)
        .map_err(map_archive_error)
}

pub(in crate::acp) fn safe_dest_path(dest_dir: &Path, raw_rel: &str) -> Result<PathBuf> {
    tools_archive::safe_dest_path(dest_dir, raw_rel).map_err(map_archive_error)
}

pub(in crate::acp) fn set_executable_mode(path: &Path, executable: bool) -> Result<()> {
    tools_archive::set_executable_mode(path, executable).map_err(map_archive_error)
}

fn map_archive_error(err: tools_archive::ArchiveError) -> AcpError {
    match err {
        tools_archive::ArchiveError::InvalidEntry(msg) => AcpError::InvalidParams(msg),
        tools_archive::ArchiveError::Protocol(msg) => AcpError::Protocol(msg),
        tools_archive::ArchiveError::Io(io) => AcpError::Io(io),
    }
}
