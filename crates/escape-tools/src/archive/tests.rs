use std::fs;
use std::io::Write;

use flate2::write::{DeflateEncoder, GzEncoder};
use flate2::{Compression, Crc};
use tempfile::tempdir;

use super::*;

fn build_tar_bytes(entries: &[(&str, u8, &[u8], u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, typeflag, payload, mode) in entries {
        let mut hdr = [0_u8; 512];
        let name_bytes = name.as_bytes();
        hdr[..name_bytes.len()].copy_from_slice(name_bytes);
        let mode_str = format!("{mode:07o}\0");
        hdr[100..108].copy_from_slice(mode_str.as_bytes());
        let size_str = format!("{:011o}\0", payload.len());
        hdr[124..136].copy_from_slice(size_str.as_bytes());
        hdr[156] = typeflag;
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        hdr[148..156].fill(b' ');
        let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
        let cksum = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(cksum.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(payload);
        let rem = payload.len() % 512;
        if rem != 0 {
            out.resize(out.len() + (512 - rem), 0);
        }
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(raw).expect("gz write");
    enc.finish().expect("gz finish")
}

fn build_single_entry_zip(
    name: &str,
    payload: &[u8],
    deflate: bool,
    crc_override: Option<u32>,
) -> Vec<u8> {
    let (method, compressed) = if deflate {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(payload).expect("deflate write");
        (8_u16, enc.finish().expect("deflate finish"))
    } else {
        (0_u16, payload.to_vec())
    };
    let mut crc = Crc::new();
    crc.update(payload);
    let crc_bytes = crc_override.unwrap_or_else(|| crc.sum()).to_le_bytes();
    let mut zip = Vec::new();
    zip.extend_from_slice(b"PK\x03\x04");
    zip.extend_from_slice(&20_u16.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip.extend_from_slice(&method.to_le_bytes());
    zip.extend_from_slice(&0_u32.to_le_bytes());
    zip.extend_from_slice(&crc_bytes);
    let comp_u32 = u32::try_from(compressed.len()).expect("u32");
    let pay_u32 = u32::try_from(payload.len()).expect("u32");
    let name_u16 = u16::try_from(name.len()).expect("u16");
    zip.extend_from_slice(&comp_u32.to_le_bytes());
    zip.extend_from_slice(&pay_u32.to_le_bytes());
    zip.extend_from_slice(&name_u16.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip.extend_from_slice(name.as_bytes());
    zip.extend_from_slice(&compressed);

    let cd_offset = u32::try_from(zip.len()).expect("u32");
    zip.extend_from_slice(b"PK\x01\x02");
    zip.extend_from_slice(&0x0314_u16.to_le_bytes());
    zip.extend_from_slice(&20_u16.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip.extend_from_slice(&method.to_le_bytes());
    zip.extend_from_slice(&0_u32.to_le_bytes());
    zip.extend_from_slice(&crc_bytes);
    zip.extend_from_slice(&comp_u32.to_le_bytes());
    zip.extend_from_slice(&pay_u32.to_le_bytes());
    zip.extend_from_slice(&name_u16.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip.extend_from_slice(&(0o10_0755_u32 << 16).to_le_bytes());
    zip.extend_from_slice(&0_u32.to_le_bytes());
    zip.extend_from_slice(name.as_bytes());

    let cd_size = u32::try_from(zip.len()).expect("u32") - cd_offset;
    zip.extend_from_slice(b"PK\x05\x06");
    zip.extend_from_slice(&0_u32.to_le_bytes());
    zip.extend_from_slice(&1_u16.to_le_bytes());
    zip.extend_from_slice(&1_u16.to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_offset.to_le_bytes());
    zip.extend_from_slice(&0_u16.to_le_bytes());
    zip
}

#[test]
fn tar_gz_extraction_writes_files_and_verifies_digests() {
    let tmp = tempdir().expect("tempdir");
    let tar = build_tar_bytes(&[("bin/ripwire", b'0', b"#!/bin/sh\necho ok\n", 0o755)]);
    let gz = gzip_bytes(&tar);
    let archive = tmp.path().join("cli.tar.gz");
    fs::write(&archive, &gz).expect("write tar.gz");

    let sha256 = ExpectedDigest::Sha256(sha256_hex(&gz));
    sha256.verify_file(&archive).expect("sha256 ok");
    let sha512 = ExpectedDigest::Sha512(sha512_hex(&gz));
    sha512.verify_file(&archive).expect("sha512 ok");
    let wrong = ExpectedDigest::Sha256("0".repeat(64));
    assert!(wrong.verify_file(&archive).is_err());

    let dest_bad = tmp.path().join("out-bad");
    assert!(
        extract_archive_verified(&archive, &dest_bad, ArchiveFormat::TarGz, "ripwire", &wrong)
            .is_err()
    );
    assert!(!dest_bad.exists(), "must fail before extracting");

    let dest = tmp.path().join("out");
    let files = extract_archive_verified(&archive, &dest, ArchiveFormat::TarGz, "ripwire", &sha256)
        .expect("extract");
    assert_eq!(files, vec![dest.join("bin/ripwire")]);
    assert_eq!(
        fs::read_to_string(dest.join("bin/ripwire")).expect("read"),
        "#!/bin/sh\necho ok\n"
    );
}

#[test]
fn tar_gz_rejects_traversal_absolute_symlinks_and_hardlinks() {
    let tmp = tempdir().expect("tempdir");
    for bad_name in ["../evil", "/etc/passwd", "C:\\evil.exe"] {
        let tar = build_tar_bytes(&[(bad_name, b'0', b"bad", 0o644)]);
        let archive = tmp.path().join("trav.tar.gz");
        fs::write(&archive, gzip_bytes(&tar)).expect("write");
        let err = extract_archive(
            &archive,
            &tmp.path().join("out"),
            ArchiveFormat::TarGz,
            "ripwire",
        )
        .expect_err("traversal rejected");
        assert!(
            matches!(err, ArchiveError::InvalidEntry(_)),
            "unexpected error for {bad_name}: {err}"
        );
    }

    for (label, flag) in [("symlink", b'2'), ("hardlink", b'1')] {
        let link = build_tar_bytes(&[("bin/ripwire", flag, b"", 0o777)]);
        let link_archive = tmp.path().join(format!("{label}.tar.gz"));
        fs::write(&link_archive, gzip_bytes(&link)).expect("write");
        let err = extract_archive(
            &link_archive,
            &tmp.path().join(format!("out-{label}")),
            ArchiveFormat::TarGz,
            "ripwire",
        )
        .expect_err("link rejected");
        assert!(err.to_string().contains("link"), "{err}");
    }
}

#[test]
fn zip_extraction_supports_store_deflate_and_rejects_traversal_and_bad_crc() {
    let tmp = tempdir().expect("tempdir");
    for (name, deflate) in [("store.zip", false), ("deflate.zip", true)] {
        let zip_bytes = build_single_entry_zip("pkg/ripwire", b"hello zip world", deflate, None);
        let zpath = tmp.path().join(name);
        fs::write(&zpath, &zip_bytes).expect("write zip");
        let out = tmp.path().join(format!("out-{name}"));
        let files = extract_archive(&zpath, &out, ArchiveFormat::Zip, "ripwire").expect("unzip");
        assert_eq!(
            fs::read_to_string(&files[0]).expect("read"),
            "hello zip world"
        );
    }

    let zip_bad_crc = build_single_entry_zip("pkg/ripwire", b"hello", false, Some(0xDEAD_BEEF));
    let bad_crc_path = tmp.path().join("bad-crc.zip");
    fs::write(&bad_crc_path, &zip_bad_crc).expect("write");
    let crc_err = extract_archive(
        &bad_crc_path,
        &tmp.path().join("out-crc"),
        ArchiveFormat::Zip,
        "ripwire",
    )
    .expect_err("bad crc rejected");
    assert!(crc_err.to_string().contains("CRC-32"), "{crc_err}");

    let zip_bad = build_single_entry_zip("../outside", b"nope", false, None);
    let bad_path = tmp.path().join("bad.zip");
    fs::write(&bad_path, &zip_bad).expect("write bad zip");
    assert!(extract_archive(&bad_path, &tmp.path().join("out2"), ArchiveFormat::Zip, "x").is_err());
}
