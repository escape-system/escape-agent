import { Badge } from "@escape/ui/badge"
import { Button } from "@escape/ui/button"
import { Dialog, DialogBody, DialogHeader, DialogTitleGroup } from "@escape/ui/dialog"
import { Icon } from "@escape/ui/icon"
import { TextInput } from "@escape/ui/text-input"
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { showToast } from "@/shell/notifications/toast"
import {
  isExternalAuthBusy,
  isExternalInstallBusy,
  useExternalAgentActions,
  useExternalAgents,
  type ExternalAgentStatus,
} from "./external-agents-api"
import {
  EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES,
  availabilityLabelKey,
  availabilityVariant,
  downloadPercent,
  formatBytes,
  formatVersionBadge,
  installPhaseLabelKey,
} from "./external-agent-helpers"

export function DialogExternalAgent(props: { agentId: string; autoStartSignIn?: boolean }) {
  const language = useLanguage()
  const platform = usePlatform()
  const agentsQuery = useExternalAgents()
  const actions = useExternalAgentActions()

  const [busyAction, setBusyAction] = createSignal(false)
  const [newProfileLabel, setNewProfileLabel] = createSignal("")
  const [ptyInput, setPtyInput] = createSignal("")
  const [manualInstallOpen, setManualInstallOpen] = createSignal(false)
  const [manualAuthOpen, setManualAuthOpen] = createSignal(false)
  const [copiedKey, setCopiedKey] = createSignal<string>()
  const [autoStarted, setAutoStarted] = createSignal(false)
  let copyTimer: ReturnType<typeof setTimeout> | undefined
  let ptyOutputRef: HTMLPreElement | undefined

  onCleanup(() => {
    if (copyTimer !== undefined) clearTimeout(copyTimer)
  })

  const agent = createMemo<ExternalAgentStatus | undefined>(() => {
    const data = agentsQuery.data
    if (!data?.available) return undefined
    return data.agents.find((entry) => entry.descriptor.id === props.agentId)
  })

  createEffect(() => {
    const lines = agent()?.authFlow?.outputLines
    if (lines && lines.length > 0 && ptyOutputRef) {
      ptyOutputRef.scrollTop = ptyOutputRef.scrollHeight
    }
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

  const runAction = async (fn: () => Promise<unknown>, successTitle?: string) => {
    setBusyAction(true)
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
      setBusyAction(false)
    }
  }

  const triggerAuth = (deviceCode = false) => {
    const current = agent()
    if (!current) return
    void runAction(() => actions.startAuth(current.descriptor.id, { deviceCode }))
  }

  // Optional one-click entry from the row's "Sign in" button when already installed.
  createEffect(() => {
    if (!props.autoStartSignIn || autoStarted()) return
    const current = agent()
    if (current && current.installed && !current.signedIn && !isExternalAuthBusy(current.authFlow?.status)) {
      setAutoStarted(true)
      triggerAuth(false)
    }
  })

  return (
    <Show
      when={agent()}
      fallback={
        <Dialog size="medium">
          <DialogHeader>
            <DialogTitleGroup title={props.agentId} description={language.t("settings.externalAgents.description")} />
          </DialogHeader>
          <DialogBody>
            <p class="text-12-regular text-v2-text-text-muted">{language.t("settings.externalAgents.status.unavailable")}</p>
          </DialogBody>
        </Dialog>
      }
    >
      {(st) => {
        const desc = () => st().descriptor
        const install = () => st().install
        const authFlow = () => st().authFlow
        const installBusy = () => isExternalInstallBusy(install()?.phase)
        const authBusy = () => isExternalAuthBusy(authFlow()?.status)
        const pct = () => downloadPercent(st())
        const busy = () => busyAction() || installBusy()
        const showManualInstall = () => !st().canInstall || manualInstallOpen()
        const showManualAuth = () => manualAuthOpen() || authFlow()?.status === "failed"

        return (
          <Dialog size="large">
            <DialogHeader>
              <DialogTitleGroup
                title={desc().displayName}
                description={desc().description}
              />
            </DialogHeader>
            <DialogBody>
              <div class="ea-agent-dialog-body" data-scrollable>
                <div class="flex flex-wrap items-center gap-1.5">
                  <Badge variant="subtle">{desc().vendor}</Badge>
                  <Badge variant={availabilityVariant(st().availability)}>
                    {language.t(availabilityLabelKey(st().availability))}
                  </Badge>
                  <Show when={formatVersionBadge(st().installedVersion)}>
                    {(ver) => <Badge variant="subtle">{ver()}</Badge>}
                  </Show>
                  <Show when={st().installed}>
                    <Badge variant="subtle">
                      {st().managedInstall
                        ? language.t("settings.externalAgents.source.managed")
                        : language.t("settings.externalAgents.source.system")}
                    </Badge>
                  </Show>
                  <Show when={st().signedIn}>
                    <Badge variant="accent">{language.t("settings.externalAgents.signedIn")}</Badge>
                  </Show>
                </div>

                {/* Runtime / Install section */}
                <section class="ea-agent-panel">
                  <div class="ea-agent-panel-header">
                    <span class="ea-agent-panel-title">{language.t("settings.externalAgents.runtimeTitle")}</span>
                    <div class="flex flex-wrap items-center gap-1.5">
                      <Show when={installBusy()}>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          disabled={busyAction()}
                          onClick={() => void runAction(() => actions.cancelInstall(desc().id))}
                        >
                          {language.t("ui.common.cancel")}
                        </Button>
                      </Show>
                      <Show when={!installBusy() && st().canInstall}>
                        <Button
                          size="small"
                          variant={st().installed ? "outline" : "submit"}
                          disabled={busy()}
                          onClick={() =>
                            void runAction(
                              () => actions.startInstall(desc().id),
                              language.t("settings.externalAgents.installStarted"),
                            )
                          }
                        >
                          {st().installed
                            ? language.t("settings.externalAgents.update")
                            : language.t("settings.externalAgents.install")}
                        </Button>
                      </Show>
                      <Show when={!installBusy() && st().canUninstall}>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          disabled={busy()}
                          onClick={() =>
                            void runAction(
                              () => actions.uninstall(desc().id),
                              language.t("settings.externalAgents.uninstalled"),
                            )
                          }
                        >
                          {language.t("settings.externalAgents.uninstall")}
                        </Button>
                      </Show>
                    </div>
                  </div>

                  <p class="ea-agent-status-line">
                    {st().installed
                      ? st().binaryPath ?? language.t("settings.externalAgents.status.ready")
                      : install()?.unsupportedReason ?? language.t("settings.externalAgents.notInstalledNote")}
                  </p>

                  <Show when={installBusy() && install()}>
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
                            <Show when={pct() !== undefined}>
                              <span class="ea-update-progress-pct">{pct()}%</span>
                            </Show>
                          </span>
                        </div>
                        <div
                          class="ea-update-progress-track"
                          role="progressbar"
                          aria-valuemin={0}
                          aria-valuemax={100}
                          aria-valuenow={pct()}
                        >
                          <div
                            class="ea-update-progress-fill"
                            data-indeterminate={pct() === undefined ? "true" : undefined}
                            style={{ width: pct() !== undefined ? `${pct()}%` : undefined }}
                          />
                        </div>
                        <Show when={ins().logTail}>
                          {(line) => <div class="ea-agent-log-tail">{line()}</div>}
                        </Show>
                      </div>
                    )}
                  </Show>

                  <Show when={install()?.phase === "failed" && install()?.error}>
                    {(err) => (
                      <p role="alert" class="ea-agent-status-line" data-tone="error">
                        {err()}
                      </p>
                    )}
                  </Show>

                  <Show when={desc().installCommand}>
                    {(cmd) => (
                      <div class="flex flex-col gap-2">
                        <Show when={st().canInstall}>
                          <button
                            type="button"
                            class="ea-agent-disclosure-btn"
                            aria-expanded={manualInstallOpen()}
                            onClick={() => setManualInstallOpen((v) => !v)}
                          >
                            {language.t("settings.externalAgents.manualInstall")}
                            <Icon name={manualInstallOpen() ? "chevron-down" : "chevron-right"} size="small" />
                          </button>
                        </Show>
                        <Show when={showManualInstall()}>
                          <div class="ea-agent-code-box">
                            <code>{cmd()}</code>
                            <Button
                              size="small"
                              variant="ghost-muted"
                              onClick={() => void copyText("install-cmd", cmd())}
                            >
                              {copiedKey() === "install-cmd"
                                ? language.t("settings.externalAgents.copied")
                                : language.t("settings.externalAgents.copyCommand")}
                            </Button>
                          </div>
                        </Show>
                      </div>
                    )}
                  </Show>
                </section>

                {/* Account / Sign-in section */}
                <section class="ea-agent-panel">
                  <div class="ea-agent-panel-header">
                    <span class="ea-agent-panel-title">{language.t("settings.externalAgents.authTitle")}</span>
                    <div class="flex flex-wrap items-center gap-1.5">
                      <Show when={authBusy()}>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          disabled={busyAction()}
                          onClick={() => void runAction(() => actions.cancelAuth(desc().id))}
                        >
                          {language.t("ui.common.cancel")}
                        </Button>
                      </Show>
                      <Show when={!authBusy() && st().installed}>
                        <Button
                          size="small"
                          variant="submit"
                          disabled={busy()}
                          onClick={() => triggerAuth(false)}
                        >
                          {st().signedIn
                            ? language.t("settings.externalAgents.reconnect")
                            : language.t("settings.externalAgents.signIn")}
                        </Button>
                        <Show when={desc().supportsDeviceCode === true}>
                          <Button
                            size="small"
                            variant="outline"
                            disabled={busy()}
                            onClick={() => triggerAuth(true)}
                          >
                            {language.t("settings.externalAgents.deviceCodeSignIn")}
                          </Button>
                        </Show>
                      </Show>
                      <Show when={st().signedIn}>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          disabled={busy()}
                          onClick={() =>
                            void runAction(
                              () => actions.logout(desc().id, st().activeProfileId),
                              language.t("settings.externalAgents.signedOut"),
                            )
                          }
                        >
                          {language.t("settings.externalAgents.signOut")}
                        </Button>
                      </Show>
                    </div>
                  </div>

                  <Show when={authFlow()?.status === "pending" || authFlow()?.status === "starting"}>
                    <div class="ea-agent-auth-banner" role="status" aria-live="polite">
                      <div class="flex min-w-0 flex-1 flex-col gap-1">
                        <span class="text-12-medium text-v2-text-text-base">
                          {authFlow()?.message ?? language.t("settings.externalAgents.authWaiting")}
                        </span>
                        <Show when={authFlow()?.userCode}>
                          {(code) => (
                            <div class="flex flex-wrap items-center gap-2">
                              <span class="text-11-regular text-v2-text-text-muted">
                                {language.t("settings.externalAgents.deviceCodeLabel")}
                              </span>
                              <span class="ea-agent-device-code">{code()}</span>
                              <Button
                                size="small"
                                variant="ghost-muted"
                                onClick={() => void copyText("device-code", code())}
                              >
                                {copiedKey() === "device-code"
                                  ? language.t("settings.externalAgents.copied")
                                  : language.t("settings.externalAgents.copyCommand")}
                              </Button>
                            </div>
                          )}
                        </Show>
                      </div>
                      <Show when={authFlow()?.authUrl}>
                        {(url) => (
                          <div class="flex items-center gap-1.5">
                            <Button
                              size="small"
                              variant="submit"
                              onClick={() => platform.openExternal(url())}
                            >
                              {language.t("settings.externalAgents.openSignInPage")}
                            </Button>
                            <Button
                              size="small"
                              variant="ghost-muted"
                              onClick={() => void copyText("auth-url", url())}
                            >
                              {copiedKey() === "auth-url"
                                ? language.t("settings.externalAgents.copied")
                                : language.t("settings.externalAgents.copyLink")}
                            </Button>
                          </div>
                        )}
                      </Show>
                    </div>
                  </Show>

                  <Show when={authFlow()?.status === "pending" && authFlow()?.interactive}>
                    <div class="ea-agent-pty-box">
                      <Show when={(authFlow()?.outputLines?.length ?? 0) > 0}>
                        <pre ref={ptyOutputRef} class="ea-agent-pty-output">
                          {(authFlow()?.outputLines ?? []).join("\n")}
                        </pre>
                      </Show>
                      <form
                        class="flex flex-wrap items-center gap-1.5"
                        onSubmit={(e) => {
                          e.preventDefault()
                          const payload = `${ptyInput()}\r`
                          void runAction(async () => {
                            await actions.sendAuthInput(desc().id, payload)
                            setPtyInput("")
                          })
                        }}
                      >
                        <div class="min-w-[160px] flex-1">
                          <TextInput
                            value={ptyInput()}
                            maxLength={EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES - 1}
                            disabled={busyAction()}
                            placeholder={language.t("settings.externalAgents.ptyInputPlaceholder")}
                            onInput={(e) => setPtyInput(e.currentTarget.value)}
                          />
                        </div>
                        <Button size="small" variant="submit" type="submit" disabled={busyAction()}>
                          {language.t("settings.externalAgents.ptySend")}
                        </Button>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          type="button"
                          disabled={busyAction()}
                          onClick={() => void runAction(() => actions.sendAuthInput(desc().id, "\x1b[A"))}
                        >
                          ↑
                        </Button>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          type="button"
                          disabled={busyAction()}
                          onClick={() => void runAction(() => actions.sendAuthInput(desc().id, "\x1b[B"))}
                        >
                          ↓
                        </Button>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          type="button"
                          disabled={busyAction()}
                          onClick={() => void runAction(() => actions.sendAuthInput(desc().id, "\r"))}
                        >
                          Enter
                        </Button>
                        <Button
                          size="small"
                          variant="ghost-muted"
                          type="button"
                          disabled={busyAction()}
                          onClick={() => void runAction(() => actions.sendAuthInput(desc().id, "\x03"))}
                        >
                          Ctrl+C
                        </Button>
                      </form>
                    </div>
                  </Show>

                  <Show when={authFlow()?.status === "failed" && authFlow()?.error}>
                    {(err) => (
                      <p role="alert" class="ea-agent-status-line" data-tone="error">
                        {err()}
                      </p>
                    )}
                  </Show>

                  <Show when={desc().loginCommand}>
                    {(cmd) => (
                      <div class="flex flex-col gap-2">
                        <button
                          type="button"
                          class="ea-agent-disclosure-btn"
                          aria-expanded={showManualAuth()}
                          onClick={() => setManualAuthOpen((v) => !v)}
                        >
                          {language.t("settings.externalAgents.authTrouble")}
                          <Icon name={showManualAuth() ? "chevron-down" : "chevron-right"} size="small" />
                        </button>
                        <Show when={showManualAuth()}>
                          <div class="ea-agent-code-box">
                            <code>{cmd()}</code>
                            <Button
                              size="small"
                              variant="ghost-muted"
                              onClick={() => void copyText("login-cmd", cmd())}
                            >
                              {copiedKey() === "login-cmd"
                                ? language.t("settings.externalAgents.copied")
                                : language.t("settings.externalAgents.copyLogin")}
                            </Button>
                          </div>
                        </Show>
                      </div>
                    )}
                  </Show>
                </section>

                {/* Usage / Quota section (only when runtime exposes official endpoint) */}
                <Show when={st().canRefreshUsage}>
                  <section class="ea-agent-panel">
                    <div class="ea-agent-panel-header">
                      <div class="flex items-center gap-2">
                        <span class="ea-agent-panel-title">{language.t("settings.externalAgents.usageTitle")}</span>
                        <Show when={st().usage?.planType}>
                          {(plan) => <Badge variant="subtle">{plan()}</Badge>}
                        </Show>
                      </div>
                      <Button
                        size="small"
                        variant="outline"
                        disabled={busy() || !st().installed}
                        onClick={() => void runAction(() => actions.refreshUsage(desc().id))}
                      >
                        {language.t("settings.externalAgents.refreshUsage")}
                      </Button>
                    </div>
                    <Show
                      when={st().usage?.available && (st().usage?.windows.length ?? 0) > 0}
                      fallback={
                        <p class="ea-agent-status-line">
                          {st().usage?.message ?? language.t("settings.externalAgents.usageEmpty")}
                        </p>
                      }
                    >
                      <div class="ea-agent-usage-grid">
                        <For each={st().usage?.windows ?? []}>
                          {(win) => {
                            const remaining = Math.max(0, Math.round(100 - win.usedPercent))
                            return (
                              <div class="ea-agent-usage-row">
                                <div class="ea-agent-usage-meta">
                                  <span>{win.label}</span>
                                  <span class="font-medium text-v2-text-text-base">
                                    {remaining}% {language.t("settings.externalAgents.remaining")}
                                  </span>
                                </div>
                                <div class="ea-agent-usage-track" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={remaining}>
                                  <div class="ea-agent-usage-fill" style={{ width: `${remaining}%` }} />
                                </div>
                              </div>
                            )
                          }}
                        </For>
                      </div>
                    </Show>
                  </section>
                </Show>

                {/* Isolated profiles section */}
                <Show when={st().canManageProfiles}>
                  <section class="ea-agent-panel">
                    <div class="ea-agent-panel-header">
                      <span class="ea-agent-panel-title">{language.t("settings.externalAgents.profilesTitle")}</span>
                      <span class="text-11-regular text-v2-text-text-faint">
                        {language.t("settings.externalAgents.profilesNote")}
                      </span>
                    </div>

                    <Show when={(st().profiles?.length ?? 0) > 0}>
                      <div class="ea-agent-profile-list">
                        <For each={st().profiles ?? []}>
                          {(profile) => (
                            <div class="ea-agent-profile-row" data-active={profile.active ? "true" : undefined}>
                              <div class="flex min-w-0 items-center gap-2">
                                <span class="truncate text-12-medium text-v2-text-text-base">{profile.label}</span>
                                <Show when={profile.active}>
                                  <Badge variant="accent">{language.t("settings.externalAgents.activeProfile")}</Badge>
                                </Show>
                                <Show when={profile.signedIn}>
                                  <Badge variant="subtle">{language.t("settings.externalAgents.signedIn")}</Badge>
                                </Show>
                              </div>
                              <div class="flex shrink-0 items-center gap-1.5">
                                <Show when={!profile.active}>
                                  <Button
                                    size="small"
                                    variant="ghost-muted"
                                    disabled={busy()}
                                    onClick={() => void runAction(() => actions.selectProfile(desc().id, profile.id))}
                                  >
                                    {language.t("settings.externalAgents.useProfile")}
                                  </Button>
                                </Show>
                                <Button
                                  size="small"
                                  variant="ghost-muted"
                                  disabled={busy()}
                                  onClick={() => void runAction(() => actions.removeProfile(desc().id, profile.id))}
                                >
                                  {language.t("settings.externalAgents.removeProfile")}
                                </Button>
                              </div>
                            </div>
                          )}
                        </For>
                      </div>
                    </Show>

                    <form
                      class="flex flex-wrap items-center gap-2"
                      onSubmit={(e) => {
                        e.preventDefault()
                        const label = newProfileLabel().trim()
                        if (!label) return
                        void runAction(async () => {
                          await actions.addProfile(desc().id, label)
                          setNewProfileLabel("")
                        })
                      }}
                    >
                      <div class="min-w-[180px] flex-1">
                        <TextInput
                          value={newProfileLabel()}
                          disabled={busy()}
                          placeholder={language.t("settings.externalAgents.newProfilePlaceholder")}
                          onInput={(e) => setNewProfileLabel(e.currentTarget.value)}
                        />
                      </div>
                      <Button size="small" variant="outline" type="submit" disabled={busy() || !newProfileLabel().trim()}>
                        {language.t("settings.externalAgents.addProfile")}
                      </Button>
                    </form>
                  </section>
                </Show>

                <div class="flex flex-wrap items-center justify-between gap-2 text-11-regular text-v2-text-text-faint">
                  <span>{language.t("settings.externalAgents.tosNote")}</span>
                  <Show when={desc().docsUrl}>
                    {(url) => (
                      <Button size="small" variant="ghost-muted" onClick={() => platform.openExternal(url())}>
                        <Icon name="link" size="small" />
                        {language.t("settings.externalAgents.docs")}
                      </Button>
                    )}
                  </Show>
                </div>
              </div>
            </DialogBody>
          </Dialog>
        )
      }}
    </Show>
  )
}
