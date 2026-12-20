//! Content-addressed deflate blob storage (`flate2`, SHA-256 keyed) for
//! deduplicating oversized `metadata.files[*].patch` diffs across messages
//! and forked sessions.
//!
//! Compact reads (`?view=compact`) never touch `blob_store` (zero decompression
//! CPU on initial session open). Full reads hydrate `patchRef` transparently.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::db::Store;
use crate::error::StoreError;

/// Summary of compressed blob storage usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobStats {
    pub count: u64,
    pub raw_bytes: u64,
    pub compressed_bytes: u64,
}

/// Controls [`Store::dedup_message_patches`].
#[derive(Debug, Clone, Copy)]
pub struct DedupOptions {
    /// Minimum UTF-8 byte length of a `patch` string before it is moved into `blob_store`.
    pub min_bytes: usize,
    /// When `false`, report projected savings without mutating any rows.
    pub apply: bool,
}

impl Default for DedupOptions {
    fn default() -> Self {
        Self {
            min_bytes: 1_024,
            apply: false,
        }
    }
}

/// Outcome of a patch-deduplication pass over `session_message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupReport {
    pub applied: bool,
    pub messages_scanned: usize,
    pub messages_updated: usize,
    pub patches_deduped: usize,
    pub unique_blobs_added: usize,
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    pub saved_bytes: u64,
}

fn hash_hex(raw: &[u8]) -> String {
    let digest = Sha256::digest(raw);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn compress_fast(raw: &[u8]) -> Result<Vec<u8>, StoreError> {
    let mut encoder = DeflateEncoder::new(Vec::with_capacity(raw.len() / 3), Compression::fast());
    encoder.write_all(raw).map_err(StoreError::Io)?;
    encoder.finish().map_err(StoreError::Io)
}

fn decompress(compressed: &[u8]) -> Result<Vec<u8>, StoreError> {
    let mut decoder = DeflateDecoder::new(compressed);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(StoreError::Io)?;
    Ok(out)
}

pub(crate) fn put_blob_conn(
    conn: &Connection,
    raw: &[u8],
) -> Result<(String, usize, bool), StoreError> {
    let hash = hash_hex(raw);
    if let Some(existing) = conn
        .query_row(
            "SELECT compressed_bytes FROM blob_store WHERE hash = ?1",
            [&hash],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok((hash, usize::try_from(existing).unwrap_or(0), false));
    }
    let compressed = compress_fast(raw)?;
    let raw_len = i64::try_from(raw.len()).unwrap_or(i64::MAX);
    let comp_len = i64::try_from(compressed.len()).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT OR IGNORE INTO blob_store (hash, raw_bytes, compressed_bytes, data)
         VALUES (?1, ?2, ?3, ?4)",
        params![&hash, raw_len, comp_len, &compressed],
    )?;
    Ok((hash, compressed.len(), true))
}

pub(crate) fn get_blob_conn(conn: &Connection, hash: &str) -> Result<Option<Vec<u8>>, StoreError> {
    let data: Option<Vec<u8>> = conn
        .query_row(
            "SELECT data FROM blob_store WHERE hash = ?1",
            [hash],
            |row| row.get(0),
        )
        .optional()?;
    match data {
        Some(bytes) => Ok(Some(decompress(&bytes)?)),
        None => Ok(None),
    }
}

