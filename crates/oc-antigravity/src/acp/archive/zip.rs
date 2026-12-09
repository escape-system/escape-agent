//! Pure-Rust ZIP reader via Central Directory (methods 0=store, 8=deflate).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::read::DeflateDecoder;

use super::super::error::{AcpError, Result};
use super::{
    MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES, safe_dest_path, set_executable_mode,
    validate_size_budget,
};

struct ZipCentralEntry {
    name: String,
    method: u16,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    external_attr: u32,
}

pub(super) fn extract_zip(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut file = File::open(archive_path)?;
    let entries = read_zip_central_directory(&mut file)?;
    if entries.len() > MAX_ARCHIVE_ENTRIES {
        return Err(AcpError::Protocol(format!(
            "zip archive exceeds {MAX_ARCHIVE_ENTRIES} entries"
        )));
    }
    let mut extracted = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries {
        extract_single_zip_entry(
            &mut file,
            dest_dir,
            &entry,
            &mut total_bytes,
            &mut extracted,
        )?;
    }
    Ok(extracted)
}

fn extract_single_zip_entry(
    file: &mut File,
    dest_dir: &Path,
    entry: &ZipCentralEntry,
    total_bytes: &mut u64,
    extracted: &mut Vec<PathBuf>,
) -> Result<()> {
    let unix_mode = (entry.external_attr >> 16) & 0o17_0000;
    if unix_mode == 0o12_0000 {
        return Err(AcpError::InvalidParams(format!(
            "zip archive contains disallowed symlink '{}'",
            entry.name
        )));
    }
    if entry.name.ends_with('/') {
        let trimmed = entry.name.trim_matches(['.', '/']);
        if !trimmed.is_empty() {
            let dir = safe_dest_path(dest_dir, &entry.name)?;
            fs::create_dir_all(dir)?;
        }
        return Ok(());
    }
    validate_size_budget(entry.uncompressed_size, total_bytes)?;
    let target = safe_dest_path(dest_dir, &entry.name)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }

    let data_offset = zip_local_data_offset(file, entry.local_header_offset)?;
    file.seek(SeekFrom::Start(data_offset))?;
    let mut limited = file.take(entry.compressed_size);
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;

    let written = match entry.method {
        0 => copy_bounded(&mut limited, &mut out, entry.uncompressed_size)?,
        8 => {
            let mut decoder = DeflateDecoder::new(limited);
            copy_bounded(&mut decoder, &mut out, entry.uncompressed_size)?
        }
        other => {
            return Err(AcpError::Protocol(format!(
                "unsupported zip compression method {other} for '{}'",
                entry.name
            )));
        }
    };
    if written != entry.uncompressed_size {
        return Err(AcpError::Protocol(format!(
            "zip entry '{}' declared {} bytes, got {written}",
            entry.name, entry.uncompressed_size
        )));
    }
    drop(out);
    let exec_perm = ((entry.external_attr >> 16) & 0o111) != 0;
    set_executable_mode(&target, exec_perm)?;
    extracted.push(target);
    Ok(())
}

fn copy_bounded(reader: &mut dyn Read, out: &mut dyn Write, max_bytes: u64) -> Result<u64> {
    let mut total: u64 = 0;
    let mut buf = vec![0_u8; 64 * 1024].into_boxed_slice();
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(total);
        }
        total = total
            .checked_add(n as u64)
            .filter(|t| *t <= max_bytes && *t <= MAX_ARCHIVE_ENTRY_BYTES)
            .ok_or_else(|| {
                AcpError::Protocol(
                    "zip entry uncompressed payload exceeds declared size".to_owned(),
                )
            })?;
        out.write_all(&buf[..n])?;
    }
}

fn read_zip_central_directory(file: &mut File) -> Result<Vec<ZipCentralEntry>> {
    let file_len = file.metadata()?.len();
    let tail_len = file_len.min(65_557);
    let tail_start = file_len.saturating_sub(tail_len);
    file.seek(SeekFrom::Start(tail_start))?;
    let tail_usize = usize::try_from(tail_len).unwrap_or(65_557);
    let mut tail = vec![0_u8; tail_usize];
    file.read_exact(&mut tail)?;

    let eocd_rel = tail
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| AcpError::Protocol("zip end-of-central-directory not found".to_owned()))?;
    if eocd_rel + 22 > tail.len() {
        return Err(AcpError::Protocol("truncated zip EOCD record".to_owned()));
    }
    let eocd = &tail[eocd_rel..];
    let total_entries = usize::from(le_u16(&eocd[10..12]));
    let cd_size = u64::from(le_u32(&eocd[12..16]));
    let cd_offset = u64::from(le_u32(&eocd[16..20]));

    if total_entries > MAX_ARCHIVE_ENTRIES || cd_size > 16 * 1024 * 1024 {
        return Err(AcpError::Protocol(
            "zip central directory exceeds safety limits".to_owned(),
        ));
    }
    file.seek(SeekFrom::Start(cd_offset))?;
    let dir_len = usize::try_from(cd_size).unwrap_or(0);
    let mut cd = vec![0_u8; dir_len];
    file.read_exact(&mut cd)?;

    let mut pos = 0_usize;
    let mut entries = Vec::with_capacity(total_entries);
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            return Err(AcpError::Protocol(
                "invalid zip central directory signature".to_owned(),
            ));
        }
        let method = le_u16(&cd[pos + 10..pos + 12]);
        let comp = u64::from(le_u32(&cd[pos + 20..pos + 24]));
        let uncomp = u64::from(le_u32(&cd[pos + 24..pos + 28]));
        let name_len = usize::from(le_u16(&cd[pos + 28..pos + 30]));
        let extra_len = usize::from(le_u16(&cd[pos + 30..pos + 32]));
        let comment_len = usize::from(le_u16(&cd[pos + 32..pos + 34]));
        let ext_attr = le_u32(&cd[pos + 38..pos + 42]);
        let local_off = u64::from(le_u32(&cd[pos + 42..pos + 46]));
        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end + extra_len + comment_len > cd.len() {
            return Err(AcpError::Protocol(
                "truncated zip directory entry".to_owned(),
            ));
        }
        let name = String::from_utf8_lossy(&cd[name_start..name_end]).into_owned();
        entries.push(ZipCentralEntry {
            name,
            method,
            compressed_size: comp,
            uncompressed_size: uncomp,
            local_header_offset: local_off,
            external_attr: ext_attr,
        });
        pos = name_end + extra_len + comment_len;
    }
    Ok(entries)
}

fn zip_local_data_offset(file: &mut File, local_offset: u64) -> Result<u64> {
    file.seek(SeekFrom::Start(local_offset))?;
    let mut hdr = [0_u8; 30];
    file.read_exact(&mut hdr)?;
    if &hdr[0..4] != b"PK\x03\x04" {
        return Err(AcpError::Protocol("invalid zip local header".to_owned()));
    }
    let name_len = u64::from(le_u16(&hdr[26..28]));
    let extra_len = u64::from(le_u16(&hdr[28..30]));
    Ok(local_offset + 30 + name_len + extra_len)
}

fn le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
