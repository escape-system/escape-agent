//! Config persistence and lock helpers for the MCP manager.

use std::io;
use std::path::Path;
use std::sync::RwLock;

use escape_mcp::McpError;
use escape_types::ApiError;
use serde_json::{Map, Value};

use crate::data::config_patch;

pub(super) fn read_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn write_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn config_error(error: &ApiError) -> McpError {
    if error.status() == 400 {
        McpError::Config(error.to_string())
    } else {
        McpError::Io(io::Error::other(error.to_string()))
    }
}

/// Merge (or remove, for `None`) one `mcp.servers.<name>` entry.
pub(super) fn persist_server(
    dir: &Path,
    name: &str,
    config: Option<&Value>,
) -> Result<(), ApiError> {
    config_patch::update_document(dir, |document| {
        let mcp = document
            .entry("mcp".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !mcp.is_object() {
            return Err(ApiError::bad_request(
                "existing config mcp is not an object",
            ));
        }
        let servers = mcp
            .as_object_mut()
            .expect("checked above")
            .entry("servers".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !servers.is_object() {
            return Err(ApiError::bad_request(
                "existing config mcp.servers is not an object",
            ));
        }
        let empty = {
            let servers = servers.as_object_mut().expect("checked above");
            match config {
                Some(config) => {
                    servers.insert(name.to_owned(), config.clone());
                }
                None => {
                    let _ = servers.remove(name);
                }
            }
            servers.is_empty()
        };
        if empty {
            let remove_mcp = match document.get_mut("mcp").and_then(Value::as_object_mut) {
                Some(mcp) => {
                    let _ = mcp.remove("servers");
                    mcp.is_empty()
                }
                None => false,
            };
            if remove_mcp {
                let _ = document.remove("mcp");
            }
        }
        Ok(())
    })
    .map(|_| ())
}
