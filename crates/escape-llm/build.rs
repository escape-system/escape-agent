//! Compress the bundled models.dev snapshot so the release binary does not
//! keep the 8 MB JSON resident for the life of the process.

use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use flate2::Compression;
use flate2::write::GzEncoder;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let source = manifest.join("data/models-snapshot.json");
    println!("cargo:rerun-if-changed={}", source.display());

    let json = fs::read(&source).expect("read data/models-snapshot.json");
    let output =
        PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("models-snapshot.json.gz");
    let file = fs::File::create(&output).expect("create compressed catalog snapshot");
    let mut encoder = GzEncoder::new(file, Compression::best());
    encoder.write_all(&json).expect("compress catalog snapshot");
    encoder.finish().expect("finish catalog snapshot gzip");
}
