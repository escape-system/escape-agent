# 14 — Config and permissions (Escape Agent v2)

> [!IMPORTANT]
> **Escape Agent v2 decoupling & hot-reload contract (active)**:
> - All 18 workspace crates are named `escape-*` (`crates/escape-*`), binary is `escape-agent`, env vars are `ESCAPE_*`, HTTP headers are `x-escape-*`, and CORS origin scheme is `escape://renderer`. The `opencode-go` / `opencode` (Zen) LLM providers and `OPENCODE_API_KEY` remain supported as external inference providers.
> - Canonical config root: `$ESCAPE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/escape-agent` (fallback `~/.config/escape-agent`); project directory: `.escape-agent/`; files: `escape.json` / `escape.jsonc` (`escape.jsonc` preferred as write target). System dir: `/etc/escape-agent` (macOS `/Library/Application Support/escape-agent`, Windows `%ProgramData%\escape-agent`).
> - One-time non-destructive legacy migration (`POST /api/config/migrate-legacy`, `escape-agent config migrate`) copies `~/.config/opencode/` (`opencode.jsonc`/`opencode.json` → `escape.jsonc`, `antigravity-accounts.json`, `antigravity-models.json`, `antigravity.json(c)`, `service.json`) without deleting originals.
> - **Default permissions are open (`Effect::Allow`)**: `Effect::default()` and implicit fallback are `Allow`, default rules are `[{"action":"*","resource":"*","effect":"allow"}]` (no `*.env` `ask` rules), and builtin `shell_search_builtin_deny` is removed (controlled live via `tools.shell_search_policy`: `"allow"` default | `"deny_readonly"` | `"deny_all"`). Hardline catastrophic shell guards (`rm -rf /`, fork bombs, raw block device writes, shutdown/reboot) and protected credential-store paths (`antigravity-accounts.json`, `acp-profiles.json`, `antigravity-oauth-token`, `application_default_credentials.json`, `escape.db`, `.ssh/id_*`, `.aws/credentials`, `.aws/config`, `.netrc`) remain enforced.
> - **Gitignored & hidden access defaults**: `tools.search.include_gitignored` and `tools.search.include_hidden` default to `true` across `glob`, `grep`, and `/api/fs/find` (`.git/` and protected credential-store files stay excluded; callers may explicitly pass `no_ignore: false` / `hidden: false`). `tools.search.code_intel_include_gitignored` defaults to `false` to prevent indexing `node_modules/`/`target/` into RAM unless opted in.
> - **Zero-restart live hot reload**: `ConfigService` stores `RwLock<Arc<ConfigSnapshot>>` with monotonic `revision`, deep-merge validated `PATCH /api/config`, raw JSONC `GET`/`PUT /api/config/raw`, schema metadata `GET /api/config/schema`, state introspection `GET /api/config/state` (effective values + source layer + diagnostics + legacy availability), reset `POST /api/config/reset`, rolling history & rollback `GET /api/config/history` + `POST /api/config/rollback`, manual reload `POST /api/config/reload`, and a background polling file watcher (1.5s, atomic-rename safe). Every reload emits ephemeral SSE `config.updated` (`{ revision, changedKeys, source, at }`) and `x-escape-config-reloaded` header, live-updating tools search defaults, observer/goal configs, job lane concurrency, MCP servers, models/providers, permissions, agents, and flags with **no restart**.

## Windows path resolution and permissions (v2 contract)

Directory precedence (empty/whitespace `ESCAPE_*` values fall through in
`escape-config`, `escape-cli`, `escape-llm` and `escape-antigravity`;
Linux/macOS ignore the Windows-only stages; full detail in
[35](35-windows-compatibility.md)):

| Directory | Precedence |
|---|---|
| Global config | `ESCAPE_CONFIG_DIR` → `XDG_CONFIG_HOME/escape-agent` → (Windows) `APPDATA/escape-agent` → `HOME/.config/escape-agent` → (Windows) `USERPROFILE/.config/escape-agent` → `.escape-agent` |
| Data | `ESCAPE_DATA_DIR` → `XDG_DATA_HOME/escape-agent` → `HOME/.local/share/escape-agent` → (Windows) `LOCALAPPDATA/escape-agent` → (Windows) `USERPROFILE/.local/share/escape-agent` → `<temp>/escape-agent` |
| State | `ESCAPE_STATE_DIR` → `XDG_STATE_HOME/escape-agent` → `HOME/.local/state/escape-agent` → (Windows) `LOCALAPPDATA/escape-agent/state` → (Windows) `USERPROFILE/.local/state/escape-agent` → `<temp>/escape-state` |
| System/managed | Linux `/etc/escape-agent`; macOS `/Library/Application Support/escape-agent`; Windows `%ProgramData%\escape-agent` (`ProgramData`/`PROGRAMDATA`, fallback `C:\ProgramData`) |

- `HOME` stays ahead of `LOCALAPPDATA`/`USERPROFILE` on Windows so existing
  tempdir isolation keeps working; a normal Windows host without `HOME` uses
  `APPDATA` for config and `LOCALAPPDATA` for data/state first.
- Antigravity CLI config (`antigravity.json`/`antigravity.jsonc`) uses
  `ESCAPE_CONFIG_DIR` → legacy `ESCAPE_ANTIGRAVITY_CONFIG_DIR` →
  `XDG_CONFIG_HOME/escape-agent` → (Windows) `APPDATA/escape-agent` →
  `HOME/.config/escape-agent` → (Windows) `USERPROFILE/.config/escape-agent` →
  `.escape-agent`.
