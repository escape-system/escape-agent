//! OhMyRust-style 5-way anti-cheat clearance, TOCTOU file hash checks, and
//! line-shift-resilient finding IDs for mission verification.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Pre/post evidence captured for a single finding fix attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearanceEvidence {
    /// Whether the targeted finding ID is no longer present in the post-fix scan.
    pub case_gone: bool,
    /// SHA-256 hex digest of the target source file before the fix.
    pub pre_source_hash: String,
    /// SHA-256 hex digest of the target source file after the fix.
    pub post_source_hash: String,
    /// Matching rule findings in the edited file before the fix.
    pub before_file_rule_count: u64,
    /// Matching rule findings in the edited file after the fix.
    pub after_file_rule_count: u64,
    /// Matching rule findings across the workspace before the fix.
    pub before_workspace_rule_count: u64,
    /// Matching rule findings across the workspace after the fix.
    pub after_workspace_rule_count: u64,
    /// Total waived/suppressed findings before the fix.
    pub pre_waived_count: u64,
    /// Total waived/suppressed findings after the fix.
    pub post_waived_count: u64,
}

/// Outcome of [`verify_clearance`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearanceCheck {
    /// `true` only when all 5 anti-cheat conditions pass.
    pub cleared: bool,
    /// Reasons each violated condition failed; empty when `cleared` is `true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
}

/// Enforces all 5 anti-cheat clearance conditions on `evidence`:
/// 1. `case_gone`
/// 2. `post_source_hash != pre_source_hash`
/// 3. `after_file_rule_count < before_file_rule_count`
/// 4. `after_workspace_rule_count < before_workspace_rule_count`
/// 5. `post_waived_count <= pre_waived_count`
#[must_use]
pub fn verify_clearance(evidence: &ClearanceEvidence) -> ClearanceCheck {
    let mut reasons = Vec::new();
    if !evidence.case_gone {
        reasons.push("case_still_present".to_owned());
    }
    if evidence.post_source_hash == evidence.pre_source_hash {
        reasons.push("source_hash_unchanged".to_owned());
    }
    if evidence.after_file_rule_count >= evidence.before_file_rule_count {
        reasons.push(format!(
            "file_rule_count_not_reduced:{}->{}",
            evidence.before_file_rule_count, evidence.after_file_rule_count
        ));
    }
    if evidence.after_workspace_rule_count >= evidence.before_workspace_rule_count {
        reasons.push(format!(
            "workspace_rule_count_not_reduced:{}->{}",
            evidence.before_workspace_rule_count, evidence.after_workspace_rule_count
        ));
    }
    if evidence.post_waived_count > evidence.pre_waived_count {
        reasons.push(format!(
            "waived_count_increased:{}->{}",
            evidence.pre_waived_count, evidence.post_waived_count
        ));
    }
    ClearanceCheck {
        cleared: reasons.is_empty(),
        reasons,
    }
}

/// Streams `path` through SHA-256 and returns the lowercase hex digest.
pub fn file_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 8192];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(bytes_to_hex(&hasher.finalize()))
}

/// Verifies that every `(path, expected_sha256_hex)` pair still matches the
/// current on-disk contents. Returns all mismatched, unreadable, or missing
/// paths when any check fails.
pub fn verify_unchanged_hashes(expected: &[(PathBuf, String)]) -> Result<(), Vec<PathBuf>> {
    let mut mismatched = Vec::new();
    for (path, expected_hex) in expected {
        match file_sha256_hex(path) {
            Ok(actual) if actual.eq_ignore_ascii_case(expected_hex) => {}
            _ => mismatched.push(path.clone()),
        }
    }
    if mismatched.is_empty() {
        Ok(())
    } else {
        Err(mismatched)
    }
}

