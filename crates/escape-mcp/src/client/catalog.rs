//! MCP catalog refresh and calls: tools, prompts, resources and ping.

use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::error::{McpError, McpResult};
use crate::tool::{McpTool, normalize_input_schema, sanitize_tool_definitions};

use super::McpClient;
use super::lock;

impl McpClient {
    /// Refreshes and returns the tool catalog, dropping invalid tools and
    /// tools carrying hidden Unicode Tag characters in their call contract,
    /// stripping Unicode Tags from descriptive fields, and normalizing
    /// `schemars`-style string-const unions in `input_schema`.
    pub async fn refresh_tools(&self) -> McpResult<Vec<McpTool>> {
        Ok(self
            .refresh_tools_for_change(None)
            .await?
            .unwrap_or_else(|| self.tools()))
    }

    pub(super) async fn refresh_tools_for_change(
        &self,
        expected_generation: Option<u64>,
    ) -> McpResult<Option<Vec<McpTool>>> {
        let gate = &self.inner.tools_refresh;
        let ticket = gate.requested.fetch_add(1, Ordering::SeqCst) + 1;
        let _guard = gate.lock.lock().await;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(self.closed_error());
        }
        if let Some(expected) = expected_generation
            && self.inner.generation.load(Ordering::SeqCst) != expected
        {
            return Ok(None);
        }
        if gate.completed.load(Ordering::SeqCst) >= ticket {
            return Ok(None);
        }
        let target = gate.requested.load(Ordering::SeqCst);
        let (raw, generation) = if self.supports("tools") {
            self.list_pages_with_gen("tools/list", "tools").await?
        } else {
            (Vec::new(), self.inner.generation.load(Ordering::SeqCst))
        };
        let mut parsed = Vec::new();
        for value in raw {
            match McpTool::from_wire(&self.inner.server, &value) {
                Ok(tool) => parsed.push(tool),
                Err(error) => {
                    let name = value
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("<unknown>");
                    tracing::warn!(
                        server = %self.inner.server,
                        tool = %name,
                        %error,
                        "skipping invalid MCP tool"
                    );
                }
            }
        }
        // Sanitize before normalization so tagged `$defs` are caught before
        // unused-def pruning and variant descriptions are stripped before merge.
        let mut tools = sanitize_tool_definitions(&self.inner.server, parsed);
        for tool in &mut tools {
            normalize_input_schema(&mut tool.input_schema);
        }
        let committed = {
            let _transport_guard = self
                .inner
                .transport
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.closed.load(Ordering::SeqCst) {
                return Err(self.closed_error());
            }
            if self.inner.generation.load(Ordering::SeqCst) == generation {
                let mut state = lock(&self.inner.state);
                state.tools.clone_from(&tools);
                gate.completed.store(target, Ordering::SeqCst);
                true
            } else {
                false
            }
        };
        Ok(committed.then_some(tools))
    }

    /// Alias for [`Self::refresh_tools`].
    pub async fn list_tools(&self) -> McpResult<Vec<McpTool>> {
        self.refresh_tools().await
    }

    /// Cached tools (no request).
    #[must_use]
    pub fn tools(&self) -> Vec<McpTool> {
        lock(&self.inner.state).tools.clone()
    }

    /// Calls a tool with the server's own tool name.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> McpResult<Value> {
        let timeout = self.inner.timeouts.execution();
        let params = json!({"name": name, "arguments": arguments});
        self.request_recovering("tools/call", Some(params), timeout)
            .await
            .map_err(|error| match error {
                McpError::ToolReturnedError { .. } => error,
                McpError::Timeout(after) => McpError::ToolCall {
                    server: self.inner.server.clone(),
                    tool: name.to_owned(),
                    message: format!("MCP tool timed out after {}s", after.as_secs()),
                },
                other => McpError::ToolCall {
                    server: self.inner.server.clone(),
                    tool: name.to_owned(),
                    message: other.to_string(),
                },
            })
    }

    /// Refreshes and returns the prompt catalog.
    pub async fn refresh_prompts(&self) -> McpResult<Vec<Value>> {
        Ok(self
            .refresh_prompts_for_change(None)
            .await?
            .unwrap_or_else(|| self.prompts()))
    }

    pub(super) async fn refresh_prompts_for_change(
        &self,
        expected_generation: Option<u64>,
    ) -> McpResult<Option<Vec<Value>>> {
        let gate = &self.inner.prompts_refresh;
        let ticket = gate.requested.fetch_add(1, Ordering::SeqCst) + 1;
        let _guard = gate.lock.lock().await;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(self.closed_error());
        }
        if let Some(expected) = expected_generation
            && self.inner.generation.load(Ordering::SeqCst) != expected
        {
            return Ok(None);
        }
        if gate.completed.load(Ordering::SeqCst) >= ticket {
            return Ok(None);
        }
        let target = gate.requested.load(Ordering::SeqCst);
        let (prompts, generation) = if self.supports("prompts") {
            self.list_pages_with_gen("prompts/list", "prompts").await?
        } else {
            (Vec::new(), self.inner.generation.load(Ordering::SeqCst))
        };
        let committed = {
            let _transport_guard = self
                .inner
                .transport
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.closed.load(Ordering::SeqCst) {
                return Err(self.closed_error());
            }
            if self.inner.generation.load(Ordering::SeqCst) == generation {
                let mut state = lock(&self.inner.state);
                state.prompts.clone_from(&prompts);
                gate.completed.store(target, Ordering::SeqCst);
                true
            } else {
                false
            }
        };
        Ok(committed.then_some(prompts))
    }

    /// Cached prompts.
    #[must_use]
    pub fn prompts(&self) -> Vec<Value> {
        lock(&self.inner.state).prompts.clone()
    }

    /// Gets one prompt.
    pub async fn get_prompt(&self, name: &str, arguments: Option<Value>) -> McpResult<Value> {
        let timeout = self.inner.timeouts.execution();
        let params = json!({"name": name, "arguments": arguments.unwrap_or_else(|| json!({}))});
        self.request_recovering("prompts/get", Some(params), timeout)
            .await
    }

    /// Refreshes resource and resource-template catalogs.
    pub async fn refresh_resources(&self) -> McpResult<Vec<Value>> {
        Ok(self
            .refresh_resources_for_change(None)
            .await?
            .unwrap_or_else(|| self.resources()))
    }

    pub(super) async fn refresh_resources_for_change(
        &self,
        expected_generation: Option<u64>,
    ) -> McpResult<Option<Vec<Value>>> {
        let gate = &self.inner.resources_refresh;
        let ticket = gate.requested.fetch_add(1, Ordering::SeqCst) + 1;
        let _guard = gate.lock.lock().await;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(self.closed_error());
        }
        if let Some(expected) = expected_generation
            && self.inner.generation.load(Ordering::SeqCst) != expected
        {
            return Ok(None);
        }
        if gate.completed.load(Ordering::SeqCst) >= ticket {
            return Ok(None);
        }
        let target = gate.requested.load(Ordering::SeqCst);
        let (resources, templates, generation) = if self.supports("resources") {
            let (resources, generation) = self
                .list_pages_with_gen("resources/list", "resources")
                .await?;
            // Some servers declare resources without implementing template listing.
            let (templates, generation) = match self
                .list_pages_with_gen("resources/templates/list", "resourceTemplates")
                .await
            {
                Ok((templates, templates_gen)) => (templates, templates_gen),
                Err(error) => {
                    tracing::debug!(server = %self.inner.server, %error, "MCP resource templates unavailable");
                    (Vec::new(), generation)
                }
            };
            (resources, templates, generation)
        } else {
            (
                Vec::new(),
                Vec::new(),
                self.inner.generation.load(Ordering::SeqCst),
            )
        };
        let committed = {
            let _transport_guard = self
                .inner
                .transport
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.closed.load(Ordering::SeqCst) {
                return Err(self.closed_error());
            }
            if self.inner.generation.load(Ordering::SeqCst) == generation {
                let mut state = lock(&self.inner.state);
                state.resources.clone_from(&resources);
                state.templates = templates;
                gate.completed.store(target, Ordering::SeqCst);
                true
            } else {
                false
            }
        };
        Ok(committed.then_some(resources))
    }

    fn closed_error(&self) -> McpError {
        McpError::NotConnected {
            server: self.inner.server.clone(),
            reason: "client is shut down".to_owned(),
        }
    }

    /// Cached resources.
    #[must_use]
    pub fn resources(&self) -> Vec<Value> {
        lock(&self.inner.state).resources.clone()
    }

    /// Cached resource templates.
    #[must_use]
    pub fn resource_templates(&self) -> Vec<Value> {
        lock(&self.inner.state).templates.clone()
    }

    /// Reads one resource; `None` when the server has no resources capability.
    pub async fn read_resource(&self, uri: &str) -> McpResult<Option<Value>> {
        if !self.supports("resources") {
            return Ok(None);
        }
        let timeout = self.inner.timeouts.execution();
        self.request_recovering("resources/read", Some(json!({"uri": uri})), timeout)
            .await
            .map(Some)
    }

    /// Pings the server.
    pub async fn ping(&self) -> McpResult<Value> {
        self.request_recovering("ping", None, self.inner.timeouts.catalog())
            .await
    }
}
