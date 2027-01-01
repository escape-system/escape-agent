import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js"
import { useDialog } from "@escape/ui/context/dialog"
import { Icon } from "@escape/ui/icon"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { ExternalLink } from "@/runtime/platform/external-link"
import { apiFetch } from "@/runtime/server/api-fetch"
import { useSettingsSurface } from "@/settings/surface"
import DialogThirdPartyNotices from "./notices/dialog"
import { BRAND, EscapeMark } from "@/escape/brand"

type UpdateStatus = {
  currentVersion: string
  phase: string
  latestAvailable?: string
  releaseUrl?: string
  lastCheckedAt?: number
  downloadedBytes?: number
  totalBytes?: number
  lastError?: string
  rollbackReason?: string
  quarantinedVersions?: Array<{ version: string; reason: string; at: number }>
  config?: {
    enabled: boolean
    auto_update: boolean
    channel: string
    apply_policy: string
  }
}

type StatusTone = "ready" | "active" | "success" | "warning" | "danger"
type UpdateAction = "check" | "apply" | "rollback"

const IN_FLIGHT_PHASES = new Set([
  "checking",
  "downloading",
  "verifying",
  "draining",
  "snapshotting",
  "swapping",
  "restarting",
  "health_checking",
  "resuming",
  "rolling_back",
])

const APPLY_IN_FLIGHT_PHASES = new Set([
  "downloading",
  "verifying",
  "draining",
  "snapshotting",
  "swapping",
  "restarting",
  "health_checking",
  "resuming",
])

