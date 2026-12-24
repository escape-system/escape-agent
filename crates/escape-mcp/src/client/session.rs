//! MCP session lifecycle: connect, transport attach, reconnect and shutdown.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use url::Url;

use crate::config::{McpServerConfig, expand_placeholders};
use crate::error::{McpError, McpResult};
use crate::transport::http::{HttpFactory, HttpOptions, HttpTransport};
use crate::transport::stdio::{StdioFactory, StdioOptions, StdioTransport};
use crate::transport::{Transport, TransportFactory};

use super::handler::ClientHandler;
use super::handshake::{apply_init, handshake, host_environment};
use super::lock;
use super::{ClientOptions, Inner, McpClient, McpStatus, State};

impl McpClient {
    /// Connects using a configured server entry.
    ///
    /// Disabled servers are rejected; callers represent them with
    /// [`McpStatus::Disabled`].
    pub async fn connect(
        name: &str,
        config: &McpServerConfig,
        options: ClientOptions,
    ) -> McpResult<Self> {
        if config.disabled() {
            return Err(McpError::NotConnected {
                server: name.to_owned(),
                reason: "disabled".to_owned(),
            });
        }
        let timeouts = options.timeouts.merged_with(&config.timeout());
        let (transport, factory): (Arc<dyn Transport>, Option<Arc<dyn TransportFactory>>) =
            match config {
                McpServerConfig::Local(local) => {
                    let cwd = match &local.cwd {
                        Some(cwd) if Path::new(cwd).is_absolute() => PathBuf::from(cwd),
                        Some(cwd) => options.directory.join(cwd),
                        None => options.directory.clone(),
                    };
                    let environment = expand_placeholders(&local.environment, &host_environment())?;
                    let stdio = StdioOptions {
                        server: name.to_owned(),
                        command: local.command.clone(),
                        cwd,
                        environment,
                    };
                    let transport = StdioTransport::spawn(stdio.clone())?;
                    (transport, Some(Arc::new(StdioFactory::new(stdio))))
                }
                McpServerConfig::Remote(remote) => {
                    let url = Url::parse(&remote.url)
                        .map_err(|error| McpError::Config(format!("invalid MCP URL: {error}")))?;
                    let headers = expand_placeholders(&remote.headers, &host_environment())?;
                    let http = HttpOptions {
                        server: name.to_owned(),
                        url,
                        headers,
                        protocol_version: None,
                    };
                    let transport = HttpTransport::new(http.clone())?;
                    (transport, Some(Arc::new(HttpFactory::new(http))))
                }
            };
        let options = ClientOptions {
            timeouts,
            protocol: config.protocol(),
            ..options
        };
        Self::connect_transport(name, transport, factory, options).await
    }

    /// Connects over an already-open transport (used by tests and attached
    /// transports). `factory`, when present, enables one reconnect on session
    /// expiry.
    pub async fn connect_transport(
        name: &str,
        transport: Arc<dyn Transport>,
        factory: Option<Arc<dyn TransportFactory>>,
        options: ClientOptions,
    ) -> McpResult<Self> {
        let (closed_tx, _) = tokio::sync::watch::channel(false);
        let inner = Arc::new(Inner {
            server: name.to_owned(),
            directory: options.directory.clone(),
            client_info: options.client_info.clone(),
            protocol: options.protocol,
            timeouts: options.timeouts.clone(),
            elicitation: options.elicitation.clone(),
            transport: RwLock::new(transport.clone()),
            factory,
            state: Mutex::new(State::default()),
            status_handler: RwLock::new(options.status_handler.clone()),
            change_handler: RwLock::new(options.change_handler.clone()),
            reconnect_lock: tokio::sync::Mutex::new(()),
            tools_refresh: super::RefreshGate::default(),
            prompts_refresh: super::RefreshGate::default(),
            resources_refresh: super::RefreshGate::default(),
            generation: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            closed_tx,
            shutdown_emitted: AtomicBool::new(false),
        });
        let client = Self {
            inner: inner.clone(),
        };
        inner.set_status(McpStatus::Pending);
        transport.set_event_handler(Arc::new(ClientHandler::new(&inner, 1)));
        let result = async {
            let init = handshake(&inner, &transport).await?;
            transport.set_protocol_version(&init.protocol_version);
            apply_init(&inner, init);
            transport.notify("notifications/initialized", None).await?;
            client.refresh_tools().await?;
            inner.set_status(McpStatus::Connected);
            Ok(())
        }
        .await;
        match result {
            Ok(()) => Ok(client),
            Err(error) => {
                let status = match &error {
                    McpError::NeedsAuth { message, .. } => McpStatus::NeedsAuth {
                        error: message.clone(),
                    },
                    other => McpStatus::Failed {
                        error: other.to_string(),
                    },
                };
                inner.set_status(status);
                transport.shutdown().await;
                Err(error)
            }
        }
    }

