//! Verification audit section: nudges/loops, recent records and derived
//! unverified state from `mutation_record` + `verification_record`.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use escape_types::audit::{UnverifiedAudit, VerificationRecentAudit, VerifyAudit};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Row, params_from_iter};
use sha2::{Digest, Sha256};

use crate::db::Store;
use crate::error::StoreError;

use super::{scope_cte, to_u64};

const NON_CODE_EXTENSIONS: &[&str] = &[
    "md", "markdown", "rst", "txt", "text", "log", "csv", "tsv", "png", "jpg", "jpeg", "gif",
    "svg", "ico", "lock",
];
const NON_CODE_FILENAMES: &[&str] = &[
    "license",
    "readme",
    "notice",
    "authors",
    "contributors",
    "changelog",
    "codeowners",
];

struct VerificationLite {
    id: String,
    created: i64,
    repo_root: String,
    snapshot_hash: String,
    recipe_id: Option<String>,
    command: String,
    status: String,
    exit_code: Option<i32>,
    duration_ms: Option<i64>,
    failure_signature: Option<String>,
    scope: String,
    paths: Option<Vec<String>>,
}

impl VerificationLite {
    fn recent(&self) -> VerificationRecentAudit {
        VerificationRecentAudit {
            id: Some(self.id.clone()),
            repo_root: self.repo_root.clone(),
            snapshot_hash: self.snapshot_hash.clone(),
            recipe_id: self.recipe_id.clone(),
            command: self.command.clone(),
            status: self.status.clone(),
            exit_code: self.exit_code,
            duration_ms: self.duration_ms.and_then(|ms| u64::try_from(ms).ok()),
            created: self.created,
        }
    }
}

