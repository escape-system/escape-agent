# 32 — Modular Provider Registry, Discovery & Rotation

## Overview

Provider metadata, reasoning/thinking synthesis, discovery targets, integration
auth descriptors, quota capability declarations, and catalog assembly live in a
unified plugin registry in `escape-llm::registry` instead of being duplicated across
`catalog/convert.rs`, `catalog/variants.rs`, `escape-server/src/data/model/`, and
`oc-cli/src/bootstrap/`.

This keeps the Rust codebase aligned with `opencode` (`PluginInternal` +
`ProviderRefresh`) and `t3code` (`ProviderDriver` + `ProviderRegistry` +
`ModelManifest`), while preserving every `AGENTS.md` invariant: zero `unsafe_code`,
no automatic mid-turn model fallback across chains, same-model multi-key
rotation via `KeyPool`, and ToS-safe `agy acp` process isolation.

## Architecture (`escape-llm::registry`)

1. **`ProviderPlugin` / `ProviderDescriptor`**:
   - Each provider defines `id`, display name, aliases, default base URL, env
     var list, discovery endpoint profile (`OpenAiCompatible`, `OpenRouter`,
     `Anthropic`, `Gemini`), integration auth specs (`Key`, `Env`, custom
     OAuth descriptors), bidirectional subscription aliases (`opencode` <->
     `opencode-go`), and specialized-feed ownership flags (`opencode`,
     `opencode-go`, `nous`).
   - Built-in plugins register in `ProviderRegistry::builtin()`; external
     crates (such as `escape-antigravity` ACP profiles/overlay) register cleanly
     without cyclic crate dependencies.
2. **Modular Reasoning Dialects & Discovered Variants**:
   - Dialects (`OpenAiChat`, `OpenAiResponses`, `OpenResponses`, `Anthropic`,
     `Gemini`, `GoogleInteractions`, plus provider-specific dialects like
     DeepSeek, Cohere, Mistral/OpenRouter/Zai/Moonshot/Alibaba/Venice/Vercel)
     implement `ReasoningDialect`.
   - `catalog::discovery` invokes family/provider reasoning inference for
     `Anthropic` (`/v1/models`), `Gemini` (`/v1beta/models`), and bare
     `OpenAiCompatible` rows so dynamically discovered models expose valid
     thinking variants (`variants`) instead of empty lists.
   - Non-chat media/decision routes (`images`, `embeddings`, `speech`,
     `transcriptions`, `videos`, `decisions`) stay `Protocol::Unsupported` and
     never match chat substring fallbacks.
3. **Unified `CatalogPipeline`**:
   - CLI boot, background 6 h refresh, and `POST /api/model/refresh` execute one
     shared overlay sequence (`snapshot/live feed -> built-in feeds ->
     discovery -> registered overlays including antigravity and
     antigravity-acp -> user providers config`).

## Organizer, Key Rotation & Antigravity ACP Integration

1. **Unified Visibility (`key_health` & `/api/quotas`)**:
   - `HarnessTurnHook::pool_health()` surfaces isolated ACP profile states
     (profile id/label, active status, cooldown `until_ms`, failure reason,
     usage summary) into `escape-runtime::key_health` so `organizer` inspects and
     targets `antigravity-acp` profiles alongside SQLite/env keys.
   - `GET /api/quotas` and `GET /api/integration` avoid duplicate or shadowed
     `"antigravity-acp"` entries.
2. **Same-Session Rotation & Coordinator Load Balancing**:
   - `subagent` continuation (`sessionID` reuse via `continue_child`) accepts
     optional `model`, `key`, `agent`, `role`, `lane`, and `group` overrides so
     the coordinator can rotate an existing worker onto a healthier model or key
     without discarding conversation history.
   - `resolve_spawn_credential` distributes coordinator worker spawns across
     healthy keys (`balanced_healthy_key`) instead of pinning all parallel
     children onto an inherited single key, and verifies pinned credential ids
     remain active in the pool.
   - `turn/stream.rs` records `FailureKind::ModelUnavailable` into `ModelHealth`
     (keeping `KeyPool` credential cooldowns strictly separate from model
     availability).
3. **ACP Harness & Pool Hardening (`escape-antigravity`)**:
   - `session_ops` sends `AntigravityProfile::session_meta` (`{"antigravity":
     {"systemPrompt": {"append": ...}}}`), applies requested session mode on
     wire, and routes RPC-level quota/rate errors into profile cooldown
     rotation.
   - `pool` serializes profile switches with an async lock, clears stale auth
     secrets/GCP fields on profile switches, parses upstream `reset_at` hints,
     and avoids leaking `env_clear` spawns in `usage` checks (`PATH`/`TMPDIR`
     plus timeout).
