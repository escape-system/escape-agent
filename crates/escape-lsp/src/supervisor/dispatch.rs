//! File/workspace client lookup, diagnostics queries, tool dispatch, and shutdown.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::Value;

use crate::client::LspClient;
use crate::config::{LspServerConfig, has_explicit_root_marker, resolve_root};
use crate::error::LspError;
use crate::{LspEvent, tools};

use super::{DiagnosticsReport, LspSupervisor, ServerKey, Slot, SlotState, canonical_or_owned};

impl LspSupervisor {
    /// Return a ready client for `file`, spawning lazily.
    pub async fn client_for_file(&self, file: &Path) -> Result<Arc<LspClient>, LspError> {
        let config = self.config();
        if !config.enabled {
            return Err(LspError::Disabled);
        }
        let file = if file.is_absolute() {
            file.to_path_buf()
        } else {
            self.inner.workspace_root.join(file)
        };
        let file = canonical_or_owned(&file);
        if !file.starts_with(&self.inner.workspace_root) {
            return Err(LspError::OutsideRoot(file));
        }
        let candidates: Vec<LspServerConfig> = config
            .servers_for_file(&file)
            .into_iter()
            .cloned()
            .collect();
        if candidates.is_empty() {
            return Err(LspError::NoServer(file));
        }

        let mut unavailable: Option<LspError> = None;
        let mut failure: Option<LspError> = None;
        for server in candidates {
            if server.id == "deno"
                && server.command.first().map(String::as_str) == Some("deno")
                && !has_explicit_root_marker("deno", &file, &self.inner.workspace_root)
            {
                continue;
            }
            let root = resolve_root(&server.id, &file, &self.inner.workspace_root);
            let argv = match server.resolve_command(&root) {
                Ok(argv) => argv,
                Err(reason) => {
                    unavailable.get_or_insert(LspError::Unavailable {
                        server: server.id.clone(),
                        reason,
                    });
                    continue;
                }
            };
            let key = ServerKey {
                server_id: server.id.clone(),
                root: root.clone(),
            };
            match self.ensure(&key, server, argv).await {
                Ok(client) => return Ok(client),
                Err(error) => {
                    if matches!(error, LspError::BudgetExceeded { .. }) {
                        failure = Some(error);
                    } else {
                        unavailable.get_or_insert(error);
                    }
                }
            }
        }
        Err(failure.or(unavailable).unwrap_or(LspError::NoServer(file)))
    }

    /// First ready client for the workspace root (used by `workspaceSymbol`
    /// when no file position was supplied).
    pub async fn client_for_workspace(&self) -> Result<Arc<LspClient>, LspError> {
        let config = self.config();
        if !config.enabled {
            return Err(LspError::Disabled);
        }
        let mut unavailable: Option<LspError> = None;
        let servers: Vec<LspServerConfig> = config.active_servers().into_iter().cloned().collect();
        for server in servers {
            let root = self.inner.workspace_root.clone();
            let argv = match server.resolve_command(&root) {
                Ok(argv) => argv,
                Err(reason) => {
                    unavailable.get_or_insert(LspError::Unavailable {
                        server: server.id.clone(),
                        reason,
                    });
                    continue;
                }
            };
            let key = ServerKey {
                server_id: server.id.clone(),
                root,
            };
            match self.ensure(&key, server, argv).await {
                Ok(client) => return Ok(client),
                Err(error) => {
                    unavailable.get_or_insert(error);
                }
            }
        }
        Err(unavailable.unwrap_or_else(|| LspError::NoServer(self.inner.workspace_root.clone())))
    }

    /// Open (or refresh) a file without waiting for diagnostics.
    pub async fn warm_file(&self, file: &Path) -> Result<(), LspError> {
        let client = self.client_for_file(file).await?;
        client.touch_file(file, false).await?;
        Ok(())
    }

    /// Synchronize a file after an edit and wait for diagnostics.
    pub async fn touch_and_wait(
        &self,
        file: &Path,
    ) -> Result<Option<crate::diagnostics::CachedDiagnostics>, LspError> {
        let client = self.client_for_file(file).await?;
        client.touch_file(file, true).await
    }

    /// Force a `didClose` for a file on every client that has it open.
    pub async fn close_file(&self, file: &Path) {
        let file = canonical_or_owned(file);
        let slots: Vec<Arc<Slot>> = self.inner.slots.lock().values().cloned().collect();
        for slot in slots {
            let client = {
                let state = slot.state.lock().await;
                match &*state {
                    SlotState::Ready { client, .. } => Some(client.clone()),
                    _ => None,
                }
            };
            if let Some(client) = client {
                client.close_file(&file).await;
            }
        }
    }

