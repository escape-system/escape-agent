//! Pure-Rust ZIP reader via Central Directory (methods 0=store, 8=deflate).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::Crc;
use flate2::read::DeflateDecoder;

use super::{
    ArchiveError, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES, Result, looks_like_unix_executable,
    safe_dest_path, set_executable_mode, validate_size_budget,
};

struct ZipCentralEntry {
    name: String,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    creator_os: u8,
    external_attr: u32,
}

pub(super) fn extract_zip(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut file = File::open(archive_path)?;
    let entries = read_zip_central_directory(&mut file)?;
    if entries.len() > MAX_ARCHIVE_ENTRIES {
        return Err(ArchiveError::Protocol(format!(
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
    let has_unix_attrs = matches!(entry.creator_os, 3 | 19) || ((entry.external_attr >> 16) != 0);
    let unix_mode = (entry.external_attr >> 16) & 0o17_0000;
    if has_unix_attrs && unix_mode != 0 && !matches!(unix_mode, 0o10_0000 | 0o04_0000) {
        return Err(ArchiveError::InvalidEntry(format!(
            "zip archive contains disallowed symlink or special file '{}'",
            entry.name
        )));
    }
    let norm_name = entry.name.replace('\\', "/");
    if norm_name.ends_with('/') || (has_unix_attrs && unix_mode == 0o04_0000) {
        let trimmed = norm_name.trim_matches(['.', '/']);
        if !trimmed.is_empty() {
            let dir = safe_dest_path(dest_dir, &norm_name)?;
            fs::create_dir_all(dir)?;
        }
        return Ok(());
    }
    validate_size_budget(entry.uncompressed_size, total_bytes)?;
    let target = safe_dest_path(dest_dir, &norm_name)?;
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

    let (written, got_crc) = match entry.method {
        0 => copy_bounded(&mut limited, &mut out, entry.uncompressed_size)?,
        8 => {
            let mut decoder = DeflateDecoder::new(limited);
            copy_bounded(&mut decoder, &mut out, entry.uncompressed_size)?
        }
        other => {
            return Err(ArchiveError::Protocol(format!(
                "unsupported zip compression method {other} for '{}'",
                entry.name
            )));
        }
    };
    if written != entry.uncompressed_size {
        return Err(ArchiveError::Protocol(format!(
            "zip entry '{}' declared {} bytes, got {written}",
            entry.name, entry.uncompressed_size
        )));
    }
    if got_crc != entry.crc32 {
        return Err(ArchiveError::Protocol(format!(
            "zip entry '{}' failed CRC-32 verification (expected {:#010x}, got {got_crc:#010x})",
            entry.name, entry.crc32
        )));
    }
    drop(out);
    let exec_perm = if matches!(entry.creator_os, 3 | 19) && ((entry.external_attr >> 16) != 0) {
        ((entry.external_attr >> 16) & 0o111) != 0
    } else {
        looks_like_unix_executable(&norm_name, &target)
    };
    set_executable_mode(&target, exec_perm)?;
    extracted.push(target);
    Ok(())
}

fn copy_bounded(reader: &mut dyn Read, out: &mut dyn Write, max_bytes: u64) -> Result<(u64, u32)> {
    let mut total: u64 = 0;
    let mut crc = Crc::new();
    let mut buf = vec![0_u8; 64 * 1024].into_boxed_slice();
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok((total, crc.sum()));
        }
        total = total
            .checked_add(n as u64)
            .filter(|t| *t <= max_bytes && *t <= MAX_ARCHIVE_ENTRY_BYTES)
            .ok_or_else(|| {
                ArchiveError::Protocol(
                    "zip entry uncompressed payload exceeds declared size".to_owned(),
                )
            })?;
        crc.update(&buf[..n]);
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

    let eocd_rel = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&pos| {
            tail[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06]
                && pos + 22 + usize::from(le_u16(&tail[pos + 20..pos + 22])) == tail.len()
        })
        .ok_or_else(|| {
            ArchiveError::Protocol("zip end-of-central-directory not found".to_owned())
        })?;
    let eocd = &tail[eocd_rel..];
    let total_entries = usize::from(le_u16(&eocd[10..12]));
    let cd_size = u64::from(le_u32(&eocd[12..16]));
    let cd_offset = u64::from(le_u32(&eocd[16..20]));

    if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        return Err(ArchiveError::Protocol(
            "ZIP64 archives are not supported".to_owned(),
        ));
    }
    if total_entries > MAX_ARCHIVE_ENTRIES
        || cd_size > 16 * 1024 * 1024
        || cd_offset
            .checked_add(cd_size)
            .is_none_or(|end| end > file_len)
    {
        return Err(ArchiveError::Protocol(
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
            return Err(ArchiveError::Protocol(
                "invalid zip central directory signature".to_owned(),
            ));
        }
        let creator_os = cd[pos + 5];
        let method = le_u16(&cd[pos + 10..pos + 12]);
        let crc32 = le_u32(&cd[pos + 16..pos + 20]);
        let comp = u64::from(le_u32(&cd[pos + 20..pos + 24]));
        let uncomp = u64::from(le_u32(&cd[pos + 24..pos + 28]));
        let name_len = usize::from(le_u16(&cd[pos + 28..pos + 30]));
        let extra_len = usize::from(le_u16(&cd[pos + 30..pos + 32]));
        let comment_len = usize::from(le_u16(&cd[pos + 32..pos + 34]));
        let ext_attr = le_u32(&cd[pos + 38..pos + 42]);
        let local_off = u64::from(le_u32(&cd[pos + 42..pos + 46]));
        if comp == 0xFFFF_FFFF || uncomp == 0xFFFF_FFFF || local_off == 0xFFFF_FFFF {
            return Err(ArchiveError::Protocol(
                "ZIP64 entry sizes or offsets are not supported".to_owned(),
            ));
        }
        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end + extra_len + comment_len > cd.len() {
            return Err(ArchiveError::Protocol(
                "truncated zip directory entry".to_owned(),
            ));
        }
        let name = String::from_utf8_lossy(&cd[name_start..name_end]).into_owned();
        entries.push(ZipCentralEntry {
            name,
            method,
            crc32,
            compressed_size: comp,
            uncompressed_size: uncomp,
            local_header_offset: local_off,
            creator_os,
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
        return Err(ArchiveError::Protocol(
            "invalid zip local header".to_owned(),
        ));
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
