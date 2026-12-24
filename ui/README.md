# UI build

The web app lives in [`app`](app) (`@escape/app`, SolidJS + Vite/Rolldown). The build script installs from the committed lockfile, builds the app, copies the result to `../web/dist`, and verifies the dist.

## Requirements

- Bun (the workspace lockfile is `app/bun.lock`). Node alone is not enough.
- No sibling OpenCode checkout is required. `ESCAPE_UI_DIR` can point at another already-prepared app tree.

## Run

```sh
./build.sh          # macOS / Linux / Git Bash
./build.ps1         # Windows PowerShell
```

Output: `../web/dist` (gitignored). `escape-server` serves it from disk. Replacing `web/dist` takes effect without a Rust rebuild.

`build.sh` runs `bun install --frozen-lockfile --ignore-scripts`, builds `@escape/app`, copies `ghostty-vt.wasm`, verifies `web/dist`, and checks bundle budgets.

## Source layout

```
app/                 # Escape Agent web workspace (@escape/*)
app/packages/app     # session UI, settings, composer
build.sh / build.ps1
verify-dist.mjs
patches/             # historical provenance; the live tree is ui/app
```

Edit `app/packages/app` for session UI, settings, and composer behavior. See [docs/13-ui.md](../docs/13-ui.md).

## Endpoints the UI consumes

| Panel | Route |
|---|---|
| Subagent tree | `GET /api/experimental/subagent/tree?sessionID=` |
| Session flags | `GET`/`PUT /api/session/{sid}/flags` |
| Session audit | `GET /api/session/{sid}/audit` |
| Observer | `GET /api/experimental/observer` |
| Goal chip | `GET /api/experimental/goal?sessionID=` |
| Jobs / lanes | job conveyor and lane routes |
| Models control plane | `GET /api/models/registry`, `PUT /api/config/models` |
| Quotas | `GET /api/quotas` |

Unavailable routes render an inline unavailable state. They do not invent placeholder data.

## Current state

Do not commit `web/dist`. If Bun is missing, the build scripts exit before touching `dist`.