    /// Cached diagnostics for a path, merging every client that has seen it.
    pub async fn diagnostics_json(&self, file: &Path) -> Value {
        let file = canonical_or_owned(file);
        let slots: Vec<Arc<Slot>> = self.inner.slots.lock().values().cloned().collect();
        let mut merged: Vec<Value> = Vec::new();
        for slot in slots {
            if !file.starts_with(&slot.key.root) {
                continue;
            }
            let cached = {
                let state = slot.state.lock().await;
                match &*state {
                    SlotState::Ready { client, .. } => client.cached_diagnostics(&file),
                    _ => None,
                }
            };
            if let Some(cached) = cached {
                for item in cached.merged() {
                    if !merged.contains(&item) {
                        merged.push(item);
                    }
                }
            }
        }
        Value::Array(merged)
    }

    /// `lsp` tool entry point.
    pub async fn execute_tool(&self, input: &tools::LspToolInput) -> Result<Value, LspError> {
        tools::execute(self, input).await
    }

    /// Diagnostics report for the `lsp_diagnostics` tool, including whether a
    /// live server actually inspected the file vs being unavailable/unconfigured.
    pub async fn diagnostics_report(&self, file: &Path) -> DiagnosticsReport {
        let abs = if file.is_absolute() {
            file.to_path_buf()
        } else {
            self.inner.workspace_root.join(file)
        };
        let canonical = canonical_or_owned(&abs);

        let slots: Vec<Arc<Slot>> = self.inner.slots.lock().values().cloned().collect();
        for slot in slots {
            if !canonical.starts_with(&slot.key.root) {
                continue;
            }
            let ready_client = {
                let state = slot.state.lock().await;
                match &*state {
                    SlotState::Ready { client, .. } if !client.is_exited() => {
                        Some(Arc::clone(client))
                    }
                    _ => None,
                }
            };
            if let Some(client) = ready_client
                && client.cached_diagnostics(&canonical).is_some()
            {
                return DiagnosticsReport {
                    diagnostics: self.diagnostics_json(&canonical).await,
                    server_state: "ready",
                    note: None,
                };
            }
        }

        match self.client_for_file(&canonical).await {
            Ok(client) => {
                let _ = client.touch_file(&canonical, true).await;
                DiagnosticsReport {
                    diagnostics: self.diagnostics_json(&canonical).await,
                    server_state: "ready",
                    note: None,
                }
            }
            Err(err) => {
                let server_state = match &err {
                    LspError::Disabled => "disabled",
                    LspError::NoServer(_) => "not_configured",
                    LspError::Unavailable { .. } | LspError::Spawn { missing: true, .. } => {
                        "binary_missing"
                    }
                    LspError::Backoff { .. } => "backoff",
                    _ => "error",
                };
                let note = format!(
                    "No active LSP server for `{}` ({err}). Do NOT treat [] as clean syntax/type verification; run compiler, linter, or tests directly.",
                    file.display()
                );
                DiagnosticsReport {
                    diagnostics: Value::Array(Vec::new()),
                    server_state,
                    note: Some(note),
                }
            }
        }
    }

    /// `lsp_diagnostics` tool entry point.
    pub async fn execute_diagnostics_tool(&self, path: &Path) -> Result<Value, LspError> {
        Ok(self.diagnostics_json(path).await)
    }

    /// Shut every client down; used on reload and process exit.
    pub async fn shutdown_all(&self) {
        self.inner.shutting_down.store(true, Ordering::Release);
        self.inner
            .generation
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        let slots: Vec<Arc<Slot>> = {
            let mut map = self.inner.slots.lock();
            map.drain().map(|(_, slot)| slot).collect()
        };
        let mut clients = Vec::new();
        let mut spawning = Vec::new();
        for slot in &slots {
            let mut state = slot.state.lock().await;
            match std::mem::replace(&mut *state, SlotState::Cold) {
                SlotState::Ready { client, .. } => {
                    clients.push((client, slot.cost));
                }
                SlotState::Spawning(shared) => {
                    spawning.push(shared);
                }
                SlotState::Cold | SlotState::Broken { .. } => {}
            }
        }
        for (client, cost) in clients {
            client.shutdown().await;
            self.inner.release(cost);
        }
        for shared in spawning {
            let _ = shared.await;
        }
        let _ = self.inner.events.send(LspEvent::Updated);
    }
}
