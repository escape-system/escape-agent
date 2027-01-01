import { createSignal, For, onMount, Show } from "solid-js"
import { useDialog } from "@escape/ui/context/dialog"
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
  const [busy, setBusy] = createSignal(false)
  const [message, setMessage] = createSignal<string | undefined>()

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

  const checkNow = async () => {
    setBusy(true)
    setMessage(undefined)
    try {
      const response = await request("/api/update/check", { method: "POST" })
      if (!response.ok) {
        const text = await response.text()
        setMessage(text || `${response.status} ${response.statusText}`)
        return
      }
      const res = (await response.json()) as {
        data?: { updateAvailable?: boolean; latestVersion?: string }
      }
      setMessage(
        res.data?.updateAvailable
          ? language.t("settings.about.update.found", { version: res.data.latestVersion ?? "" })
          : language.t("settings.about.update.current"),
      )
      await loadStatus()
    } catch (err) {
      setMessage(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  const applyNow = async () => {
    setBusy(true)
    setMessage(undefined)
    try {
      const response = await request("/api/update/apply", {
        method: "POST",
        body: JSON.stringify({}),
      })
      if (!response.ok) {
        const text = await response.text()
        setMessage(text || `${response.status} ${response.statusText}`)
        return
      }
      setMessage(language.t("settings.about.update.started"))
      await loadStatus()
    } catch (err) {
      setMessage(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  const rollbackNow = async () => {
    setBusy(true)
    setMessage(undefined)
    try {
      const response = await request("/api/update/rollback", {
        method: "POST",
        body: JSON.stringify({}),
      })
      if (!response.ok) {
        const text = await response.text()
        setMessage(text || `${response.status} ${response.statusText}`)
        return
      }
      setMessage(language.t("settings.about.update.rollingBack"))
      await loadStatus()
    } catch (err) {
      setMessage(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  const showNotices = () => {
    void dialog.show(() => <DialogThirdPartyNotices />)
  }

  return (
    <div class="settings-about-content">
      <div class="ea-about">
        <div class="ea-about-hero">
          <EscapeMark src={BRAND.mark} class="ea-about-mark" decorative={false} alt={BRAND.name} />
          <div class="ea-about-title">{BRAND.name.toUpperCase()}</div>
          <div class="ea-about-kicker">{language.t("settings.about.kicker")}</div>
          <div class="ea-about-meta">
            <span class="ea-about-pill">
              {language.t("settings.about.version", {
                version: platform.version ?? language.t("settings.about.devVersion"),
              })}
            </span>
            <span class="ea-about-pill">{language.t("settings.about.license")}</span>
          </div>
        </div>

        <Show when={status()}>
          {(st) => (
            <div class="ea-about-rows" style={{ "margin-bottom": "16px" }}>
              <div class="ea-about-row">
                <dt>{language.t("settings.about.update.auto")}</dt>
                <dd>
                  {st().config?.auto_update
                    ? language.t("settings.about.update.on")
                    : language.t("settings.about.update.off")}{" "}
                  ·{" "}
                  {language.t("settings.about.update.status", {
                    policy: st().config?.apply_policy ?? "idle_or_checkpoint",
                    phase: st().phase,
                  })}
                </dd>
              </div>
              <Show when={st().latestAvailable}>
                <div class="ea-about-row">
                  <dt>{language.t("settings.about.update.latest")}</dt>
                  <dd>
                    v{st().latestAvailable}
                    <Show when={st().releaseUrl}>
                      {(url) => (
                        <>
                          {" "}
                          ·{" "}
                          <ExternalLink href={url()} class="ea-about-link">
                            {language.t("settings.about.update.notes")}
                          </ExternalLink>
                        </>
                      )}
                    </Show>
                  </dd>
                </div>
              </Show>
              <div class="ea-about-row">
                <dt>{language.t("settings.about.update.actions")}</dt>
                <dd style={{ display: "flex", gap: "10px", "flex-wrap": "wrap" }}>
                  <button type="button" class="ea-about-link" disabled={busy()} onClick={() => void checkNow()}>
                    {language.t("settings.about.update.check")}
                  </button>
                  <button type="button" class="ea-about-link" disabled={busy()} onClick={() => void applyNow()}>
                    {language.t("settings.about.update.apply")}
                  </button>
                  <button type="button" class="ea-about-link" disabled={busy()} onClick={() => void rollbackNow()}>
                    {language.t("settings.about.update.rollback")}
                  </button>
                </dd>
              </div>
              <Show when={message() || st().lastError}>
                <div class="ea-about-row">
                  <dt>{language.t("settings.about.update.info")}</dt>
                  <dd>{message() ?? st().lastError}</dd>
                </div>
              </Show>
              <Show when={(st().quarantinedVersions?.length ?? 0) > 0}>
                <div class="ea-about-row">
                  <dt>{language.t("settings.about.update.quarantine")}</dt>
                  <dd>
                    <For each={st().quarantinedVersions ?? []}>
                      {(item) => <div>v{item.version}: {item.reason}</div>}
                    </For>
                  </dd>
                </div>
              </Show>
            </div>
          )}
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
