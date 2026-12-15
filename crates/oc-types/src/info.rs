//! `GET /api/info` response.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub version: String,
    pub pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    pub urls: Vec<String>,
    pub paths: ServerPaths,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ServerCapabilities>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPaths {
    pub tmp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCapabilities {
    #[serde(rename = "persistentPty", skip_serializing_if = "Option::is_none")]
    pub persistent_pty: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_info_round_trips_and_omits_optionals() {
        let minimal = ServerInfo {
            version: "0.5.2".to_owned(),
            pid: 42,
            hostname: None,
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: "/tmp".to_owned(),
            },
            capabilities: None,
        };
        let text = serde_json::to_string(&minimal).unwrap();
        assert!(!text.contains("null"));
        assert!(!text.contains("hostname"));
        assert!(!text.contains("capabilities"));
        assert_eq!(serde_json::from_str::<ServerInfo>(&text).unwrap(), minimal);

        let full = ServerInfo {
            hostname: Some("localhost".to_owned()),
            capabilities: Some(ServerCapabilities {
                persistent_pty: Some(true),
            }),
            ..minimal
        };
        let val = serde_json::to_value(&full).unwrap();
        assert_eq!(val["capabilities"]["persistentPty"], true);
        assert_eq!(serde_json::from_value::<ServerInfo>(val).unwrap(), full);
    }
}