- The default database is `<data>/escape.db`; managed AGY installs and ACP
  profiles live under `<data>/antigravity-runtime` and
  `<data>/providers/antigravity/<sha256(profile)>`.
- `~\`/`~/` home prefixes expand in permission rules for `read`/`edit`/
  `external_directory` (alongside `~`, `$HOME`, `$HOME/`, `$HOME\`), in
  `{file:...}` references, in skill roots and in worktree `directory` expansion;
  the tools sandbox secret guard also expands `$USERPROFILE`, `${USERPROFILE}`
  and `%USERPROFILE%`.
- `{env:VAR}` config substitution uses the load env over the process env;
  `escape-mcp` `{env:NAME}` server config placeholders match exactly first and
  ASCII case-insensitively on Windows.
- **Windows permissions/locking notes**: permission globs match
  case-insensitively on Windows only; `0600`/`0o700` file and directory modes
  are Unix-only (`escape-store` DB, service registration, ACP profiles) and rely
  on inherited `%LOCALAPPDATA%`/profile ACLs on Windows. The SQLite single-writer
  lock `<db>.lock` uses `share_mode(0)` on Windows (OS error 32 maps to the
  "database ... already in use by another escape-agent server" conflict;
  released on process exit) and creates the lock exclusively with a PID
  liveness check (`kill -0`) on Unix. Config/cache/service-registration/migration
  writes remove an existing destination before rename on Windows (Unix keeps
  atomic rename). Managed AGY release read-only locking (`lock_tree_readonly`,
  `0o555`/`0o444`) is a documented no-op on Windows.

---

## Historical v1 reference (superseded where noted above)

## Files and roots

- `opencode.json` and `opencode.jsonc` (JSONC), both parsed.
- Global config: `$XDG_CONFIG_HOME/opencode` (fallback `~/.config/opencode`).
- Data: `$XDG_DATA_HOME/opencode` (fallback `~/.local/share/opencode`);
  state/cache analogous.
- System/managed: `/Library/Application Support/opencode` (macOS),
  `%ProgramData%\opencode` (Windows), `/etc/opencode` (Linux); macOS MDM
  `ai.opencode.managed`.
- Project discovery walks upward from the location directory collecting
  `opencode.json(c)`, `.opencode/`, `.claude/`, `.agents/`.
- `.claude`/`.agents` feed skills/agents compatibility only.

Load order (low → high):

1. managed policy statements (reversed)
2. Console/integration documents
3. well-known/remote documents
4. global dir files + `Directory`
5. `OPENCODE_CONFIG` explicit file
6. ancestor direct files
7. project `.opencode` dirs
8. `OPENCODE_CONFIG_CONTENT`
9. managed settings/system dir + MDM

`Config.latest(entries,key)`: the last document defining a key replaces the
whole value. Map-like keys (`agents`, `providers`, `mcp.servers`, `commands`,
`policies`) are folded per document by their plugins, not deep-merged.

Text substitution before parse: `{env:VAR}` (process env, or well-known
credential) and `{file:path}` (relative to the config dir, `~/` expands,
missing ⇒ empty, `//` comment lines skipped). Substitution is textual and
escaped only when the JSON would break.

Writes: settings write only explicitly patched keys, atomically, to the
highest-precedence existing global file (`opencode.jsonc` preferred). A
user-supplied file's mode is never changed.

## V1 aliases (must keep working)

`provider→providers`, `agent`/`mode→agents`, `plugin→plugins`,
`permission`+`tools→permissions`, `command→commands`, `reference→references`,
`attachment→media`, `snapshot→snapshots`, `autoupdate→update`,
`autoshare→share`, `small_model→agents.title.model`,
`enabled_providers`/`disabled_providers→policies`,
`experimental.mcp_timeout→mcp.timeout`.

Action renames: `write|patch|apply_patch→edit`, `task→subagent`, `bash→shell`.
Dropped with a warning (not an error): top-level `logLevel`, `server`,
`subagent_depth`, `layout`; `experimental.disable_paste_summary`,
`batch_tool`, `openTelemetry`, `primary_tools`, `continue_loop_on_deny`.

## Canonical keys