    pub(super) async fn reconnect(&self, observed_generation: u64) -> McpResult<()> {
        let closed_error = || McpError::NotConnected {
            server: self.inner.server.clone(),
            reason: "client is shut down".to_owned(),
        };
        let _guard = self.inner.reconnect_lock.lock().await;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(closed_error());
        }
        if self.inner.generation.load(Ordering::SeqCst) != observed_generation {
            return Ok(());
        }
        let Some(factory) = self.inner.factory.clone() else {
            self.inner.set_status(McpStatus::Failed {
                error: "MCP session expired and the transport cannot reconnect".to_owned(),
            });
            return Err(McpError::NotConnected {
                server: self.inner.server.clone(),
                reason: "session expired".to_owned(),
            });
        };
        let mut closed_rx = self.inner.closed_tx.subscribe();
        if *closed_rx.borrow() {
            return Err(closed_error());
        }
        let previous = self.inner.current_transport();
        let transport = tokio::select! {
            biased;
            _ = closed_rx.changed() => return Err(closed_error()),
            result = factory.create() => result?,
        };
        if self.inner.closed.load(Ordering::SeqCst) {
            transport.shutdown().await;
            return Err(closed_error());
        }
        let generation = observed_generation + 1;
        transport.set_event_handler(Arc::new(ClientHandler::new(&self.inner, generation)));
        let init = tokio::select! {
            biased;
            _ = closed_rx.changed() => {
                transport.shutdown().await;
                return Err(closed_error());
            }
            result = handshake(&self.inner, &transport) => match result {
                Ok(init) => init,
                Err(error) => {
                    transport.shutdown().await;
                    if !self.inner.closed.load(Ordering::SeqCst) {
                        self.inner.set_status(McpStatus::Failed {
                            error: error.to_string(),
                        });
                    }
                    return Err(error);
                }
            }
        };
        if self.inner.closed.load(Ordering::SeqCst) {
            transport.shutdown().await;
            return Err(closed_error());
        }
        transport.set_protocol_version(&init.protocol_version);
        let notify = tokio::select! {
            biased;
            _ = closed_rx.changed() => {
                transport.shutdown().await;
                return Err(closed_error());
            }
            result = transport.notify("notifications/initialized", None) => result,
        };
        if let Err(error) = notify {
            transport.shutdown().await;
            if !self.inner.closed.load(Ordering::SeqCst) {
                self.inner.set_status(McpStatus::Failed {
                    error: error.to_string(),
                });
            }
            return Err(error);
        }
        let committed = {
            let mut slot = self
                .inner
                .transport
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.closed.load(Ordering::SeqCst) {
                false
            } else {
                // Advance generation before releasing the transport lock so an
                // old transport's on_close() cannot match the new connection.
                self.inner.generation.store(generation, Ordering::SeqCst);
                *slot = transport.clone();
                let mut state = lock(&self.inner.state);
                state.protocol_version = Some(init.protocol_version);
                state.capabilities = init.capabilities;
                state.server_info = init.server_info;
                state.instructions = init.instructions;
                state.status = Some(McpStatus::Connected);
                true
            }
        };
        if !committed {
            transport.shutdown().await;
            return Err(closed_error());
        }
        tokio::spawn(async move {
            previous.shutdown().await;
        });
        self.inner.emit_status_event(McpStatus::Connected);
        Ok(())
    }

    /// Closes the transport and marks the client disabled.
    pub async fn shutdown(&self) {
        // Signal cancellation immediately so any in-flight reconnect aborts
        // promptly, then serialize teardown under reconnect_lock.
        self.inner.closed.store(true, Ordering::SeqCst);
        let _ = self.inner.closed_tx.send(true);
        let _guard = self.inner.reconnect_lock.lock().await;
        self.inner.current_transport().shutdown().await;
        let emit_disabled = {
            let mut state = lock(&self.inner.state);
            state.clear_catalog();
            state.status = Some(McpStatus::Disabled);
            !self.inner.shutdown_emitted.swap(true, Ordering::SeqCst)
        };
        if emit_disabled {
            self.inner.emit_status_event(McpStatus::Disabled);
        }
    }
}
