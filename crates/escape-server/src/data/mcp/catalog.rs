//! Status snapshots and merged resource catalogs from connected clients.

use escape_mcp::{McpClient, McpServerConfig, McpStatus};
use serde_json::{Map, Value, json};

use super::manager::{ClientState, ConnectCounts, McpManager};

impl McpManager {
    /// Status rows for `GET /api/mcp`, in configuration order.
    pub async fn snapshot(&self) -> Vec<Value> {
        let servers = self.servers();
        let clients = self.clients.lock().await;
        servers
            .iter()
            .map(|(name, config)| {
                let state = clients
                    .get(name)
                    .cloned()
                    .unwrap_or(ClientState::Disconnected);
                let mut row = Map::new();
                row.insert("name".to_owned(), json!(name));
                row.insert(
                    "type".to_owned(),
                    json!(match config {
                        McpServerConfig::Local(_) => "local",
                        McpServerConfig::Remote(_) => "remote",
                    }),
                );
                if config.disabled() {
                    row.insert("status".to_owned(), json!("disabled"));
                    return Value::Object(row);
                }
                let (status, error, counts) = describe(&state);
                row.insert("status".to_owned(), json!(status));
                if let Some(error) = error {
                    row.insert("error".to_owned(), json!(error));
                }
                if let Some(counts) = counts {
                    row.insert("tools".to_owned(), json!(counts.tools));
                    row.insert("prompts".to_owned(), json!(counts.prompts));
                    row.insert("resources".to_owned(), json!(counts.resources));
                }
                Value::Object(row)
            })
            .collect()
    }

    /// Resource/template catalog for `GET /api/mcp/resource`.
    ///
    /// Every connected server's cached catalogs are merged into one
    /// `{resources, templates}` object; each row is tagged with its `server`.
    /// Disconnected and disabled servers contribute nothing.
    pub async fn resource_catalog(&self) -> Value {
        let servers = self.servers();
        let clients = self.clients.lock().await;
        let mut resources = Vec::new();
        let mut templates = Vec::new();
        for name in servers.keys() {
            let Some(ClientState::Connected(client)) = clients.get(name) else {
                continue;
            };
            if client.status() != McpStatus::Connected {
                continue;
            }
            for resource in client.resources() {
                resources.push(tag_server(name, &resource));
            }
            for template in client.resource_templates() {
                templates.push(tag_server(name, &template));
            }
        }
        json!({ "resources": resources, "templates": templates })
    }
}

fn tag_server(server: &str, item: &Value) -> Value {
    let mut object = item.as_object().cloned().unwrap_or_default();
    object.insert("server".to_owned(), json!(server));
    Value::Object(object)
}

pub(super) fn counts(client: &McpClient) -> ConnectCounts {
    ConnectCounts {
        tools: client.tools().len(),
        prompts: client.prompts().len(),
        resources: client.resources().len(),
    }
}

fn describe(state: &ClientState) -> (&'static str, Option<String>, Option<ConnectCounts>) {
    match state {
        ClientState::Disconnected => ("disconnected", None, None),
        ClientState::Failed { error } => ("failed", Some(error.clone()), None),
        ClientState::NeedsAuth => ("needs_auth", None, None),
        ClientState::Connected(client) => match client.status() {
            McpStatus::Connected => ("connected", None, Some(counts(client))),
            McpStatus::Pending | McpStatus::Disabled => ("disconnected", None, None),
            McpStatus::Failed { error } => ("failed", Some(error), None),
            McpStatus::NeedsAuth { error } => ("needs_auth", Some(error), None),
        },
    }
}