| Key | Type | Default |
|---|---|---|
| `$schema` | string | — |
| `shell` | string | platform default |
| `model` | `"provider/model[#variant]"` or `{providerID,model,variant?}` | first configured |
| `models` | `{chain?,chains?,fallback?,notes?,agent_notes?,hidden?,favorites?,pricing?,quota?}` | absent: no chain, no quota, no price override |
| `default_agent` | string | `engineer` (legacy `build` is normalized to it) |
| `update` | `disable\|notify\|auto` | channel |
| `share` | `manual\|auto\|disabled` | `manual` (inert) |
| `enterprise` | `{url?}` | — |
| `username` | string | OS user |
| `timezone` | IANA | server local |
| `permissions` | `{action,resource,effect}[]` | agent defaults |
| `policies` | `{action:"provider.use"\|"tool.use"\|"integration.use",resource,effect:"allow"\|"deny"}[]` | none |
| `agents` | map of `{model?,request?,system?,description?,mode?,hidden?,color?,steps?,disabled?,permissions?}` | built-ins |
| `snapshots` | bool | true |
| `watcher` | `{ignore?:string[]}` | `[]` |
| `formatter` | bool or map `{disabled?,command?,environment?,extensions?}` | auto |
| `lsp` | bool or map `{command,extensions?,disabled?,env?,initialization?}` | built-ins |
| `media` | `{image?:{auto_resize?,max_width?,max_height?,max_base64_bytes?}}` | defaults |
| `tool_output` | `{max_lines?,max_bytes?}` | 2000 / 51200 |
| `mcp` | `{timeout?,servers?}` | — |
| `compaction` | `{auto?,keep?{tokens?},buffer?,ceiling_tokens?}` | false / 15000 / 15% |
| `skills` | string[] | dirs `skill/`, `skills/` |
| `commands` | map `{template,description?,agent?,model?,subtask?}` | markdown |
| `instructions` | string[] | AGENTS.md discovery |
| `references` | map | — |
| `websearch` | false or `{provider}` | auto |
| `plugins` | `(string\|{package,options?})[]` | none |
| `worktree` | `{directory}` | — |
| `warming` | bool or `{prompt?,interval?,duration?}` | false |
| `providers` | map `Provider` | models.dev |
| `experimental` | `{portable_shell_scanner?,todo?,background_compaction?,media_blob?,image_generate?,schedules?,subagent_depth?,location_idle_timeout?,policies?}` | mostly false; depth 1; idle 60 min |

`Provider`/`Model` fields and `Provider.Request` remain exactly as upstream
(`settings`, `headers`, `body`, `compatibility`, `capabilities`, `variants`,
`cost[]`, `limit`). Model ref syntax `provider/id[#variant]` is parsed in one
place; unknown variants are rejected with the list of available ones.

`providers` also stays upstream-shaped for credentials: backup keys are **not**
a config key. A provider's keys are `credential` rows (one row per key), and the
config only names providers and their environment variables
(`providers.<id>.env`).

#### `providers.<id>.models` — override, not requirement

