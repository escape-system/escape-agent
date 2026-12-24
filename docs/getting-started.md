# Getting started

This guide starts Escape Agent 0.13.1 from source, connects a provider, and opens the web UI.

## Requirements

- Rust stable, 1.90 or newer
- Bun (web UI build)
- Git

Windows path, shell, and `.cmd` notes: [35-windows-compatibility.md](35-windows-compatibility.md).

## Build

```sh
git clone https://github.com/escape-system/escape-agent.git
cd escape-agent
bash ui/build.sh          # Windows: powershell -ExecutionPolicy Bypass -File ui/build.ps1
cargo build -p escape-cli --bin escape-agent
```

`ui/build.sh` writes `web/dist`. The server discovers that directory next to the binary, or from `--web-dist` / `ESCAPE_WEB_DIST`.

Release archives already contain the binary and `web/dist`. See [23-release.md](23-release.md).

## Serve

```sh
./target/debug/escape-agent serve --port 4096
```

Default bind is `127.0.0.1:4096`. Open `http://127.0.0.1:4096`.

Health checks:

```sh
curl -s http://127.0.0.1:4096/api/info
curl -N http://127.0.0.1:4096/api/event
```

Optional password:

```sh
./target/debug/escape-agent serve --password secret
curl -s -u escape:secret http://127.0.0.1:4096/api/info
```

Accepted Basic usernames are `escape` and `escape-agent`. `ESCAPE_SERVER_USERNAME` adds another username. `ESCAPE_PASSWORD` sets the password.

Useful flags: `--hostname`, `--directory`, `--db`, `--web-dist`, `--service`. Database default: `~/.local/share/escape-agent/escape.db` (`ESCAPE_DATA_DIR`, `ESCAPE_DB`).

## Connect a provider

Keys are stored as credentials. They never enter `escape.jsonc` or logs.

**UI.** Settings → Providers → connect the provider and paste the key.

**CLI.**

```sh
export FIREWORKS_API_KEY=...   # your key; do not commit it
./target/debug/escape-agent auth login --provider fireworks-ai --api-key "$FIREWORKS_API_KEY"
./target/debug/escape-agent auth list
```

Other common provider ids: `openai`, `anthropic`, `openrouter`, `google`. Antigravity uses OAuth (`escape-agent auth login --provider google`) or the ToS-safe ACP path (`escape-agent auth acp`). See [providers.md](providers.md) and [26-antigravity-auth.md](26-antigravity-auth.md).

## First session

1. Click **New session**.
2. Confirm the composer model. After Fireworks is connected, search `DeepSeek` and choose **DeepSeek Flash Latest**.
3. Send a prompt. The timeline streams tokens over SSE.
4. Open **Subagents** in the session header to see children.

The default primary agent is `engineer`. Complex level starts at Basic. Organizer requires Complex L4; see [user-guide.md](user-guide.md).

## Point models at Fireworks DeepSeek

Canonical config: `~/.config/escape-agent/escape.jsonc`. Project overlay: `.escape-agent/escape.jsonc`.

```jsonc
{
  "$schema": "https://escape-agent.dev/schema/config-v1.json",
  "model": "fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest",
  "small_model": "fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest",
  "subagents": {
    "default_model": "fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest"
  },
  "models": {
    "chain": ["fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest"],
    "chains": {
      "organizer": ["fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest"],
      "foreman": ["fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest"]
    }
  },
  "observer": {
    "enabled": true,
    "model": "fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest"
  }
}
```

`models.chain` reorders the picker. It does not hide models and it does not enable automatic fallback. Chat-picker visibility is `!models.hidden[ref] && providerConnected`.

Config hot-reloads. An external file edit is picked up by the watcher; `PUT /api/config/models` applies on the next turn.

## Terminal

```sh
./target/debug/escape-agent chat
./target/debug/escape-agent run "Summarize this repository in one sentence."
```

## Next

- [user-guide.md](user-guide.md) — agents, Complex L0–L4, organizer
- [providers.md](providers.md) — keys and Fireworks
- [demos.md](demos.md) — recorded UI clips
- [14-config-permissions.md](14-config-permissions.md) — full config contract
