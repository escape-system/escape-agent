
fn join_output_with_suffix(tail: &str, suffix: &str) -> String {
    if tail.is_empty() {
        return suffix.to_owned();
    }
    let reserve = suffix.len().saturating_add(1);
    let budget = AUTOMATION_MAX_OUTPUT_BYTES.saturating_sub(reserve);
    let trimmed = bound_automation_output(tail, budget);
    format!("{trimmed}\n{suffix}")
}

fn read_tail_bytes(path: &Path, max_bytes: usize) -> std::io::Result<String> {
    let length = fs::metadata(path)?.len();
    let start = length.saturating_sub(max_bytes as u64);
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut offset = 0;
    if start > 0 {
        while offset < bytes.len() && (bytes[offset] & 0b1100_0000) == 0b1000_0000 {
            offset += 1;
        }
    }
    Ok(String::from_utf8_lossy(&bytes[offset..]).into_owned())
}