A hand-written `providers.<id>.models` map is not the intended way to populate a
provider, only to **override** one. Discovery runs: `escape-llm`'s
provider-independent pass (`catalog::discovery`) is called from
`crates/escape-server/src/data/model/` on refresh and from
`crates/escape-cli/src/bootstrap/` at boot (cache only) and in the 6 h loop, so a
provider that publishes a model list contributes the ids the catalog does not
already serve without any config entry. The map is the top layer below
Antigravity, used to pin a model the provider does not publish, correct
metadata, or add a route discovery cannot infer; it is fully supported and wins
over a discovered entry. The orchestration API and its exceptions
(`SPECIALIZED_DISCOVERY_PROVIDERS`, `google-vertex`, `google` under Antigravity)
are in [17](17-interfaces.md#server-modules).

Discovery sources, one per endpoint shape (`DiscoveryApi`):

| Provider shape | Endpoint | Notes |
|---|---|---|
| OpenAI-compatible | `GET <base_url>/models` | `{"data":[{"id":…}]}`; rows shaped like models.dev v2 records keep their route, prices and variants |
| `OpenRouter` | `GET <base_url>/models` | same body plus prices, modalities and parameters; defaults to the `@opencode/ai/providers/openrouter` package |
| Anthropic | `GET <base_url>/v1/models` | `x-api-key`/Bearer plus `anthropic-version`; `has_more`/`last_id` pagination |
| Gemini | `GET <base_url>/models` (base URL is the `/v1beta` root) | key header or `?key=`; `nextPageToken` pagination; only `generateContent` rows become chat models |

Precedence, low to high — discovery adds, it never replaces:

1. embedded models.dev snapshot (cold-start floor);
2. live models.dev feed (replaces the snapshot);
3. provider discovery (`catalog::discovery`, additive only);
4. `providers.<id>.models` (this overlay — override, wins);
5. Antigravity's own catalog overlay (highest).

`opencode-go` and `nous` are unchanged: they keep their dedicated feeds and
`refresh::apply_provider_models`, where the provider list is authoritative for
**membership** and a dropped id is withdrawn. Generic discovery makes no such
claim: it only adds ids the catalog does not serve, never downgrades an existing
entry, and never prunes, so a bad or truncated list cannot remove a model.
`opencode` and `opencode-go` are two catalog views of the same subscription: a
credential connected as either marks both available, so the `opencode/*` feed
rows show up for an `opencode-go` subscriber (the auth flow writes
`integrationID = "opencode-go"`). That alias only adds a provider already in the
catalog and not disabled; it is not a config key and has no config surface.
Discovery never writes this config document: no `providers` entry appears behind
the user's back.

Neither of these changes picker visibility: it stays exactly
`!models.hidden[ref] && providerConnected`, and `chain`/`chains` still only order
the list (see the `models` section below).

#### Backup keys (several credentials per provider)

- Multiple credentials per provider are supported; they are ordinary
  `credential` rows sharing one `integration_id`. No schema change and no
  config flag: every non-active row is a backup.
- **At most one active row per integration** is a code invariant enforced
  transactionally (`create_credential`, `update_credential`,
  `activate_credential`, `set_credential_primary` clear the sibling flags inside
  one transaction — `crates/escape-store/src/credentials.rs:115-120,373-391`), not a
  schema constraint: `integration_id` carries no unique index
  (`crates/escape-store/src/schema.rs:192-198`).
- The primary key is the row with `active = 1`. `Store::credential_pool` orders
  the pool `active DESC, id ASC`, so the primary is tried first and the rest in
  creation order (ids encode creation time), stable across restarts
  (`crates/escape-store/src/credentials.rs:303-331`). `Store::set_credential_primary`
  moves the flag; an unknown or foreign credential id is refused without writing
  (`:333-366`).
- Cooldowns are per failing key, not per model: `oc_llm::KeyPool` keeps `quota`
  5 min, `rate_limit` 60 s, `auth` 30 min, `transport` 30 s, and never remembers
  `model_unavailable`/`invalid_request`/`empty_response`/`unknown`
  (`crates/escape-llm/src/key_pool.rs:206-217`). They are process-local and reset on
  restart; only the active flag is durable.
- Rotation is bounded per candidate: `MAX_KEY_ATTEMPTS = 8` caps how many pool
  entries one model attempt will try, even if the store reports more keys
  (`crates/escape-runtime/src/turn/stream.rs:51`, `:300`). Model fallback is
  disabled, so exhausting the pool surfaces the failing key's error directly on
  that model without switching models.
- Compaction cools but does not rotate: `mark_compaction_key` records the
  cooldown for the key it tried and stops there, so one compaction attempt uses
  one key and the *next* turn picks a different key
  (`crates/escape-runtime/src/turn/compaction.rs:557`). Compaction makes one
  attempt (`COMPACTION_MAX_ATTEMPTS = 1`) without switching models.
- Secrets do not enter the config document as a turn credential: the runtime
  resolves the store's credential first, otherwise the provider's declared `env`
  names (`crates/escape-llm/src/client.rs:174-180`). A
  `providers.<id>.settings.apiKey` is read only by the quota probe
  (`crates/escape-server/src/data/quotas/credentials.rs:28,108`), not for turns, so a
  key belongs in the credential store or the environment.

Full design: [27](27-key-pool.md).

### `models` — routing, visibility, cost, quota

One additive, namespaced top-level object (frozen schema v1; the wire shape is
[02](02-protocol.md), the resolver contract [05](05-subagents.md), the UI
[13](13-ui.md)):

```jsonc
"models": {
  "chain":  ["google/gemini-3-pro", "opencode-go/glm-5.3-flash"],
  "chains": { "coordinator": ["google/gemini-3-pro"] },
  "fallback": { "on": ["empty_response","transport","rate_limit","quota"], "max_hops": 2 },
  "notes":  { "google/gemini-3-pro": "flat-rate tier" },
  "agent_notes": { "explore": { "opencode-go/glm-5.3-flash": "read-only worker" } },
  "hidden": ["provider/model"], "favorites": ["provider/model"],
  "pricing": { "google/gemini-3-pro": { "input":1.25,"output":5.0,"cacheRead":0.3,"cacheWrite":1.5 } },
  "quota": { "reserve_percent":10, "window_hours":5,
             "default": { "max_cost_usd":5.0, "max_requests":100 },
             "models":  { "provider/model": { "max_cost_usd":2.0, "max_requests":50 } } }
}
```

| Sub-key | Shape | Meaning |
|---|---|---|
| `chain` | `string[]` of `provider/model[#variant]` | ordered list for picker ordering and standalone roles (`scribe`, `observer`, `compaction`); does not override `subagent` spawns or trigger turn fallback |
| `chains` | map `agentID -> string[]` | per-role list (`scribe`, `observer`, `compaction`, …) used for picker ordering and standalone role selection |
| `fallback.on` | `("empty_response"\|"transport"\|"rate_limit"\|"quota"\|"model_unavailable")[]` | accepted in config/wire for compatibility; automatic runtime model fallback is disabled (`FallbackPolicy::allows` always returns `false`) |
| `fallback.max_hops` | integer | accepted in config/wire for compatibility (0..=5); defaults to 0 and automatic runtime fallback is disabled |
| `notes` | map `provider/model -> string` | free-text note shown next to the model in the Models tab |
| `agent_notes` | map `agentID -> { provider/model -> string }` | legacy per-agent note. The Models tab does **not** edit it: it is read-only and renders as a badge ([13](13-ui.md)). The wire is not dead — `PUT /api/config/models` still accepts `agent_notes` and merges it (`crates/escape-server/src/data/models_registry.rs:1235-1236`) |
| `hidden` | `provider/model[]` | models hidden from the pickers (`visible=false` on the wire). Picker visibility is exactly `!hidden[ref] && providerConnected`; the chain and `favorites` affect **order** only ([13](13-ui.md)) |
| `favorites` | `provider/model[]` | pinned models (`favorite=true` on the wire); sorted first in the chat picker |
| `pricing` | map `provider/model -> {input,output,cacheRead,cacheWrite}` (USD per 1M tokens) | cost override applied on top of the catalog |
| `quota.reserve_percent` | number 0–100 | share of a model's window kept in reserve before the resolver treats it as exhausted |
| `quota.window_hours` | integer | rolling window (hours) the usage rollup is compared against |
| `quota.default` | `{max_cost_usd?,max_requests?}` | per-model budget applied to every model without an explicit entry |
| `quota.models` | map `provider/model -> {max_cost_usd?,max_requests?}` | per-model budget |

Rules:

- Additive and namespaced: no existing key changes meaning, and the whole block
  is absent by default. Unknown keys inside it are preserved, like every other
  config key ([§ Canonical keys](#canonical-keys) above).
- Every model ref is validated against the catalog: an unknown ref is rejected
  with `invalid_model: <ref>` and **nothing** is written (atomic). Arrays
  replace, maps merge key-by-key on write.
- Writes go through `PUT /api/config/models` only, and land in the
  highest-precedence existing global file with the same atomic write path as
  every other settings write (see "Writes" above). Per-agent quota/tone data
  lives here, not in `agents`: `agent.*` stays upstream-shaped and its
  `normalize/agents.rs` whitelist is untouched.
- Live reload: `PUT /api/config/models` stores the committed block in the
  config service's `models` cell (`ConfigService::set_models`), and the runtime
  re-parses `models` (`models_section()`) per spawn and per turn. The change
  therefore applies to the next spawn/turn with **no restart**, and the response
  carries `x-opencode-config-reloaded: models` instead of a restart hint. An
  **external edit** to the config file still needs a restart: nothing watches the
  file, and `ConfigService::refresh_models_from_disk()` runs only on demand.
- `chain`/`chains` are a **routing preference order**, never a visibility
  allowlist and not a gate: a call model (`subagent {model: …}`, `model:`
  argument) always wins even when it is outside the chain, and a model outside
  the chain is still offered by the chat picker. Picker visibility is
  `!models.hidden[ref] && providerConnected`; the chain and `favorites` only
  order the list (favorites first, then chain index, then name). The live config
  had a one-entry chain, so treating the chain as a filter hid 690 of 692 models.
- `models.chains.<role>` is resolved via `chain_for(role)`
  (`crates/escape-runtime/src/subagent/settings.rs:53-61`), where a role without an
  entry inherits `models.chain`. Standalone roles `scribe`
  (`crates/escape-cli/src/scribe.rs:164`), `observer`
  (`crates/escape-server/src/observer_host/mod.rs:158`) and `compaction` still read
  their configured first usable entry (or the turn's current model for
  `compaction`). Automatic mid-turn and mid-compaction model fallback is disabled
  (`COMPACTION_MAX_ATTEMPTS = 1`, `FallbackPolicy::allows` always `false`): if
  an explicit `subagent { model }` fails resolution or a turn fails after
  same-model key rotation, the error is surfaced directly to the caller without
  switching models (`session.model.fallback` is not emitted automatically).
  The completed compaction row and the `session.compaction.ended` payload name the
  model that produced the summary, and `session.model` is not rewritten.
  A configured chain candidate whose provider declares credential env names but
  has no stored/environment credential (and is not hook-owned, and is not the
  session's own provider) is skipped without spending the single attempt, so the
  session's own model compacts instead of failing with a 401. A manual compaction
  never rewrites the session's `outcome`: it preserves the last completed
  execution's `idle_outcome`/`idle_reason` while it marks the session busy.
- `models.notes[ref]` is the **only** editable note: one inline editor on the chain
   row plus the catalog note indicator, both writing `models.notes`
   ([13](13-ui.md)). `agent_notes` stays readable for compatibility and renders a
   read-only legacy badge, and the Models tab never writes it — but the server still
   accepts and merges `agent_notes` on `PUT /api/config/models`
   (`crates/escape-server/src/data/models_registry.rs:1162-1163,1235-1236`).
- `hidden` removes a model from the chat picker (`visible=false` on the wire) and
  greys it in the Models tab list; `favorites` sorts models first in the chat
  picker. Neither changes routing.
- `pricing` is the documented cost override. The Antigravity builtin catalog
  intentionally prices every model at zero
  (`crates/escape-antigravity/src/models/builtin.rs:300-305`, overlaid by
  `crates/escape-antigravity/src/models/overlay.rs:40-57`), so a `google/*` model
  reports `cost: 0` until the user overrides it here. Builtin prices are not
  edited: existing users keep their zero-cost defaults, and the override is
  explicit and per model.
- Automatic model discovery does **not** touch this block. A model that enters
  the catalog through `catalog::discovery` is a normal catalog row: it is
  visible under the same rule (`!models.hidden[ref] && providerConnected`), it is
  ordered by the same `favorites` first, then `chain` index, then name, and it is
  not added to `chain`, `chains` or `hidden`. Discovery changes what the catalog
  contains, never which models the picker shows or in what order.

### Our additive keys

```jsonc
{
  "models":    { /* see below and 02 */ },
  "subagents": { /* see 05 */ },
  "flags":     { "complex": { "enabled": false, "level": 0 }, "heavy": { "enabled": true, "primary": false } },
  "observer":  { /* see 08 */ },
  "goal":      { /* see 08 */ },
  "lsp_install": false,
  "lanes":     { "cargo": 1, "node": 1, "network": 4, "gpu": 1, "default": 8 },
  "events":    { "persist": true }
}
```

Execution flags resolve config defaults (`flags`) merged with session/root metadata
(`metadata.flags` and legacy `subagentMode` / `maxDepth`) via
`oc_config::SessionFlags` and `GET`/`PUT /api/session/{sid}/flags`:

- `flags.complex.{enabled, level: 0..=4, maxDepth?}` grades orchestration depth
  (`maxDepth = level + 1`, overrideable explicitly via `maxDepth`) and children
  budget; Level ≥ 2 Complex side-effect restriction denies only the mutation
  tools `write`, `edit`, `patch`, `symbol_edit` at the primary root
  (`complex_side_effect_denied` with delegate-organizer alternative). Core
  `read`, `glob`, `grep`, `code_intel` (`code_map` alias), `shell`, `job`, `lane`
  and orchestration/plan/verify/coordinate tools stay available at every
  level/role/flag. Opening or continuing `organizer` requires
  `flags.complex.enabled && flags.complex.level >= 4`
  (`oc_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL = 4`,
  `ComplexFlag::allows_organizer()`); below it denial `organizer_level_required`.
- `flags.heavy.{enabled, primary}` controls spawning the `heavy` whole-file
  worker (120 steps, `whole = true` default on `read`, inspecting via `read`/
  `code_intel`/`glob`/`grep` and delegating verification to `foreman`) and
  optionally promotes unrestricted primary sessions (`Basic` or `Complex
  Level 1`) into whole-file mode (untruncated `read` outputs past 48 KiB and
  120-step floor); under Complex Level ≥ 2 root stays strictly orchestrated and
  hints `organizer` to dispatch `heavy` workers when enabled.

These are served in `GET /api/config`. `shell`, `subagents`, `observer`,
`goal`, `lanes`, `lsp_install`, `events` and `models` are written via
`PATCH /api/experimental/config` ([02](02-protocol.md)) (legacy `memory` keys are
accepted and ignored without failing load/patch); unknown keys in a
config document are preserved and ignored, never rejected. `models` also has a
typed writer, `PUT /api/config/models` ([02](02-protocol.md)), which validates
every ref first and answers 400 `InvalidRequestError` (`invalid_model: <ref>`)
for an unknown one, writing nothing. `PATCH /api/experimental/config` answers
`x-opencode-restart: required` (other keys are still read at startup).
`PUT /api/config/models` does **not**: it publishes the new block to the live
`models` cell and answers `x-opencode-config-reloaded: models`, so the policy
applies to the next spawn/turn. Only external edits to a config file need a
restart. `.escape-agent/workspace.json` is read by two loaders:
`oc_config::load_workspace_recipes` (lenient P1 view: top-level `verification` +
`repos[].verification`) and strict `oc_config::load_workspace_manifest` (full
P2 manifest: repos, protected/live paths, services, budgets); see *Workspace
manifest* below.

### Workspace manifest (`.escape-agent/workspace.json`)

Shipped P2 (Wave D `ea74265`, `99d5257`). Optional JSONC file discovered at the
session/project directory or nearest ancestor; absent -> safe empty default
(`present:false`, no path restrictions, default budgets). Loader
`oc_config::load_workspace_manifest(start) -> Result<WorkspaceManifest,
WorkspaceError>` (`crates/escape-config/src/workspace_manifest.rs` + `workspace.rs`);
legacy `load_workspace_recipes` stays lenient. `WorkspaceError::{Io,Validation}`
displays as `failed to read workspace manifest: ...` /
`invalid workspace manifest: ...`.

```jsonc
{
  "version": 1,                         // optional when absent (=1); present must be 1
  "repos": [{
    "id": "escape",                     // unique non-empty id
    "root": ".",                        // relative to manifest root or absolute inside it
    "languages": ["rust"],
    "verification": [                   // recipes per §5.3
      { "id": "verify-unit", "command": "cargo test --workspace", "scope": "root" }
    ],
    "protectedPaths": ["docs/secrets/**"],
    "services": ["api"]                 // service ids
  }],
  "protectedPaths": ["**/*.pem"],
  "livePaths": ["var/lib/escape/**", "web/dist/**"],
  "services": [{
    "id": "api",
    "repoID": "escape",
    "livePath": "var/lib/escape",
    "artifactPath": "target/release/escape",
    "health": { "command": "curl -fsS http://127.0.0.1:4096/api/info",
                "url": "http://127.0.0.1:4096/api/info",   // command and/or url
                "timeoutMs": 5000, "retries": 5 },
    "restart": { "stop": "systemctl stop escape", "start": "systemctl start escape" },
    "stop": "systemctl stop escape",    // flat aliases accepted; restart.* wins per field
    "start": "systemctl start escape"
  }],
  "budgets": {
    "diskMinFreeGb": 5, "ramMinFreeMb": 512,
    "maxParallelHeavyJobs": 2, "maxParallelCargoTargets": 1,
    "targetDir": "target"               // must resolve inside workspace root
  }
}
```

| Path/field | Meaning |
|---|---|
| `version` | Missing accepted as 1; present must be `1`. |
| `repos[].{id,root,languages?,verification,protectedPaths?,services?}` | Repo roots resolve to absolute paths inside the workspace root; `root` defaults `"."`; repo `protectedPaths` are prefixed by the repo root relative path for PDP matching; `services` reference `services[].id`. |
| `protectedPaths` (top-level + per repo) | Globs denied to ordinary side-effect tools (PDP), fed to audit. |
| `livePaths` | Globs only a deploy job may write; also deny ordinary side-effect tools. |
| `services[].{id,repoID,livePath,artifactPath?,health?,restart?,stop?,start?}` | Deploy/health definitions; `health` requires a non-empty `command` or `url` (`timeoutMs` default 5000, `retries` default 5, both rejected when empty strings); hooks must be non-empty when present; `restart.{stop,start}` wins field-wise over top-level `stop`/`start` via `effective_hooks()`. |
| `budgets.{diskMinFreeGb?,ramMinFreeMb?,maxParallelHeavyJobs?,maxParallelCargoTargets?,targetDir?}` | Binary GiB/MiB disk/RAM floors, heavy/cargo concurrency caps, target dir reported by audit; `targetDir` must resolve inside the workspace root. |

Strict validation rejects: unsupported `version`; duplicate/empty repo ids,
service ids or per-array recipe ids; empty recipe commands; dangling
`repo.services`, `service.repoID` or `recipes[].services` references; repo
roots, `service.livePath`/`artifactPath` or `budgets.targetDir` escaping the
workspace root (lexical normalization plus canonical symlink containment);
invalid globs (empty, NUL, `..` segment, nested `[`, unmatched `]`/unclosed
bracket); empty health command/url or empty hooks. Unknown fields are ignored.
There is no `depends_on` field and no cycle validation. P1
`load_workspace_recipes` intentionally stays lenient for recipe-only shapes.

**HTTP.** Protected `GET /api/workspace` returns `200` with the effective
manifest summary envelope
`{present, manifestPath?, root, version:1, repos, verification?,
protectedPaths, livePaths, services, budgets}` (optional fields omitted, never
`null`; absent -> `present:false`, empty arrays, `budgets:{}`). Invalid manifest
returns `500 WorkspaceManifestError` with the loader message; auth-enabled
servers return `401` first. No caching; the route/profile read the file per
request.

**PDP integration.** `WorkspaceManifestPolicy`
(`escape-runtime/src/capability/manifest.rs`) is loaded from the session directory
in `capability/profile.rs::workspace_policy_for_session` and attached to
`EffectiveCapabilityProfile.workspace`. A present manifest contributes
`livePaths`, service `livePath` + `livePath/**`, top-level repo
`protectedPaths` (repo patterns prefixed), default DB sidecar patterns `*.db`,
`*.db-wal`, `*.db-shm`, and service ids. Path normalization/canonicalization
and glob matching are anchored at the manifest root. Any side-effect intent
(`fs.write`/`process.exec` from write/edit/patch/`symbol_edit`/shell/job
commands) touching these paths denies with `reasonCode:"live_path_protected"`,
`source:"manifest_live_path"`, action/resource/tool, alternative
`{kind:"tool", tool:"job", description:"Use Safe deploy (job deploy)."}`,
message suffix, `metadata.policy`, one durable `policy.denied` and a
`policy_denied` audit row. Read-only core actions (`fs.read`/`fs.search`/
`git.read`/`verify`/`delegate`) and ordinary reads remain allowed; mission
profile `protectedPaths` keep `capability_not_in_profile` (source
`capability_profile`). Invalid manifest in runtime profile computation logs a
warning and falls back to an empty policy (fail-open for tool auth; `GET
/api/workspace` still answers 500). Deploy (`job` action `deploy`) is allowed
iff the profile grants `deploy` AND the manifest configures at least one
service; otherwise `capability_not_in_profile`/`capability_profile` with
delegate-organizer alternative (message names the workspace manifest service).
Subagents inherit the manifest policy from the session workspace root.
`profile_wire_json`/ACP still carry only the mission profile (residual parity
gap).

**Budgets.** `escape-jobs/src/budget.rs` provides `ResourceProbe` (`SystemResourceProbe`
reads `/proc/meminfo` `MemAvailable` and runs `df -Pk` with bounded 2 s timeout),
`check_budgets`, `budgets_configured`, `active_target_dirs` (manifest
`targetDir` + `CARGO_TARGET_DIR`), and `JobService::{set_budgets,
preflight_budgets, preflight_budgets_with, ...}`. Preflight applies before
enqueue to heavy/cargo `Command` jobs and deploy route/tool/runner; resource
floors (GiB/MiB converted to bytes) apply to heavy/cargo lanes and non-Command
kinds; concurrency caps count active `Queued|Running` `Command` jobs on
heavy/cargo lanes; unknown probe samples skip that check. Refusals return
`JobError::BudgetExceeded {resource, required, available}` (`"disk"|"ram"|
"maxParallelHeavyJobs"|"maxParallelCargoTargets"`, concurrency
`required=active+1`, `available=cap`), mapped by `POST /api/job` and
`POST /api/job/deploy` to `409 ConflictError` with those extras. CLI bootstrap
attaches manifest budgets when configured. Recipe repo scoping uses the strict
manifest repo map; `verify_async` keeps per-repo routing.

## Permissions

Rules are ordered `{action, resource, effect: allow|deny|ask}`. Evaluation is
**last match wins**; no match ⇒ `ask`. Glob matching: `*`, `?`, literal
otherwise; case-insensitive only on Windows. Rules compose:

```
agent.permissions ++ session.permissions
```

Global document `permissions` are pushed onto every agent first, then per-agent
rules are appended (agent wins). Saved rules are appended after config rules for
ask/allow resolution, but a config `deny` cannot be lifted.

Shipped P1 single PDP (`escape-runtime/src/capability/pdp.rs`) with P2 manifest
integration layers in order: sandbox protected artifact → mission capability
profile (non-core missing/out-of-scope/deploy-missing-service/mission protected
path denies `capability_not_in_profile`, source `capability_profile`) →
manifest live/protected/DB side-effect path check (`live_path_protected`,
source `manifest_live_path`) → agent/builtin/session rules (last-match-wins) →
Complex side-effect restriction → shell guard/Ask. Every denial returns a
structured `reasonCode` + allowed alternative (`[reason_code=...; ...]` message
suffix, `metadata.policy`, one durable `policy.denied`, plus `policy_denied`
audit row). Primary core actions `fs.read`/`fs.search`/`git.read`/`verify`/
`delegate` are never removed by Complex/role/flag/profile or manifest path
protection; builtin shell-search denies for `explore`/`heavy` remain with the
rationale in `docs/34` §4.5.2.

Defaults:

```
*:* allow
read *.env ask
read *.env.* ask
read *.env.example allow
```

Built-in agents, canonical order: `engineer` primary (the default agent,
full tools), `architect` primary (denies `edit`/`write`/`patch` except
`docs/**`), `review` primary (denies `edit`/`write`/`patch` entirely), `general`
subagent (denies `question`; spawning is governed by `subagents.*`, not by a
permission rule), `explore` subagent (deny-all then allows
shell/grep/glob/webfetch/websearch/read/code_intel/box:read (env ask) +
`external_directory`, denies `subagent`, and allows piped output-shaping filters without file args after permitted commands while blocking standalone `rg`/`grep`/`find`/`cat`/`head`/`tail`/`ls`; config alias `code_map` normalizes to `code_intel`), `ui` subagent (denies
`edit`/`write`/`patch` outside `ui/**`/`web/**`/`frontend/**`), `docs` subagent (denies
`edit`/`write`/`patch` outside `docs/**`, `README.md`, `AGENTS.md`); hidden
`compaction`, `title`, `summary` deny all. Legacy ids are aliases normalized at
config load and wherever a stored id is read: `build` → `engineer`, `plan` →
`architect`, `reviewer` → `review`.
The built-in conveyor/verification coordinator is `foreman` (legacy `builder`
id normalizes to `foreman`). Custom project agent templates (for example
`.opencode/agent/*.md`) remain optional non-builtin extensions whose
`permissions` and `steps` come from the `agents.<id>` entry in `opencode.json`,
because agent markdown frontmatter cannot express permissions.

Context boxes add the actions `box:read` and `box:write`, with the box key as
the resource (`docs/25-context-boxes.md`). Primaries and `general` get both;
`explore` gets `box:read` only; a custom agent can be write-only by allowing
`box:write` and denying `box:read`. `compaction.auto` defaults to `false`, so
threshold compaction only runs when the document opts in; an explicit
`compaction.ceiling_tokens` arms the same guard without `auto`, and the
threshold is `ceiling − buffer` (buffer absent ⇒ `max(8k, 10% of the window)`),
so the guard fires before the hard ceiling.

Ask flow:

1. Tool calls `permission.assert`.
2. `deny` → `BlockedError` / `permission.rejected`; `allow` → continue.
3. `ask` → insert `permission_request`, publish `permission.asked`, await.
4. Reply `once|always|reject`:
   - `once` resolves one;
   - `always` saves the `save` resources for the project and re-evaluates other
     pending requests of the same session, auto-resolving now-allowed ones;
   - `reject` fails the requester and all pending requests of that session
     (`DeclinedError`, or `CorrectedError{feedback}` when a message is given).
5. No timeout (upstream behavior). Shutdown/session close rejects all pending
   and emits `permission.replied`.

Saved permissions: `{id:"psv_…", projectID, action, resource, time}` unique per
(project, action, resource).

Policies are separate: `provider.use|tool.use|integration.use`, allow/deny only,
evaluated earliest-wins (managed policy strongest). `integration.use` matches
`mcp:<name>` / `skill:<id>` / `plugin:<target>`.

## Credentials and auth

- Credentials (OAuth/key/external) live in the SQLite `credential` table
  (`id, integration_id, label, value, active`), DB 0600. Not a keyring.
- Several rows may share one `integration_id` (backup keys); exactly one of them
  is `active`, and that invariant is enforced in the store transaction, not by
  the schema. Ordering, rotation and cooldowns: [27](27-key-pool.md). Key
  material is never written to a config document or a log line; `PoolKey`'s
  `Debug` redacts it (`crates/escape-llm/src/key_pool.rs:53-60`).
- MCP OAuth tokens use integration ids `mcp_<sha1(name+"\0"+url)[0:16]>`.
- Legacy `auth.json` is imported once.
- Server auth: password from `--password` (`ESCAPE_PASSWORD` env), or the
  `ESCAPE_SERVER_PASSWORD` alias; `serve --service` reuses
  `service.json:password` or generates a random base64url one, retrievable with
  `escape-agent service get password` (never printed in logs). An explicit
  empty password disables auth. Basic username is fixed `opencode`; the web app
  shows its connect/login screen when `/api/info` answers 401. Static assets
  and `/auth/connect` remain public so that screen can load.
- `credential.list` returns secret values: treat the route as privileged and
  never log bodies.

## Offline

Everything above loads locally. Well-known/Console/models.dev failures fall back
to the cached or bundled snapshot. No network on the startup path. Telemetry is
off unless `OTEL_EXPORTER_OTLP_ENDPOINT` is set; no product analytics.
