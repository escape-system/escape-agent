//! Safe pure-Rust `.tar.gz` reader (ustar + PAX `'x'`/`'g'` + GNU `'L'`).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use super::super::error::{AcpError, Result};
use super::{MAX_ARCHIVE_ENTRIES, safe_dest_path, set_executable_mode, validate_size_budget};

pub(super) fn extract_tar_gz(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let file = File::open(archive_path)?;
    let mut gz = GzDecoder::new(file);
    extract_tar_stream(&mut gz, dest_dir)
}

fn extract_tar_stream(reader: &mut dyn Read, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut extracted = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut entries: usize = 0;
    let mut pax_path: Option<String> = None;
    let mut pax_size: Option<u64> = None;
    let mut gnu_long_path: Option<String> = None;
    let mut header = [0_u8; 512];

    while read_exact_or_eof(reader, &mut header)? {
        if header.iter().all(|&b| b == 0) {
            break;
        }
        entries += 1;
        if entries > MAX_ARCHIVE_ENTRIES {
            return Err(AcpError::Protocol(format!(
                "tar archive exceeds {MAX_ARCHIVE_ENTRIES} entries"
            )));
        }
        let typeflag = header[156];
        let header_size = parse_tar_number(&header[124..136])?;
        let size = pax_size.take().unwrap_or(header_size);
        let mode = parse_tar_number(&header[100..108])?;
        let raw_name = parse_ustar_path(&header);
        let name = gnu_long_path
            .take()
            .or_else(|| pax_path.take())
            .unwrap_or(raw_name);

        if typeflag == b'x' || typeflag == b'g' {
            let meta_bytes = read_tar_payload_bytes(reader, size, 128 * 1024)?;
            let parsed = parse_pax_records(&meta_bytes);
            if typeflag == b'x' {
                pax_path = parsed.path;
                pax_size = parsed.size;
            }
            continue;
        }
        if typeflag == b'L' {
            let long_bytes = read_tar_payload_bytes(reader, size, 16 * 1024)?;
            let trimmed = String::from_utf8_lossy(&long_bytes)
                .trim_end_matches('\0')
                .to_owned();
            gnu_long_path = Some(trimmed);
            continue;
        }

        handle_tar_entry(
            reader,
            dest_dir,
            &name,
            typeflag,
            size,
            mode,
            &mut total_bytes,
            &mut extracted,
        )?;
    }
    Ok(extracted)
}

#[allow(clippy::too_many_arguments)]
fn handle_tar_entry(
    reader: &mut dyn Read,
    dest_dir: &Path,
    name: &str,
    typeflag: u8,
    size: u64,
    mode: u64,
    total_bytes: &mut u64,
    extracted: &mut Vec<PathBuf>,
) -> Result<()> {
    if matches!(typeflag, b'1' | b'2' | b'3' | b'4' | b'6') {
        return Err(AcpError::InvalidParams(format!(
            "tar archive contains disallowed link or special node '{name}'"
        )));
    }
    if typeflag == b'5' {
        let trimmed = name.trim_matches(['.', '/']);
        if !trimmed.is_empty() {
            let dir = safe_dest_path(dest_dir, name)?;
            fs::create_dir_all(&dir)?;
        }
        skip_tar_padding(reader, size)?;
        return Ok(());
    }
    if !matches!(typeflag, b'0' | 0) {
        return Err(AcpError::InvalidParams(format!(
            "tar archive contains unsupported entry type '{}' for '{name}'",
            char::from(typeflag)
        )));
    }
    validate_size_budget(size, total_bytes)?;
    let target = safe_dest_path(dest_dir, name)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;
    copy_exact_bounded(reader, &mut out, size)?;
    skip_tar_padding(reader, size)?;
    drop(out);
    set_executable_mode(&target, mode & 0o111 != 0)?;
    extracted.push(target);
    Ok(())
}

fn read_exact_or_eof(reader: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            return if filled == 0 {
                Ok(false)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated tar header",
                ))
            };
        }
        filled += n;
    }
    Ok(true)
}

fn parse_tar_number(field: &[u8]) -> Result<u64> {
    if let Some(&first) = field.first()
        && first & 0x80 != 0
    {
        let mut acc: u64 = u64::from(first & 0x7f);
        for &b in &field[1..] {
            acc = (acc << 8) | u64::from(b);
        }
        return Ok(acc);
    }
    let text = std::str::from_utf8(field)
        .map_err(|e| AcpError::Protocol(format!("invalid tar octal header: {e}")))?;
    let trimmed = text.trim_matches(['\0', ' ']);
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8)
        .map_err(|e| AcpError::Protocol(format!("invalid tar number '{trimmed}': {e}")))
}

fn parse_ustar_path(header: &[u8; 512]) -> String {
    let name = c_string(&header[0..100]);
    let prefix = c_string(&header[345..500]);
    if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    }
}

fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn read_tar_payload_bytes(reader: &mut dyn Read, size: u64, limit: u64) -> Result<Vec<u8>> {
    if size > limit {
        return Err(AcpError::Protocol(
            "oversized tar metadata record".to_owned(),
        ));
    }
    let len = usize::try_from(size)
        .map_err(|_| AcpError::Protocol("tar metadata size overflows usize".to_owned()))?;
    let mut buf = vec![0_u8; len];
    reader.read_exact(&mut buf)?;
    skip_tar_padding(reader, size)?;
    Ok(buf)
}

struct PaxMeta {
    path: Option<String>,
    size: Option<u64>,
}

fn parse_pax_records(bytes: &[u8]) -> PaxMeta {
    let mut meta = PaxMeta {
        path: None,
        size: None,
    };
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        let Some((_len, rest)) = line.split_once(' ') else {
            continue;
        };
        if let Some((key, value)) = rest.split_once('=') {
            match key {
                "path" => meta.path = Some(value.to_owned()),
                "size" => meta.size = value.parse::<u64>().ok(),
                _ => {}
            }
        }
    }
    meta
}

fn skip_tar_padding(reader: &mut dyn Read, size: u64) -> std::io::Result<()> {
    let rem = usize::try_from(size % 512).unwrap_or(0);
    if rem == 0 {
        return Ok(());
    }
    let mut pad = [0_u8; 512];
    reader.read_exact(&mut pad[..512 - rem])
}

fn copy_exact_bounded(reader: &mut dyn Read, out: &mut dyn Write, size: u64) -> Result<()> {
    let mut remaining = size;
    let mut buf = vec![0_u8; 64 * 1024].into_boxed_slice();
    while remaining > 0 {
        let chunk = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = reader.read(&mut buf[..chunk])?;
        if n == 0 {
            return Err(AcpError::Protocol(
                "unexpected EOF reading tar file payload".to_owned(),
            ));
        }
        out.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    Ok(())
}