function phaseTone(phase: string): StatusTone {
  if (phase === "failed") return "danger"
  if (phase === "available" || phase === "rolled_back") return "warning"
  if (phase === "completed" || phase === "succeeded") return "success"
  if (IN_FLIGHT_PHASES.has(phase) || phase === "staged") return "active"
  return "ready"
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B"
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(bytes >= 10 * 1024 ? 0 : 1)} KB`
  return `${Math.round(bytes)} B`
}

function formatRelative(timestampMs: number, locale: string): string {
  const diffSeconds = Math.round((timestampMs - Date.now()) / 1000)
  const abs = Math.abs(diffSeconds)
  try {
    const rtf = new Intl.RelativeTimeFormat(locale, { numeric: "auto" })
    if (abs < 60) return rtf.format(diffSeconds, "second")
    const diffMinutes = Math.round(diffSeconds / 60)
    if (Math.abs(diffMinutes) < 60) return rtf.format(diffMinutes, "minute")
    const diffHours = Math.round(diffMinutes / 60)
    if (Math.abs(diffHours) < 24) return rtf.format(diffHours, "hour")
    const diffDays = Math.round(diffHours / 24)
    return rtf.format(diffDays, "day")
  } catch {
    return new Date(timestampMs).toLocaleString(locale)
  }
}

export function SettingsAbout() {
  const language = useLanguage()
  const platform = usePlatform()
  const dialog = useDialog()
  const surface = useSettingsSurface()

  // About sits outside the per-server settings scope, so it talks to the selected server directly.
  const request = (path: string, init?: RequestInit) => {
    const connection = surface.server()?.connection
    if (!connection) return Promise.reject(new Error(language.t("error.serverSDK.noServerAvailable")))
    return apiFetch(connection.http, path, init)
  }

  const [status, setStatus] = createSignal<UpdateStatus | undefined>()
  const [activeAction, setActiveAction] = createSignal<UpdateAction | undefined>()
  const [feedback, setFeedback] = createSignal<{ tone: "info" | "danger"; text: string } | undefined>()

  const busy = () => activeAction() !== undefined

  const localizePolicy = (policy: string) => {
    switch (policy) {
      case "idle_or_checkpoint":
        return language.t("settings.about.update.policy.idle_or_checkpoint")
      case "idle_only":
        return language.t("settings.about.update.policy.idle_only")
      case "immediate":
        return language.t("settings.about.update.policy.immediate")
      case "manual":
        return language.t("settings.about.update.policy.manual")
      default:
        return policy
    }
  }

  const localizePhase = (phase: string) => {
    switch (phase) {
      case "idle":
        return language.t("settings.about.update.phase.idle")
      case "checking":
        return language.t("settings.about.update.phase.checking")
      case "available":
        return language.t("settings.about.update.phase.available")
      case "downloading":
        return language.t("settings.about.update.phase.downloading")
      case "verifying":
        return language.t("settings.about.update.phase.verifying")
      case "staged":
        return language.t("settings.about.update.phase.staged")
      case "draining":
        return language.t("settings.about.update.phase.draining")
      case "snapshotting":
        return language.t("settings.about.update.phase.snapshotting")
      case "swapping":
        return language.t("settings.about.update.phase.swapping")
      case "restarting":
        return language.t("settings.about.update.phase.restarting")
      case "health_checking":
        return language.t("settings.about.update.phase.health_checking")
      case "resuming":
        return language.t("settings.about.update.phase.resuming")
      case "completed":
        return language.t("settings.about.update.phase.completed")
      case "succeeded":
        return language.t("settings.about.update.phase.succeeded")
      case "rolling_back":
        return language.t("settings.about.update.phase.rolling_back")
      case "rolled_back":
        return language.t("settings.about.update.phase.rolled_back")
      case "failed":
        return language.t("settings.about.update.phase.failed")
      default:
        return phase
    }
  }

  const loadStatus = async () => {
    try {
      const response = await request("/api/update/status")
      if (!response.ok) return
      const res = (await response.json()) as { data?: UpdateStatus }
      if (res.data) setStatus(res.data)
    } catch {
      // Server may be an older build without `/api/update/status`.
    }
  }

  onMount(() => {
    void loadStatus()
  })

  // Poll live status while an update transition or download is actively in flight.
  createEffect(() => {
    const phase = status()?.phase
    if (!phase || !IN_FLIGHT_PHASES.has(phase)) return
    const timer = window.setInterval(() => {
      void loadStatus()
    }, 1200)
    onCleanup(() => window.clearInterval(timer))
  })

  const checkNow = async () => {
    setActiveAction("check")
    setFeedback(undefined)
    try {
      const response = await request("/api/update/check", { method: "POST" })
      if (!response.ok) {
        const text = await response.text()
        setFeedback({ tone: "danger", text: text || `${response.status} ${response.statusText}` })
        return
      }
      const res = (await response.json()) as {
        data?: { updateAvailable?: boolean; latestVersion?: string }
      }
      setFeedback({
        tone: "info",
        text: res.data?.updateAvailable
          ? language.t("settings.about.update.found", { version: res.data.latestVersion ?? "" })
          : language.t("settings.about.update.current"),
      })
      await loadStatus()
    } catch (err) {
      setFeedback({ tone: "danger", text: err instanceof Error ? err.message : String(err) })
    } finally {
      setActiveAction(undefined)
    }
  }

  const applyNow = async () => {
    setActiveAction("apply")
    setFeedback(undefined)
    try {
      const response = await request("/api/update/apply", {
        method: "POST",
        body: JSON.stringify({}),
      })
      if (!response.ok) {
        const text = await response.text()
        setFeedback({ tone: "danger", text: text || `${response.status} ${response.statusText}` })
        return
      }
      setFeedback({ tone: "info", text: language.t("settings.about.update.started") })
      await loadStatus()
    } catch (err) {
      setFeedback({ tone: "danger", text: err instanceof Error ? err.message : String(err) })
    } finally {
      setActiveAction(undefined)
    }
  }

  const rollbackNow = async () => {
    setActiveAction("rollback")
    setFeedback(undefined)
    try {
      const response = await request("/api/update/rollback", {
        method: "POST",
        body: JSON.stringify({}),
      })
      if (!response.ok) {
        const text = await response.text()
        setFeedback({ tone: "danger", text: text || `${response.status} ${response.statusText}` })
        return
      }
      setFeedback({ tone: "info", text: language.t("settings.about.update.rollingBack") })
      await loadStatus()
    } catch (err) {
      setFeedback({ tone: "danger", text: err instanceof Error ? err.message : String(err) })
    } finally {
      setActiveAction(undefined)
    }
  }

  const downloadProgress = createMemo(() => {
    const st = status()
    if (!st) return undefined
    const downloaded = st.downloadedBytes
    const total = st.totalBytes
    const hasTotal = typeof total === "number" && total > 0
    const hasDownloaded = typeof downloaded === "number" && downloaded >= 0
    const show =
      st.phase === "downloading" ||
      (hasTotal &&
        hasDownloaded &&
        (st.phase === "verifying" || st.phase === "staged" || (downloaded > 0 && downloaded < total)))
    if (!show) return undefined
    const safeDownloaded = hasDownloaded ? downloaded : 0
    const percent = hasTotal ? Math.max(0, Math.min(100, Math.round((safeDownloaded / total) * 100))) : undefined
    return {
      downloaded: safeDownloaded,
      total: hasTotal ? total : undefined,
      percent,
      indeterminate: !hasTotal,
    }
  })

  const showNotices = () => {
    void dialog.show(() => <DialogThirdPartyNotices />)
  }

  return (
    <div class="settings-about-content">
      <div class="ea-about">
        <div class="ea-about-hero">
          <div class="ea-about-mark-wrap">
            <EscapeMark src={BRAND.mark} class="ea-about-mark" decorative={false} alt={BRAND.name} />
          </div>
          <div class="ea-about-title">{BRAND.name.toUpperCase()}</div>
          <div class="ea-about-kicker">{language.t("settings.about.kicker")}</div>
          <div class="ea-about-meta">
            <span class="ea-about-pill" data-accent="gold">
              {language.t("settings.about.version", {
                version: platform.version ?? status()?.currentVersion ?? language.t("settings.about.devVersion"),
              })}
            </span>
            <Show when={status()?.config?.channel}>
              {(channel) => <span class="ea-about-pill">{channel()}</span>}
            </Show>
            <span class="ea-about-pill">{language.t("settings.about.license")}</span>
          </div>
        </div>

        <Show when={status()}>
          {(st) => {
            const hasUpdate = () =>
              !!st().latestAvailable && st().latestAvailable !== st().currentVersion
            const applyDisabled = () => busy() || APPLY_IN_FLIGHT_PHASES.has(st().phase)
            const rollbackDisabled = () => busy() || st().phase === "rolling_back"

            return (
              <section class="ea-update-card" aria-label={language.t("settings.about.update.title")}>
                <header class="ea-update-header">
                  <div class="ea-update-heading">
                    <span class="ea-update-heading-title">{language.t("settings.about.update.title")}</span>
                    <Show when={hasUpdate()}>
                      <span class="ea-about-pill" data-accent="gold">
                        {language.t("settings.about.update.availableBadge", {
                          version: st().latestAvailable ?? "",
                        })}
                      </span>
                    </Show>
                  </div>
                  <span class="ea-update-badge" data-tone={phaseTone(st().phase)}>
                    <span class="ea-update-badge-dot" aria-hidden="true" />
                    {localizePhase(st().phase)}
                  </span>
                </header>

                <div class="ea-update-grid">
                  <div class="ea-update-stat">
                    <span class="ea-update-stat-label">{language.t("settings.about.update.currentVersion")}</span>
                    <span class="ea-update-stat-value">
                      <span class="ea-update-mono">v{st().currentVersion}</span>
                      <Show when={!hasUpdate() && st().latestAvailable}>
                        <span class="ea-about-pill">{language.t("settings.about.update.upToDate")}</span>
                      </Show>
                    </span>
                  </div>

                  <div class="ea-update-stat">
                    <span class="ea-update-stat-label">{language.t("settings.about.update.latest")}</span>
                    <span class="ea-update-stat-value">
                      <Show
                        when={st().latestAvailable}
                        fallback={<span class="ea-update-mono">v{st().currentVersion}</span>}
                      >
                        {(latest) => (
                          <>
                            <span class="ea-update-mono">v{latest()}</span>
                            <Show when={st().releaseUrl}>
                              {(url) => (
                                <ExternalLink href={url()} class="ea-update-release-link">
                                  <span>{language.t("settings.about.update.notes")}</span>
                                  <Icon name="outline-arrow-up-right" size="small" class="size-3" />
                                </ExternalLink>
                              )}
                            </Show>
                          </>
                        )}
                      </Show>
                    </span>
                  </div>

                  <div class="ea-update-stat">
                    <span class="ea-update-stat-label">{language.t("settings.about.update.auto")}</span>
                    <span class="ea-update-stat-value">
                      <span>
                        {st().config?.auto_update
                          ? language.t("settings.about.update.on")
                          : language.t("settings.about.update.off")}
                      </span>
                      <span aria-hidden="true">·</span>
                      <span>{localizePolicy(st().config?.apply_policy ?? "idle_or_checkpoint")}</span>
                    </span>
                  </div>

                  <div class="ea-update-stat">
                    <span class="ea-update-stat-label">{language.t("settings.about.update.lastChecked")}</span>
                    <span
                      class="ea-update-stat-value"
                      title={
                        st().lastCheckedAt
                          ? new Date(st().lastCheckedAt!).toLocaleString(language.intl())
                          : undefined
                      }
                    >
                      <Icon name="clock" size="small" class="size-3 shrink-0 opacity-70" />
                      <span>
                        {st().lastCheckedAt
                          ? formatRelative(st().lastCheckedAt!, language.intl())
                          : language.t("settings.about.update.neverChecked")}
                      </span>
                    </span>
                  </div>
                </div>

                <Show when={downloadProgress()}>
                  {(progress) => (
                    <div
                      class="ea-update-progress"
                      role="progressbar"
                      aria-label={language.t("settings.about.update.downloadingProgress")}
                      aria-valuemin={0}
                      aria-valuemax={progress().indeterminate ? undefined : 100}
                      aria-valuenow={progress().percent}
                      aria-valuetext={
                        progress().total !== undefined
                          ? `${progress().percent ?? 0}% (${formatBytes(progress().downloaded)} / ${formatBytes(progress().total!)})`
                          : formatBytes(progress().downloaded)
                      }
                    >
                      <div class="ea-update-progress-meta">
                        <span class="ea-update-progress-label">
                          {language.t("settings.about.update.downloadingProgress")}
                        </span>
                        <span class="ea-update-progress-bytes">
                          <Show when={progress().percent !== undefined}>
                            <span class="ea-update-progress-pct">{progress().percent}%</span>
                          </Show>
                          <span>
                            {progress().total !== undefined
                              ? `${formatBytes(progress().downloaded)} / ${formatBytes(progress().total!)}`
                              : formatBytes(progress().downloaded)}
                          </span>
                        </span>
                      </div>
                      <div class="ea-update-progress-track">
                        <div
                          class="ea-update-progress-fill"
                          data-indeterminate={progress().indeterminate ? "true" : undefined}
                          style={{
                            width: progress().indeterminate ? undefined : `${progress().percent ?? 0}%`,
                          }}
                        />
                      </div>
                    </div>
                  )}
                </Show>

                <Show when={st().rollbackReason}>
                  {(reason) => (
                    <div class="ea-update-callout" data-tone="warning" role="status">
                      <Icon name="warning" size="small" class="ea-update-callout-icon size-3.5" />
                      <div class="ea-update-callout-body">
                        <span class="ea-update-callout-title">
                          {language.t("settings.about.update.rollbackReason")}
                        </span>
                        <span>{reason()}</span>
                      </div>
                    </div>
                  )}
                </Show>

                <Show when={st().lastError && (!feedback() || feedback()?.tone !== "danger")}>
                  <div class="ea-update-callout" data-tone="danger" role="alert">
                    <Icon name="outline-hexagonal-warning" size="small" class="ea-update-callout-icon size-3.5" />
                    <div class="ea-update-callout-body">
                      <span class="ea-update-callout-title">
                        {language.t("settings.about.update.errorTitle")}
                      </span>
                      <span>{st().lastError}</span>
                    </div>
                  </div>
                </Show>

                <Show when={feedback()}>
                  {(note) => (
                    <div
                      class="ea-update-callout"
                      data-tone={note().tone}
                      role={note().tone === "danger" ? "alert" : "status"}
                    >
                      <Icon
                        name={note().tone === "danger" ? "outline-hexagonal-warning" : "info"}
                        size="small"
                        class="ea-update-callout-icon size-3.5"
                      />
                      <div class="ea-update-callout-body">
                        <span>{note().text}</span>
                      </div>
                    </div>
                  )}
                </Show>

                <div class="ea-update-actions">
                  <button
                    type="button"
                    class="ea-update-btn ea-update-btn-primary"
                    disabled={applyDisabled()}
                    onClick={() => void applyNow()}
                  >
                    <Show when={activeAction() === "apply"}>
                      <Icon name="outline-rotate-clockwise" size="small" class="ea-update-spin size-3.5" />
                    </Show>
                    <span>
                      {activeAction() === "apply"
                        ? language.t("settings.about.update.applying")
                        : language.t("settings.about.update.apply")}
                    </span>
                  </button>

                  <button
                    type="button"
                    class="ea-update-btn"
                    disabled={busy()}
                    onClick={() => void checkNow()}
                  >
                    <Icon
                      name="outline-rotate-clockwise"
                      size="small"
                      class={activeAction() === "check" ? "ea-update-spin size-3.5" : "size-3.5"}
                    />
                    <span>
                      {activeAction() === "check"
                        ? language.t("settings.about.update.checking")
                        : language.t("settings.about.update.check")}
                    </span>
                  </button>

                  <button
                    type="button"
                    class="ea-update-btn ea-update-btn-ghost"
                    disabled={rollbackDisabled()}
                    onClick={() => void rollbackNow()}
                  >
                    <Icon
                      name="outline-undo"
                      size="small"
                      class={activeAction() === "rollback" ? "ea-update-spin size-3.5" : "size-3.5"}
                    />
                    <span>
                      {activeAction() === "rollback"
                        ? language.t("settings.about.update.rollingBackShort")
                        : language.t("settings.about.update.rollback")}
                    </span>
                  </button>
                </div>

                <Show when={(st().quarantinedVersions?.length ?? 0) > 0}>
                  <div class="ea-update-quarantine">
                    <span class="ea-update-quarantine-title">
                      {language.t("settings.about.update.quarantine")}
                    </span>
                    <ul class="ea-update-quarantine-list">
                      <For each={st().quarantinedVersions ?? []}>
                        {(item) => (
                          <li class="ea-update-quarantine-item">
                            <div class="ea-update-quarantine-main">
                              <span class="ea-update-quarantine-ver">v{item.version}</span>
                              <span>{item.reason}</span>
                            </div>
                            <Show when={item.at}>
                              <span
                                class="ea-update-quarantine-at"
                                title={new Date(item.at).toLocaleString(language.intl())}
                              >
                                {formatRelative(item.at, language.intl())}
                              </span>
                            </Show>
                          </li>
                        )}
                      </For>
                    </ul>
                  </div>
                </Show>
              </section>
            )
          }}
        </Show>

        <div class="ea-about-copy">
          <p>{language.t("settings.about.description")}</p>
          <p>{language.t("settings.about.builtOn")}</p>
        </div>

        <dl class="ea-about-rows">
          <div class="ea-about-row">
            <dt>{language.t("settings.about.repository")}</dt>
            <dd>
              <ExternalLink href={BRAND.repository} class="ea-about-link">
                <bdi dir="ltr">{language.t("settings.about.website")}</bdi>
              </ExternalLink>
            </dd>
          </div>
          <div class="ea-about-row">
            <dt>{language.t("settings.about.licenseLabel")}</dt>
            <dd>{language.t("settings.about.license")}</dd>
          </div>
          <div class="ea-about-row">
            <dt>{language.t("settings.about.typeset")}</dt>
            <dd>Inter · IBM Plex Sans Condensed · IBM Plex Mono</dd>
          </div>
          <div class="ea-about-row">
            <dt>{language.t("settings.about.notices.title")}</dt>
            <dd>
              <button type="button" class="ea-about-link" onClick={() => void showNotices()}>
                {language.t("settings.about.notices.license")}
              </button>
            </dd>
          </div>
        </dl>

        <p class="ea-about-tagline">{language.t("settings.about.tagline")}</p>
        <p class="ea-about-fineprint">{language.t("settings.about.trademark")}</p>
        <p class="ea-about-fineprint">{language.t("settings.about.copyright")}</p>
      </div>
    </div>
  )
}
