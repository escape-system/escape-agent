//! Explicit user-triggered managed installation for the official `agy` CLI.
//!
//! Nothing in `escape-antigravity` downloads or removes executables implicitly on
//! startup. Install, update check, and uninstall only run when called
//! explicitly by CLI commands or HTTP routes.
//!
//! Network behavior of the installer client:
//!
//! - **Proxies**: environment `HTTP_PROXY`/`http_proxy`, `HTTPS_PROXY`/`https_proxy`,
//!   `ALL_PROXY`/`all_proxy`, and `NO_PROXY`/`no_proxy` are merged with (on Windows)
//!   the `WinINET` registry values (`ProxyEnable`, `ProxyServer`, `ProxyOverride`),
//!   with environment variables winning per scheme. Loopback hosts are never proxied.
//! - **TLS roots**: the workspace `reqwest` build trusts OS native roots; if
//!   `SSL_CERT_FILE` points at a PEM bundle its certificates are added as extra roots
//!   (useful for corporate TLS interception or custom mirrors).
//! - **Retries**: manifest and registry JSON fetches plus artifact downloads retry up
//!   to 3 attempts on connect/send/stream errors and HTTP 408/429/5xx with a short
//!   backoff (300 ms, 1 s). Every attempt truncates/recreates the temporary file.
//! - **Errors**: reqwest errors surface the full `std::error::Error::source` chain,
//!   the URL, and a platform troubleshooting hint, and are logged at warn level.
//! - **Mirrors**: `ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE` overrides the manifest base
//!   URL; `ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE` rewrites the official Google Cloud
//!   Storage release prefix after the manifest URL has been validated against the
//!   official prefix (`SHA-512`/`SHA-256` verification stays mandatory).
//! - **Fallback**: [`AntigravityInstaller::install_from_manifest`] tries the official
//!   manifest first and then the ACP Registry (`antigravity-acp` id, with legacy
//!   `antigravity` accepted). If downloading the manifest asset fails and the registry
//!   points at a distinct asset, that registry asset is attempted.

include!("types.rs");
include!("installer.rs");
include!("transfer.rs");
