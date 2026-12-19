<p align="center">
  <img src="assets/logo.png" alt="Escape Agent Logo" width="128" />
</p>

# Escape Agent (`escape-agent`)

[English](#english) | [Türkçe](#türkçe)

---

<a name="english"></a>
## English

### Overview
**Escape Agent** is a high-performance, asynchronous Rust server and runtime designed for autonomous agent execution, interactive code assistance, and developer workflows. Built as a wire-compatible Rust reimplementation and extension of core OpenCode server protocols, it pairs a native Rust backend with a branded, glass-themed SolidJS web client.

> **Status:** Active Developer Preview (Alpha). Core session lifecycle, tools, observer loops, the local Mission Runtime (workspace manifest, durable mission ledger, Safe deploy, Session Audit) and the job conveyor are implemented with an offline test suite (including fault-injection and incident replay tests). Unfinished features (such as Code Mode, V1 session imports and JS sidecar bridge execution) return truthful 501/503 statuses.

### Key Capabilities & Highlights
- **High-Performance Asynchronous Runtime**: Built on Tokio and Axum with zero `unsafe_code`, deterministic error handling, and crash-resilient persistence (survives process kills without state corruption).
- **Multi-Agent Orchestration & Job Conveyor**: Hierarchical subagent spawning with organizer/foreman coordination, concurrency control and the durable job conveyor belt (`escape-jobs`: timers, dependencies, merge/split/hold, self-restart, build/test lanes).
- **Resilient Tool Sandbox**: Sandboxed execution of core engineering tools (`read`, `write`, `edit`, `patch`, `glob`, `grep`, `shell`, `job`, `code_intel`) with path-aware secret guard, strict input size enforcement and output limits.
- **Protocol & Integration Support**:
  - **MCP (Model Context Protocol)**: stdio, HTTP, and OAuth client support.
  - **LSP (Language Server Protocol)**: Diagnostic integration and multi-language tool operations.
  - **Plugins**: Extensible native host interface with JavaScript sidecar bridge contracts.
- **Mission Runtime (P0–P2 shipped)**:
  - Durable event-sourced mission ledger with checkpoints, idempotent kill -9 recovery, Wait Manager/background detach, capability broker/single PDP with structured denials (`capability_not_in_profile`, `live_path_protected`), verification ledger with wrapper-aware classification and async recipes, progress-aware non-destructive observer repair, mission-aware step budget, typed compaction state and durable same-model provider retry (no automatic model fallback).
  - Workspace manifest (`.escape-agent/workspace.json`) with multi-repo roots, verification recipes, protected/live paths, services, health/restart hooks and budgets; manifest live/protected/DB paths are protected from ordinary tools (`live_path_protected`) with deploy-only writes.
  - **Safe deploy** (`JobKind::Deploy`, `POST /api/job/deploy`): staged build/copy, version/digest validation, atomic same-filesystem swap with retained backup, service hooks, health gate, post-deploy verification, rollback and boot crash recovery; live SQLite DB/WAL/SHM are never touched.
  - **Session Audit** (`GET /api/session/{sid}/audit` + UI dialog): bounded on-demand report of policy denials, verification/unverified state, background waits, observer repairs/cancellations, job lock waits, step/token/context usage, resources and deterministic threshold warnings.
  - Offline fault-injection and constructed anonymized incident replay suite (`escape-server/tests/fault_injection.rs`, `escape-testkit/fixtures/mission-runtime/`).
- **Observer & Goals**: Goal-tracking and self-healing observer loops (`escape-observer`) with progress-aware liveness and checkpoint-before-destructive repair; durable context boxes for cross-session knowledge.
- **Tailored Modern Web UI**: Adapted from OpenCode's SolidJS client with custom Escape Agent aurora/glass aesthetics, integrated SSE streaming, and Playwright verification suites.
- **Conflict-Free Storage**: Stores SQLite state in a dedicated directory (`~/.local/share/escape-agent/escape.db`), preventing database or migration collisions with upstream OpenCode.

### Workspace Architecture
The project is organized as a modular Cargo workspace:

| Crate | Purpose |
|---|---|
| [`escape-types`](crates/escape-types) | Core wire protocols, typed event payloads, deploy/audit/mission types |
| [`escape-alloc`](crates/escape-alloc) | Global allocator wrapper (`yimalloc`) |
| [`escape-store`](crates/escape-store) | SQLite persistence, migrations 0001–0021, event log, mission/deploy/audit repos |
| [`escape-config`](crates/escape-config) | Configuration discovery, JSONC parsing, layered merge, permissions, agents, workspace manifest |
| [`escape-llm`](crates/escape-llm) | Catalog, key pool and streaming providers (OpenAI, Anthropic, Gemini, Antigravity gateway) |
| [`escape-tools`](crates/escape-tools) | Sandboxed filesystem, search, patch, shell and capability parsing tools |
| [`escape-runtime`](crates/escape-runtime) | Turn loop, sessions, prompt assembly, mission ledger, capability PDP, verification, deploy executor, audit |
| [`escape-observer`](crates/escape-observer) | Expectation matching, progress-aware liveness and non-destructive repair ladder |
| [`escape-subagents`](crates/escape-subagents) | Subagent lifecycle, spawn/sibling policy, delegation hierarchy |
| [`escape-jobs`](crates/escape-jobs) | Job conveyor belt, timers/deps, merge/split/hold, deploy runner seam, budgets, self-restart |
| [`escape-mcp`](crates/escape-mcp) | Model Context Protocol client (stdio / HTTP / OAuth) |
| [`escape-lsp`](crates/escape-lsp) | Language Server supervisor, diagnostics and code intelligence |
| [`escape-plugin`](crates/escape-plugin) | Native host and JS sidecar plugin runtime |
| [`escape-antigravity`](crates/escape-antigravity) | Antigravity OAuth, multi-account pool, Cloud Code gateway and ACP control plane |
| [`escape-pty`](crates/escape-pty) | Pseudo-terminal process daemon |
| [`escape-server`](crates/escape-server) | Axum web server, HTTP routes, SSE, auth and static asset hosting |
| [`escape-cli`](crates/escape-cli) | Command-line interface and daemon supervisor (`escape-agent serve`) |
| [`escape-testkit`](crates/escape-testkit) | Offline test fixtures, fake providers, scenario harnesses and `oc-bench` |

### Documentation
Detailed architecture and interface specifications are available in the [`docs/`](docs/README.md) directory:
- [00 — Vision & Requirements](docs/00-vision.md)
- [01 — Architecture & Crate Graph](docs/01-architecture.md)
- [02 — Protocol, Envelopes & SSE](docs/02-protocol.md)
- [03 — Storage & Crash Recovery](docs/03-storage.md)
- [04 — Agent Runtime & Turn Loop](docs/04-agent-runtime.md)
- [08 — Goals & Observer Loop](docs/08-goals-observer.md)
- [13 — UI & Session Audit Panel](docs/13-ui.md)
- [14 — Config, Permissions & Workspace Manifest](docs/14-config-permissions.md)
- [15 — Performance & Budgets](docs/15-performance.md)
- [17 — Interfaces & Module Map](docs/17-interfaces.md)
- [18 — Live Implementation Status](docs/18-status.md)
- [20 — Engineering Guide](docs/20-handoff.md)
- [23 — Release & Archive Layout](docs/23-release.md)
- [33 — Job Conveyor, Foreman & Self-Restart](docs/33-jobs.md)
- [34 — Mission Runtime (P0–P2: ledger, manifest, Safe deploy, audit, fault suite)](docs/34-mission-runtime.md)
- [35 — Windows Compatibility (paths, shells, `.cmd` shims, Windows AGY installer, troubleshooting)](docs/35-windows-compatibility.md)

### Prebuilt Binaries

Ready-made builds are attached to [GitHub Releases](https://github.com/escape-system/escape-agent/releases)
as `escape-agent-<version>-<os>-<arch>.tar.gz` plus a `.sha256` checksum sidecar; see
[docs/23-release.md](docs/23-release.md) for the archive layout.

### Getting Started

#### Prerequisites
- Rust (stable toolchain, 1.90+)
- Bun (for building the web UI)

#### Building and Running the Server
```sh
# Build the workspace
cargo build

# Start the server on default port 4096
cargo run -p escape-cli --bin escape-agent -- serve --port 4096

# Test server health and event stream
curl -s http://127.0.0.1:4096/api/info
curl -N http://127.0.0.1:4096/api/event
```

To run with authentication:
```sh
cargo run -p escape-cli --bin escape-agent -- serve --password secret
curl -s -u opencode:secret http://127.0.0.1:4096/api/info
```

#### Building the Web UI
```sh
ui/build.sh          # Linux/macOS
# or ui/build.ps1    # Windows
```
The compiled UI assets are written to `web/dist` and automatically served by `escape-server`.

**Windows:** run the UI build from PowerShell with
`powershell -ExecutionPolicy Bypass -File ui/build.ps1` (requires Bun and Node on
`PATH`). It matches `ui/build.sh` (frozen lockfile, `--ignore-scripts`, copies
`ghostty-vt.wasm`, verifies `web/dist`, checks bundle budgets); `ui/build.sh`
itself needs a POSIX shell (Git Bash or WSL). Windows paths, `.cmd` shims,
proxy/TLS troubleshooting and the Windows AGY installer are documented in
[docs/35-windows-compatibility.md](docs/35-windows-compatibility.md). Release
archives include `escape-agent-<version>-windows-x86_64.zip` and `.tar.gz`.

#### Testing & Verification
```sh
# Formatting, lint and workspace tests (offline; temp dirs/SQLite, no API keys)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# UI build (checks bundle budgets and writes web/dist)
bash ui/build.sh   # Windows: powershell -ExecutionPolicy Bypass -File ui/build.ps1
# Optional UI unit/browser suites from ui/vendor/opencode/packages/app:
#   bun run test:unit
#   bun run test:browser
```
The mission-runtime fault suite runs as part of `cargo test --workspace`
(`escape-server/tests/fault_injection.rs`) and uses the constructed anonymized
fixture under `crates/escape-testkit/fixtures/mission-runtime/`.

### Release & Local Deployment

Publishing a release requires a `vX.Y.Z` tag matching `[workspace.package] version`
in `Cargo.toml` exactly (bump the version and refresh `Cargo.lock` first). Pushing
the tag triggers `.github/workflows/release.yml`, which runs the verification gates,
builds the UI and `escape-cli`, and publishes `escape-agent-<version>-linux-x86_64.tar.gz`
(plus Windows archives and checksums) with `web/dist` packaged next to the binary;
see [docs/23-release.md](docs/23-release.md) for archive layout and re-publishing.

Local release build:

```sh
bash ui/build.sh
cargo build --release -p escape-cli --bin escape-agent
```

The binary is written to `target/release/escape-agent` and the UI assets to `web/dist`
(passed to the server with `--web-dist` when not located next to the binary). The
systemd service runs the installed copy at `/usr/local/bin/opencode`.

For safe local deployment on the systemd host:
- **UI-only updates** do not require a restart: validate the new `web/dist`, keep a
  timestamped backup of the old directory, and swap the directory atomically on the
  same filesystem. (`ui/build.sh` recreates `web/dist` in place, so stage directories
  when updating a live service.)
- **Binary updates**: stage `/usr/local/bin/opencode.new`, validate `--version`, copy
  the current binary to a fresh timestamped backup
  (`/usr/local/bin/opencode.bak-<timestamp>`), then atomically `mv` the staged binary
  into place. Rollback restores the timestamped backup the same way.
- **Restarting `escape-agent.service` terminates active sessions and the harness**
  (`KillMode=control-group` also kills child processes). Never run `systemctl restart`
  inline from a session hosted by the service. Restart only when no sessions are
  active, or schedule a detached restart (`systemd-run --on-active=...`), or hand off
  the exact swap and restart commands to the operator.
- Never edit or replace the live SQLite database/WAL files under
  `~/.local/share/escape-agent/` during deployment.

### License
This project is licensed under the [MIT License](LICENSE). Portions of the web UI and wire contracts are adapted from [OpenCode](https://github.com/opencode-ai/opencode) under the MIT License.

---

<a name="türkçe"></a>
## Türkçe

### Genel Bakış
**Escape Agent**, otonom yazılım geliştirme ajanları, etkileşimli kod asistanları ve geliştirici iş akışları için tasarlanmış yüksek performanslı, asenkron bir Rust sunucusu ve çalışma zamanıdır (runtime). Temel OpenCode sunucu protokollerinin wire-uyumlu, bellek güvenli ve modüler bir Rust uygulamasıdır; koyu/cam (aurora/glass) temalı SolidJS web arayüzü ile birlikte çalışır.

> **Durum:** Geliştirici Önizlemesi (Alfa). Oturum yaşam döngüsü, araçlar, gözlemci döngüleri, yerel Mission Runtime (çalışma alanı manifesti, kalıcı görev defteri, Safe deploy, Session Audit) ve iş konveyörü çevrimdışı test paketiyle (fault-injection ve olay tekrar oynatma testleri dahil) uygulanmıştır. Henüz tamamlanmamış gelişmiş özellikler (Code Mode, V1 oturum aktarımı, JS sidecar köprüsü vb.) gerçeğe uygun 501/503 yanıtları döndürür.

### Temel Özellikler ve Yetenekler
- **Yüksek Performanslı Asenkron Mimari**: Tokio ve Axum üzerine kurulu; `unsafe_code` içermeyen, deterministik hata yönetimi sunan ve ani süreç sonlandırmalarına (`kill -9`) karşı dayanıklı kalıcılık mimarisi.
- **Çoklu Ajan Orkestrasyonu ve İş Konveyörü**: Organizer/foreman koordinasyonuyla hiyerarşik alt ajan yönetimi, eşzamanlılık kontrolü ve kalıcı iş konveyörü (`escape-jobs`: zamanlayıcılar, bağımlılıklar, birleştirme/bölme/bekletme, kendini yeniden başlatma, derleme/test kulvarları).
- **Güvenli Araç Yürütme (Tools)**: Kod okuma, yazma, akıllı düzenleme (edit/patch), dosya arama (glob/grep), kabuk, iş ve kod zekâsı araçları için yol farkındalıklı gizli bilgi koruması, boyut kotası ve güvenli yürütme.
- **Protokol ve Genişleme Desteği**:
  - **MCP (Model Context Protocol)**: stdio, HTTP ve OAuth desteği.
  - **LSP (Language Server Protocol)**: Dil sunucusu gözetimi, tanılama ve kod zekası.
  - **Eklenti (Plugin) Sistemi**: Yerel Rust arayüzü ve JavaScript yan süreç (sidecar) köprü sözleşmeleri.
- **Mission Runtime (P0–P2 uygulandı)**:
  - Olay kaynaklı kalıcı görev defteri, kontrol noktaları, `kill -9` sonrası idempotent kurtarma, Wait Manager/arka plana ayırma, yetenek aracısı/tek PDP ve yapılandırılmış ret kodları (`capability_not_in_profile`, `live_path_protected`), sarmalayıcı farkındalıklı doğrulama defteri ve asenkron tarifler, ilerleme farkındalıklı yıkıcı olmayan gözlemci onarımı, görev farkındalıklı adım bütçesi, tiplenmiş sıkıştırma durumu ve aynı modelde kalıcı sağlayıcı yeniden denemesi (otomatik model geri dönüşü yok).
  - Çalışma alanı manifesti (`.escape-agent/workspace.json`): çoklu depo kökleri, doğrulama tarifleri, korumalı/canlı yollar, servisler, sağlık/yeniden başlatma kancaları ve bütçeler; canlı/korumalı/DB yolları normal araçlara kapalıdır (`live_path_protected`), yalnızca deploy yazabilir.
  - **Safe deploy** (`JobKind::Deploy`, `POST /api/job/deploy`): aşamalı derleme/kopyalama, sürüm/özet doğrulaması, atomik takas + saklanan yedek, servis kancaları, sağlık kapısı, deploy sonrası doğrulama, geri alma ve açılışta çökme kurtarma; canlı SQLite DB/WAL/SHM dosyalarına dokunulmaz.
  - **Session Audit** (`GET /api/session/{sid}/audit` + UI penceresi): politika retleri, doğrulama/doğrulanmamış durum, arka plan beklemeleri, gözlemci onarımları/iptalleri, iş kilidi bekleme süreleri, adım/token/bağlam kullanımı, kaynaklar ve deterministik eşik uyarılarının sınırlı çevrimiçi raporu.
  - Çevrimdışı fault-injection ve yapılandırılmış anonimleştirilmiş olay tekrar oynatma paketi (`escape-server/tests/fault_injection.rs`, `escape-testkit/fixtures/mission-runtime/`).
- **Gözlemci ve Hedefler**: İlerleme farkındalıklı canlılık ve yıkıcı işlem öncesi kontrol noktası ile kendi kendini onaran gözlemci döngüsü (`escape-observer`); oturumlar arası bilgi için kalıcı bağlam kutuları.
- **Özelleştirilmiş Modern Web Arayüzü**: OpenCode SolidJS istemcisi temel alınarak hazırlanan Escape Agent aurora/cam temalı arayüz, SSE üzerinden canlı akış ve Playwright testleri.
- **Çakışmasız Veri Depolama**: Varsayılan SQLite veritabanı ayrılmış bir dizinde (`~/.local/share/escape-agent/escape.db`) saklanır; upstream OpenCode şemalarıyla çakışma yaşanmaz.

### Modüler Crate Mimarisi

| Crate | Açıklama |
|---|---|
| [`escape-types`](crates/escape-types) | Protokol veri modelleri, tiplenmiş olay yükleri, deploy/audit/mission tipleri |
| [`escape-alloc`](crates/escape-alloc) | Global ayırıcı sarmalayıcısı (`yimalloc`) |
| [`escape-store`](crates/escape-store) | SQLite kalıcılık, 0001–0021 göçleri, olay günlüğü, mission/deploy/audit depoları |
| [`escape-config`](crates/escape-config) | Konfigürasyon keşfi, JSONC, katmanlı birleştirme, izinler, ajanlar, çalışma alanı manifesti |
| [`escape-llm`](crates/escape-llm) | Katalog, anahtar havuzu ve akış sağlayıcıları (OpenAI, Anthropic, Gemini, Antigravity ağ geçidi) |
| [`escape-tools`](crates/escape-tools) | Korumalı dosya sistemi, arama, yama, kabuk ve yetenek ayrıştırma araçları |
| [`escape-runtime`](crates/escape-runtime) | Tur döngüsü, oturumlar, prompt montajı, görev defteri, yetenek PDP'si, doğrulama, deploy yürütücüsü, denetim |
| [`escape-observer`](crates/escape-observer) | Beklenti eşleme, ilerleme farkındalıklı canlılık ve yıkıcı olmayan onarım merdiveni |
| [`escape-subagents`](crates/escape-subagents) | Alt ajan yaşam döngüsü, başlatma/kardeş politikası, delegasyon hiyerarşisi |
| [`escape-jobs`](crates/escape-jobs) | İş konveyörü, zamanlayıcı/bağımlılıklar, birleştirme/bölme/bekletme, deploy çalıştırıcı arayüzü, bütçeler, kendini yeniden başlatma |
| [`escape-mcp`](crates/escape-mcp) | Model Context Protocol istemcisi (stdio / HTTP / OAuth) |
| [`escape-lsp`](crates/escape-lsp) | Dil sunucusu gözetimi, tanılama ve kod zekâsı |
| [`escape-plugin`](crates/escape-plugin) | Yerel ve JS yan süreç tabanlı eklenti çalışma zamanı |
| [`escape-antigravity`](crates/escape-antigravity) | Antigravity OAuth, çoklu hesap havuzu, Cloud Code ağ geçidi ve ACP kontrol düzlemi |
| [`escape-pty`](crates/escape-pty) | Sözde terminal (PTY) süreç yönetimi |
| [`escape-server`](crates/escape-server) | Axum HTTP sunucusu, rotalar, SSE, kimlik doğrulama ve statik varlık sunumu |
| [`escape-cli`](crates/escape-cli) | Komut satırı arayüzü ve sunucu başlatıcı (`escape-agent serve`) |
| [`escape-testkit`](crates/escape-testkit) | Çevrimdışı test araçları, sahte sağlayıcılar, senaryo koşucuları ve `oc-bench` |

### Detaylı Dokümantasyon
Mimarinin derinlemesine incelendiği teknik şartnameler [`docs/`](docs/README.md) dizininde yer almaktadır:
- [00 — Vizyon ve Gereksinimler](docs/00-vision.md)
- [01 — Mimari ve Crate Grafiği](docs/01-architecture.md)
- [02 — Protokol ve SSE Arayüzü](docs/02-protocol.md)
- [03 — Kalıcı Depolama ve Kurtarma](docs/03-storage.md)
- [04 — Ajan Çalışma Zamanı (Runtime)](docs/04-agent-runtime.md)
- [08 — Hedefler ve Gözlemci Döngüsü](docs/08-goals-observer.md)
- [13 — Arayüz ve Session Audit Paneli](docs/13-ui.md)
- [14 — Yapılandırma, İzinler ve Çalışma Alanı Manifesti](docs/14-config-permissions.md)
- [15 — Performans ve Bütçeler](docs/15-performance.md)
- [17 — Arayüzler ve Modül Haritası](docs/17-interfaces.md)
- [18 — Güncel Uygulama Durumu](docs/18-status.md)
- [20 — Mühendislik Rehberi](docs/20-handoff.md)
- [23 — Sürüm ve Arşiv Düzeni](docs/23-release.md)
- [33 — İş Konveyörü, Foreman ve Kendini Yeniden Başlatma](docs/33-jobs.md)
- [34 — Mission Runtime (P0–P2: defter, manifest, Safe deploy, audit, fault paketi)](docs/34-mission-runtime.md)
- [35 — Windows Uyumluluğu (yollar, kabuklar, `.cmd` shimları, Windows AGY kurulumu, sorun giderme)](docs/35-windows-compatibility.md)

### Hazır Derlenmiş Paketler

Hazır derlenmiş sürümler [GitHub Releases](https://github.com/escape-system/escape-agent/releases)
sayfasında `escape-agent-<sürüm>-<işletim sistemi>-<mimari>.tar.gz` (Windows için ayrıca `.zip`) ve `.sha256` sağlama toplamı
dosyasıyla yayınlanır; arşiv düzeni için [docs/23-release.md](docs/23-release.md).

### Başlarken

#### Gereksinimler
- Rust (güncel stable sürüm, 1.90+)
- Bun (Web arayüzünü derlemek için)

#### Sunucuyu Derleme ve Çalıştırma
```sh
# Projeyi derleyin
cargo build

# Sunucuyu 4096 portunda başlatın
cargo run -p escape-cli --bin escape-agent -- serve --port 4096

# Bilgi ve SSE olay akışını test edin
curl -s http://127.0.0.1:4096/api/info
curl -N http://127.0.0.1:4096/api/event
```

Parola korumalı çalıştırma:
```sh
cargo run -p escape-cli --bin escape-agent -- serve --password secret
curl -s -u opencode:secret http://127.0.0.1:4096/api/info
```

#### Web Arayüzünü Derleme
```sh
ui/build.sh          # Linux/macOS
# veya ui/build.ps1  # Windows
```
Derlenen arayüz dosyaları `web/dist` içerisine aktarılır ve `escape-server` tarafından doğrudan sunulur.

**Windows:** arayüz derlemesini PowerShell'den çalıştırın:
`powershell -ExecutionPolicy Bypass -File ui/build.ps1` (`PATH` üzerinde Bun ve
Node gerekir). Betik `ui/build.sh` ile eşdeğerdir (dondurulmuş lockfile,
`--ignore-scripts`, `ghostty-vt.wasm` kopyalama, `web/dist` doğrulaması, paket
bütçesi denetimi); `ui/build.sh` ise POSIX kabuğu (Git Bash veya WSL) gerektirir.
Windows yolları, `.cmd` shimları, proxy/TLS sorun giderme ve Windows AGY
kurulumu [docs/35-windows-compatibility.md](docs/35-windows-compatibility.md)
belgesindedir. Sürüm arşivleri `escape-agent-<sürüm>-windows-x86_64.zip` ve
`.tar.gz` dosyalarını içerir.

#### Test ve Doğrulama
```sh
# Biçimlendirme, statik analiz ve çalışma alanı testleri (çevrimdışı; geçici dizin/SQLite, API anahtarı yok)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Web arayüzü derlemesi (paket bütçelerini denetler, web/dist üretir)
bash ui/build.sh   # Windows: powershell -ExecutionPolicy Bypass -File ui/build.ps1
# İsteğe bağlı arayüz birim/tarayıcı testleri (ui/vendor/opencode/packages/app):
#   bun run test:unit
#   bun run test:browser
```
Mission-runtime fault paketi `cargo test --workspace` kapsamında çalışır
(`escape-server/tests/fault_injection.rs`) ve `crates/escape-testkit/fixtures/mission-runtime/`
altındaki yapılandırılmış anonimleştirilmiş fixture'ı kullanır.

### Sürüm ve Yerel Dağıtım

Sürüm yayınlamak için `vX.Y.Z` etiketi `Cargo.toml` içindeki
`[workspace.package] version` değeriyle tam olarak eşleşmelidir (önce sürümü artırıp
`Cargo.lock` dosyasını yenileyin). Etiketi göndermek `.github/workflows/release.yml`
iş akışını tetikler; doğrulama kapılarını çalıştırır, arayüzü ve `escape-cli` derlemesini
yapar ve `web/dist` klasörü ikili dosyanın yanında olacak şekilde
`opencode-<sürüm>-linux-x86_64.tar.gz` paketini (Windows arşivleri ve sağlama
toplamlarıyla) yayınlar; arşiv düzeni ve yeniden yayınlama için
[docs/23-release.md](docs/23-release.md).

Yerel sürüm derlemesi:

```sh
bash ui/build.sh
cargo build --release -p escape-cli --bin escape-agent
```

İkili dosya `target/release/escape-agent`, arayüz varlıkları ise `web/dist` altında
üretilir (ikili dosyanın yanında olmadığında sunucuya `--web-dist` ile verilir).
systemd servisi kurulu kopyayı, yani `/usr/local/bin/opencode` dosyasını çalıştırır.

systemd ana makinesinde güvenli yerel dağıtım için:
- **Yalnızca arayüz güncellemeleri** yeniden başlatma gerektirmez: yeni `web/dist`
  klasörünü doğrulayın, eski dizinin zaman damgalı yedeğini saklayın ve dizini aynı
  dosya sisteminde atomik olarak değiştirin. (`ui/build.sh` `web/dist` klasörünü yerinde
  yeniden oluşturur; canlı serviste güncelleme için ayrı bir dizinde hazırlayın.)
- **İkili dosya güncellemeleri**: `/usr/local/bin/opencode.new` dosyasını hazırlayın,
  `--version` ile doğrulayın, mevcut ikiliyi yeni bir zaman damgalı yedeğe
  (`/usr/local/bin/opencode.bak-<zaman>`) kopyalayın ve hazırlanan ikiliyi atomik `mv`
  ile yerine koyun. Geri alma, zaman damgalı yedeği aynı şekilde geri koyar.
- **`escape-agent.service` yeniden başlatmak etkin oturumları ve harness'i sonlandırır**
  (`KillMode=control-group` alt süreçleri de sonlandırır). Servis tarafından barındırılan
  bir oturumdan satır içi `systemctl restart` çalıştırmayın. Yalnızca etkin oturum yokken
  yeniden başlatın; ya da ayrık zamanlanmış yeniden başlatma (`systemd-run --on-active=...`)
  planlayın veya kesin takas ve yeniden başlatma komutlarını operatöre devredin.
- Dağıtım sırasında `~/.local/share/escape-agent/` altındaki canlı SQLite
  veritabanına/WAL dosyalarına asla dokunmayın veya bunları değiştirmeyin.

### Lisans
Bu proje [MIT Lisansı](LICENSE) altında lisanslanmıştır. Web arayüzü ve protokol sözleşmelerinin ilgili kısımları MIT Lisansı kapsamında [OpenCode](https://github.com/opencode-ai/opencode) projesinden uyarlanmıştır.
