import { Badge } from "@escape/ui/badge"
import { Button } from "@escape/ui/button"
import { useDialog } from "@escape/ui/context/dialog"
import { Icon } from "@escape/ui/icon"
import { ProviderIcon } from "@escape/ui/provider-icon"
import { createEffect, createSignal, For, onCleanup, Show, type Component } from "solid-js"
import { useQueryClient } from "@tanstack/solid-query"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { useServerSDK } from "@/runtime/server/client"
import { showToast } from "@/shell/notifications/toast"
import { SettingsList } from "@/settings/list"
import { DialogExternalAgent } from "./external-agent-dialog"
import {
  isExternalAuthBusy,
  isExternalInstallBusy,
  useExternalAgentActions,
  useExternalAgents,
  type ExternalAgentStatus,
} from "./external-agents-api"
import {
  attachExternalAgentEventStream,
  availabilityLabelKey,
  availabilityVariant,
  downloadPercent,
  formatBytes,
  formatVersionBadge,
  installPhaseLabelKey,
  resolveVendorIconId,
  vendorInitials,
} from "./external-agent-helpers"

export const ExternalAgentsSection: Component<{
  onManageAntigravityAcp?: () => void
}> = (props) => {
  const dialog = useDialog()
  const language = useLanguage()
  const platform = usePlatform()
  const sdk = useServerSDK()
  const queryClient = useQueryClient()
  const agentsQuery = useExternalAgents()
  const actions = useExternalAgentActions()
  const [copiedKey, setCopiedKey] = createSignal<string>()
  const [busyID, setBusyID] = createSignal<string>()
  let copyTimer: ReturnType<typeof setTimeout> | undefined

  createEffect(() => {
    const scope = sdk.scope
    const dispose = attachExternalAgentEventStream(sdk, () => {
      void queryClient.invalidateQueries({ queryKey: [scope, "external-agents"] })
    })
    onCleanup(dispose)
  })

  onCleanup(() => {
    if (copyTimer !== undefined) clearTimeout(copyTimer)
  })

  const copyText = async (key: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value)
      setCopiedKey(key)
      if (copyTimer !== undefined) clearTimeout(copyTimer)
      copyTimer = setTimeout(() => {
        copyTimer = undefined
        setCopiedKey((current) => (current === key ? undefined : current))
      }, 1_500)
    } catch {
      showToast({ variant: "error", title: language.t("common.requestFailed") })
    }
  }

  const runAction = async (id: string, fn: () => Promise<unknown>, successTitle?: string) => {
    setBusyID(id)
    try {
      await fn()
      if (successTitle) showToast({ variant: "success", icon: "circle-check", title: successTitle })
    } catch (err) {
      showToast({
        variant: "error",
        title: language.t("common.requestFailed"),
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setBusyID((current) => (current === id ? undefined : current))
    }
  }

  const openManage = (status: ExternalAgentStatus, autoStartSignIn = false) => {
    if (status.descriptor.kind === "antigravity" && props.onManageAntigravityAcp) {
      props.onManageAntigravityAcp()
      return
    }
    void dialog.show(() => <DialogExternalAgent agentId={status.descriptor.id} autoStartSignIn={autoStartSignIn} />)
  }

  const summaryLine = (status: ExternalAgentStatus): { text: string; tone?: "error" | "ready" } | undefined => {
    const ins = status.install
    if (ins?.phase === "failed" && ins.error) return { text: ins.error, tone: "error" }
    if (isExternalInstallBusy(ins?.phase)) return undefined
    if (status.authFlow?.status === "failed" && status.authFlow.error) {
      return { text: status.authFlow.error, tone: "error" }
    }
    if (status.availability === "ready" || status.signedIn) {
      return { text: language.t("settings.externalAgents.readyNote"), tone: "ready" }
    }
    if (!status.installed) {
      if (ins?.unsupportedReason) return { text: ins.unsupportedReason }
      if (status.descriptor.subscriptionPlans.length > 0) {
        return {
          text: language.t("settings.externalAgents.useSubscription", {
            plans: status.descriptor.subscriptionPlans.slice(0, 2).join(" / "),
          }),
        }
      }
      return { text: language.t("settings.externalAgents.notInstalledNote") }
    }
    if (status.message) return { text: status.message }
    return { text: language.t("settings.externalAgents.installedSignInNote") }
  }

  const renderCard = (status: ExternalAgentStatus) => {
    const desc = status.descriptor
    const isAntigravity = desc.kind === "antigravity"
    const iconId = resolveVendorIconId(desc.iconId)
    const versionBadge = formatVersionBadge(status.installedVersion)
    const installBusy = isExternalInstallBusy(status.install?.phase)
    const authBusy = isExternalAuthBusy(status.authFlow?.status)
    const pct = downloadPercent(status)
    const rowBusy = busyID() === desc.id || installBusy
    const note = summaryLine(status)

    return (
      <div class="settings-provider-row ea-agent-card" data-component="external-agent-row" data-agent-id={desc.id}>
        <div class="ea-agent-card-top">
          <div class="settings-provider-lead min-w-0 flex-1">
            <span class="ea-agent-avatar" data-ready={status.signedIn ? "true" : undefined} aria-hidden="true">
              <Show when={iconId} fallback={vendorInitials(desc.displayName)}>
                {(id) => <ProviderIcon id={id()} class="h-4 w-4" />}
              </Show>
            </span>
            <div class="settings-provider-copy min-w-0 flex-1">
              <div class="settings-provider-main flex-wrap">
                <span class="settings-provider-name">{desc.displayName}</span>
                <Badge variant="subtle">{desc.vendor}</Badge>
                <Badge variant={availabilityVariant(status.availability)}>
                  {language.t(availabilityLabelKey(status.availability))}
                </Badge>
                <Show when={versionBadge}>
                  {(ver) => <Badge variant="subtle">{ver()}</Badge>}
                </Show>
                <Show when={status.installed && status.managedInstall}>
                  <Badge variant="subtle">{language.t("settings.externalAgents.source.managed")}</Badge>
                </Show>
                <Show when={status.signedIn}>
                  <Badge variant="accent">{language.t("settings.externalAgents.signedIn")}</Badge>
                </Show>
                <Show when={status.profileCount > 0}>
                  <Badge variant="subtle">
                    {language.t("settings.externalAgents.profiles", { count: String(status.profileCount) })}
                  </Badge>
                </Show>
                <Show when={status.activeProfileId}>
                  {(profile) => <Badge variant="subtle">{profile()}</Badge>}
                </Show>
              </div>
              <p class="settings-provider-description">{desc.description}</p>
              <Show when={note}>
                {(n) => (
                  <p class="ea-agent-status-line" data-tone={n().tone}>
                    {n().text}
                  </p>
                )}
              </Show>
            </div>
          </div>

          <div class="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
            <Show when={installBusy && !isAntigravity}>
              <Button
                size="small"
                variant="ghost-muted"
                disabled={busyID() === desc.id}
                onClick={() => void runAction(desc.id, () => actions.cancelInstall(desc.id))}
              >
                {language.t("ui.common.cancel")}
              </Button>
            </Show>

            <Show when={!installBusy && !status.installed && status.canInstall}>
              <Button
                size="small"
                variant="submit"
                disabled={rowBusy}
                onClick={() => {
                  if (isAntigravity) {
                    openManage(status)
                    return
                  }
                  void runAction(
                    desc.id,
                    () => actions.startInstall(desc.id),
                    language.t("settings.externalAgents.installStarted"),
                  )
                }}
              >
                {language.t("settings.externalAgents.install")}
              </Button>
            </Show>

            <Show when={!installBusy && !status.installed && !status.canInstall && desc.installCommand}>
              {(cmd) => (
                <Button
                  size="small"
                  variant="outline"
                  onClick={() => void copyText(`${desc.id}:install`, cmd())}
                >
                  {copiedKey() === `${desc.id}:install`
                    ? language.t("settings.externalAgents.copied")
                    : language.t("settings.externalAgents.copyInstall")}
                </Button>
              )}
            </Show>

            <Show when={!installBusy && status.installed && !status.signedIn && !authBusy}>
              <Button size="small" variant="submit" onClick={() => openManage(status, !isAntigravity)}>
                {language.t("settings.externalAgents.signIn")}
              </Button>
            </Show>

            <Show when={desc.docsUrl}>
              {(url) => (
                <Button
                  size="small"
                  variant="ghost-muted"
                  onClick={() => platform.openExternal(url())}
                >
                  <Icon name="link" size="small" />
                  {language.t("settings.externalAgents.docs")}
                </Button>
              )}
            </Show>

            <Button size="small" variant="neutral" onClick={() => openManage(status)}>
              {language.t("settings.externalAgents.manage")}
            </Button>
          </div>
        </div>

        <Show when={installBusy && status.install}>
          {(ins) => (
            <div class="ea-update-progress" role="status" aria-live="polite">
              <div class="ea-update-progress-meta">
                <span class="ea-update-progress-label">{language.t(installPhaseLabelKey(ins().phase))}</span>
                <span class="ea-update-progress-bytes">
                  <Show when={typeof ins().bytesDownloaded === "number"}>
                    <span>
                      {formatBytes(ins().bytesDownloaded ?? 0)}
                      {typeof ins().bytesTotal === "number" && (ins().bytesTotal ?? 0) > 0
                        ? ` / ${formatBytes(ins().bytesTotal ?? 0)}`
                        : ""}
                    </span>
                  </Show>
                  <Show when={pct !== undefined}>
                    <span class="ea-update-progress-pct">{pct}%</span>
                  </Show>
                </span>
              </div>
              <div
                class="ea-update-progress-track"
                role="progressbar"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={pct}
              >
                <div
                  class="ea-update-progress-fill"
                  data-indeterminate={pct === undefined ? "true" : undefined}
                  style={{ width: pct !== undefined ? `${pct}%` : undefined }}
                />
              </div>
              <Show when={ins().logTail}>
                {(line) => <div class="ea-agent-log-tail">{line()}</div>}
              </Show>
            </div>
          )}
        </Show>

        <Show when={authBusy && status.authFlow}>
          {(flow) => (
            <div class="ea-agent-auth-banner" role="status" aria-live="polite">
              <div class="flex min-w-0 flex-1 flex-wrap items-center gap-2">
                <span class="text-12-medium text-v2-text-text-base">
                  {flow().message ?? language.t("settings.externalAgents.authWaiting")}
                </span>
                <Show when={flow().userCode}>
                  {(code) => <span class="ea-agent-device-code">{code()}</span>}
                </Show>
              </div>
              <div class="flex items-center gap-1.5">
                <Show when={flow().authUrl}>
                  {(url) => (
                    <Button size="small" variant="submit" onClick={() => platform.openExternal(url())}>
                      {language.t("settings.externalAgents.openSignInPage")}
                    </Button>
                  )}
                </Show>
                <Button size="small" variant="ghost-muted" onClick={() => openManage(status)}>
                  {language.t("settings.externalAgents.manage")}
                </Button>
              </div>
            </div>
          )}
        </Show>
      </div>
    )
  }

  return (
    <Show when={agentsQuery.data?.available && agentsQuery.data.agents.length > 0}>
      <div class="settings-section" data-component="external-agents-section">
        <div class="flex items-center justify-between gap-2">
          <h3 class="settings-section-title">{language.t("settings.externalAgents.title")}</h3>
          <Button
            size="small"
            variant="ghost-muted"
            disabled={agentsQuery.isFetching}
            onClick={() => void agentsQuery.refetch()}
          >
            {language.t("common.refresh")}
          </Button>
        </div>
        <p class="mb-2 text-11-regular text-v2-text-text-muted">
          {language.t("settings.externalAgents.description")}
        </p>
        <SettingsList variant="catalog">
          <For each={agentsQuery.data?.available ? agentsQuery.data.agents : []}>
            {(agent) => renderCard(agent)}
          </For>
        </SettingsList>
      </div>
    </Show>
  )
}
