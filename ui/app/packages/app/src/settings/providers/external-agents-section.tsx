import { Badge } from "@escape/ui/badge"
import { Button } from "@escape/ui/button"
import { Icon } from "@escape/ui/icon"
import { createSignal, For, onCleanup, Show, type Component } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { showToast } from "@/shell/notifications/toast"
import { SettingsList } from "@/settings/list"
import {
  useExternalAgents,
  type ExternalAgentAvailability,
  type ExternalAgentStatus,
} from "./external-agents-api"

function availabilityVariant(availability: ExternalAgentAvailability): "accent" | "subtle" | "neutral" {
  switch (availability) {
    case "ready":
      return "accent"
    case "auth-required":
    case "too-old":
      return "neutral"
    default:
      return "subtle"
  }
}

export const ExternalAgentsSection: Component<{
  onManageAntigravityAcp?: () => void
}> = (props) => {
  const language = useLanguage()
  const platform = usePlatform()
  const agentsQuery = useExternalAgents()
  const [copiedID, setCopiedID] = createSignal<string>()
  let copyTimer: ReturnType<typeof setTimeout> | undefined

  onCleanup(() => {
    if (copyTimer !== undefined) clearTimeout(copyTimer)
  })

  const availabilityLabel = (availability: ExternalAgentAvailability) => {
    switch (availability) {
      case "ready":
        return language.t("settings.externalAgents.status.ready")
      case "auth-required":
        return language.t("settings.externalAgents.status.authRequired")
      case "not-installed":
        return language.t("settings.externalAgents.status.notInstalled")
      case "too-old":
        return language.t("settings.externalAgents.status.tooOld")
      case "unavailable":
        return language.t("settings.externalAgents.status.unavailable")
      case "error":
        return language.t("settings.externalAgents.status.error")
    }
  }

  const copyCommand = async (id: string, command: string) => {
    try {
      await navigator.clipboard.writeText(command)
      setCopiedID(id)
      if (copyTimer !== undefined) clearTimeout(copyTimer)
      copyTimer = setTimeout(() => {
        copyTimer = undefined
        setCopiedID((current) => (current === id ? undefined : current))
      }, 1_500)
    } catch {
      showToast({ variant: "error", title: language.t("common.requestFailed") })
    }
  }

  const renderCard = (status: ExternalAgentStatus) => {
    const desc = status.descriptor
    const isAntigravity = desc.kind === "antigravity" && props.onManageAntigravityAcp

    return (
      <div class="settings-provider-row" data-component="external-agent-row" data-agent-id={desc.id}>
        <div class="settings-provider-lead min-w-0 flex-1">
          <div class="settings-provider-copy min-w-0 flex-1">
            <div class="settings-provider-main flex-wrap">
              <span class="settings-provider-name">{desc.displayName}</span>
              <Badge variant="subtle">{desc.vendor}</Badge>
              <Badge variant={availabilityVariant(status.availability)}>
                {availabilityLabel(status.availability)}
              </Badge>
              <Show when={status.installedVersion}>
                {(version) => <Badge variant="subtle">v{version()}</Badge>}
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
            <Show when={desc.subscriptionPlans.length > 0}>
              <div class="mt-1 flex flex-wrap gap-1.5">
                <For each={desc.subscriptionPlans}>
                  {(plan) => <span class="text-11-regular text-v2-text-text-faint">{plan}</span>}
                </For>
              </div>
            </Show>
            <Show when={status.message}>
              {(msg) => <p class="mt-1 text-11-regular text-v2-text-text-muted">{msg()}</p>}
            </Show>
            <Show when={!status.installed && desc.installHint}>
              {(hint) => (
                <p class="mt-1 font-mono text-11-regular text-v2-text-text-faint">{hint()}</p>
              )}
            </Show>
          </div>
        </div>
        <div class="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
          <Show when={desc.loginCommand}>
            {(cmd) => (
              <Button
                size="small"
                variant="ghost-muted"
                onClick={() => void copyCommand(desc.id, cmd())}
              >
                {copiedID() === desc.id
                  ? language.t("settings.externalAgents.copied")
                  : language.t("settings.externalAgents.copyLogin")}
              </Button>
            )}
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
          <Show when={isAntigravity}>
            <Button size="small" variant="neutral" onClick={() => props.onManageAntigravityAcp?.()}>
              {language.t("settings.externalAgents.manage")}
            </Button>
          </Show>
        </div>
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
