# 31 — Antigravity ACP Control Plane (ToS-safe)

This doc locks down how `escape-agent` integrates with Google Antigravity
without turning the official runtime into a raw model proxy. It supersedes the
Antigravity *integration* guidance in [26](26-antigravity-auth.md) while
[26](26-antigravity-auth.md) and [30](30-tos-safe-harness.md) remain the record
of the legacy Cloud Code gateway.

## 1. Architecture decision

The repository already ships two very different things:

| Piece | Nature | Antigravity relationship |
|---|---|---|
| `escape-antigravity` gateway (`gateway/`, `oauth*`, `accounts`, `rotation`) | Own agent loop calls Cloud Code `/v1internal:streamGenerateContent` with consumer OAuth | **Raw model proxy** — the shape Section 6(b) prohibits on consumer plans |
| `docs/30-tos-safe-harness.md` | Locks the gateway off by default (`OC_ALLOW_ANTIGRAVITY_OAUTH=1` to re-enable) | Mitigation, not an integration |

The ToS-compatible path is a **thin ACP control plane**: `escape-agent` runs the
official, unmodified `agy acp` runtime as a local child process and talks
Agent Client Protocol (JSON-RPC 2.0 over stdio) to it. The runtime keeps its own
agent loop, system prompt, tools and OAuth tokens; the client only manages the
process, renders `session/update` events, answers permission requests and
handles authentication *through the runtime*.

Rules that follow from that:

