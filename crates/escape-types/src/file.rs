//! File and diff wire entities (`FileSystem.Entry`, `FileDiff.Info`).

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

#[allow(clippy::ref_option, clippy::trivially_copy_pass_by_ref)]
fn is_not_true(value: &Option<bool>) -> bool {
    !matches!(value, Some(true))
}

#[allow(clippy::ref_option, clippy::trivially_copy_pass_by_ref)]
fn serialize_literal_true<S>(value: &Option<bool>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(true) => serializer.serialize_some(&true),
        _ => serializer.serialize_none(),
    }
}

fn deserialize_literal_true<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<bool>::deserialize(deserializer)? {
        Some(false) => Err(D::Error::custom("FileDiff.more must be true when present")),
        other => Ok(other),
    }
}

/// `FileSystem.Entry.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    File,
    Directory,
}

/// `FileSystem.Entry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: FileKind,
}

/// `FileDiff.Info.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Added,
    Deleted,
    Modified,
}

/// `FileDiff.Info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub file: String,
    pub patch: String,
    pub additions: i64,
    pub deletions: i64,
    pub status: FileStatus,
    /// Literal `true` on the truncation marker entry.
    #[serde(
        default,
        skip_serializing_if = "is_not_true",
        serialize_with = "serialize_literal_true",
        deserialize_with = "deserialize_literal_true"
    )]
    pub more: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_entry_uses_type_discriminator() {
        let entry = FileEntry {
            path: "src/main.rs".to_owned(),
            kind: FileKind::File,
        };
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            serde_json::json!({"path": "src/main.rs", "type": "file"})
        );
    }

    #[test]
    fn diff_omits_more_when_absent() {
        let diff = FileDiff {
            file: "a.rs".to_owned(),
            patch: "@@ -1 +1 @@".to_owned(),
            additions: 1,
            deletions: 0,
            status: FileStatus::Modified,
            more: None,
        };
        let text = serde_json::to_string(&diff).unwrap();
        assert_eq!(
            text,
            r#"{"file":"a.rs","patch":"@@ -1 +1 @@","additions":1,"deletions":0,"status":"modified"}"#
        );
    }

    #[test]
    fn diff_enforces_literal_true_for_more() {
        let with_false = FileDiff {
            file: "a.rs".to_owned(),
            patch: String::new(),
            additions: 0,
            deletions: 0,
            status: FileStatus::Modified,
            more: Some(false),
        };
        let encoded = serde_json::to_value(&with_false).unwrap();
        assert!(encoded.get("more").is_none());

        let rejected = serde_json::from_value::<FileDiff>(serde_json::json!({
            "file": "a.rs",
            "patch": "",
            "additions": 0,
            "deletions": 0,
            "status": "modified",
            "more": false
        }));
        assert!(rejected.is_err());

        let accepted: FileDiff = serde_json::from_value(serde_json::json!({
            "file": "a.rs",
            "patch": "",
            "additions": 0,
            "deletions": 0,
            "status": "modified",
            "more": true
        }))
        .unwrap();
        assert_eq!(accepted.more, Some(true));
    }
}
