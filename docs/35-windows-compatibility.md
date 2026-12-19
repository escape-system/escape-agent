# 35 — Windows Compatibility (and Windows AGY / Antigravity ACP)

This document is the contract and end-user guide for running Escape Agent on
Windows, including the Windows installer path for the official Antigravity CLI
(`agy` / `agy acp`). Windows support is additive: every fallback is gated on
`cfg!(windows)` / `#[cfg(windows)]` (or an explicit pure `windows: bool`
parameter for unit tests), and Linux/macOS behavior is unchanged.

Related docs: [14 — config & permissions](14-config-permissions.md) (path
precedence and permissions), [31 — Antigravity ACP control plane](31-antigravity-acp.md)
(installer/API detail), [23 — release](23-release.md) (archives and CI).

## 1. Verification status and CI

### CI and release workflows

- `.github/workflows/ci.yml` runs a **blocking** Rust matrix on
  `ubuntu-latest` and `windows-latest` (no `experimental` flag, no
  `continue-on-error`). Both legs run:
  - `cargo clippy --locked --workspace --all-targets -- -D warnings`
  - `cargo test --locked --workspace`
- The Linux performance gate (`oc-bench idle-rss` against a release
  `escape-cli` binary) remains Linux-only and blocking; the Windows leg does
  not run it.
- The `ui` job still runs `bash ui/build.sh` on `ubuntu-latest`.
- `.github/workflows/release.yml` already cross-builds the Windows binary
  (`x86_64-pc-windows-gnu` on `ubuntu-latest`, mingw-w64 linker) alongside
  Linux and ships `escape-agent-<version>-windows-x86_64.tar.gz` and
  `.zip` with `web/dist` beside `escape-agent.exe`.

### Verification on the development host (Linux x86_64)

No native Windows host is available in this workspace. Verification here is:

1. Host gates (Linux), per slice during implementation and re-checked for
   this document.
2. Windows-target cross-compilation (`x86_64-pc-windows-gnu`) for `check` and
   `clippy`; pure platform-parameterized unit tests run on Linux for both
   flavors.
3. UI unit tests and production build on Linux (Bun 1.4.4).

Windows runtime behavior (ConPTY, PowerShell/cmd execution, WinINET proxy read,
junction creation, `taskkill`, Windows disk probes) is executed by the blocking
`windows-latest` CI leg, not on this host. No Windows-host runtime test pass is
claimed from the Linux workspace.

| Check | Command | Result on Linux host |
|---|---|---|
| Formatting | `cargo fmt --all --check` | clean (`FMT_RC=0`) |
| Host clippy | `cargo clippy --workspace --all-targets -- -D warnings` | green per slice (workers used `--no-deps -p <crate>`); enforced workspace-wide in CI |
| Host tests | `cargo test --workspace` | green per slice (`escape-antigravity` 183 lib + 15 + 3 integration; config/llm/jobs/store/cli/runtime/server/tools/pty/testkit/observer/subagents/mcp/lsp/plugin/types suites all passed); enforced workspace-wide in CI |
| Windows-target check | `cargo check --target x86_64-pc-windows-gnu --workspace --all-targets` | green per slice |
| Windows-target clippy | `cargo clippy --target x86_64-pc-windows-gnu --workspace --all-targets -- -D warnings` | green per slice (`--no-deps` for runtime/server while other slices were mid-edit) |
| UI unit tests (changed areas) | see §5.6 | 45 pass / 0 fail (shell commands/menus), 55 pass / 0 fail (gui-plugins path/artifact/policy), 5 pass / 0 fail (existing background slice) |
| UI production build | `bun run build` in `ui/app/packages/app` | succeeds (vite build + PWA precache) |
| UI dist verification | `bun ui/verify-dist.mjs` / `ui/build.ps1` | `verify-dist` channel fixtures pass; `ui/build.ps1` is not executable on this Linux host and was verified by parity review only |
| Full UI typecheck | `bun run typecheck` in `ui/app/packages/app` | pre-existing red: 450 errors in 26 files (mostly e2e/playwright and pre-existing src errors); not caused by the Windows changes |

## 2. Path resolution contract

The precedence tables below are the frozen contract implemented by
`escape-config`, `escape-cli`, `escape-llm`, `escape-antigravity` and the
`escape-server` data helpers. Empty/whitespace `ESCAPE_*` values fall through
in `escape-config`, `escape-cli`, `escape-llm` and `escape-antigravity`.

### Global config directory

| Order | Source | Result |
|---|---|---|
| 1 | `ESCAPE_CONFIG_DIR` | exact path |
| 2 | `XDG_CONFIG_HOME` | `$XDG_CONFIG_HOME/escape-agent` |
| 3 (Windows only) | `APPDATA` | `%APPDATA%\escape-agent` |
| 4 | `HOME` | `$HOME/.config/escape-agent` |
| 5 (Windows only) | `USERPROFILE` | `%USERPROFILE%\.config\escape-agent` |
| 6 | fallback | `.escape-agent` (relative to the location/cwd) |

Linux/macOS ignore `APPDATA` and `USERPROFILE`. On Windows, `HOME` stays
**ahead of** `LOCALAPPDATA`/`USERPROFILE` so existing tests and tempdir
isolation (`HOME` set by harnesses) keep working; on a normal Windows host
without `HOME`, `%APPDATA%\escape-agent` is chosen before `%USERPROFILE%`.

Used by: `escape-config/src/discovery.rs` (`config_dir_with`),
`escape-server/src/data/config_patch.rs` (`global_dir_from`),
`escape-config/src/service/misc.rs` (`models_dir`, which also honors
`ESCAPE_CONFIG_DIR` from the load env).

### Data directory

| Order | Source | Result |
|---|---|---|
| 1 | `ESCAPE_DATA_DIR` | exact path |
| 2 | `XDG_DATA_HOME` | `$XDG_DATA_HOME/escape-agent` |
| 3 | `HOME` | `$HOME/.local/share/escape-agent` |
| 4 (Windows only) | `LOCALAPPDATA` | `%LOCALAPPDATA%\escape-agent` |
| 5 (Windows only) | `USERPROFILE` | `%USERPROFILE%\.local\share\escape-agent` |
| 6 | fallback | `<temp>/escape-agent` |

Used by: `escape-cli/src/paths.rs` (`default_db_path` = `<data>/escape.db`),
`escape-server/src/data/worktree/paths.rs`, `escape-llm/src/catalog/refresh/mod.rs`
(catalog caches), `escape-antigravity` ACP state root (see below).

The default SQLite database is `<data>/escape.db`. The ACP manager is built with
`state_dir = <data dir>` (`escape-cli/src/antigravity_cmd/acp.rs`), so managed
AGY runtime installs live under `<data>/antigravity-runtime` and isolated ACP
profiles under `<data>/providers/antigravity/<sha256(profile_id)>/`.

### State directory

| Order | Source | Result |
|---|---|---|
| 1 | `ESCAPE_STATE_DIR` | exact path |
| 2 | `XDG_STATE_HOME` | `$XDG_STATE_HOME/escape-agent` |
| 3 | `HOME` | `$HOME/.local/state/escape-agent` |
| 4 (Windows only) | `LOCALAPPDATA` | `%LOCALAPPDATA%\escape-agent\state` |
| 5 (Windows only) | `USERPROFILE` | `%USERPROFILE%\.local\state\escape-agent` |
| 6 | fallback | `<temp>/escape-state` |

