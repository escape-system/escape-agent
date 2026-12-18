//! Request and query payloads for the persistent-PTY alias routes.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct PersistentCreate {
    #[serde(rename = "sessionID")]
    pub(super) session_id: Option<String>,
    pub(super) command: Option<String>,
    pub(super) args: Vec<String>,
    pub(super) cwd: Option<String>,
    pub(super) title: String,
    pub(super) env: BTreeMap<String, String>,
    pub(super) size: Option<PtySize>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct PtySize {
    pub(super) cols: u16,
    pub(super) rows: u16,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct PersistentUpdate {
    pub(super) size: Option<PtySize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ReadParams {
    pub(super) lines: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct PersistentListParams {
    #[serde(rename = "sessionID")]
    pub(super) session_id: Option<String>,
}
