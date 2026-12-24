# 23 — Release

A release is a `vX.Y.Z` git tag plus a GitHub Release carrying multi-platform archives:
`escape-agent-<version>-linux-x86_64.tar.gz`, `escape-agent-<version>-windows-x86_64.tar.gz`,
`escape-agent-<version>-windows-x86_64.zip`, their `.sha256` sidecars, and `SHA256SUMS`.
Each archive contains the `escape-cli` server binary (`escape-agent` or `escape-agent.exe`),
the built web UI at `web/dist`, `README.md`, and `LICENSE`.

Layout inside the archive:

```
escape-agent-0.13.1-linux-x86_64/   (or escape-agent-0.13.1-windows-x86_64/)
  escape-agent                     (or escape-agent.exe)
  README.md
  LICENSE
  web/dist/…
  web/dist/index.html
```

`web/dist` sits next to the binary on purpose: the server discovers the UI
exe-relatively (`crates/escape-cli/src/paths.rs:59-80`, `web/dist/index.html`), so an
extracted archive serves the app without `--web-dist`. The flag and
`ESCAPE_WEB_DIST` (`crates/escape-cli/src/cli.rs:83-84`) still override it.

`web/dist` is git-ignored (`.gitignore:2:/web/dist`); it is built in CI, never
committed.

## CPU portability

Release binaries are baseline **x86-64-v2** (SSE4.2 + POPCNT, roughly 2009 and
newer). `.cargo/config.toml` pins `-C target-cpu=x86-64-v2` so a release built
on any host — including a Zen 4/5 machine — never picks up AVX-512. The release
workflow scans the Linux binary for `%zmm` registers and fails if AVX-512
instructions are present.

v0.3.10 shipped an AVX-512 build produced with the machine-local
`target-cpu=znver5` flag and crashed with `SIGILL` on AVX2-only CPUs; v0.3.11
fixes that.

## Triggers

Two paths, one workflow (`.github/workflows/release.yml`):

1. **Push a tag** — a `v*` tag starts `verify` → `build and publish`.
2. **Manual** — `workflow_dispatch` with a `tag` input, to re-publish a tag that
   already exists (a failed publish, a corrected runner image, deleted assets).
   The input tag must already exist in the repo.

Both paths run the same code: `verify` executes `cargo fmt --all --check`,
`cargo clippy --locked --workspace --all-targets -- -D warnings` and
`cargo test --locked --workspace`; `build` then builds the UI (`bash ui/build.sh`,
bun `1.4.4`, `bun install --frozen-lockfile --ignore-scripts`), builds
`cargo build --locked --release -p escape-cli --bin escape-agent` for Linux
(`x86_64-unknown-linux-gnu`) and Windows (`x86_64-pc-windows-gnu`, mingw-w64
linker), checks the Linux binary reports the tag version and has no
unconditional AVX-512, packages, and publishes. Windows users build the same UI
locally with `ui/build.ps1` (parity with `ui/build.sh`).

The workflow declares read-only default permissions (`permissions: contents: read`);
only the `build and publish` job is granted `contents: write`, because only that
job uploads release assets. No third-party release action is used, only the `gh`
CLI. Re-running on an existing tag does **not** delete the release: the publish
step checks `gh release view` and, when the release exists, uploads the fresh
assets with `--clobber` (`.github/workflows/release.yml:150-152`), which replaces
same-named assets and keeps the release body, notes and other assets intact. Only
a run whose tag has no release yet takes the
`gh release create --generate-notes --verify-tag` branch.

## The version-must-match rule

The tag must equal `[workspace.package] version` in `Cargo.toml` exactly, minus
the leading `v`. The workflow fails before building if they differ:

```
::error::Cargo.toml version (0.1.0) != tag (0.1.1); bump [workspace.package] version first
```

A tag like `nonsense` or `0.1.0` (no `v`) is rejected earlier by the
`^v[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$` check. Pre-release suffixes are
allowed (`v0.2.0-rc.1`), as long as the Cargo version string matches verbatim.

To release, bump the version and refresh the lockfile so CI sees it:

```sh
# edit [workspace.package] version = "0.3.8" in Cargo.toml
cargo metadata --format-version 1 > /dev/null   # refreshes Cargo.lock
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
git add Cargo.toml Cargo.lock
git commit -m "chore(release): 0.3.8"
git push origin main
```

## Tagging

```sh
git tag -a v0.3.8 -m "v0.3.8"
git push origin v0.3.8
```

The tag push triggers the workflow. Watch it with `gh run list` / `gh run watch`.
No manual asset upload; do not attach files by hand.

To re-publish without a new tag:

```sh
gh workflow run release.yml -f tag=v0.3.8
```

## Running a released build

```sh
tar xzf escape-agent-0.3.8-linux-x86_64.tar.gz
cd escape-agent-0.3.8-linux-x86_64
sha256sum -c ../escape-agent-0.3.8-linux-x86_64.tar.gz.sha256   # if the sidecar is alongside
./escape-agent serve --hostname 0.0.0.0 --port 8788
```

The server finds `web/dist` next to the binary. Auth on the HTTP surface is
HTTP Basic with user `opencode` and the `--password`/`ESCAPE_PASSWORD` value
(or the `ESCAPE_SERVER_PASSWORD` alias) from the environment
(`/etc/escape-agent.env` for the systemd deployment).

## Local systemd deployment

The host deployment runs `escape-agent.service` (unit under
`/etc/systemd/system/`, with memory drop-ins).
The unit starts:

```sh
/usr/local/bin/escape-agent serve --hostname <addr> --port 8788 \
  --web-dist /root/escape-agent/web/dist
```