impl Store {
    /// Verification nudges/loops, recent records and derived unverified state.
    #[allow(clippy::too_many_lines)]
    pub async fn audit_verify(
        &self,
        session_ids: &[String],
        since: Option<i64>,
        loop_threshold: u64,
    ) -> Result<VerifyAudit, StoreError> {
        let Some((cte, base)) = scope_cte(session_ids) else {
            return Ok(VerifyAudit::default());
        };
        self.read(move |conn| {
            let mut args = base.clone();
            args.push(SqlValue::Integer(
                i64::try_from(loop_threshold).unwrap_or(i64::MAX),
            ));
            let mut sql = format!(
                "{cte}SELECT COUNT(*), COALESCE(SUM(CASE WHEN count >= ? THEN 1 ELSE 0 END), 0) FROM verify_nudge WHERE session_id IN (SELECT id FROM scope)"
            );
            if let Some(since) = since {
                sql.push_str(" AND last_at >= ?");
                args.push(SqlValue::Integer(since));
            }
            let (nudges, loops): (i64, i64) =
                conn.query_row(&sql, params_from_iter(args.iter()), |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;

            let mut args = base.clone();
            let mut sql = format!("{cte}SELECT {VERIFICATION_COLUMNS}");
            sql.push_str(" FROM verification_record WHERE session_id IN (SELECT id FROM scope)");
            if let Some(since) = since {
                sql.push_str(" AND created >= ?");
                args.push(SqlValue::Integer(since));
            }
            sql.push_str(" ORDER BY created DESC, id DESC LIMIT 20");
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            let mut recent = Vec::new();
            while let Some(row) = rows.next()? {
                recent.push(verification_lite(row)?.recent());
            }

            let args = base.clone();
            let sql = format!(
                "{cte}SELECT DISTINCT repo_root FROM mutation_record WHERE session_id IN (SELECT id FROM scope) OR actor_session_id IN (SELECT id FROM scope) UNION SELECT DISTINCT repo_root FROM verification_record WHERE session_id IN (SELECT id FROM scope) ORDER BY repo_root ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            let mut roots = Vec::new();
            while let Some(row) = rows.next()? {
                roots.push(row.get::<_, String>(0)?);
            }

            let mut unverified = Vec::new();
            for repo_root in roots {
                let mut args = base.clone();
                args.push(SqlValue::Text(repo_root.clone()));
                let sql = format!(
                    "{cte}SELECT files_json FROM mutation_record WHERE repo_root = ? AND (session_id IN (SELECT id FROM scope) OR actor_session_id IN (SELECT id FROM scope)) ORDER BY created DESC, rowid DESC LIMIT 500"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(params_from_iter(args.iter()))?;
                let mut files = BTreeSet::new();
                while let Some(row) = rows.next()? {
                    let raw: String = row.get(0)?;
                    let parsed: Vec<String> = serde_json::from_str(&raw).map_err(|error| {
                        StoreError::Corrupt(format!("mutation files json is invalid: {error}"))
                    })?;
                    files.extend(parsed.into_iter().filter(|file| !file.is_empty()));
                }
                if files.is_empty() {
                    continue;
                }
                // Verification recording hashes the repository's whole mutation
                // ledger (`Store::list_mutations(repo_root, 500)`): both
                // `record_verification_observation` and
                // `verification_snapshot_hash` feed every ledger file into
                // `snapshot_hash`. Hash the same basis here so a passing
                // verification recorded for this tree matches even when other
                // sessions mutated the same repository; `files` stays scoped for
                // the reported unverified set.
                let ledger_sql =
                    "SELECT files_json FROM mutation_record WHERE repo_root = ? ORDER BY created DESC, rowid DESC LIMIT 500";
                let mut ledger_stmt = conn.prepare(ledger_sql)?;
                let mut ledger_rows =
                    ledger_stmt.query(params_from_iter([SqlValue::Text(repo_root.clone())]))?;
                let mut ledger_files = BTreeSet::new();
                while let Some(row) = ledger_rows.next()? {
                    let raw: String = row.get(0)?;
                    let parsed: Vec<String> = serde_json::from_str(&raw).map_err(|error| {
                        StoreError::Corrupt(format!("mutation files json is invalid: {error}"))
                    })?;
                    ledger_files.extend(parsed.into_iter().filter(|file| !file.is_empty()));
                }
                let ledger_files: Vec<String> = ledger_files.into_iter().collect();
                let files: Vec<String> = files.into_iter().collect();
                let current_hash = snapshot_hash(Path::new(&repo_root), &ledger_files);
                let mut args = base.clone();
                args.push(SqlValue::Text(repo_root.clone()));
                args.push(SqlValue::Text(current_hash.clone()));
                let sql = format!(
                    "{cte}SELECT {VERIFICATION_COLUMNS} FROM verification_record WHERE repo_root = ? AND snapshot_hash = ? AND session_id IN (SELECT id FROM scope) ORDER BY created DESC, id DESC LIMIT 500"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(params_from_iter(args.iter()))?;
                let mut records = Vec::new();
                while let Some(row) = rows.next()? {
                    records.push(verification_lite(row)?);
                }
                let passed: Vec<&VerificationLite> =
                    records.iter().filter(|row| row.status == "passed").collect();
                let unverified_files: Vec<String> = files
                    .iter()
                    .filter(|file| !passed.iter().any(|row| covers(row, file)))
                    .cloned()
                    .collect();
                let covers_all = passed
                    .iter()
                    .any(|row| row.scope == "root" || files.iter().all(|file| covers(row, file)));
                let mut failed_signatures = BTreeSet::new();
                let mut failed_verifications = Vec::new();
                for row in records
                    .iter()
                    .filter(|row| matches!(row.status.as_str(), "failed" | "timeout"))
                {
                    let superseded = passed.iter().any(|ok| {
                        ok.created >= row.created && (covers_all || ok.command == row.command)
                    });
                    if superseded {
                        continue;
                    }
                    let key = row
                        .failure_signature
                        .clone()
                        .unwrap_or_else(|| format!("failed:cmd={}", short_command(&row.command)));
                    if failed_signatures.insert(key) && failed_verifications.len() < 20 {
                        failed_verifications.push(row.recent());
                    }
                }
                if unverified_files.is_empty() && failed_verifications.is_empty() {
                    continue;
                }
                unverified.push(UnverifiedAudit {
                    repo_root,
                    snapshot_hash: current_hash,
                    files: unverified_files,
                    failed_verifications: (!failed_verifications.is_empty())
                        .then_some(failed_verifications),
                });
            }
            Ok(VerifyAudit {
                nudges: to_u64(nudges),
                loops: to_u64(loops),
                unverified,
                recent,
            })
        })
        .await
    }
}

const VERIFICATION_COLUMNS: &str = "id, created, repo_root, snapshot_hash, recipe_id, command, status, exit_code, duration_ms, failure_signature, scope, paths_json";

fn verification_lite(row: &Row<'_>) -> Result<VerificationLite, StoreError> {
    let paths_json: Option<String> = row.get(11)?;
    let paths = match paths_json {
        None => None,
        Some(raw) => Some(serde_json::from_str(&raw).map_err(|error| {
            StoreError::Corrupt(format!("verification paths json is invalid: {error}"))
        })?),
    };
    Ok(VerificationLite {
        id: row.get(0)?,
        created: row.get(1)?,
        repo_root: row.get(2)?,
        snapshot_hash: row.get(3)?,
        recipe_id: row.get(4)?,
        command: row.get(5)?,
        status: row.get(6)?,
        exit_code: row.get(7)?,
        duration_ms: row.get(8)?,
        failure_signature: row.get(9)?,
        scope: row.get(10)?,
        paths,
    })
}

fn covers(row: &VerificationLite, file: &str) -> bool {
    if row.status != "passed" {
        return false;
    }
    match row.scope.as_str() {
        "root" => true,
        "subtree" | "paths" => match row.paths.as_deref() {
            Some(paths) if !paths.is_empty() => {
                paths.iter().any(|pattern| path_covers(pattern, file))
            }
            _ => true,
        },
        _ => false,
    }
}

fn path_covers(pattern: &str, file: &str) -> bool {
    let pattern = pattern
        .trim()
        .trim_start_matches("./")
        .trim_end_matches('/');
    if pattern.is_empty() {
        return false;
    }
    let file = file.trim().trim_start_matches("./");
    if pattern.contains(['*', '?', '[']) {
        return glob_match(pattern, file);
    }
    file == pattern || file.starts_with(&format!("{pattern}/"))
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = text.chars().collect();
    glob_match_at(&p, &s)
}

fn glob_match_at(p: &[char], s: &[char]) -> bool {
    if p.is_empty() {
        return s.is_empty();
    }
    if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
        return glob_match_at(&p[2..], s) || (!s.is_empty() && glob_match_at(p, &s[1..]));
    }
    match p[0] {
        '*' => {
            glob_match_at(&p[1..], s) || (!s.is_empty() && s[0] != '/' && glob_match_at(p, &s[1..]))
        }
        '?' => !s.is_empty() && s[0] != '/' && glob_match_at(&p[1..], &s[1..]),
        ch => !s.is_empty() && s[0] == ch && glob_match_at(&p[1..], &s[1..]),
    }
}

fn short_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_code_file(path: &str) -> bool {
    let p = Path::new(path);
    if let Some(name) = p.file_name().and_then(|n| n.to_str())
        && NON_CODE_FILENAMES.contains(&name.to_lowercase().as_str())
    {
        return false;
    }
    if let Some(ext) = p.extension().and_then(|e| e.to_str())
        && NON_CODE_EXTENSIONS.contains(&ext.to_lowercase().as_str())
    {
        return false;
    }
    true
}

fn normalize_relative(raw: &str) -> String {
    let path = Path::new(raw.trim());
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn snapshot_hash(repo_root: &Path, ledger_files: &[String]) -> String {
    let mut files: Vec<String> = ledger_files
        .iter()
        .map(|file| normalize_relative(file))
        .filter(|file| !file.is_empty() && is_code_file(file))
        .collect();
    files.sort();
    files.dedup();
    let mut hasher = Sha256::new();
    for file in &files {
        let digest = match std::fs::read(repo_root.join(file)) {
            Ok(bytes) => escape_types::hex::encode(Sha256::digest(&bytes)),
            Err(_) => "missing".to_owned(),
        };
        hasher.update(file.as_bytes());
        hasher.update([0]);
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    escape_types::hex::encode(hasher.finalize())
}