/// Restores `patch` strings from `blob_store` for any file entry carrying
/// `patchRef`. Callers should fast-path skip when raw JSON lacks `"patchRef"`.
pub(crate) fn hydrate_patch_refs_conn(
    conn: &Connection,
    value: &mut Value,
) -> Result<(), StoreError> {
    let Some(parts) = value.get_mut("content").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for part in parts {
        if part.get("type").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let Some(files) = part
            .get_mut("state")
            .and_then(|s| s.get_mut("metadata"))
            .and_then(|m| m.get_mut("files"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for file in files {
            let Some(obj) = file.as_object_mut() else {
                continue;
            };
            let Some(hash) = obj
                .get("patchRef")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            if let Some(bytes) = get_blob_conn(conn, &hash)?
                && let Ok(text) = String::from_utf8(bytes)
            {
                obj.insert("patch".to_owned(), Value::String(text));
                obj.remove("patchRef");
            }
        }
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "single linear pass over session_message keeping dry-run and apply strictly aligned"
)]
impl Store {
    /// Stores `raw` compressed with fast deflate keyed by SHA-256 hex digest.
    pub async fn put_blob(&self, raw: Vec<u8>) -> Result<String, StoreError> {
        self.write(move |conn| {
            let (hash, _, _) = put_blob_conn(conn, &raw)?;
            Ok(hash)
        })
        .await
    }

    /// Loads and decompresses a blob stored via [`Store::put_blob`].
    pub async fn get_blob(&self, hash: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let hash = hash.to_owned();
        self.read(move |conn| get_blob_conn(conn, &hash)).await
    }

    /// Returns aggregate row count and raw vs compressed bytes in `blob_store`.
    pub async fn blob_stats(&self) -> Result<BlobStats, StoreError> {
        self.read(|conn| {
            let (count, raw_bytes, compressed_bytes): (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(raw_bytes), 0), COALESCE(SUM(compressed_bytes), 0)
                 FROM blob_store",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            Ok(BlobStats {
                count: u64::try_from(count).unwrap_or(0),
                raw_bytes: u64::try_from(raw_bytes).unwrap_or(0),
                compressed_bytes: u64::try_from(compressed_bytes).unwrap_or(0),
            })
        })
        .await
    }

    /// Deduplicates and deflate-compresses `metadata.files[*].patch` strings
    /// across `session_message`, replacing inline patch text with `patchRef`
    /// hashes while keeping full reads seamlessly transparent.
    pub async fn dedup_message_patches(
        &self,
        opts: DedupOptions,
    ) -> Result<DedupReport, StoreError> {
        let min_bytes = opts.min_bytes;
        self.write(move |conn| {
            let mut seen_hashes = std::collections::HashSet::<String>::new();
            let mut existing = conn.prepare("SELECT hash FROM blob_store")?;
            let mut rows = existing.query([])?;
            while let Some(row) = rows.next()? {
                seen_hashes.insert(row.get(0)?);
            }
            drop(rows);
            drop(existing);

            let mut messages_scanned = 0usize;
            let mut messages_updated = 0usize;
            let mut patches_deduped = 0usize;
            let mut unique_blobs_added = 0usize;
            let mut raw_bytes = 0u64;
            let mut stored_bytes = 0u64;

            let candidates: Vec<(String, String, String)> = {
                let mut stmt = conn.prepare(
                    "SELECT session_id, id, data FROM session_message
                     WHERE data LIKE '%\"patch\"%'",
                )?;
                let mut rows = stmt.query([])?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    out.push((row.get(0)?, row.get(1)?, row.get(2)?));
                }
                out
            };

            let tx = if opts.apply {
                Some(conn.transaction()?)
            } else {
                None
            };
            for (session_id, id, raw_json) in candidates {
                messages_scanned += 1;
                let Ok(mut value) = serde_json::from_str::<Value>(&raw_json) else {
                    continue;
                };
                let mut changed = false;
                if let Some(parts) = value.get_mut("content").and_then(Value::as_array_mut) {
                    for part in parts {
                        if part.get("type").and_then(Value::as_str) != Some("tool") {
                            continue;
                        }
                        let Some(files) = part
                            .get_mut("state")
                            .and_then(|s| s.get_mut("metadata"))
                            .and_then(|m| m.get_mut("files"))
                            .and_then(Value::as_array_mut)
                        else {
                            continue;
                        };
                        for file in files {
                            let Some(obj) = file.as_object_mut() else {
                                continue;
                            };
                            let Some(patch) = obj.get("patch").and_then(Value::as_str) else {
                                continue;
                            };
                            if patch.len() < min_bytes {
                                continue;
                            }
                            let bytes = patch.as_bytes();
                            let hash = hash_hex(bytes);
                            let already_seen = !seen_hashes.insert(hash.clone());
                            let comp_len = if let Some(ref tx) = tx {
                                let (_, comp_len, added) = put_blob_conn(tx, bytes)?;
                                if added {
                                    unique_blobs_added += 1;
                                    stored_bytes = stored_bytes.saturating_add(comp_len as u64);
                                }
                                comp_len
                            } else if already_seen {
                                0
                            } else {
                                let comp = compress_fast(bytes)?;
                                unique_blobs_added += 1;
                                stored_bytes = stored_bytes.saturating_add(comp.len() as u64);
                                comp.len()
                            };
                            if comp_len < bytes.len() || already_seen {
                                raw_bytes = raw_bytes.saturating_add(bytes.len() as u64);
                                patches_deduped += 1;
                                obj.insert("patch".to_owned(), Value::String(String::new()));
                                obj.insert("patchRef".to_owned(), Value::String(hash));
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    messages_updated += 1;
                    if let Some(ref tx) = tx {
                        let encoded = serde_json::to_string(&value).map_err(StoreError::Json)?;
                        tx.execute(
                            "UPDATE session_message SET data = ?1 WHERE session_id = ?2 AND id = ?3",
                            params![&encoded, &session_id, &id],
                        )?;
                    }
                }
            }
            if let Some(tx) = tx {
                tx.commit()?;
            }
            Ok(DedupReport {
                applied: opts.apply,
                messages_scanned,
                messages_updated,
                patches_deduped,
                unique_blobs_added,
                raw_bytes,
                stored_bytes,
                saved_bytes: raw_bytes.saturating_sub(stored_bytes),
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewMessage, NewSession};
    use serde_json::json;

    #[tokio::test]
    async fn dedup_message_patches_compresses_once_and_hydrates_transparently() {
        let store = Store::open_memory().await.unwrap();
        store
            .create_session(NewSession {
                id: "ses_blob".to_owned(),
                parent_id: None,
                project_id: "prj_1".to_owned(),
                directory: "/tmp".to_owned(),
                title: Some("blob".to_owned()),
                agent: None,
                model: None,
                metadata: None,
                permissions: None,
                time_created: 1,
            })
            .await
            .unwrap();
        let patch = "@@ -1,4 +1,4 @@\n-old line content\n+new line content\n".repeat(80);
        for id in ["msg_b1", "msg_b2"] {
            store
                .append_message(NewMessage {
                    id: id.to_owned(),
                    session_id: "ses_blob".to_owned(),
                    kind: "assistant".to_owned(),
                    time_created: 2,
                    data: json!({
                        "content": [{
                            "type": "tool",
                            "id": "call_1",
                            "name": "edit",
                            "state": {
                                "status": "completed",
                                "metadata": {
                                    "files": [{
                                        "file": "src/lib.rs",
                                        "status": "modified",
                                        "additions": 80,
                                        "deletions": 80,
                                        "patch": patch
                                    }]
                                }
                            }
                        }]
                    }),
                })
                .await
                .unwrap();
        }

        let dry = store
            .dedup_message_patches(DedupOptions {
                min_bytes: 256,
                apply: false,
            })
            .await
            .unwrap();
        assert!(!dry.applied);
        assert_eq!(dry.patches_deduped, 2);
        assert_eq!(dry.unique_blobs_added, 1);
        assert!(dry.saved_bytes > patch.len() as u64);

        let applied = store
            .dedup_message_patches(DedupOptions {
                min_bytes: 256,
                apply: true,
            })
            .await
            .unwrap();
        assert!(applied.applied);
        assert_eq!(applied.unique_blobs_added, 1);
        assert_eq!(applied.messages_updated, 2);

        let stats = store.blob_stats().await.unwrap();
        assert_eq!(stats.count, 1);
        assert!(stats.compressed_bytes < stats.raw_bytes / 4);

        // Full read transparently re-hydrates the exact patch text.
        let msg = store
            .get_message("ses_blob", "msg_b1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            msg["content"][0]["state"]["metadata"]["files"][0]["patch"].as_str(),
            Some(patch.as_str())
        );
        assert!(
            msg["content"][0]["state"]["metadata"]["files"][0]
                .get("patchRef")
                .is_none()
        );
    }
}
