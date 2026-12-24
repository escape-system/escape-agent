# Providers and models

Escape Agent talks to catalog providers through `escape-llm`. A session always runs the resolved model. Automatic model fallback is disabled.

## Credentials

- Store keys in the UI (**Settings → Providers**) or with `escape-agent auth login --provider <id> --api-key <key>`.
- List with `escape-agent auth list`.
- Key material stays in SQLite (`credential` rows). It never enters `escape.jsonc` or a log line.
- A provider may hold several keys. The primary pointer is durable (`credential.active`). Per-key cooldowns are in-memory and reset on restart.
- Rotation happens on the **same** model. A 429/quota event does not switch the session to another model.

Contract: [27-key-pool.md](27-key-pool.md).

## Model policy

Resolution for a turn uses the session/agent model. Subagent spawns:

1. Explicit `model` on the `subagent` call — that reference only; failure is loud.
2. Otherwise `agents.<id>.model` → `subagents.agents.<id>.model` → (organizer only) `models.chains.organizer[0]` → `subagents.default_model` → parent model.

`models.chain` / `models.chains.<role>` / `models.fallback` remain in config and in `PUT /api/config/models` for the Models UI. They are a preference order for roles that still consult a chain (for example observer/scribe). They are not a visibility filter and they do not hop models after a failure.

Chat-picker visibility: `!models.hidden[ref] && providerConnected`. Favorites and the chain only reorder rows. `models.notes[ref]` is the editable note.

`PUT /api/config/models` applies on the next spawn or turn. An external edit of the config file is picked up by the watcher.

## Fireworks AI

Provider id: `fireworks-ai`. Escape Agent calls `api.fireworks.ai` (or `us.api.fireworks.ai` when `providers.fireworks-ai.settings.region` is `"us"`).

Connect:

```sh
escape-agent auth login --provider fireworks-ai --api-key "$FIREWORKS_API_KEY"
```

Demo model used in the README clips:

```
fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest
```

Display name in the picker: **DeepSeek Flash Latest**. The catalog also exposes DeepSeek Chat, Pro Latest, V3/V4 variants, and `fireworks-ai/auto` (Nexus Auto) with effort variants.

Fireworks routes send `x-fireworks-session-id` and `x-session-affinity`. Served-model and trace headers land in `native.routing` when present. Account verification: `GET /api/provider/fireworks/account`. Signals: `POST /api/provider/fireworks/signals`. Neither route returns key material.

Optional `providers.fireworks-ai.settings.forwardProviderKeys` forwards Anthropic/OpenAI keys on Fireworks requests. Explicit request headers win. Secrets are not logged.

Protocol notes: [02-protocol.md](02-protocol.md). Registry: [32-modular-provider-registry.md](32-modular-provider-registry.md).

## Other providers

OpenAI, Anthropic, Gemini, OpenRouter, and OpenCode Zen (`opencode` / `opencode-go`) remain supported as inference providers. Antigravity uses a multi-account pool ([26](26-antigravity-auth.md)) or the official ACP runtime ([31](31-antigravity-acp.md)).

## Example overlay

See the Fireworks block in [getting-started.md](getting-started.md). Keep the API key out of that file.