Used by: `escape-cli/src/service.rs` (`state_dir_with`, public) for managed
service registration (`service.json` for channel `latest`, else
`service-<channel>.json`).

### Managed system directory

- Windows: `%ProgramData%\escape-agent` (`ProgramData` is read first, then
  `PROGRAMDATA`; if neither is set the resolver falls back to
  `C:\ProgramData` before appending `escape-agent`).
- macOS: `/Library/Application Support/escape-agent`.
- Linux: `/etc/escape-agent`.

### Antigravity crate config directory

`escape_antigravity::config::io::resolve_config_dir` resolves `antigravity.json`
/ `antigravity.jsonc` (and Antigravity account files) with one extra legacy
override:

1. `ESCAPE_CONFIG_DIR`
2. `ESCAPE_ANTIGRAVITY_CONFIG_DIR` (legacy crate override)
3. `XDG_CONFIG_HOME/escape-agent`
4. (Windows) `APPDATA/escape-agent`
5. `HOME/.config/escape-agent`
6. (Windows) `USERPROFILE/.config/escape-agent`
7. `.escape-agent`

### Home-prefix (`~\`) and env-token expansion

- `~\` (and `~/`) is accepted as a home prefix alongside `$HOME`/`${HOME}` in:
  - permission rules for `read`/`edit`/`external_directory` resources
    (`~`, `$HOME`, `~/`, `~\`, `$HOME/`, `$HOME\`),
  - `{file:...}` config substitution references (`~/` and `~\`),
  - skill roots and worktree `directory` expansion (`~`, `~/`, Windows `~\`;
    home source is `HOME` with `USERPROFILE` fallback on Windows),
  - the tools sandbox secret guard: `~`, `$HOME`, `${HOME}`, `$USERPROFILE`,
    `${USERPROFILE}`, `%USERPROFILE%` (case variants) followed by `/` or `\`.
- The tools sandbox home directory prefers `HOME`; on Windows it falls back to
  `USERPROFILE` and finally `C:\Users\user` (non-Windows keeps `/home/user`).
- `{env:VAR}` substitution in config uses the load environment over the process
  environment. `escape-mcp`'s `{env:NAME}` server-config placeholder uses an
  exact match first and an ASCII case-insensitive match on Windows, so
  `{env:PATH}` resolves Windows' `Path`.
- `escape-config` legacy migration copies `~/.config/opencode` files into the
  active global config directory. On Windows the install step removes an
  existing destination before renaming (Windows refuses rename-over-existing),
  as do live config writes, catalog cache writes, service registration and the
  ACP MCP bridge descriptor.

## 3. Shells and process execution

### Shell selection and argument contract

| Subsystem | Unix | Windows |
|---|---|---|
| Deploy executor (`escape-runtime/src/job/deploy/process.rs`) | `sh -c <command>` | `pwsh` → `powershell` → `%COMSPEC%` → `cmd.exe`. PowerShell: `-NoLogo -NoProfile -NonInteractive -Command <command>`; cmd: `/c <command>`. Git Bash is **not** selected. |
| Job command runner (`escape-runtime/src/job/runner/execute.rs`, `runner/shell.rs`) and `shell` tool (`escape-tools/src/shell`) | `$SHELL` (bash/sh/zsh/ksh) or `/bin/bash` → `/usr/bin/bash` → `/bin/zsh` → `/bin/sh`. POSIX gets `-o pipefail -c` when the shell accepts it (probed once per binary with a fixed `printf ok` command and cached), else `-c`. | `pwsh` → `powershell` → Git for Windows `bash.exe` (POSIX, same pipefail probe) → `%COMSPEC%` → `cmd.exe`. PowerShell args `-NoLogo -NoProfile -NonInteractive -Command`; cmd `/c`; POSIX `-o pipefail -c` / `-c`. |
| Server shell manager (`escape-server/src/data/shells/selection.rs`) | Configured `shell` (default `/bin/bash`) if present, else `$SHELL` → `/bin/bash` → `/usr/bin/bash` → `/bin/sh` → `/usr/bin/sh` → `sh`. | Configured `shell` (config default `pwsh`) resolved on `PATH` with `PATHEXT`; if not installed: `pwsh` → `powershell` → `%COMSPEC%` → `cmd.exe`. `kind_of` uses the file stem (`cmd` → Cmd, `pwsh`/`powershell` → PowerShell, else Posix). |
| PTY (`escape-pty/src/shell.rs`) | `$SHELL` (executable) → `bash` → `sh`. | `pwsh` → `powershell` → `%COMSPEC%` → `cmd.exe`. |

Details:

- Deploy commands are passed verbatim as one argument to the selected shell.
  Deploy hooks, verification recipes, health checks and restart commands
  written as POSIX shell (`sh`, `&&`, `$VAR`, pipes) must be rewritten in
  PowerShell or cmd syntax on Windows. The deploy executor has no Git Bash
  fallback.
- `<command>` for the shell tool and job runner is also passed as a single
  argument after the shell flags. On Windows, PowerShell/cmd quoting is the
  shell's own; the POSIX `pipefail` probe does not apply to PowerShell/cmd.
- PTY login args: `-l` is passed when the shell base name (after `\`/`/` and
  optional extension) is `bash`, `sh`, `zsh`, `dash`, `ksh`, or `fish`; so
  `C:\Program Files\Git\bin\bash.exe` gets `-l`, while `powershell.exe`,
  `pwsh.exe` and `cmd.exe` do not.
- `escape-config` default `shell`: `pwsh` on Windows, `/bin/zsh` on macOS,
  `/bin/bash` on Linux.

### Headless process spawning (`CREATE_NO_WINDOW`)

All headless children on Windows are spawned with `CREATE_NO_WINDOW`
(`0x0800_0000`) so no console window flashes. Subsystems covered:

- `escape-antigravity`: ACP runtime spawn (`acp/process.rs`), `agy --version`
  probe (`acp/discovery.rs`), `agy usage --json` (`acp/usage.rs`),
  `agy acp --login` (`acp/profile/oauth/login_process.rs`), installer Windows
  disk probe (`acp/install/channel.rs`), profile junction creation
  (`acp/profile/mcp_links.rs`), `taskkill` teardown (`acp/process.rs`), and the
  CLI OAuth browser opener (`escape-cli/src/antigravity_cmd/auth.rs`).
- `escape-tools`: `shell` tool spawn, `taskkill` tree kill, `ripwire` CLI and
  `ripwire --mcp` daemon spawns, git harden helpers, `probe_pipefail`.
- `escape-runtime`: job command runner, deploy executor, `git_probe`, and the
  shared `process_tree::kill_tree` `taskkill`.
- `escape-jobs`: PowerShell resource probes (RAM/disk).
- `escape-server`: session shell manager spawn, shell `taskkill`, VCS/worktree
  `git` spawns.
- `escape-mcp`: stdio transport spawn and `taskkill` teardown.
- `escape-lsp`: LSP spawn and `taskkill` teardown.
- `escape-plugin`: sidecar spawn and `taskkill` teardown.
- `escape-testkit`: server harness spawn and `taskkill` teardown.
- `escape-cli`: browser open (`rundll32` / `cmd.exe` fallback).

Explicit interactive PTYs (`escape-pty` / ConPTY) and the OS browser launched by
the user are not headless children and are unaffected.

### Process-tree teardown

- **Windows**: `taskkill /F /T /PID <pid>` (hidden, no console). The `escape-antigravity`
  ACP shutdown uses `taskkill /PID <pid> /T /F`; it is always forced on Windows
  (term-first is Unix-only).
- **Unix**: children are spawned in their own process group
  (`process_group(0)`); teardown sends `kill -TERM -<pgid>`, waits 500 ms, then
  `kill -KILL -<pgid>`.
- Applies to: job runner timeout/cancel, deploy hook/recipe/health timeout and
  cancellation, shell tool timeout/cancel, server shell manager kill, MCP
  stdio close/drop, LSP client terminate/EOF, plugin sidecar stop, ACP runtime
  shutdown, testkit server harness stop.
- Best-effort synchronous `Drop` paths for MCP/LSP/plugin still call
  `start_kill` only (a wrapped `.cmd` shim's `cmd.exe` child tree is torn down
  on the explicit async close/kill paths via `taskkill /T /F`).

### Windows self-restart and port hand-over

`escape-cli/src/serve.rs` implements the job-conveyor `Restart` path as:

- Under a supervisor (`INVOCATION_ID` or `NOTIFY_SOCKET` set): exit cleanly and
  let the supervisor respawn.
- Unix: `exec` the current binary with the raw OS arguments (replaces the
  process).
- Windows: spawn the same current executable with the same raw arguments using
  `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP` (`0x0000_0208`), null
  stdin/stdout/stderr, then return `Ok(())` and let the old process exit.
- If the executable cannot be resolved, the restart fails with an error rather
  than silently doing nothing.

`escape-cli/src/net.rs` `bind_with_fallback` retries the requested port up to
20 times at 50 ms (1 s total) on `AddrInUse` before scanning upward for the next
free port, covering the restart hand-over window. Port `0` binds an ephemeral
listener directly.

### Database single-writer lock

- Lock file: `<db>.lock` next to the SQLite database (`<data>/escape.db.lock` by
  default).
- Windows: opens the lock with `share_mode(0)` (no sharing). A second server
  gets OS error 32 (`ERROR_SHARING_VIOLATION`), reported as
  `StoreError::Conflict("database ... is already in use by another escape-agent server")`.
  The OS releases the handle when the process exits, so there is no stale-PID
  file to take over.
- Unix: creates the lock exclusively, writes the PID, checks liveness with
  `kill -0`, and takes over a lock left by a dead process.
- Database file permissions `0600` and other POSIX `chmod` restrictions are
  Unix-only; Windows inherits the ACLs of `%LOCALAPPDATA%` / the user profile.

## 4. `.cmd`/PATHEXT resolution and LSP file URIs

### Windows command/shim resolution (MCP stdio, LSP, plugin sidecar)

npm-installed tools (`npx`, `npm`, `bun.cmd`, `node.cmd`, language servers)
ship as `.cmd`/`.bat` scripts on Windows. `CreateProcessW` cannot execute a
batch script and does not search `PATH` for extensionless names using
`PATHEXT`. Each of `escape-mcp` (`transport/stdio/command.rs`), `escape-lsp`
(`command.rs`) and `escape-plugin` (`sidecar/command.rs`) carries the same pure
platform-agnostic helper:

- `DEFAULT_PATHEXT` = `.COM;.EXE;.BAT;.CMD`; `PATHEXT` is normalized
  (lowercase, dot-prefixed, deduplicated, default when unset/empty).
- A bare program name (no `/`, `\` or drive prefix) is searched on `PATH` in
  `PATHEXT` order; if it already has an extension only that name is probed.
  A path-qualified extensionless program tries `PATHEXT` suffixes in order.
  If nothing matches, the original program is returned and the normal spawn
  error surfaces.
- If the resolved target is an existing `.cmd`/`.bat` file, it is launched as
  `cmd.exe` (`COMSPEC` when non-empty, else `cmd.exe`) with a single raw
  command line: `/D /S /C "<quoted script path and arguments>"`. Otherwise the
  resolved target is spawned directly. Non-Windows targets are returned
  unchanged.
- Quoting mirrors Rust std's batch-argument escaping (`append_bat_arg`):
  arguments are quoted when empty, ending in `\`, or containing anything
  outside ASCII alphanumerics and `# $ * + - . / : ? @ \ _`; embedded quotes
  are doubled; backslash runs before a quote or the closing quote are escaped;
  `%` is defused with the `%%cd:~,` form so `%VAR%` is not expanded. Arguments
  containing CR/LF are rejected. Batch script paths containing `"`, `^`, `%`,
  CR/LF, ending in `\`, or non-Unicode are rejected with a clear
  spawn/transport error.
- Environment lookup in explicit server/sidecar env lists is exact-match first,
  ASCII case-insensitive on Windows. `escape-mcp` config `{env:NAME}`
  placeholders follow the same rule.
- Plugin runtime detection (`escape-plugin/src/sidecar/runtime.rs`) scans for
  `bun` then `node` with Windows suffixes `.exe`, `.cmd`, `.bat` (`.exe`
  preferred); the configured `plugin_host.command` also goes through
  `plan_launch`, so `bun.cmd`/`node.cmd` wrap through `cmd.exe /D /S /C`.
- LSP server resolution (`escape-lsp/src/config/root.rs` `resolve_executable`)
  prefers `PATHEXT` executables (`.com/.exe/.bat/.cmd`) on Windows and no
  longer accepts an extensionless POSIX shim that `CreateProcessW` cannot run;
  path-qualified extensionless names try `PATHEXT`; drive- and root-relative
  paths are recognized. Unix behavior is unchanged.
- `shell` PATH lookup (`escape-tools`), `ripwire` discovery
  (`RIPWIRE_PATH`, `$HOME/.local/bin/ripwire`, `PATH` with `ripwire<PATHEXT>`
  then bare `ripwire`, `HOME`→`USERPROFILE` fallback), PTY shell discovery and
  Antigravity `which` all honor `PATHEXT` on Windows.

### LSP `file:` URIs

`escape-lsp/src/uri.rs` parameterizes conversion by platform:

- Windows `C:\work dir\a.rs` ↔ `file:///C:/work%20dir/a.rs`; lowercase drive
  letters and percent-encoded drive colons (`C%3A`) are accepted when parsing.
