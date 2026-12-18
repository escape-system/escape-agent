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
| `process` | `RuntimeProcess::spawn` (own process group, `kill_on_drop`), `shutdown`: stdin EOF → 5 s grace → `SIGTERM` to the group → 2 s → `SIGKILL`; Windows `taskkill /T`. |
| `protocol` | ACP v1 wire types: `initialize`, `authenticate`, `logout`, `session/new`, `session/load`, `session/resume`, `session/list`, `session/set_mode`, `session/prompt`, `session/cancel`, `session/close`, `session/set_config_option`, `session/update` (`SessionUpdate` with unknown-variant preservation), `session/request_permission`, `fs/read_text_file`, `fs/write_text_file`, `$/cancel_request`, `ContentBlock`, error codes. Newline framing capped at 16 MiB. |
| `client` | `AcpClientHandler` trait; `DenyAllClient` (fail-closed default) and `AutoApproveClient` (confined to roots); symlink-aware `confine_path` canonicalizes the deepest existing ancestor so dangling or foreign links cannot escape session roots; 8 MiB regular-file read cap + UTF-8 check. |
| `session` | `AcpClient::{connect, connect_with_options}` (`AcpClientOptions` sets `fs.write_text_file = false` by default for Antigravity so `agy` preserves diff edits instead of substituting whole-file `client_edit_file`); one reader task, pending-request map failed once on close, broadcast of `session/update`, typed methods, timeout sends `$/cancel_request`. |
| `profile` | Isolated `--gemini-dir <profile>` + `--app-data-dir antigravity-acp`, `AGY_ACP_FORCE_FILE_STORAGE=1`, `SSH_CONNECTION=127.0.0.1 0 127.0.0.1 0` (per-profile file token storage instead of shared OS keyring), browser-suppression helper, `~/.gemini/{AGENTS.md,GEMINI.md,config/skills.json,config/mcp_config.json,config/skills,antigravity-cli/skills}` symlink + empty-placeholder cleanup, profile `GetMcpServerStates` settle polling (suppressing `<plugin>_<server>` duplicates), `agy acp --login` & stdout/stderr OAuth URL extraction + strict `accounts.google.com` & loopback callback validation. |
| `archive` & `install` | Explicit user-triggered installer (never implicit): official Google CLI manifest (`SHA-512`) with ACP Registry fallback (`cdn.agentclientprotocol.com/registry/v1/latest/registry.json`, `SHA-256`), ≥ 1.25 GiB disk free check, pure-Rust `flate2` zip-slip & symlink-escape safe tar.gz/zip extraction, read-only release dir locking (`0o555`/`0o500`/`0o400`), `agy --version` & `agentInfo.name == "Antigravity ACP Server"` validation, and uninstall. |
| `normalize` & `edit_location` | Real-world `agy acp` quirk normalization: `ReadRepair` (`client_view_file`), `Run update_steps` → `plan` update mapping, `run_command` non-zero `exitCode` → `failed`, head-preserved command lines + bounded payloads (`toolSummary` stripped on proxied MCP calls), `interaction_*` questions & `ask_question` (`q1, q10, q2` numeric sorting + `qN_other`), and pre-edit file hunk placement for `replace_file_content`/`multi_replace_file_content`. |
| `outcome` & `usage` | Symlink-safe read-only `conversations/<sessionId>.db` `steps` inspection (`QUOTA_EXHAUSTED`, Go duration reset delay parser, `VALIDATION_REQUIRED` 403 `validation_url`, `INVALID_THINKING_SIGNATURE` broken-session classification, post-model 404); explicit `agy usage --json` (1.5.22+) probe via isolated `usage-home` copy feeding `/api/quotas`. |
| `manager` | `AntigravityAcpManager` shared runtime controller (`types`, `handler`, `auth_ops`, `session_ops`, `pool`, `usage_ops`, `attachments`): isolated multi-profile pool (`acp-profiles.json`) with persisted per-profile `auth_method` & quota cache (`acp-usage-cache.json`) across restarts, pool-wide `refresh_all_usage()`, logout cache clearing, & cooldown rotation, multi-session process reuse with persisted `session/load`/`session/resume` continuity (symlink-free storage check, `acpPolicySignature` match, suppressed replay pump barrier, broadcast lag recovery) and automatic fresh-session reset when `SessionFlags` / `AcpSessionPolicy` / `systemPrompt.append` change (`prepare_chat_session_with_policy`), stale in-memory session invalidation on child respawn and broken-session metadata cleanup, default serialized turn execution (`serialize_prompts = 1`), `escape-agent mcp` stdio bridge config (`"escape-agent"` vs orchestration-only `"escape-agent-orchestrator"` with `--no-direct-tools --session <sid> --bridge-file <0600 json>`), Complex L2-L4 root `fs/read_text_file` & native tool permission denial, pending permission & question round-trips, attachment preparation with magic-byte MIME sniffing, broken-session rotation, auth/install lifecycle. |
| Server, CLI & UI | `AppState::antigravity_acp()` + `/api/antigravity/acp/*` routes (`status`, `install`, `auth/*`, `usage`, `profiles*`, `sessions*`, `permissions/{id}/reply`, `questions/{id}/reply`) bridged onto the SSE bus (`antigravity.acp.*`), unified `/api/quotas`, `/api/experimental/mcp/*` runtime tool bridge (authenticated via `AppState::mcp_bridge_token()`), and `escape-runtime` `SessionFlags` + `mode_instructions` propagation (`HarnessTurnRequest`); `escape-agent auth acp ...` / `opencode antigravity acp ...` / `escape-agent mcp --no-direct-tools --session --bridge-file` CLI commands; UI Settings/Providers & Quotas controls, real-time SSE stream console, multi-profile pool bar, visual quota progress bars, and permission/question approval display. |

## 3. Verification discipline

All automated unit, integration, and HTTP server tests drive `fake_acp_agent`
or synthetic temp directories/SQLite logs/tarballs; no automated test invokes a
live Google consumer account or performs implicit binary downloads.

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
