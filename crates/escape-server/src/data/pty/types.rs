//! Wire payload and query types for the `/api/pty` routes.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Size {
    pub(super) rows: u16,
    pub(super) cols: u16,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CreatePayload {
    pub(super) id: Option<String>,
    pub(super) title: Option<String>,
    pub(super) command: Option<String>,
    pub(super) args: Vec<String>,
    pub(super) cwd: Option<String>,
    pub(super) env: BTreeMap<String, String>,
    pub(super) size: Option<Size>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct UpdatePayload {
    pub(super) title: Option<String>,
    pub(super) size: Option<Size>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ConnectParams {
    pub(super) ticket: Option<String>,
    pub(super) cursor: Option<String>,
    pub(super) protocol: Option<u8>,
    #[serde(rename = "location[directory]")]
    pub(super) directory: Option<String>,
}