- Verbatim paths (`\\?\C:\...`, `\\?\UNC\server\share\...`) are stripped to
  `file:///C:/...` and `file://server/share/...`.
- UNC paths (`\\server\share\path`) round-trip as `file://server/share/path`;
  `file:////server/share/path` also parses as a UNC path.
- Drive-less rooted URIs (`file:///workspace/a.rs`) parse to
  `\workspace\a.rs` on Windows.
- Unix: backslashes are literal filename bytes (`%5C`), no longer rewritten to
  `/`.

## 5. Platform fixes across the workspace

### 5.1 `escape-tools` — paths, globs, secret guard, ripwire

- `util/path.rs`: pure `is_absolute_for(input, windows)` classifies POSIX `/x`,
  Windows drive (`C:\x`, `C:/x`) and UNC (`\\server\share`, `//server/share`)
  as absolute; root-relative `\x` and drive-relative `C:x` are not absolute.
  `PathGlob` has a Windows flavor that normalizes `\`↔`/` in both pattern and
  candidate; non-Windows keeps backslash escape semantics. `relative_display`
  uses `/` separators and leaves cross-root targets (two Windows drives) as a
  slashed absolute path.
- `capability/paths.rs`: relative base-path stripping normalizes separators so
  a Windows backslash base matches slash-normalized candidates; tests cover
  `C:\`, `C:/`, UNC, and backslash relative globs.
- `code_map/files.rs`: `relative_to` emits forward slashes for all platforms;
  `native_index/ops_deep.rs` `looks_like_repo_path` handles Windows
  backslashes and rejects drive/UNC/absolute paths.
- Secret guard: the command-operand lexer keeps backslashes for non-escapable
  characters in unquoted and double-quoted words so paths like
  `C:\Users\u\.ssh\id_rsa` and `%USERPROFILE%\.aws\credentials` reach the
  guard; `command_basename` splits on `/` and `\` and strips
  `.exe/.cmd/.bat` case-insensitively; protected markers match backslash,
  drive/UNC and home-token paths, and globs (e.g. `**\.ssh\id_rsa`).
- `ripwire` environment: `ALLOWED_RIPWIRE_ENV_VARS` now passes the Windows
  system variables needed by a `CreateProcess`/DLL/user-profile lookup
  (`SYSTEMROOT`, `SYSTEMDRIVE`, `WINDIR`, `USERPROFILE`, `APPDATA`,
  `LOCALAPPDATA`, `TEMP`, `TMP`, `COMSPEC`, `PATHEXT`, `PROGRAMDATA`,
  `PROGRAMFILES`, `PROGRAMFILES(X86)`, `COMMONPROGRAMFILES`, `HOMEDRIVE`,
  `HOMEPATH`, `OS`, `PROCESSOR_ARCHITECTURE`, `NUMBER_OF_PROCESSORS`,
  `USERNAME`, `USERDOMAIN`, `COMPUTERNAME`, `PUBLIC`, `ALLUSERSPROFILE`)
  alongside the existing PATH/HOME/etc. allowlist; `RIPWIRE_*` overrides are
  forwarded; names match case-insensitively on Windows. Secret-looking
  variables are still stripped.
- Windows target fixes in tests: POSIX `pipefail`/`printf` suites are gated
  `#![cfg(unix)]`; the secret-env bubblewrap tests are `#[cfg(unix)]`;
  cross-platform path tests compile on both targets.