- **Never read, copy or forward OAuth tokens.** The client has no token
  parameter, no token field and no token log line. Authentication is delegated
  to `agy` (`authenticate`, terminal `--login`, or the runtime's own settings).
- **Never bypass the runtime's loop.** `escape-agent`'s own turn loop must not
  feed prompts to `agy` as a completion endpoint. Delegation means handing a
  whole task to the official harness and reading its finished result.
- **Honest identity.** `initialize.clientInfo` is
  `{name:"escape-agent", title:"Escape Agent", version}`. Impersonating another
  client (`zed`) to unlock models is prohibited.
- **Isolated multi-profile sandboxing (optional pool, no OAuth proxy).** Each ACP
  profile owns an independent isolated `--gemini-dir` / `--app-data-dir` sandbox
  tracked secret-free in `acp-profiles.json`; switching or cooldown-rotating profiles
  after `QuotaExhausted` / `RateLimited` launches a clean official `agy acp` process
  for that profile without ever copying, reading, or sharing consumer OAuth tokens.
- **Fail closed.** Unknown permission-option kinds are never auto-approved;
  paths outside the session root set are refused; default concurrency is 1.

## 2. Architecture & modules (`escape-antigravity::acp`, `escape-server`, `escape-cli`, UI)

| Layer / Module | Contract |
|---|---|
| `discovery` | `RuntimeDiscovery::resolve()`: configured binary → managed install → `agy` on `PATH`; `agy --version` probe; `MIN_RUNTIME = 1.5.1`, `RECOMMENDED_RUNTIME = 1.5.22`; `managed_child_env` strips leaked API/cloud env keys (`GEMINI_API_KEY`, `GOOGLE_API_KEY`, `GOOGLE_APPLICATION_CREDENTIALS`, `GOOGLE_CLOUD_*`, `GCLOUD_PROJECT`, `AGY_ACP_*`, `GEMINI_HOME`, `BROWSER`, `CHROME_CRASHPAD_PIPE_NAME`), pins `AGY_CLI_DISABLE_AUTO_UPDATE=true`, `NO_PROXY`/`no_proxy`, and resolves Linux `SSL_CERT_FILE` CA bundles; `client_info()`. Refuses to start on an incompatible runtime. |
| `process` | `RuntimeProcess::spawn` (own process group, `kill_on_drop`; `CREATE_NO_WINDOW` on Windows), `shutdown`: stdin EOF → 5 s grace → `SIGTERM` to the group → 2 s → `SIGKILL` on Unix; on Windows `taskkill /PID <pid> /T /F` (hidden, always forced). |
| `protocol` | ACP v1 wire types: `initialize`, `authenticate`, `logout`, `session/new`, `session/load`, `session/resume`, `session/list`, `session/set_mode`, `session/prompt`, `session/cancel`, `session/close`, `session/set_config_option`, `session/update` (`SessionUpdate` with unknown-variant preservation), `session/request_permission`, `fs/read_text_file`, `fs/write_text_file`, `$/cancel_request`, `ContentBlock`, error codes. Newline framing capped at 16 MiB. |
| `client` | `AcpClientHandler` trait; `DenyAllClient` (fail-closed default) and `AutoApproveClient` (confined to roots); symlink-aware `confine_path` canonicalizes the deepest existing ancestor so dangling or foreign links cannot escape session roots; 8 MiB regular-file read cap + UTF-8 check. |
| `session` | `AcpClient::{connect, connect_with_options}` (`AcpClientOptions` sets `fs.write_text_file = false` by default for Antigravity so `agy` preserves diff edits instead of substituting whole-file `client_edit_file`); one reader task, pending-request map failed once on close, broadcast of `session/update`, typed methods, timeout sends `$/cancel_request`. |
| `profile` | Isolated `--gemini-dir <profile>` + `--app-data-dir antigravity-acp`, `AGY_ACP_FORCE_FILE_STORAGE=1`, `SSH_CONNECTION=127.0.0.1 0 127.0.0.1 0` (per-profile file token storage instead of shared OS keyring), browser-suppression helper (Unix `/bin/true`; Windows strips ambient `BROWSER` only, no `/bin/true` injection), `~/.gemini/{AGENTS.md,GEMINI.md,config/skills.json,config/mcp_config.json,config/skills,antigravity-cli/skills}` links + empty-placeholder cleanup (Unix symlinks; Windows dirs symlink → NTFS junction `mklink /J` → recursive copy with stale-copy refresh/upgrade and managed-copy removal; Windows file copies; failures warn), profile `GetMcpServerStates` settle polling (suppressing `<plugin>_<server>` duplicates), `agy acp --login` & stdout/stderr OAuth URL extraction + strict `accounts.google.com` & loopback callback validation, `usage_env` Windows system-variable passthrough, `default_user_home` HOME→USERPROFILE→HOMEDRIVE+HOMEPATH, `0o700` profile perms Unix-only (Windows inherits ACLs). |
| `archive` & `install` | Explicit user-triggered installer (never implicit): official Google CLI manifest (`SHA-512`) with a real ACP Registry fallback (`ACP_REGISTRY_URL` = `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`; agent id `antigravity-acp`, legacy `antigravity` accepted; `registry_target()` mapping; `SHA-256`; digest mandatory), 1,250 MiB disk-free check (Unix `df -Pk`, Windows hidden PowerShell `DriveInfo` probe), pure-Rust `flate2` zip-slip & symlink-escape safe tar.gz/zip extraction, read-only release dir locking (`0o555`/`0o500`/`0o400`, Unix-only no-op on Windows), `agy --version` & `agentInfo.name == "Antigravity ACP Server"` validation, and honest uninstall (locked-file errors with actionable hint, no fake success). See §2.1. |
| `normalize` & `edit_location` | Real-world `agy acp` quirk normalization: `ReadRepair` (`client_view_file`), `Run update_steps` → `plan` update mapping, `run_command` non-zero `exitCode` → `failed`, head-preserved command lines + bounded payloads (`toolSummary` stripped on proxied MCP calls), `interaction_*` questions & `ask_question` (`q1, q10, q2` numeric sorting + `qN_other`), and pre-edit file hunk placement for `replace_file_content`/`multi_replace_file_content`. |
| `outcome` & `usage` | Symlink-safe read-only `conversations/<sessionId>.db` `steps` inspection (`QUOTA_EXHAUSTED`, Go duration reset delay parser, `VALIDATION_REQUIRED` 403 `validation_url`, `INVALID_THINKING_SIGNATURE` broken-session classification, post-model 404); explicit `agy usage --json` (1.5.22+) probe via isolated `usage-home` copy feeding `/api/quotas`. |
| `manager` | `AntigravityAcpManager` shared runtime controller (`types`, `handler`, `auth_ops`, `session_ops`, `pool`, `usage_ops`, `attachments`): isolated multi-profile pool (`acp-profiles.json`) with persisted per-profile `auth_method` & quota cache (`acp-usage-cache.json`) across restarts, pool-wide `refresh_all_usage()`, logout cache clearing, & cooldown rotation, multi-session process reuse with persisted `session/load`/`session/resume` continuity (symlink-free storage check, `acpPolicySignature` match, suppressed replay pump barrier, broadcast lag recovery) and automatic fresh-session reset when `SessionFlags` / `AcpSessionPolicy` / `systemPrompt.append` change (`prepare_chat_session_with_policy`), stale in-memory session invalidation on child respawn and broken-session metadata cleanup, default serialized turn execution (`serialize_prompts = 1`), `escape-agent mcp` stdio bridge config (`"escape-agent"` vs orchestration-only `"escape-agent-orchestrator"` with `--no-direct-tools --session <sid> --bridge-file <0600 json>`), Complex L2-L4 root `fs/read_text_file` & native tool permission denial, pending permission & question round-trips, attachment preparation with magic-byte MIME sniffing, broken-session rotation, auth/install lifecycle. |
| Server, CLI & UI | `AppState::antigravity_acp()` + `/api/antigravity/acp/*` routes (`status`, `install`, `auth/*`, `usage`, `profiles*`, `sessions*`, `permissions/{id}/reply`, `questions/{id}/reply`) bridged onto the SSE bus (`antigravity.acp.*`), unified `/api/quotas`, `/api/experimental/mcp/*` runtime tool bridge (authenticated via `AppState::mcp_bridge_token()`), and `escape-runtime` `SessionFlags` + `mode_instructions` propagation (`HarnessTurnRequest`); `escape-agent auth acp ...` / `opencode antigravity acp ...` / `escape-agent mcp --no-direct-tools --session --bridge-file` CLI commands; UI Settings/Providers & Quotas controls, real-time SSE stream console, multi-profile pool bar, visual quota progress bars, and permission/question approval display. |

## 2.1 Installer channels, network and Windows behavior

- **Channels and fallback.** `install_from_manifest()` tries the official Google
  manifest first (`{manifest_base}/{cli_target}.json`; Windows targets
  `windows_amd64`/`windows_arm64`). If manifest fetch/parse fails, or the
  manifest asset install fails and the registry points at a distinct asset, it
  falls back to the ACP Registry (`InstallerConfig.registry_url` defaults to
  `ACP_REGISTRY_URL`; `agents[]` id `antigravity-acp` preferred, legacy
  `antigravity` accepted). If the registry resolves to the exact same asset
  (URL + digests) that just failed, the original manifest error is returned
  without re-downloading; otherwise both failures are combined as
  `official Antigravity manifest path failed: ...; ACP Registry fallback failed: ...`.
  Registry archive URLs must be HTTPS (loopback `http://` for `localhost`,
  `127.0.0.1`, `::1` is accepted for local mirrors/offline tests). Digest
  verification is mandatory: an asset with neither `sha512` nor `sha256` is
  refused.
- **Target mapping** (`registry_target(os, arch, musl)` re-exported from
  `acp::install`; Google manifest target `cli_target` for contrast):

  | Host | Manifest target | Registry target | Storage suffix |
  |---|---|---|---|
  | Windows x86_64 | `windows_amd64` | `windows-x86_64` | `windows-x64/cli_windows_x64.exe` |
  | Windows aarch64 | `windows_arm64` | `windows-aarch64` | `windows-arm/cli_windows_arm64.exe` |
  | Linux x86_64 | `linux_amd64` | `linux-x86_64` | `linux-x64/cli_linux_x64.tar.gz` |
  | Linux x86_64 musl | `linux_amd64_musl` | `linux-x86_64` | `linux-x64-musl/cli_linux_x64_musl.tar.gz` |
  | Linux aarch64 | `linux_arm64` | `linux-aarch64` | `linux-arm/cli_linux_arm64.tar.gz` |
  | Linux aarch64 musl | `linux_arm64_musl` | `linux-aarch64` | `linux-arm-musl/cli_linux_arm64_musl.tar.gz` |
  | macOS x86_64 | `darwin_amd64` | `darwin-x86_64` | `darwin-x64/cli_mac_x64.tar.gz` |
  | macOS aarch64 | `darwin_arm64` | `darwin-aarch64` | `darwin-arm/cli_mac_arm64.tar.gz` |
- **Proxy.** The installer client builds an explicit proxy plan from
  `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY` (upper/lower case) merged
  with the Windows WinINET registry (`HKCU\Software\Microsoft\Windows\CurrentVersion\Internet
  Settings`: `ProxyEnable`, `ProxyServer` single `host:port` or
  `http=...;https=...;socks=...`, `ProxyOverride`). Environment overrides
  WinINET per scheme (`http` = HTTP_PROXY → ALL_PROXY → WinINET;
  `https` = HTTPS_PROXY → ALL_PROXY → WinINET); loopback is always direct;
  `*`, `<local>`, domain suffixes, IPs and CIDR rules are supported; SOCKS and
  invalid entries are warned/ignored.
- **TLS.** Workspace `reqwest` enables `rustls-tls` + `rustls-tls-native-roots`
  (OS native roots via `rustls-native-certs`, plus webpki roots). If
  `SSL_CERT_FILE` is set, its PEM bundle is added as extra roots (missing/empty/
  invalid files warn and are ignored).
- **Retries and errors.** Manifest/registry JSON fetches and artifact downloads
  retry up to 3 attempts (backoff 300 ms, 1 s) on connect/send/stream errors,
  truncated `Content-Length`, and HTTP 408/429/5xx; other 4xx, redirects,
  JSON parse errors and oversized archives fail fast. Each download attempt
  truncates/recreates the temp file. Transport errors flatten the full
  `std::error::Error::source()` chain, include the URL, append the Windows
  troubleshooting hint (network/WinINET/HTTPS_PROXY/TLS/`SSL_CERT_FILE`), log
  at `warn`, and surface as `AcpError::Transport` (`ACP transport error: ...`).
- **Env overrides.** `ANTIGRAVITY_CLI_MANIFEST_BASE_ENV`
  (`ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE`) overrides the manifest base (blank
  ignored; manifest JSON URL still validated against the official storage
  prefix). `ANTIGRAVITY_CLI_STORAGE_BASE_ENV`
  (`ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE`) rewrites the official
  `https://storage.googleapis.com/antigravity-public/antigravity-cli/` prefix
  after manifest validation and only for `http`/`https` mirror bases; digest
  verification still applies. `InstallerConfig.registry_url` overrides the
  registry index URL (default `ACP_REGISTRY_URL`).
- **Windows process/profile behavior.** Hidden spawns (`CREATE_NO_WINDOW`) for
  `agy --version`, `agy acp`, `agy usage --json`, `agy acp --login`, installer
  disk probe, profile junction helper and `taskkill`; `usage_env` passes the
  Windows system variables needed by the Electron/Node runtime; profile `~/.gemini`
  directory links use symlink → NTFS junction (`cmd.exe /D /C mklink /J`) →
  recursive copy with copy refresh/upgrade; `lock_tree_readonly`/unlock are
  Unix-only no-ops on Windows (a running `agy.exe` locks files and surfaces
  actionable "close any running Antigravity/agy process..." errors; uninstall
  verifies leftovers and leaves state `Failed` on failure rather than faking
  success); `BROWSER` suppression on Windows only strips ambient `BROWSER` (no
  `/bin/true` injection); the CLI OAuth browser open uses hidden `rundll32.exe
  url.dll,FileProtocolHandler <url>` with a quoted, validation-gated `cmd.exe
  /C start` fallback.
- **Public API additions.** `InstallerConfig.registry_url`, re-exported
  `registry_target`, and exported `ANTIGRAVITY_CLI_MANIFEST_BASE_ENV` /
  `ANTIGRAVITY_CLI_STORAGE_BASE_ENV` alongside `ACP_REGISTRY_URL`.
- **Limitations.** Windows read-only release locking is a no-op; `BROWSER`
  has no POSIX no-op equivalent; registry loopback HTTP exists only for local
  mirrors/tests; Windows runtime behavior is cross-compiled on Linux and
  exercised by the blocking `windows-latest` CI leg (see
  [35](35-windows-compatibility.md)).

## 3. Verification discipline

All automated unit, integration, and HTTP server tests drive `fake_acp_agent`
or synthetic temp directories/SQLite logs/tarballs; no automated test invokes a
live Google consumer account or performs implicit binary downloads. The
workspace is cross-checked for `x86_64-pc-windows-gnu` (`check`/`clippy`) on
Linux, and the blocking `windows-latest` CI leg runs the workspace clippy/test
gates on a real Windows host ([35](35-windows-compatibility.md)).

## 4. Operating discipline (anti-abuse)

The December 2026 contract revision legalized official ACP use, but automated
abuse detection still produces false positives (403 `PERMISSION_DENIED`
reports from developers running the unmodified runtime with a dozen short
integration tests). Therefore:

- CI and integration tests use the fake agent only. A live consumer account is
  never driven by automated tests; live smoke tests use a separately billed
  `GEMINI_API_KEY`.
- Human-speed, low-concurrency sessions; no background polling (`agy -p
  /usage` loops), no scheduled jobs, no shared workspaces on a personal login.
- Quota comes from `usage_update` during turns; plan quota only on an explicit
  user refresh (`agy usage --json` on 1.5.22+).
- One appeal per account: after a reinstatement, a single leftover wrapper or
  proxy can mean a permanent ban. The setup wizard should therefore ask users
  to remove old third-party wrappers and revoke stale grants at
  `myaccount.google.com/permissions` before connecting.

## 5. Legal/reference links

- Google Antigravity Additional Terms: <https://antigravity.google/terms>
- ACP specification: <https://agentclientprotocol.com>
- ACP registry: <https://github.com/agentclientprotocol/registry>

This document records an engineering architecture, not legal advice; the
terms text is authoritative.