with `WorkingDirectory=/root/escape-agent`, an environment file at
`/etc/escape-agent.env` (never print or commit its values), `Restart=always` and
`KillMode=control-group`. The running binary is the installed copy at
`/usr/local/bin/opencode` (`escape-agent` is a symlink to it), not the repo's
`target/release/opencode`; the UI is served from `/root/escape-agent/web/dist`.

Deployment rules:

- **Never touch the live database/WAL** under `/root/.local/share/escape-agent/`
  (the SQLite database, WAL, SHM and lock files). Deployment only replaces the
  binary and `web/dist`.
- **UI-only changes** are read from disk per request, so no restart is needed.
  Validate the candidate, keep a timestamped backup of the old directory, and swap
  directories with same-filesystem renames.
- **Binary activation requires a service restart**, and restarting
  `escape-agent.service` terminates every active session and the harness:
  `KillMode=control-group` kills the whole cgroup (shells and child processes
  included), and in-flight turns/SSE streams are lost. Never run
  `systemctl restart` inline from a shell inside that cgroup, including the inline
  restart path in `rebuild.sh`.

Safe staged swap:

```sh
# 1. Build (gates already green) and validate
bash ui/build.sh
cargo build --release -p oc-cli --bin opencode
./target/release/opencode --version

# 2. Fresh timestamped backups (do not rely on a stale opencode.prev)
ts=$(date -u +%Y%m%d-%H%M%S)
install -m 0755 /usr/local/bin/opencode "/usr/local/bin/opencode.bak-${ts}"
cp -a /root/escape-agent/web/dist "/root/escape-agent/web/dist.bak-${ts}"
sha256sum /usr/local/bin/opencode "/usr/local/bin/opencode.bak-${ts}"

# 3. Stage and validate the new binary on the same filesystem
install -m 0755 target/release/opencode /usr/local/bin/opencode.new
/usr/local/bin/opencode.new --version

# 4. Atomic binary swap; UI dir swap (same filesystem) if the UI changed
mv -f /usr/local/bin/opencode.new /usr/local/bin/opencode
```

For UI updates, validate the staged directory with
`bun ui/verify-dist.mjs --dist <dir>` and
`node ui/perf/check-dist-budget.mjs --dist <dir>`, then swap it into place beside
the timestamped backup. Keep a fresh timestamped backup for every deploy; do not
use a stale `opencode.prev` as the rollback target.

Activation and health:

- Restart only when no sessions are active. Because a restart kills the service
  cgroup, schedule it detached from that cgroup, for example:

  ```sh
  systemd-run --unit="escape-agent-deploy-${ts}" --on-active=10s \
    systemctl restart escape-agent.service
  ```

  Otherwise leave the staged binary/backups in place and hand off the exact swap
  and restart commands to the operator.
- Health check after restart: `/` returns `200` (unauthenticated static index) and
  authenticated `GET /api/info` returns `200` with the expected `version` and a new
  `pid`. Unauthenticated `/api/info` is `401`; `/api/health` is not a route.
- Rollback: move the timestamped backups back atomically
  (`/usr/local/bin/opencode.bak-<timestamp>` → `/usr/local/bin/opencode` and
  `web/dist.bak-<timestamp>` → `web/dist`), then restart via the same detached
  procedure.

P2 Safe deploy (`JobKind::Deploy`) is not configured for this repo (there is no
`.escape-agent/workspace.json` in the repo root), so local deployment uses the
manual procedure above. The legacy `opencode.service` unit (port 8787) is disabled
and must not be activated.

## Not gated

These three are pre-existing red in this checkout and are deliberately excluded
from both workflows; adding them would make every run fail for reasons
unrelated to the change under test:

| Command | Status | Reason |
|---|---|---|
| `bun run typecheck:tsc` | 445 errors | The vendored `packages/stories` workspace is absent from the checkout, so its imports cannot resolve. |
| `bun run typecheck:e2e` | 459 errors | Same missing `packages/stories` surface plus e2e typings that depend on it. |
| `bun run test:unit` | 929 pass / 1 fail | One stale assertion in `src/settings/search-results.test.ts`. |

CI (`ci.yml`, push to `main` / `pull_request`) gates exactly the commands that are green:
`cargo fmt --all --check`, the `rust` matrix (`ubuntu-latest` and blocking
`windows-latest`, each running `cargo clippy --workspace --all-targets -- -D warnings`
and `cargo test --workspace` with `--locked`), the `oc-bench idle-rss`
performance gate (Linux only), and the UI build (`bash ui/build.sh` →
`ui/verify-dist.mjs` and `ui/perf/check-dist-budget.mjs`). The release workflow's
`verify` job runs the fmt/clippy/test gates (with `--locked`), and its `build`
job runs `bash ui/build.sh`; release runs do not execute `oc-bench`.

## Operational notes

- The Windows `rust` leg (`windows-latest`) is **blocking**: unix-only APIs are
  cfg-gated and Windows-specific behavior (paths, `.cmd`/`PATHEXT` shims,
  headless spawns, installer network/profile handling) has dedicated coverage.
  The development workspace can only cross-check `x86_64-pc-windows-gnu`
  (`cargo check`/`clippy --target x86_64-pc-windows-gnu --workspace --all-targets`)
  on Linux; Windows-host runtime tests run in CI. See
  `docs/35-windows-compatibility.md`.
- Toolchain is `nightly` (`rust-toolchain.toml` and `dtolnay/rust-toolchain` with
  `toolchain: nightly` in `.github/workflows/{ci,release}.yml`); the workspace
  declares `rust-version = "1.90"` and `resolver = "3"`.
- Both workflows set `permissions:` and `concurrency:`; CI cancels superseded
  runs, releases do not (`cancel-in-progress: false`).