### 5.2 `escape-config` and config writes

- `settings`/`escape.jsonc` writes, legacy migration copies, service
  registration, catalog caches and the ACP MCP bridge descriptor replace files
  by removing the destination before rename on Windows. Unix keeps atomic
  rename.
- Permission `expand_home` accepts both `/` and `\` after `~`/`$HOME`.
- `{file:...}` substitution accepts `~/` and `~\`.
- `skills` roots and `{file:...}` references expand Windows home prefixes.
- Permission glob matching is case-insensitive only on Windows (see
  [14](14-config-permissions.md)).
- `escape-antigravity` `resolve_config_dir` adds the Windows `APPDATA` stage and
  keeps `ESCAPE_ANTIGRAVITY_CONFIG_DIR` as the legacy override.

### 5.3 `escape-llm`

- Catalog refresh cache directory follows the data-dir table; cache writes use
  remove-then-rename on Windows (also async path).
- Vertex ADC discovery
  (`escape-llm/src/vertex/url.rs::discover_adc_path_with`):
  `GOOGLE_APPLICATION_CREDENTIALS` always wins; otherwise
  `HOME/.config/gcloud/application_default_credentials.json`, then on Windows
  `USERPROFILE/.config/gcloud/application_default_credentials.json` and
  `%APPDATA%\gcloud\application_default_credentials.json`.

### 5.4 `escape-jobs` — resource probes

`escape-jobs/src/budget.rs` `SystemResourceProbe`:

- Unix: `/proc/meminfo` `MemAvailable` and `df -Pk` with a 2 s bound (unchanged).
- Windows: hidden `powershell.exe` (fallback `pwsh.exe`) with
  `-NoProfile -NonInteractive -Command` and a 5 s bound:
  - RAM: `(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory` (KiB
    converted to bytes with overflow check).
  - Disk: `(Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='<drive>:'").FreeSpace`
    where the drive letter comes from the probe path, else `%SystemDrive%`,
    else `C`.
  - Tolerant parsers ignore CRLF/noise lines and parse from the last numeric
    line.
- Probes run on `tokio::task::spawn_blocking` so PowerShell/`df` latency does
  not block async workers.
- If `powershell.exe`/`pwsh.exe` are unavailable or the probe fails, the sample
  is `None` and that resource check is skipped (existing "unknown sample skips
  check" semantics); it never invents a value.

### 5.5 `escape-server`, git, shells, PTY

- `data/config_patch.rs` global config dir and `data/worktree/paths.rs` data
  dir follow the tables above; worktree `expand_home` accepts `~`, `~/` and
  Windows `~\` with `HOME`→`USERPROFILE` fallback.
- Worktree path identity (`path_key`) canonicalizes, strips `\\?\` (and
  `\\?\UNC\` → `\\`), and lowercases on Windows; `display_path` and `git_path`
  strip verbatim prefixes before storing paths or invoking git.
- Session shell manager: configured shell or platform default (see §3), output
  captured to a temp file, `CREATE_NO_WINDOW` spawn and hidden `taskkill`.
- VCS and worktree `git` spawns use `CREATE_NO_WINDOW`.
- `escape-pty` shell discovery and login-arg detection handle Windows path
  separators and `.exe` suffixes; ConPTY support was already present and is
  unchanged.

### 5.6 UI (`ui/app`, `ui/build.ps1`, `ui/verify-dist.mjs`)

Changed behavior:

- `shell/commands/command.tsx`: keybind parsing treats a trailing `++` (and a
  lone `+`) as the `plus` key, so `Ctrl++` / `Ctrl+Shift++` match.
- `shell/commands/desktop-menu.ts`: Windows zoom-in accelerator is
  `Ctrl++,Ctrl+Shift++,Ctrl+=`; `shell/titlebar/windows-menu.tsx` formats menu
  accelerators via `formatKeybind`.
- `gui-plugins/src/browser/policy.ts`: guards `typeof process !== "undefined"`
  before reading `process.platform` (module is bundled into the browser
  renderer); path comparison is case-insensitive on `win32`.
- `gui-plugins/src/file/artifact-view.tsx`: absolute href detection accepts
  `C:\...` and `\...` (`/^([a-z]:)?[\\/]/i`).
- `session-ui/src/components/file-media.tsx`: binary preview title uses
  `getFilename(path)` instead of `split("/")`.
- `session-ui/src/tools/tool-renderer.tsx`: apply-patch directory label matches
  both `/` and `\`.
- `ui/build.ps1`: now matches `ui/build.sh` — runs
  `bun install --frozen-lockfile --ignore-scripts`, `bun run --filter
  "@escape/app" build`, copies `ghostty-vt.wasm` into `web/dist`, runs
  `ui/verify-dist.mjs` and `ui/perf/check-dist-budget.mjs`. Previously install
  scripts ran, `ghostty-vt.wasm` was missing (terminal unusable, dist
  verification failed), and the budget check was skipped. Because
  `ui/build.ps1` invokes `bun` and `node`, both must be on `PATH`.
- `ui/verify-dist.mjs`: favicon channel now derives from `OPENCODE_CHANNEL`
  (`beta` → `beta`, `prod` or `latest` → `prod`, anything else/absent → `dev`)
  instead of hardcoding `dev`, so beta/prod/latest builds pass verification.
  `ui/build.sh` remains POSIX-only (use Git Bash/WSL or `ui/build.ps1` on
  Windows).

Known UI gaps/notes:

- Full `bun run typecheck` is pre-existing red (450 errors in 26 files; mostly
  e2e/playwright config plus pre-existing src/test errors). The vite build
  (`bun run build`) and per-file `bun check` on changed files are clean.
- Desktop-only features (Open in app, Reveal in File Explorer, native pickers,
  browser pane, app zoom menu) depend on the desktop host bridge outside this
  repository's UI build. If the host resolves `code`/`cursor`/`zed`/
  `powershell` without `PATHEXT`/`.cmd` handling on Windows, opener entries may
  be missing or fail; the host side needs its own audit.
- Windows terminal: Ctrl+V paste and Ctrl+Shift+C copy work through DOM events;
  there is no right-click context-menu paste (UX gap versus Windows Terminal).
- A few display helpers still assume `/` (for example the line-comment mention
  `endsWith("/")`); server-relative paths are `/`-joined so this is safe for
  normal server output, but raw absolute Windows backslash tool input can hit
  edge cases.

## 6. Windows AGY (Antigravity CLI / ACP) installer pipeline

Contract summary (API details in [31](31-antigravity-acp.md)). The installer is
explicit (CLI `escape-agent auth acp install` / Settings UI / HTTP route); it
never downloads or removes executables implicitly at startup.

### 6.1 Channels, targets and fallback

1. **Official Google CLI manifest**:
   `{manifest_base}/{cli_target}.json` (default base
   `https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests`).
   JSON requires `version` (3-part numeric), `url`, `sha512` (128 hex), and the
   URL must match the official storage prefix
   `https://storage.googleapis.com/antigravity-public/antigravity-cli/<version>-<digits>/...`
   with the expected platform suffix. Windows asset format is a single
   executable (`agy.exe`); Unix is `.tar.gz` (`antigravity`).
2. **ACP Registry fallback**: if manifest fetch/parse fails, or manifest asset
   install fails and the registry points at a distinct asset, the installer
   fetches `ACP_REGISTRY_URL`
   (`https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`) and
   parses `agents[]` with id `antigravity-acp` (preferred) or legacy
   `antigravity`, `distribution.binary[<registry_target>]`, `archive`, optional
   `sha256` (64 hex), and `cmd` (default `antigravity`; `./` stripped; empty,
   `..`, or absolute paths rejected).
   - If the registry resolves to the exact same asset (URL and digests) that
     just failed on the manifest path, the original manifest error is returned
     without re-downloading.
   - If both paths fail, the error combines both:
     `official Antigravity manifest path failed: ...; ACP Registry fallback failed: ...`
     and install state becomes `Failed`.
   - Registry archive URLs must be `https://`; plain `http://` is allowed only
     for loopback mirrors/tests (`localhost`, `127.0.0.1`, `::1`).
3. **Mandatory digest**: install refuses any asset with neither `sha512` nor
   `sha256` (`refusing to install unverified ACP asset without SHA-512 or SHA-256 digest`);
   when present, digests are verified before extraction.

Target mapping (`registry_target()` re-exported from `acp::install`):

| Host os/arch | Manifest target (`cli_target`) | ACP Registry target (`registry_target`) | Official storage suffix |
|---|---|---|---|
| Windows x86_64 | `windows_amd64` | `windows-x86_64` | `windows-x64/cli_windows_x64.exe` |
| Windows aarch64 | `windows_arm64` | `windows-aarch64` | `windows-arm/cli_windows_arm64.exe` |
| Linux x86_64 | `linux_amd64` | `linux-x86_64` | `linux-x64/cli_linux_x64.tar.gz` |
| Linux x86_64 (musl) | `linux_amd64_musl` | `linux-x86_64` | `linux-x64-musl/cli_linux_x64_musl.tar.gz` |
| Linux aarch64 | `linux_arm64` | `linux-aarch64` | `linux-arm/cli_linux_arm64.tar.gz` |
| Linux aarch64 (musl) | `linux_arm64_musl` | `linux-aarch64` | `linux-arm-musl/cli_linux_arm64_musl.tar.gz` |
| macOS x86_64 | `darwin_amd64` | `darwin-x86_64` | `darwin-x64/cli_mac_x64.tar.gz` |
| macOS aarch64 | `darwin_arm64` | `darwin-aarch64` | `darwin-arm/cli_mac_arm64.tar.gz` |

`InstallerConfig.registry_url` (default `ACP_REGISTRY_URL`) lets mirrors/tests
override the registry index URL. Manifest URL validation happens before any
storage-mirror rewrite; digest verification still applies to mirrored
downloads.

### 6.2 Network client: proxy, TLS, retries, errors, mirrors

**Proxy plan** (`acp/install/proxy.rs`, pure parsers tested on every host;
WinINET read is `cfg(windows)`):

- Environment: `HTTP_PROXY`/`http_proxy`, `HTTPS_PROXY`/`https_proxy`,
  `ALL_PROXY`/`all_proxy`, and `NO_PROXY` + `no_proxy` combined. Uppercase wins
  over lowercase when both are set.
- Windows system proxy: `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet
  Settings` values `ProxyEnable` (DWORD, non-zero enables), `ProxyServer`
  (either `host:port` applying to HTTP and HTTPS, or
  `http=host:port;https=host:port;socks=...`), and `ProxyOverride` (semicolon
  or comma list, including `<local>`).
- Precedence per scheme: `http = HTTP_PROXY → ALL_PROXY → WinINET http`;
  `https = HTTPS_PROXY → ALL_PROXY → WinINET https`. Environment therefore
  overrides WinINET per scheme. Proxy values without a scheme get `http://`;
  only `http`/`https` proxies are supported. SOCKS entries from WinINET and
  unsupported schemes/invalid URLs are ignored with a warning (warnings are
  logged when the installer client is built).
- Bypass/no-proxy rules: `*` (all), `<local>` (single-label hosts without a
  dot, excluding IP literals), domain suffixes (`example.com`, `.example.com`,
  `*.example.com`), exact IPs, IPv4/IPv6 CIDR ranges, optional `:port` suffix.
  Loopback (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`) is **always
  direct** regardless of rules. `<loopback>` entries are accepted and are
  redundant.
- The client installs an explicit `reqwest::Proxy::custom` plan, i.e.
  environment proxies are supplied explicitly because adding a custom proxy
  disables reqwest's automatic proxy detection.

**TLS roots**:

- Workspace `reqwest` features include `rustls-tls` **and**
  `rustls-tls-native-roots` (`rustls-native-certs`, `openssl-probe`,
  `schannel` on Windows), so OS-native root certificates are trusted in
  addition to webpki roots.
- `SSL_CERT_FILE` (if set) is loaded as extra PEM roots via
  `reqwest::Certificate::from_pem_bundle` (multiple certificates supported).
  Missing, unreadable, empty or invalid PEM files log a warning and are ignored
  rather than aborting client construction. The variable is not stripped from
  spawned `agy` children, so it also applies there.

**Retries** (manifest/registry JSON fetch and artifact download):

- Up to 3 attempts with short backoff after failed attempts: 300 ms, then 1 s.
- Retried: connect/send/stream transport errors, truncated response
  (received bytes ≠ `Content-Length`), HTTP `408`, `429`, and `5xx`.
- Not retried: other `4xx`, redirects (`redirect::Policy::none()` treats 3xx as
  an error), JSON parse failures, filesystem write errors, and content-length
  over the archive cap.
- Every download attempt truncates/recreates the temporary file and resets the
  byte counter. Download timeout is 600 s; validation (version probe + ACP
  initialize) is 45 s.

**Error reporting**:

- Transport failures flatten the full `std::error::Error::source()` chain with
  `: ` separators (deduplicating identical messages), include the URL, and
  append the platform hint:
  `(Windows: check network connectivity, WinINET/HTTPS_PROXY proxy settings, corporate TLS interception, and SSL_CERT_FILE root certificates)`.
  They are logged at `warn` and surfaced as `AcpError::Transport`
  (the UI/API shows `ACP transport error: ...`).
- HTTP status failures include the full source chain and URL, and are logged
  at `warn`.

**Environment mirror overrides** (exported constants
`ANTIGRAVITY_CLI_MANIFEST_BASE_ENV` and `ANTIGRAVITY_CLI_STORAGE_BASE_ENV`):

- `ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE`: overrides the manifest channel base
  URL (trimmed; blank/whitespace ignored). The manifest JSON `url` is still
  validated against the official storage prefix unless the test-only
  `skip_official_url_check` flag is set.
- `ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE`: rewrites URLs that start with the
  official storage prefix
  `https://storage.googleapis.com/antigravity-public/antigravity-cli/` to the
  mirror base. The value must parse as an `http`/`https` URL (trailing `/`
  trimmed); invalid values are ignored with a warning when an official URL was
  seen. Rewriting happens **after** manifest validation and never bypasses
  digest verification. URLs that do not start with the official prefix (for
  example ACP Registry archives) are not rewritten.

### 6.3 Disk probe, extraction, validation, profile links

- Minimum free space before extraction: `MIN_INSTALL_FREE_BYTES` = 1,250 MiB
  (errors report MiB).
- Disk probe: Unix runs `df -Pk` and parses available blocks (space-safe
  parser). Windows runs a hidden `powershell.exe -NoProfile -NonInteractive
  -Command` (`DriveInfo($root).AvailableFreeSpace`) with a 15 s timeout; the
  probe path is passed through the `ESCAPE_DISK_PROBE_PATH` environment
  variable (no script interpolation). If the probe fails/returns nothing, the
  precheck is skipped (returns `None`) rather than blocking installation.
- Extraction is the existing pure-Rust zip/tar.gz/tar extraction with
  zip-slip/symlink-escape safeguards; Windows executables are single-file
  `Executable` archives.
- Validation runs `agy --version` (hidden on Windows) and an ACP `initialize`
  handshake that must report `agentInfo.name == "Antigravity ACP Server"`,
  with the managed child environment and a 45 s timeout.
- Profile config links (`~/.gemini` → isolated profile, via
  `acp/profile/mcp_links.rs`):
  - Unix: symlinks for directories and files.
  - Windows directories: try `symlink_dir` (needs Administrator or Developer
    Mode) → NTFS junction via hidden `cmd.exe /D /C mklink /J` (no admin
    required) → depth-bounded recursive copy fallback. Windows files are
    copied.
  - On Windows the sync manages copied entries: it detects unchanged copies,
    refreshes stale copies when the source changes, upgrades a copy to a
    junction/symlink when possible, and removes managed copies when the source
    disappears. Every failed link/remove/copy logs a warning rather than
    silently dropping user config. `\\?\` / `\??\` prefixes are normalized and
    Windows path comparison is case-insensitive.
  - On Unix, pre-existing non-empty real files at link paths are preserved with
    a warning.

### 6.4 Locked release trees, upgrade and uninstall

- `lock_tree_readonly` / `unlock_tree_if_exists` mark release directories and
  files read-only (`0o555` dirs / `0o444`/`0o555` files) **on Unix only**.
  Windows has no POSIX read-only directory bit; this is a documented no-op
  there. A running `agy.exe` locks itself and is handled through explicit
  errors instead of forced unlocking.
- Install/rename/remove failures on Windows add the actionable hint:
  `...; close any running Antigravity/agy process that is using the previous release, then retry`.
  This covers re-installing over the same release directory or removing a
  locked tree.
- After activating a new release, cleanup of older release directories is
  best-effort: failures log a warning and leave the old directory on disk
  (install still succeeds).
- `uninstall` removes the `releases` directory first, then `active.json`. It
  verifies that both are gone; if anything remains (for example a locked
  `agy.exe`), it leaves state `Failed` with the error (reflecting the releases still
  on disk when removal fails) and returns the error. It never reports success while
  managed files remain. `AntigravityAcpManager::uninstall_runtime` closes the
  manager's live child first (`shutdown()`), but externally started `agy.exe`
  processes still lock their own files and must be closed by the user.

### 6.5 Process behavior and environment

- `agy --version`, `agy acp`, `agy usage --json`, `agy acp --login`, installer
  probes, `taskkill` and the profile junction helper are all spawned hidden
  (`CREATE_NO_WINDOW`) on Windows.
- `usage_env` (`agy usage --json`): clears the environment and passes the
  managed child env plus `HOME` and `USERPROFILE` pointed at the isolated
  `usage-home`, plus passthrough variables:
  `PATH`, `PATHEXT`, `COMSPEC`, `SYSTEMROOT`, `SYSTEMDRIVE`, `WINDIR`,
  `HOMEDRIVE`, `HOMEPATH`, `PROGRAMDATA`, `PROGRAMFILES`, `PROGRAMFILES(X86)`,
  `USERNAME`, `PROCESSOR_ARCHITECTURE`, `NUMBER_OF_PROCESSORS`, `OS`,
  `LOCALAPPDATA`, `APPDATA`, `TMPDIR`, `TEMP`, `TMP`, `XDG_RUNTIME_DIR`.
  Ambient leaked API/cloud keys and `BROWSER` remain stripped by
  `REMOVED_ENVIRONMENT_KEYS`.
- `default_user_home` resolves `HOME` → `USERPROFILE` → `HOMEDRIVE`+`HOMEPATH`.
- `set_private_dir_perms` (`0o700`) is Unix-only; on Windows profile directories
  inherit the ACLs of `%LOCALAPPDATA%`/the configured data dir (documented
  no-op; no ACL tightening is performed).
- `SSH_CONNECTION` loopback pinning (`127.0.0.1 0 127.0.0.1 0`) for file token
  storage applies on Windows too.
- `BROWSER` suppression: Unix injects `/bin/true` for headless `--login`; on
  Windows there is no built-in no-op executable and the shell-open path
  ignores `BROWSER`, so the code only strips ambient `BROWSER` and does not
  inject an invalid POSIX path. This is a documented limitation.
- `escape-agent auth login` browser open on Windows uses hidden
  `rundll32.exe url.dll,FileProtocolHandler <url>` (argv-safe for `&` and `%`),
  falling back to hidden `cmd.exe /C start "" "<url>"` only when the URL
  contains none of `"`, `%`, CR/LF, NUL; otherwise the URL is printed for the
  user to open manually.

### 6.6 Public API additions (`escape-antigravity`)

- `InstallerConfig` gained `pub registry_url: String`
  (initialized to `ACP_REGISTRY_URL` by `InstallerConfig::new`).
- `acp::install` re-exports `registry_target` alongside the existing
  `available_disk_bytes`, `cli_target`, `host_is_musl`, `parse_acp_registry_asset`,
  `parse_cli_manifest`.
- New exported constants: `ANTIGRAVITY_CLI_MANIFEST_BASE_ENV`
  (`ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE`), `ANTIGRAVITY_CLI_STORAGE_BASE_ENV`
  (`ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE`) in addition to the existing
  `ACP_REGISTRY_URL`, `ANTIGRAVITY_CLI_MANIFEST_BASE`,
  `ANTIGRAVITY_CLI_STORAGE_PREFIX`, `MIN_INSTALL_FREE_BYTES`,
  `OFFICIAL_AGENT_NAME`.

## 7. End-user issues and troubleshooting

### 7.1 The reported Windows download failure

Reported message on Windows:

```text
ACP transport error: failed to download https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.1-5833254750781440/windows-x64/cli_windows_x64.exe: error sending request for url (...)
```

Facts and real cause:

- The URL is valid and serves the Windows x64 executable (`HTTP 200`,
  `Content-Length: 325098784`). The manifest URL
  (`.../manifests/windows_amd64.json`) is valid too; the failure is **transport**,
  not a bad URL or missing artifact.
- The old `reqwest` error `Display` showed only the top-level
  `error sending request for url (...)`; the underlying DNS/proxy/TLS/connection
  error was hidden in the source chain.
- Windows system proxy settings live in the WinINET registry
  (`HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`). The old
  installer client relied on reqwest defaults, which read proxy environment
  variables but not WinINET, so users configured only through **Windows
  Settings → Network & Internet → Proxy** had no proxy applied.
- The old TLS stack used webpki roots only, not the Windows OS certificate
  store. Corporate TLS interception (corporate root CA installed in Windows)
  therefore failed certificate verification even when the network path worked.
- The download had no retry and no fallback channel, so a transient reset or a
  proxy/TLS failure was immediately fatal.

What is fixed now:

- Transport errors surface the full source chain, URL and the Windows
  troubleshooting hint, and are logged at `warn`.
- The installer builds an explicit proxy plan merging WinINET with
  `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY` (loopback always direct).
- `reqwest` trusts native OS roots (`rustls-tls-native-roots`) and additional
  PEM roots from `SSL_CERT_FILE`.
- Manifest/registry fetches and downloads retry up to 3 attempts with backoff
  on transport errors and HTTP 408/429/5xx; truncated downloads retry cleanly.
- If the manifest path fails (fetch or download), the installer falls back to
  the ACP Registry (`antigravity-acp` id) with mandatory SHA-256/SHA-512
  verification.
- Mirror overrides exist for restrictive networks:
  `ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE` and
  `ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE` (digest verification still enforced).

User-side actions if the failure still occurs:

1. Verify basic connectivity/DNS and that a proxy is required on this network.
   If Windows Settings proxy is configured, the installer now reads WinINET; if
   you prefer explicit env vars, set `HTTPS_PROXY` (and `HTTP_PROXY` if
   needed) plus `NO_PROXY` for internal hosts. For a PAC-only/WPAD
   configuration there is no static proxy URL to read — set the explicit proxy
   env vars.
2. For corporate TLS interception, export the corporate root CA as PEM and set
   `SSL_CERT_FILE=C:\path\to\corp-root.pem` before starting `escape-agent`
   (or run `escape-agent auth acp install` from that environment). The
   installer client and spawned `agy` children inherit it.
3. Retry the install; transient resets are retried automatically, and the
   ACP Registry fallback is attempted if the Google manifest path fails.
4. Re-run with warnings visible: server logs go to **stderr** (default `info`
   for `serve`/`service`, `warn` for CLI commands; override with
   `RUST_LOG=debug`). There is no file-based server log sink. The per-profile
   `agy acp` child log is `<data dir>/providers/antigravity/<sha256(profile)>/antigravity-acp/acp.log`.
5. Check where your data/config live (see §2): by default Windows uses
   `%LOCALAPPDATA%\escape-agent` for data (the `antigravity-runtime` releases
   and ACP profiles live there) unless `ESCAPE_DATA_DIR`, `XDG_DATA_HOME`,
   `HOME` or `USERPROFILE` resolve elsewhere; config is
   `%APPDATA%\escape-agent` unless `ESCAPE_CONFIG_DIR`, `XDG_CONFIG_HOME` or
   `HOME` resolve elsewhere. A leftover partial `staging-*` directory under
   `<data>/antigravity-runtime/releases/` is safe to inspect/remove when no
   `agy`/`escape-agent` process is running.
6. If a firewall/antivirus blocks or scans the ~325 MB executable download,
   allow `escape-agent`/`powershell.exe` outbound HTTPS to
   `storage.googleapis.com`, `antigravity-cli-auto-updater-974169037036.us-central1.run.app`
   and `cdn.agentclientprotocol.com`, or use the mirror env overrides.

### 7.2 Other end-user issues and fixes

| Area | Symptom (before) | Status / fix |
|---|---|---|
| npm tools / MCP stdio | MCP server configured as `npx ...` / `npm ...` failed to spawn on Windows (`CreateProcessW` cannot run `.cmd`) | Fixed: PATH+`PATHEXT` resolution and `cmd.exe /D /S /C` wrapping with Rust-std-style quoting; unsafe script paths/args rejected clearly. Same for LSP servers and plugin sidecars (`bun.cmd`/`node.cmd`). |
| Console windows | Headless `git`, `taskkill`, `agy --version`, probes, shell manager and job commands popped console windows | Fixed: `CREATE_NO_WINDOW` on all headless spawns listed in §3. |
| Paths / config dirs | Config/data/state fell back to temp or `~/` POSIX paths on Windows | Fixed per §2; `HOME` before `LOCALAPPDATA` preserves test isolation; `~\` accepted. |
| Config write / migrate | Rename-over-existing failed on Windows | Fixed: remove-then-rename on Windows for config/cache/registration/bridge/migration; Unix atomic rename unchanged. |
| Self-restart (`job restart`) | Previously a silent no-op on Windows (Unix-only `exec`) | Fixed: detached spawn with `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`, null stdio, same args, plus 1 s `AddrInUse` retry to reclaim the port. |
| Deploy hooks / recipes / health gates | Hardcoded `sh -c` failed on Windows | Fixed by platform shell selection (`pwsh` → `powershell` → `%COMSPEC%` → `cmd.exe`), hidden spawn, process-tree kill on timeout/cancel. **POSIX hook/recipe text must be rewritten for PowerShell/cmd on Windows**; Git Bash is not selected. |
| Job budget probes | `df -Pk` and `/proc/meminfo` are Unix-only | Fixed with hidden PowerShell CIM probes (`powershell.exe` → `pwsh.exe`, 5 s); requires PowerShell on `PATH`; failures skip the corresponding resource check. |
| ACP CLI/usage/version flash | `agy --version`, `agy usage --json`, `agy acp --login` opened console windows | Fixed: `CREATE_NO_WINDOW`. |
| Locked `agy.exe` release | Upgrade/uninstall failed with obscure IO errors; old uninstall could mask failure | Installing over the same release, removing a locked tree and uninstall now return actionable "close any running Antigravity/agy process..." errors; uninstall verifies leftovers and leaves state `Failed` instead of fake success; stale old-release cleanup warns. |
| Read-only release lock | `lock_tree_readonly` is a Unix no-op on Windows | Known limitation: concurrent upgrade/uninstall while `agy.exe` is running is not forced; close the process first. |
| Windows profile links | `symlink_dir` required admin/Developer Mode; copied config never refreshed | Fixed: symlink → NTFS junction (`mklink /J`, no admin) → recursive copy; copies refresh/upgrade and are removed when the source disappears; failures warn. |
| `BROWSER` headless suppression | Unix uses `/bin/true`; Windows has no equivalent no-op | Known limitation: ambient `BROWSER` is stripped, no `/bin/true` is injected; shell-open ignores `BROWSER`. |
| Disk-space probe | Windows skipped the ≥ 1.25 GiB precheck | Fixed: hidden PowerShell `DriveInfo` probe (15 s timeout); probe failure skips the precheck. |
| `ripwire` on Windows | Only looked for bare `ripwire`, stripped Windows system env vars, flashed console windows | Fixed: `PATHEXT` candidate list, `HOME`→`USERPROFILE`, Windows system env allowlist (case-insensitive names, secrets still blocked), hidden spawns. |
| Secret guard Windows paths | Backslash paths could evade shell operand guard; `.exe/.cmd/.bat` basenames not stripped | Fixed: lexer preserves backslashes, command basename splits on `\` and strips extensions, protected markers match backslash/drive/UNC/home-token paths. |
| LSP `file:` URIs | Windows drive/UNC/verbatim paths round-trip issues | Fixed per §4. |
| Git / worktree paths | `\\?\` verbatim and case differences defeated path comparison | Fixed: canonical key strips verbatim prefix and lowercases on Windows; git receives prefix-stripped paths. |
| UI build on Windows | `ui/build.ps1` ran install scripts, missed `ghostty-vt.wasm`, failed dist verify and skipped budget check | Fixed to match `ui/build.sh`; requires Bun and Node on `PATH`. Not executed on the Linux host (no PowerShell). |
| UI dist channel verification | `verify-dist.mjs` hardcoded `icons/dev`, so beta/prod/latest builds failed | Fixed: favicon channel follows `OPENCODE_CHANNEL` (`latest`→`prod`). |
| UI zoom / keybinds | `Ctrl++` never matched; Windows menu accelerator display broken | Fixed in keybind parser + desktop/windows menu; unit-tested (live Windows desktop not validated here). |
| UI path display | Binary preview title split on `/`; apply-patch directory label only `/`; absolute href detection missed `C:\` | Fixed; browser policy now safe when `process` is undefined and compares case-insensitively on win32. |
| UI typecheck | `bun run typecheck` fails (pre-existing, unrelated) | Known: 450 pre-existing errors; vite build and changed-file checks pass. Do not gate CI on the full typecheck until fixed. |
| Desktop openers | "Open in app"/Reveal/native pickers rely on the desktop host resolving `code`/`cursor`/`zed`/`powershell` | Known risk: host must honor `PATHEXT`/`.cmd` on Windows; audited only inside this repo's UI. |
| Terminal right-click paste | No context-menu paste on Windows | Known UX gap: use Ctrl+V; Ctrl+Shift+C copies. |
| CRLF / PowerShell output | Windows text uses CRLF; PowerShell probes may print warnings/banners | Parsers are CRLF/noise tolerant; PowerShell probes use `-NoProfile -NonInteractive -Command`; `cmd /c` output is passed through unchanged. Scripts should expect CRLF when reading command output. |
| POSIX-only test suites | Shell/pipeline/flock/symlink tests cannot run on Windows | Gated with `#![cfg(unix)]` / `#[cfg(unix)]`; Windows CI loses that specific POSIX coverage by design (no shared POSIX pipefail semantics). |
| No native Windows host here | Windows runtime paths are cross-compiled, not executed, on this Linux workspace | Known verification limitation; the blocking `windows-latest` CI leg executes the Windows tests and clippy. |

### 7.3 Known limitations (summary)

- No native Windows host verification in this workspace; only
  `x86_64-pc-windows-gnu` cross-compile check/clippy plus platform-parameterized
  pure tests on Linux. Windows-host runtime tests run in CI (`windows-latest`).
- Deploy hooks/recipes/health checks use PowerShell/cmd on Windows; POSIX shell
  text must be rewritten (Git Bash is not selected by the deploy executor).
- `escape-jobs` disk/RAM probes and the AGY installer disk probe require
  `powershell.exe` (the installer) or `powershell.exe`/`pwsh.exe` (jobs); if
  absent, probes return unknown and the corresponding budget/disk check is
  skipped.
- `lock_tree_readonly`/`unlock_tree_if_exists` are no-ops on Windows; a running
  `agy.exe` locks its files and must be closed before re-installing over the
  same release or uninstalling.
- `BROWSER` suppression on Windows relies on ambient stripping; no `/bin/true`
  equivalent is injected.
- ACP Registry archive URLs are HTTPS-only except loopback `http://`
  (`localhost`, `127.0.0.1`, `::1`), which exists for local mirrors and offline
  tests; digest verification stays mandatory.
- POSIX-only test suites are gated out on Windows, so pipeline/pipefail,
  `flock`, Linux symlink and `/bin/sh` behavior is covered on Unix only.
- Full UI `typecheck` is pre-existing red; only vite build and per-file checks
  are green.
- `escape-config` server-side config/worktree directory helpers do not trim or
  ignore empty env overrides the way the core resolvers do; do not set
  `ESCAPE_CONFIG_DIR`/`ESCAPE_DATA_DIR` to empty strings.
