import { For, Show, createMemo, createSignal, type Component } from "solid-js"
import { Switch as ToggleSwitch } from "@escape/ui/switch"
import { TextInput } from "@escape/ui/text-input"
import { useLanguage } from "@/runtime/i18n/language"
import { extractServerError } from "@/runtime/server/api-fetch"
import { getPath, useLiveConfig, type PermissionRuleItem } from "./api"
import "./control.css"

export const SettingsPermissions: Component = () => {
  const cfg = useLiveConfig()
  const language = useLanguage()
  const [newAction, setNewAction] = createSignal("read")
  const [newResource, setNewResource] = createSignal("*")
  const [newEffect, setNewEffect] = createSignal<"allow" | "ask" | "deny">("allow")

  const [testAgent, setTestAgent] = createSignal("explore")
  const [testAction, setTestAction] = createSignal("shell")
  const [testResource, setTestResource] = createSignal("ls -la /tmp && find /tmp")
  const [testResult, setTestResult] = createSignal<string>()
  const [testError, setTestError] = createSignal<string>()
  const [testing, setTesting] = createSignal(false)

  const rules = createMemo<PermissionRuleItem[]>(() => {
    const raw = cfg.state()?.effective?.permissions
    if (!Array.isArray(raw)) return [{ action: "*", resource: "*", effect: "allow" }]
    return raw.map((item) => {
      const rec = item as Record<string, unknown>
      return {
        action: String(rec.action ?? "*"),
        resource: String(rec.resource ?? "*"),
        effect: (rec.effect === "deny" || rec.effect === "ask" ? rec.effect : "allow") as
          | "allow"
          | "ask"
          | "deny",
      }
    })
  })

  const saveRules = async (next: PermissionRuleItem[]) => {
    if (cfg.saving()) return
    await cfg.patch(
      {
        permissions: next,
      },
      "permissions",
    )
  }

  const addRule = () => {
    if (cfg.saving()) return
    const action = newAction().trim()
    const resource = newResource().trim()
    if (!action || !resource) return
    void saveRules([...rules(), { action, resource, effect: newEffect() }])
  }

  const removeRule = (index: number) => {
    if (cfg.saving()) return
    const next = rules().filter((_, idx) => idx !== index)
    void saveRules(next)
  }

  const moveRule = (index: number, delta: number) => {
    if (cfg.saving()) return
    const list = rules().slice()
    const target = index + delta
    if (target < 0 || target >= list.length) return
    const [item] = list.splice(index, 1)
    list.splice(target, 0, item)
    void saveRules(list)
  }

  const runTest = async () => {
    if (testing()) return
    setTesting(true)
    setTestResult(undefined)
    setTestError(undefined)
    try {
      const res = await cfg.api.request("/api/config/evaluate", {
        method: "POST",
        body: JSON.stringify({
          agent: testAgent().trim() || undefined,
          action: testAction().trim(),
          resource: testResource().trim(),
        }),
      })
      if (!res.ok) {
        setTestError(await extractServerError(res))
        return
      }
      const data = (await res.json()) as { effect: string; shellSearchPolicy: string }
      setTestResult(
        language.t("settings.permissions.tester.result", {
          effect: data.effect.toUpperCase(),
          policy: data.shellSearchPolicy,
        }),
      )
    } catch (err) {
      setTestError(err instanceof Error ? err.message : String(err))
    } finally {
      setTesting(false)
    }
  }

  const defaultEffect = () => String(cfg.state()?.permissionsDefault ?? "allow")
  const shellPolicy = () => String(cfg.state()?.shellSearchPolicy ?? "allow")
  const includeGitignored = () => Boolean(getPath(cfg.state()?.effective, "tools.search.include_gitignored") ?? true)
  const includeHidden = () => Boolean(getPath(cfg.state()?.effective, "tools.search.include_hidden") ?? true)
  const codeIntelGitignored = () =>
    Boolean(getPath(cfg.state()?.effective, "tools.search.code_intel_include_gitignored") ?? false)
  const wholeDefault = () => Boolean(getPath(cfg.state()?.effective, "tools.read.whole_default") ?? false)

  return (
    <div class="flex flex-col gap-3" data-testid="settings-permissions">
      <div class="flex flex-col gap-1">
        <h2 class="text-18-medium">{language.t("settings.permissions.title")}</h2>
        <p class="text-12-regular opacity-75">{language.t("settings.permissions.description")}</p>
      </div>

      <Show when={cfg.toast()}>
        {(msg) => (
          <div class="rounded-md border border-green-500/40 bg-green-500/10 px-3 py-2 text-12-medium">{msg()}</div>
        )}
      </Show>
      <Show when={cfg.error()}>
        {(msg) => (
          <div class="rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-12-regular">{msg()}</div>
        )}
      </Show>

      <div class="escape-ctrl-card">
        <div class="escape-ctrl-card-head">
          <div class="text-14-medium">{language.t("settings.permissions.global.title")}</div>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">{language.t("settings.permissions.defaultEffect.title")}</div>
            <div class="text-11-regular opacity-75">{language.t("settings.permissions.defaultEffect.description")}</div>
          </div>
          <select
            class="escape-ctrl-select"
            value={defaultEffect()}
            disabled={cfg.saving()}
            onChange={(e) =>
              void cfg.patch({ permissions_policy: { default_effect: e.currentTarget.value } }, "default_effect")
            }
          >
            <option value="allow">{language.t("settings.permissions.option.allowOpen")}</option>
            <option value="ask">ask</option>
            <option value="deny">deny</option>
          </select>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">{language.t("settings.permissions.shellSearch.title")}</div>
            <div class="text-11-regular opacity-75">{language.t("settings.permissions.shellSearch.description")}</div>
          </div>
          <select
            class="escape-ctrl-select"
            value={shellPolicy()}
            disabled={cfg.saving()}
            onChange={(e) =>
              void cfg.patch(
                { permissions_policy: { shell_search_policy: e.currentTarget.value } },
                "shell_search_policy",
              )
            }
          >
            <option value="allow">{language.t("settings.permissions.option.allowAll")}</option>
            <option value="deny_readonly">{language.t("settings.permissions.option.denyReadonly")}</option>
            <option value="deny_all">deny_all</option>
          </select>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">{language.t("settings.permissions.gitignored.title")}</div>
            <div class="text-11-regular opacity-75">{language.t("settings.permissions.gitignored.description")}</div>
          </div>
          <ToggleSwitch
            checked={includeGitignored()}
            onChange={(checked) =>
              void cfg.patch({ tools: { search: { include_gitignored: checked } } }, "include_gitignored")
            }
            hideLabel
          >
            {language.t("settings.permissions.gitignored.title")}
          </ToggleSwitch>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">{language.t("settings.permissions.hidden.title")}</div>
            <div class="text-11-regular opacity-75">{language.t("settings.permissions.hidden.description")}</div>
          </div>
          <ToggleSwitch
            checked={includeHidden()}
            onChange={(checked) =>
              void cfg.patch({ tools: { search: { include_hidden: checked } } }, "include_hidden")
            }
            hideLabel
          >
            {language.t("settings.permissions.hidden.title")}
          </ToggleSwitch>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">{language.t("settings.permissions.codeIntel.title")}</div>
            <div class="text-11-regular opacity-75">{language.t("settings.permissions.codeIntel.description")}</div>
          </div>
          <ToggleSwitch
            checked={codeIntelGitignored()}
            onChange={(checked) =>
              void cfg.patch(
                { tools: { search: { code_intel_include_gitignored: checked } } },
                "code_intel_include_gitignored",
              )
            }
            hideLabel
          >
            {language.t("settings.permissions.codeIntel.title")}
          </ToggleSwitch>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">{language.t("settings.permissions.wholeRead.title")}</div>
            <div class="text-11-regular opacity-75">{language.t("settings.permissions.wholeRead.description")}</div>
          </div>
          <ToggleSwitch
            checked={wholeDefault()}
            onChange={(checked) => void cfg.patch({ tools: { read: { whole_default: checked } } }, "whole_default")}
            hideLabel
          >
            {language.t("settings.permissions.wholeRead.title")}
          </ToggleSwitch>
        </div>
      </div>

      <div class="escape-ctrl-card">
        <div class="escape-ctrl-card-head">
          <div class="text-14-medium">{language.t("settings.permissions.rules.title")}</div>
          <button
            type="button"
            class="escape-ctrl-btn"
            disabled={cfg.saving()}
            onClick={() => void saveRules([{ action: "*", resource: "*", effect: "allow" }])}
          >
            {language.t("settings.permissions.rules.resetAll")}
          </button>
        </div>
        <For each={rules()}>
          {(rule, idx) => (
            <div class="escape-ctrl-row">
              <div class="flex flex-wrap items-center gap-2 text-12-regular">
                <span class="escape-ctrl-badge">#{idx() + 1}</span>
                <span class="escape-ctrl-badge">{rule.action}</span>
                <span class="opacity-60">{language.t("settings.permissions.rules.on")}</span>
                <span class="escape-ctrl-badge">{rule.resource}</span>
                <span class="escape-ctrl-badge">{rule.effect}</span>
              </div>
              <div class="flex items-center gap-1">
                <button
                  type="button"
                  class="escape-ctrl-btn"
                  disabled={cfg.saving() || idx() === 0}
                  onClick={() => moveRule(idx(), -1)}
                >
                  ↑
                </button>
                <button
                  type="button"
                  class="escape-ctrl-btn"
                  disabled={cfg.saving() || idx() === rules().length - 1}
                  onClick={() => moveRule(idx(), 1)}
                >
                  ↓
                </button>
                <button
                  type="button"
                  class="escape-ctrl-btn escape-ctrl-btn-danger"
                  disabled={cfg.saving()}
                  onClick={() => removeRule(idx())}
                >
                  {language.t("common.remove")}
                </button>
              </div>
            </div>
          )}
        </For>
        <div class="escape-ctrl-row">
          <div class="flex flex-wrap items-center gap-2">
            <TextInput
              type="text"
              class="w-32"
              placeholder={language.t("settings.permissions.rules.actionPlaceholder")}
              value={newAction()}
              onInput={(e) => setNewAction(e.currentTarget.value)}
            />
            <TextInput
              type="text"
              class="w-48"
              placeholder={language.t("settings.permissions.rules.resourcePlaceholder")}
              value={newResource()}
              onInput={(e) => setNewResource(e.currentTarget.value)}
            />
            <select
              class="escape-ctrl-select"
              value={newEffect()}
              disabled={cfg.saving()}
              onChange={(e) => setNewEffect(e.currentTarget.value as "allow" | "ask" | "deny")}
            >
              <option value="allow">allow</option>
              <option value="ask">ask</option>
              <option value="deny">deny</option>
            </select>
            <button
              type="button"
              class="escape-ctrl-btn escape-ctrl-btn-primary"
              disabled={cfg.saving()}
              onClick={addRule}
            >
              {language.t("settings.permissions.rules.add")}
            </button>
          </div>
        </div>
      </div>

      <div class="escape-ctrl-card">
        <div class="escape-ctrl-card-head">
          <div class="text-14-medium">{language.t("settings.permissions.tester.title")}</div>
        </div>
        <div class="escape-ctrl-row">
          <div class="flex flex-wrap items-center gap-2">
            <TextInput
              type="text"
              class="w-28"
              placeholder={language.t("settings.permissions.tester.agent")}
              value={testAgent()}
              onInput={(e) => setTestAgent(e.currentTarget.value)}
            />
            <TextInput
              type="text"
              class="w-28"
              placeholder={language.t("settings.permissions.tester.action")}
              value={testAction()}
              onInput={(e) => setTestAction(e.currentTarget.value)}
            />
            <TextInput
              type="text"
              class="w-64"
              placeholder={language.t("settings.permissions.tester.resource")}
              value={testResource()}
              onInput={(e) => setTestResource(e.currentTarget.value)}
            />
            <button
              type="button"
              class="escape-ctrl-btn escape-ctrl-btn-primary"
              disabled={testing()}
              onClick={() => void runTest()}
            >
              {language.t("settings.permissions.tester.evaluate")}
            </button>
          </div>
        </div>
        <Show when={testResult()}>
          {(text) => <div class="px-4 py-2 text-12-medium">{text()}</div>}
        </Show>
        <Show when={testError()}>
          {(text) => (
            <div role="alert" class="px-4 py-2 text-12-regular text-red-400">
              {text()}
            </div>
          )}
        </Show>
      </div>
    </div>
  )
}
