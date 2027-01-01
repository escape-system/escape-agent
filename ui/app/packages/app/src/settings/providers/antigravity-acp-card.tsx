import { Badge } from "@escape/ui/badge"
import { Button } from "@escape/ui/button"
import { Dialog, DialogBody, DialogHeader, DialogTitleGroup } from "@escape/ui/dialog"
import { ProviderIcon } from "@escape/ui/provider-icon"
import { Select } from "@escape/ui/select"
import { TextInput } from "@escape/ui/text-input"
import { Show, createEffect, createSignal } from "solid-js"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { showToast } from "@/shell/notifications/toast"
import {
  isInstallBusy,
  useAntigravityAcp,
  type AntigravityAuthMethod,
} from "./acp-api"
import { AntigravityAcpPendingPanel } from "./antigravity-acp-pending"
import { AntigravityAcpPoolBar } from "./antigravity-acp-pool"
import { AntigravityAcpSessionConsole } from "./antigravity-acp-session"

export function AntigravityAcpCard(props: { defaultDirectory?: string } = {}) {
  const language = useLanguage()
  const ext = useExtText()
  const acp = useAntigravityAcp()
  const [busyAction, setBusyAction] = createSignal(false)
  const [method, setMethod] = createSignal<AntigravityAuthMethod>("oauth-personal")
  const [apiKey, setApiKey] = createSignal("")
  const [gcpProject, setGcpProject] = createSignal("")
  const [gcpLocation, setGcpLocation] = createSignal("")
  const [oauthCode, setOauthCode] = createSignal("")

  createEffect(() => {
    const current = acp.query.data?.authMethod
    if (current) setMethod(current)
  })

  const status = () => acp.query.data
  const install = () => status()?.install
  const authFlow = () => status()?.authFlow
  const installBusy = () => isInstallBusy(install()?.phase)
  const busy = () => busyAction() || installBusy()

  const methods: Array<{ value: AntigravityAuthMethod; label: string }> = [
    { value: "oauth-personal", label: language.t("settings.providers.acp.method.oauthPersonal") },
    { value: "oauth-business", label: language.t("settings.providers.acp.method.oauthBusiness") },
    { value: "gemini-api-key", label: language.t("settings.providers.acp.method.geminiApiKey") },
    { value: "agent-platform", label: language.t("settings.providers.acp.method.agentPlatform") },
  ]

  const runAction = async <T = unknown>(fn: () => Promise<T>, successTitle?: string): Promise<T | undefined> => {
    setBusyAction(true)
    try {
      const result = await fn()
      if (successTitle) {
        showToast({ variant: "success", icon: "circle-check", title: successTitle })
      }
      return result
    } catch (err) {
      showToast({
        title: language.t("common.requestFailed"),
        description: err instanceof Error ? err.message : String(err),
      })
      return undefined
    } finally {
      setBusyAction(false)
    }
  }

  const submitOAuthResponse = () => {
    const trimmed = oauthCode().trim()
    if (!trimmed) return
    const fn =
      authFlow()?.redirectKind === "loopback" || trimmed.startsWith("http://127.0.0.1")
        ? () => acp.submitCallback(trimmed)
        : () => acp.submitCode(trimmed)
    void runAction(async () => {
      await fn()
      setOauthCode("")
    })
  }

  const startAuth = () => {
    void runAction(async () => {
      if (!install()?.active_version && install()?.supported) {
        await acp.install()
      }
      await acp.authStart({
        method: method(),
        apiKey: apiKey().trim() || undefined,
        gcpProject: gcpProject().trim() || undefined,
        gcpLocation: gcpLocation().trim() || undefined,
      })
    })
  }

  const formatBytes = (bytes: number) => {
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
    if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`
    return `${bytes} B`
  }

  const installPhaseLabel = (phase: string) => {
    const key = `settings.providers.acp.installPhase.${phase}` as Parameters<typeof language.t>[0]
    return language.t(key) ?? phase
  }

  const downloadPct = () => {
    const ins = install()
    if (!ins || typeof ins.bytes_downloaded !== "number" || typeof ins.bytes_total !== "number" || ins.bytes_total <= 0) {
      return undefined
    }
    return Math.min(100, Math.round((ins.bytes_downloaded / ins.bytes_total) * 100))
  }

  const progressText = () => {
    const ins = install()
    if (!ins || !installBusy()) return undefined
    const label = installPhaseLabel(ins.phase)
    const pct = downloadPct()
    return pct !== undefined ? `${label} (${pct}%)` : label
  }

  return (
    <Show when={status()}>
      {(st) => (
        <div
          data-component="antigravity-acp-card"
          class="flex flex-col gap-3 rounded-md border border-v2-border-border-base bg-v2-background-bg-base p-4 transition-all duration-200"
        >
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="settings-provider-lead">
              <ProviderIcon id="google" class="settings-provider-icon shrink-0" />
              <div class="settings-provider-copy">
                <div class="settings-provider-main">
                  <span class="settings-provider-name">{language.t("settings.providers.acp.title")}</span>
                  <Badge variant={st().signedIn ? "accent" : "subtle"}>
                    {st().signedIn
                      ? language.t("settings.providers.acp.signedIn")
                      : language.t("settings.providers.acp.signedOut")}
                  </Badge>
                  <Show when={st().version}>
                    {(ver) => <Badge variant="subtle">agy {ver()}</Badge>}
                  </Show>
                  <Show when={progressText()}>
                    {(txt) => <Badge variant="neutral">{txt()}</Badge>}
                  </Show>
                </div>
                <p class="settings-provider-description">{language.t("settings.providers.acp.description")}</p>
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-2">
              <Show
                when={install()?.active_version}
                fallback={
                  <Button
                    size="small"
                    variant="neutral"
                    disabled={busy() || !install()?.supported}
                    onClick={() => void runAction(acp.install, language.t("settings.providers.acp.installedToast"))}
                  >
                    {language.t("settings.providers.acp.install")}
                  </Button>
                }
              >
                <Button
                  size="small"
                  variant="ghost-muted"
                  disabled={busy()}
                  onClick={() => void runAction(acp.uninstall)}
                >
                  {language.t("settings.providers.acp.uninstall")}
                </Button>
              </Show>
            </div>
          </div>

          <div class="flex flex-col gap-1 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2 text-12-regular">
            <span class="font-medium text-v2-text-text-base">{ext("acp.provider.setupNoticeTitle")}</span>
            <p class="text-v2-text-text-muted">{ext("acp.provider.setupNoticeBody")}</p>
          </div>

          <Show when={installBusy() ? install() : undefined}>
            {(ins) => (
              <div class="ea-update-progress" role="status" aria-live="polite">
                <div class="ea-update-progress-meta">
                  <span class="ea-update-progress-label">{installPhaseLabel(ins().phase)}</span>
                  <span class="ea-update-progress-bytes">
                    <Show when={typeof ins().bytes_downloaded === "number"}>
                      <span>
                        {formatBytes(ins().bytes_downloaded ?? 0)}
                        {typeof ins().bytes_total === "number" && (ins().bytes_total ?? 0) > 0
                          ? ` / ${formatBytes(ins().bytes_total ?? 0)}`
                          : ""}
                      </span>
                    </Show>
                    <Show when={downloadPct() !== undefined}>
                      <span class="ea-update-progress-pct">{downloadPct()}%</span>
                    </Show>
                  </span>
                </div>
                <div
                  class="ea-update-progress-track"
                  role="progressbar"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={downloadPct()}
                >
                  <div
                    class="ea-update-progress-fill"
                    data-indeterminate={downloadPct() === undefined ? "true" : undefined}
                    style={{ width: downloadPct() !== undefined ? `${downloadPct()}%` : undefined }}
                  />
                </div>
              </div>
            )}
          </Show>

          <Show when={install()?.phase === "failed" && install()?.error}>
            {(err) => <div class="text-12-regular text-v2-state-fg-danger">{err()}</div>}
          </Show>

          <Show when={st().profiles.length > 0}>
            <AntigravityAcpPoolBar
              activeProfileId={st().activeProfileId}
              profiles={st().profiles}
              busy={busy()}
              onSelect={(id) => void runAction(() => acp.selectProfile(id), ext("acp.pool.switchedToast"))}
              onRotate={() => void runAction(acp.rotateProfile, ext("acp.pool.switchedToast"))}
              onAdd={(params) => void runAction(() => acp.addProfile(params))}
              onRemove={(id) => void runAction(() => acp.removeProfile(id))}
            />
          </Show>

          <div class="flex flex-wrap items-end gap-2">
            <div class="flex min-w-[200px] flex-1 flex-col gap-1">
              <span class="text-11-regular text-v2-text-text-muted">
                {language.t("settings.providers.acp.authMethodLabel")}
              </span>
              <Select
                options={methods}
                current={methods.find((m) => m.value === method())}
                value={(m) => m.value}
                label={(m) => m.label}
                disabled={busy()}
                onSelect={(m) => {
                  if (m) setMethod(m.value)
                }}
              />
            </div>

            <Show when={method() === "gemini-api-key" || method() === "agent-platform"}>
              <div class="min-w-[200px] flex-1">
                <TextInput
                  type="password"
                  value={apiKey()}
                  disabled={busy()}
                  placeholder={language.t("settings.providers.acp.apiKeyPlaceholder")}
                  onInput={(e) => setApiKey(e.currentTarget.value)}
                />
              </div>
            </Show>

            <Show when={method() === "oauth-business" || method() === "agent-platform"}>
              <div class="min-w-[140px] flex-1">
                <TextInput
                  value={gcpProject()}
                  disabled={busy()}
                  placeholder={language.t("settings.providers.acp.gcpProjectPlaceholder")}
                  onInput={(e) => setGcpProject(e.currentTarget.value)}
                />
              </div>
              <div class="min-w-[120px]">
                <TextInput
                  value={gcpLocation()}
                  disabled={busy()}
                  placeholder={language.t("settings.providers.acp.gcpLocationPlaceholder")}
                  onInput={(e) => setGcpLocation(e.currentTarget.value)}
                />
              </div>
            </Show>

            <Button size="normal" variant="submit" disabled={busy()} onClick={startAuth}>
              {st().signedIn
                ? language.t("settings.providers.acp.reconnect")
                : !install()?.active_version && install()?.supported
                  ? ext("acp.provider.installAndConnect")
                  : language.t("settings.providers.acp.connect")}
            </Button>
            <Show when={st().signedIn}>
              <Button size="small" variant="outline" disabled={busy()} onClick={() => void runAction(acp.refreshUsage)}>
                {language.t("settings.providers.acp.refreshUsage")}
              </Button>
              <Button size="normal" variant="ghost-muted" disabled={busy()} onClick={() => void runAction(acp.logout)}>
                {language.t("settings.providers.acp.logout")}
              </Button>
            </Show>
          </div>

          <Show when={st().usage}>
            {(usage) => (
              <div class="flex flex-col gap-1.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2">
                <div class="flex items-center justify-between gap-2">
                  <span class="text-12-medium text-v2-text-text-base">
                    {language.t("settings.quotas.usage.title")}
                  </span>
                  <span class="text-11-regular text-v2-text-text-muted">{usage().checked_at}</span>
                </div>
                <Show
                  when={usage().available && usage().windows.length > 0}
                  fallback={
                    <Show when={usage().message}>
                      {(msg) => <span class="text-11-regular text-v2-text-text-muted">{msg()}</span>}
                    </Show>
                  }
                >
                  <div class="flex flex-wrap gap-3 text-11-regular text-v2-text-text-muted">
                    {usage().windows.map((w) => (
                      <span>
                        {w.label}:{" "}
                        <strong class="font-medium text-v2-text-text-base">
                          {Math.max(0, Math.round(100 - w.used_percent))}%
                        </strong>{" "}
                        {language.t("settings.quotas.usage.remaining", {
                          percent: Math.max(0, Math.round(100 - w.used_percent)),
                        })}
                      </span>
                    ))}
                  </div>
                </Show>
              </div>
            )}
          </Show>

          <Show when={authFlow()?.status === "pending"}>
            <div class="flex flex-col gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3">
              <Show when={authFlow()?.authUrl}>
                {(url) => (
                  <a
                    href={url()}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="text-12-medium text-v2-text-text-base underline break-all"
                  >
                    {language.t("settings.providers.acp.openGoogleLogin")}
                  </a>
                )}
              </Show>
              <div class="flex flex-wrap items-center gap-2">
                <div class="min-w-[220px] flex-1">
                  <TextInput
                    value={oauthCode()}
                    disabled={busyAction()}
                    placeholder={language.t("settings.providers.acp.codePlaceholder")}
                    onInput={(e) => setOauthCode(e.currentTarget.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault()
                        submitOAuthResponse()
                      }
                    }}
                  />
                </div>
                <Button size="small" variant="submit" disabled={busyAction() || !oauthCode().trim()} onClick={submitOAuthResponse}>
                  {language.t("settings.providers.acp.submitCode")}
                </Button>
                <Button size="small" variant="ghost-muted" disabled={busyAction()} onClick={() => void runAction(acp.cancelAuth)}>
                  {language.t("ui.common.cancel")}
                </Button>
              </div>
            </div>
          </Show>

          <Show when={authFlow()?.status === "failed" && authFlow()?.error}>
            {(err) => <div class="text-12-regular text-v2-state-fg-danger">{err()}</div>}
          </Show>

          <Show when={st().signedIn || st().sessions.length > 0}>
            <AntigravityAcpSessionConsole
              defaultDirectory={props.defaultDirectory}
              sessions={st().sessions}
              busy={busyAction()}
              onCreateSession={async (params) => {
                const res = await runAction(() => acp.createSession(params))
                return res?.sessionId
              }}
              onSetMode={(sid, modeId) => void runAction(() => acp.setSessionMode(sid, modeId))}
              onSendPrompt={async (sid, text) => {
                await runAction(() => acp.sendPrompt(sid, text))
              }}
              onCancelPrompt={(sid) => void runAction(() => acp.cancelPrompt(sid))}
              onCloseSession={(sid) => void runAction(() => acp.closeSession(sid))}
            />
          </Show>

          <AntigravityAcpPendingPanel
            sessions={st().sessions}
            permissions={st().pendingPermissions}
            questions={st().pendingQuestions}
            busy={busyAction()}
            onReplyPermission={(id, opt) => void runAction(() => acp.replyPermission(id, opt))}
            onReplyQuestion={(id, ans) => void runAction(() => acp.replyQuestion(id, ans))}
            onCloseSession={(id) => void runAction(() => acp.closeSession(id))}
          />
        </div>
      )}
    </Show>
  )
}

export function DialogAntigravityAcp(props: { defaultDirectory?: string } = {}) {
  const language = useLanguage()
  const ext = useExtText()

  return (
    <Dialog size="large">
      <DialogHeader>
        <DialogTitleGroup
          title={ext("acp.provider.name")}
          description={language.t("settings.providers.acp.description")}
        />
      </DialogHeader>
      <DialogBody>
        <div class="max-h-[75vh] overflow-y-auto" data-scrollable>
          <AntigravityAcpCard defaultDirectory={props.defaultDirectory} />
        </div>
      </DialogBody>
    </Dialog>
  )
}
