<p align="center">
  <img src="assets/logo.png" alt="Escape Agent Logo" width="128" />
</p>

# Escape Agent

[English](#english) | [Türkçe](#türkçe)

Escape Agent is a local coding-agent server: one Rust binary (`escape-agent`), a SolidJS web client, and a durable session runtime. Version **0.13.1**.

---

<a name="english"></a>
## English

### What it is

`escape-agent serve` hosts the HTTP/SSE API and the web UI on one origin. A session is a durable actor: prompts, tool calls, subagents, jobs, and observer repairs survive process restarts. Provider keys live in SQLite, never in the config document or a log line.

The default primary agent is `engineer`. Subagents include `general`, `explore`, `ui`, and `docs`. At Complex Level 4 the session can open an `organizer` coordinator. `foreman` supervises the job conveyor. Automatic model fallback is off; a provider may rotate backup keys on the **same** model.

### Live demos

These clips were recorded against Escape Agent 0.13.1 with Fireworks AI **DeepSeek Flash Latest** (`fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest`). Each MP4 is also linked under the poster.

**Home and model picker** — composer, Fireworks model, DeepSeek search.

[![Home and model picker](docs/demo/01-home-and-models.png)](docs/demo/01-home-and-models.mp4)

<video controls muted playsinline poster="docs/demo/01-home-and-models.png" src="docs/demo/01-home-and-models.mp4" width="900"></video>

**Live LLM turn** — a real provider request that returns `Escape Agent is ready.`

[![Live LLM turn](docs/demo/02-live-llm-turn.png)](docs/demo/02-live-llm-turn.mp4)

<video controls muted playsinline poster="docs/demo/02-live-llm-turn.png" src="docs/demo/02-live-llm-turn.mp4" width="900"></video>

**Agent and execution mode** — switch Engineer / Architect / Review, then Basic, Complex L2, and Complex L4.

[![Agent and execution mode](docs/demo/03-agent-and-modes.png)](docs/demo/03-agent-and-modes.mp4)

<video controls muted playsinline poster="docs/demo/03-agent-and-modes.png" src="docs/demo/03-agent-and-modes.mp4" width="900"></video>

**Explore subagent** — the parent asks `explore` to list `crates/`; the Subagents drawer shows the child result.

[![Explore subagent](docs/demo/04-explore-subagent.png)](docs/demo/04-explore-subagent.mp4)

<video controls muted playsinline poster="docs/demo/04-explore-subagent.png" src="docs/demo/04-explore-subagent.mp4" width="900"></video>

**Organizer at Complex L4** — organizer spawns an `explore` worker and reports the crate survey.

[![Organizer coordinator](docs/demo/05-organizer.png)](docs/demo/05-organizer.mp4)

<video controls muted playsinline poster="docs/demo/05-organizer.png" src="docs/demo/05-organizer.mp4" width="900"></video>

**Foreman and the job belt** — Complex L1 enables foreman; it inspects the conveyor, then Automations shows Conveyor jobs.

[![Foreman and conveyor](docs/demo/06-foreman.png)](docs/demo/06-foreman.mp4)

<video controls muted playsinline poster="docs/demo/06-foreman.png" src="docs/demo/06-foreman.mp4" width="900"></video>

**Settings** — Providers, Models (including Organizer model), Observer, and Subagents.

[![Settings](docs/demo/07-settings.png)](docs/demo/07-settings.mp4)

<video controls muted playsinline poster="docs/demo/07-settings.png" src="docs/demo/07-settings.mp4" width="900"></video>

How to re-record: [docs/demos.md](docs/demos.md).

### Capabilities

- **Session runtime.** Turn loop, prompt assembly, compaction, durable same-model provider retry, and crash recovery after `kill -9`.
- **Tools.** `read`, `write`, `edit`, `patch`, `glob`, `grep`, `shell`, `job`, `code_intel`, with a path-aware secret guard.
- **Subagents and coordinators.** Spawn tree, sibling messaging policy, `organizer` (Complex L4), `foreman` (job conveyor), `heavy` (whole-file reads).
- **Mission runtime.** Durable mission ledger, workspace manifest (`.escape-agent/workspace.json`), Safe deploy (`JobKind::Deploy`), Session Audit (`GET /api/session/{sid}/audit`).
- **Job conveyor.** Timers, dependencies, merge/split/hold, build/test lanes, self-restart.
- **Observer and goals.** Progress-aware liveness and non-destructive repair.
- **Integrations.** MCP (stdio / HTTP / OAuth), LSP, native plugins, Antigravity OAuth and ACP.
- **Config.** Canonical file `~/.config/escape-agent/escape.jsonc` (project overlay `.escape-agent/`). Hot reload without a restart.
- **Storage.** SQLite at `~/.local/share/escape-agent/escape.db`.

Unfinished surfaces (Code Mode, V1 session import, JS sidecar execution) return truthful 501/503 responses.

### Quick start

Requirements: Rust 1.90+, Bun (UI build).

```sh
git clone https://github.com/escape-system/escape-agent.git
cd escape-agent
bash ui/build.sh
cargo build -p escape-cli --bin escape-agent
./target/debug/escape-agent serve --port 4096
```

Open `http://127.0.0.1:4096`. Connect a provider in **Settings → Providers**, or:

```sh
./target/debug/escape-agent auth login --provider fireworks-ai --api-key "$FIREWORKS_API_KEY"
```

Then pick a model such as `fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest`.

Password-protected serve:

```sh
./target/debug/escape-agent serve --password secret
curl -s -u escape:secret http://127.0.0.1:4096/api/info
```

Windows UI build: `powershell -ExecutionPolicy Bypass -File ui/build.ps1`. Details: [docs/getting-started.md](docs/getting-started.md), [docs/35-windows-compatibility.md](docs/35-windows-compatibility.md).

Prebuilt archives: [GitHub Releases](https://github.com/escape-system/escape-agent/releases). Layout: [docs/23-release.md](docs/23-release.md).

### Workspace

| Crate | Role |
|---|---|
| `escape-types` | Wire model, typed events, deploy/audit/mission types |
| `escape-alloc` | Global allocator wrapper |
| `escape-store` | SQLite, migrations, event log |
| `escape-config` | Discovery, JSONC, permissions, agents, workspace manifest |
| `escape-llm` | Catalog, key pool, streaming providers |
| `escape-tools` | Filesystem, search, patch, shell |
| `escape-runtime` | Sessions, turn loop, mission ledger, deploy, audit |
| `escape-observer` | Expectations, goals, repair |
| `escape-subagents` | Spawn policy, siblings, model resolution |
| `escape-jobs` | Job conveyor, lanes, deploy runner |
| `escape-mcp` / `escape-lsp` / `escape-plugin` | MCP, LSP, plugins |
| `escape-antigravity` | Antigravity OAuth, account pool, ACP |
| `escape-pty` | Pseudo-terminal daemon |
| `escape-server` | Axum routes, SSE, auth, static UI |
| `escape-cli` | `escape-agent` binary |
| `escape-testkit` | Offline fixtures and harness |

### Documentation

Start at [docs/README.md](docs/README.md).

| Guide | Contents |
|---|---|
| [Getting started](docs/getting-started.md) | Build, serve, connect Fireworks / DeepSeek |
| [User guide](docs/user-guide.md) | Agents, Complex L0–L4, organizer, foreman, audit, deploy |
| [Providers](docs/providers.md) | Keys, rotation, Fireworks, model policy |
| [Demos](docs/demos.md) | Playwright recording of the clips above |
| [Architecture](docs/01-architecture.md) | Crate graph and data flow |
| [Subagents](docs/05-subagents.md) | Organizer, spawn policy, model resolution |
| [Jobs](docs/33-jobs.md) | Conveyor, foreman, self-restart |
| [Mission runtime](docs/34-mission-runtime.md) | Ledger, Safe deploy, Session Audit |
| [Status](docs/18-status.md) | Implementation snapshot |

### Tests

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash ui/build.sh
```

Tests are offline: temp directories, temp SQLite, fake HTTP/LSP/MCP servers, no API keys.

### License

[MIT](LICENSE). Portions of the web UI and wire contracts are adapted from [OpenCode](https://github.com/opencode-ai/opencode) under the MIT License.

---

<a name="türkçe"></a>
## Türkçe

### Nedir

`escape-agent serve`, HTTP/SSE API’sini ve web arayüzünü aynı origin üzerinde sunar. Oturum kalıcı bir aktördür: istemler, araç çağrıları, alt ajanlar, işler ve gözlemci onarımları süreç yeniden başlasa da durur. Sağlayıcı anahtarları SQLite’ta tutulur; yapılandırma belgesine veya log satırına yazılmaz.

Varsayılan birincil ajan `engineer`’dır. Alt ajanlar arasında `general`, `explore`, `ui` ve `docs` vardır. Complex Level 4’te oturum bir `organizer` koordinatörü açabilir. `foreman` iş konveyörünü yönetir. Otomatik model geri dönüşü kapalıdır; bir sağlayıcı yedek anahtarları **aynı** model üzerinde döndürebilir.

### Canlı demolar

Klipler Escape Agent 0.13.1 üzerinde Fireworks AI **DeepSeek Flash Latest** (`fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest`) ile kaydedildi. Her MP4, afiş görselinin altında da bağlıdır.

**Ana sayfa ve model seçici** — besteci, Fireworks modeli, DeepSeek araması.

[![Ana sayfa ve model seçici](docs/demo/01-home-and-models.png)](docs/demo/01-home-and-models.mp4)

<video controls muted playsinline poster="docs/demo/01-home-and-models.png" src="docs/demo/01-home-and-models.mp4" width="900"></video>

**Canlı LLM turu** — gerçek sağlayıcı isteği; yanıt `Escape Agent is ready.`

[![Canlı LLM turu](docs/demo/02-live-llm-turn.png)](docs/demo/02-live-llm-turn.mp4)

<video controls muted playsinline poster="docs/demo/02-live-llm-turn.png" src="docs/demo/02-live-llm-turn.mp4" width="900"></video>

**Ajan ve çalışma modu** — Engineer / Architect / Review geçişi; ardından Basic, Complex L2 ve Complex L4.

[![Ajan ve çalışma modu](docs/demo/03-agent-and-modes.png)](docs/demo/03-agent-and-modes.mp4)

<video controls muted playsinline poster="docs/demo/03-agent-and-modes.png" src="docs/demo/03-agent-and-modes.mp4" width="900"></video>

**Explore alt ajanı** — üst oturum `explore` ile `crates/` listelenir; Subagents çekmecesi çocuk sonucu gösterir.

[![Explore alt ajanı](docs/demo/04-explore-subagent.png)](docs/demo/04-explore-subagent.mp4)

<video controls muted playsinline poster="docs/demo/04-explore-subagent.png" src="docs/demo/04-explore-subagent.mp4" width="900"></video>

**Complex L4’te organizer** — organizer bir `explore` işçisi başlatır ve crate taramasını raporlar.

[![Organizer koordinatörü](docs/demo/05-organizer.png)](docs/demo/05-organizer.mp4)

<video controls muted playsinline poster="docs/demo/05-organizer.png" src="docs/demo/05-organizer.mp4" width="900"></video>

**Foreman ve iş bandı** — Complex L1 foreman’ı açar; foreman konveyörü inceler, Automations ise Conveyor jobs görünümünü gösterir.

[![Foreman ve konveyör](docs/demo/06-foreman.png)](docs/demo/06-foreman.mp4)

<video controls muted playsinline poster="docs/demo/06-foreman.png" src="docs/demo/06-foreman.mp4" width="900"></video>

**Ayarlar** — Providers, Models (Organizer model dahil), Observer ve Subagents.

[![Ayarlar](docs/demo/07-settings.png)](docs/demo/07-settings.mp4)

<video controls muted playsinline poster="docs/demo/07-settings.png" src="docs/demo/07-settings.mp4" width="900"></video>

Yeniden kayıt: [docs/demos.md](docs/demos.md).

### Yetenekler

- **Oturum çalışma zamanı.** Tur döngüsü, istem montajı, sıkıştırma, aynı modelde kalıcı sağlayıcı yeniden denemesi ve `kill -9` sonrası kurtarma.
- **Araçlar.** `read`, `write`, `edit`, `patch`, `glob`, `grep`, `shell`, `job`, `code_intel`; yol farkındalıklı gizli bilgi koruması.
- **Alt ajanlar ve koordinatörler.** Başlatma ağacı, kardeş mesajlaşma politikası, `organizer` (Complex L4), `foreman` (iş konveyörü), `heavy` (tam dosya okuma).
- **Mission runtime.** Kalıcı görev defteri, çalışma alanı manifesti (`.escape-agent/workspace.json`), Safe deploy (`JobKind::Deploy`), Session Audit (`GET /api/session/{sid}/audit`).
- **İş konveyörü.** Zamanlayıcılar, bağımlılıklar, birleştirme/bölme/bekletme, derleme/test kulvarları, kendini yeniden başlatma.
- **Gözlemci ve hedefler.** İlerleme farkındalıklı canlılık ve yıkıcı olmayan onarım.
- **Entegrasyonlar.** MCP (stdio / HTTP / OAuth), LSP, yerel eklentiler, Antigravity OAuth ve ACP.
- **Yapılandırma.** Kanonik dosya `~/.config/escape-agent/escape.jsonc` (proje katmanı `.escape-agent/`). Yeniden başlatmadan sıcak yükleme.
- **Depolama.** SQLite: `~/.local/share/escape-agent/escape.db`.

Tamamlanmamış yüzeyler (Code Mode, V1 oturum aktarımı, JS sidecar yürütmesi) gerçeğe uygun 501/503 yanıtı döner.

### Hızlı başlangıç

Gereksinimler: Rust 1.90+, Bun (arayüz derlemesi).

```sh
git clone https://github.com/escape-system/escape-agent.git
cd escape-agent
bash ui/build.sh
cargo build -p escape-cli --bin escape-agent
./target/debug/escape-agent serve --port 4096
```

`http://127.0.0.1:4096` adresini açın. **Settings → Providers** üzerinden sağlayıcı bağlayın veya:

```sh
./target/debug/escape-agent auth login --provider fireworks-ai --api-key "$FIREWORKS_API_KEY"
```

Ardından `fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest` gibi bir model seçin.

Parola korumalı sunucu:

```sh
./target/debug/escape-agent serve --password secret
curl -s -u escape:secret http://127.0.0.1:4096/api/info
```

Windows arayüz derlemesi: `powershell -ExecutionPolicy Bypass -File ui/build.ps1`. Ayrıntı: [docs/getting-started.md](docs/getting-started.md), [docs/35-windows-compatibility.md](docs/35-windows-compatibility.md).

Hazır arşivler: [GitHub Releases](https://github.com/escape-system/escape-agent/releases). Düzen: [docs/23-release.md](docs/23-release.md).

### Çalışma alanı

| Crate | Görev |
|---|---|
| `escape-types` | Tel modeli, tiplenmiş olaylar, deploy/audit/mission tipleri |
| `escape-alloc` | Global ayırıcı sarmalayıcısı |
| `escape-store` | SQLite, göçler, olay günlüğü |
| `escape-config` | Keşif, JSONC, izinler, ajanlar, çalışma alanı manifesti |
| `escape-llm` | Katalog, anahtar havuzu, akış sağlayıcıları |
| `escape-tools` | Dosya sistemi, arama, yama, kabuk |
| `escape-runtime` | Oturumlar, tur döngüsü, görev defteri, deploy, denetim |
| `escape-observer` | Beklentiler, hedefler, onarım |
| `escape-subagents` | Başlatma politikası, kardeşler, model çözümleme |
| `escape-jobs` | İş konveyörü, kulvarlar, deploy çalıştırıcısı |
| `escape-mcp` / `escape-lsp` / `escape-plugin` | MCP, LSP, eklentiler |
| `escape-antigravity` | Antigravity OAuth, hesap havuzu, ACP |
| `escape-pty` | Sözde terminal süreci |
| `escape-server` | Axum rotaları, SSE, kimlik doğrulama, statik arayüz |
| `escape-cli` | `escape-agent` ikilisi |
| `escape-testkit` | Çevrimdışı fixture’lar ve koşum |

### Dokümantasyon

Başlangıç: [docs/README.md](docs/README.md).

| Rehber | İçerik |
|---|---|
| [Başlarken](docs/getting-started.md) | Derleme, sunucu, Fireworks / DeepSeek bağlantısı |
| [Kullanıcı rehberi](docs/user-guide.md) | Ajanlar, Complex L0–L4, organizer, foreman, audit, deploy |
| [Sağlayıcılar](docs/providers.md) | Anahtarlar, rotasyon, Fireworks, model politikası |
| [Demolar](docs/demos.md) | Yukarıdaki kliplerin Playwright kaydı |
| [Mimari](docs/01-architecture.md) | Crate grafiği ve veri akışı |
| [Alt ajanlar](docs/05-subagents.md) | Organizer, başlatma politikası, model çözümleme |
| [İşler](docs/33-jobs.md) | Konveyör, foreman, kendini yeniden başlatma |
| [Mission runtime](docs/34-mission-runtime.md) | Defter, Safe deploy, Session Audit |
| [Durum](docs/18-status.md) | Uygulama özeti |

### Testler

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash ui/build.sh
```

Testler çevrimdışıdır: geçici dizinler, geçici SQLite, sahte HTTP/LSP/MCP sunucuları, API anahtarı yok.

### Lisans

[MIT](LICENSE). Web arayüzü ve tel sözleşmelerinin bir kısmı MIT Lisansı kapsamında [OpenCode](https://github.com/opencode-ai/opencode) projesinden uyarlanmıştır.