/// Computes a line-shift-resilient finding ID from rule name, normalized
/// relative path, and trimmed source line text using SHA-256.
#[must_use]
pub fn case_id_hash(rule: &str, rel_path: &str, trimmed_line: &str) -> String {
    let normalized_path = rel_path.trim().replace('\\', "/");
    let normalized_path = normalized_path
        .strip_prefix("./")
        .unwrap_or(&normalized_path);
    let mut hasher = Sha256::new();
    hasher.update(rule.trim().as_bytes());
    hasher.update([0]);
    hasher.update(normalized_path.as_bytes());
    hasher.update([0]);
    hasher.update(trimmed_line.trim().as_bytes());
    bytes_to_hex(&hasher.finalize())
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passing_evidence() -> ClearanceEvidence {
        ClearanceEvidence {
            case_gone: true,
            pre_source_hash: "aaa111".to_owned(),
            post_source_hash: "bbb222".to_owned(),
            before_file_rule_count: 3,
            after_file_rule_count: 2,
            before_workspace_rule_count: 10,
            after_workspace_rule_count: 9,
            pre_waived_count: 1,
            post_waived_count: 1,
        }
    }

    #[test]
    fn clearance_passes_when_all_five_conditions_hold() {
        let check = verify_clearance(&passing_evidence());
        assert!(check.cleared);
        assert!(check.reasons.is_empty());

        let mut reduced_waiver = passing_evidence();
        reduced_waiver.post_waived_count = 0;
        assert!(verify_clearance(&reduced_waiver).cleared);
    }

    #[test]
    fn clearance_rejects_every_single_condition_failure() {
        let mut e = passing_evidence();
        e.case_gone = false;
        let check = verify_clearance(&e);
        assert!(!check.cleared);
        assert_eq!(check.reasons, vec!["case_still_present"]);

        let mut e = passing_evidence();
        e.post_source_hash = e.pre_source_hash.clone();
        let check = verify_clearance(&e);
        assert!(!check.cleared);
        assert_eq!(check.reasons, vec!["source_hash_unchanged"]);

        for after_file in [3, 4] {
            let mut e = passing_evidence();
            e.after_file_rule_count = after_file;
            let check = verify_clearance(&e);
            assert!(!check.cleared);
            assert_eq!(
                check.reasons,
                vec![format!("file_rule_count_not_reduced:3->{after_file}")]
            );
        }

        for after_ws in [10, 12] {
            let mut e = passing_evidence();
            e.after_workspace_rule_count = after_ws;
            let check = verify_clearance(&e);
            assert!(!check.cleared);
            assert_eq!(
                check.reasons,
                vec![format!("workspace_rule_count_not_reduced:10->{after_ws}")]
            );
        }

        let mut e = passing_evidence();
        e.post_waived_count = 2;
        let check = verify_clearance(&e);
        assert!(!check.cleared);
        assert_eq!(check.reasons, vec!["waived_count_increased:1->2"]);
    }

    #[test]
    fn clearance_reports_all_simultaneous_failures() {
        let e = ClearanceEvidence {
            case_gone: false,
            pre_source_hash: "same".to_owned(),
            post_source_hash: "same".to_owned(),
            before_file_rule_count: 2,
            after_file_rule_count: 2,
            before_workspace_rule_count: 5,
            after_workspace_rule_count: 6,
            pre_waived_count: 0,
            post_waived_count: 1,
        };
        let check = verify_clearance(&e);
        assert!(!check.cleared);
        assert_eq!(check.reasons.len(), 5, "{:?}", check.reasons);
    }

    #[test]
    fn toctou_hash_verification_detects_edits_and_missing_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.rs");
        let b = dir.path().join("b.rs");
        let missing = dir.path().join("missing.rs");
        std::fs::write(&a, "fn a() {}\n").expect("write a");
        std::fs::write(&b, "fn b() {}\n").expect("write b");

        let hash_a = file_sha256_hex(&a).expect("hash a");
        let hash_b = file_sha256_hex(&b).expect("hash b");
        assert_eq!(hash_a.len(), 64);
        assert_ne!(hash_a, hash_b);

        let expected = vec![
            (a.clone(), hash_a.to_ascii_uppercase()),
            (b.clone(), hash_b.clone()),
        ];
        assert_eq!(verify_unchanged_hashes(&expected), Ok(()));

        std::fs::write(&b, "fn b() { let _ = 1; }\n").expect("mutate b");
        let with_missing = vec![
            (a.clone(), hash_a),
            (b.clone(), hash_b),
            (missing.clone(), "0".repeat(64)),
        ];
        assert_eq!(
            verify_unchanged_hashes(&with_missing),
            Err(vec![b, missing])
        );
    }

    #[test]
    fn case_id_hash_is_stable_across_line_shifts_and_whitespace() {
        let id1 = case_id_hash("unwrap_used", "src/lib.rs", "    let x = foo().unwrap();");
        let id2 = case_id_hash("unwrap_used", "./src\\lib.rs", "let x = foo().unwrap();   ");
        assert_eq!(id1, id2);
        assert_eq!(id1.len(), 64);

        let different_rule = case_id_hash("todo", "src/lib.rs", "let x = foo().unwrap();");
        let different_path = case_id_hash("unwrap_used", "src/main.rs", "let x = foo().unwrap();");
        let different_line = case_id_hash("unwrap_used", "src/lib.rs", "let y = foo().unwrap();");
        assert_ne!(id1, different_rule);
        assert_ne!(id1, different_path);
        assert_ne!(id1, different_line);
        // Delimiter prevents boundary collisions across fields.
        assert_ne!(case_id_hash("ab", "c", "d"), case_id_hash("a", "bc", "d"));
    }
}
