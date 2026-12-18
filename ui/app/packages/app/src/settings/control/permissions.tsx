import { For, Show, createMemo, createSignal, type Component } from "solid-js"
import { Switch as ToggleSwitch } from "@escape/ui/switch"
import { TextInput } from "@escape/ui/text-input"
import { getPath, useLiveConfig, type PermissionRuleItem } from "./api"
import "./control.css"

export const SettingsPermissions: Component = () => {
  const cfg = useLiveConfig()
  const [newAction, setNewAction] = createSignal("read")
  const [newResource, setNewResource] = createSignal("*")
  const [newEffect, setNewEffect] = createSignal<"allow" | "ask" | "deny">("allow")

  const [testAgent, setTestAgent] = createSignal("explore")
  const [testAction, setTestAction] = createSignal("shell")
  const [testResource, setTestResource] = createSignal("ls -la /tmp && find /tmp")
  const [testResult, setTestResult] = createSignal<string>()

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
    await cfg.patch(
      {
        permissions: next,
      },
      "permissions",
    )
  }

  const addRule = () => {
    const action = newAction().trim()
    const resource = newResource().trim()
    if (!action || !resource) return
    void saveRules([...rules(), { action, resource, effect: newEffect() }])
  }

  const removeRule = (index: number) => {
    const next = rules().filter((_, idx) => idx !== index)
    void saveRules(next)
  }

  const moveRule = (index: number, delta: number) => {
    const list = rules().slice()
    const target = index + delta
    if (target < 0 || target >= list.length) return
    const [item] = list.splice(index, 1)
    list.splice(target, 0, item)
    void saveRules(list)
  }

  const runTest = async () => {
    const res = await cfg.api.request("/api/config/evaluate", {
      method: "POST",
      body: JSON.stringify({
        agent: testAgent().trim() || undefined,
        action: testAction().trim(),
        resource: testResource().trim(),
      }),
    })
    if (res.ok) {
      const data = (await res.json()) as { effect: string; shellSearchPolicy: string }
      setTestResult(`Result: ${data.effect.toUpperCase()} (shell search policy: ${data.shellSearchPolicy})`)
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
        <h2 class="text-18-medium">Permissions & Search Access</h2>
        <p class="text-12-regular opacity-75">
          All permissions default to <strong>allow</strong> and gitignored/hidden paths are readable out of the box (excluding `.git/` and protected credential stores). Every change takes effect immediately with no restart.
        </p>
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
          <div class="text-14-medium">Global Policy & Search Defaults</div>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">Default permission effect</div>
            <div class="text-11-regular opacity-75">Decision applied when no rule matches.</div>
          </div>
          <select
            class="escape-ctrl-select"
            value={defaultEffect()}
            onChange={(e) =>
              void cfg.patch({ permissions_policy: { default_effect: e.currentTarget.value } }, "default_effect")
            }
          >
            <option value="allow">allow (open)</option>
            <option value="ask">ask</option>
            <option value="deny">deny</option>
          </select>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">Shell search command policy</div>
            <div class="text-11-regular opacity-75">
              Controls `ls`, `find`, `rg`, `grep`, `cat`, `head`, `tail`, `awk`, `sed` in `shell`.
            </div>
          </div>
          <select
            class="escape-ctrl-select"
            value={shellPolicy()}
            onChange={(e) =>
              void cfg.patch(
                { permissions_policy: { shell_search_policy: e.currentTarget.value } },
                "shell_search_policy",
              )
            }
          >
            <option value="allow">allow (all agents)</option>
            <option value="deny_readonly">deny_readonly (explore/heavy)</option>
            <option value="deny_all">deny_all</option>
          </select>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">Include gitignored paths by default</div>
            <div class="text-11-regular opacity-75">
              Allows `glob`, `grep`, and `/api/fs/find` to traverse `node_modules/`, `target/`, `dist/`.
            </div>
          </div>
          <ToggleSwitch
            checked={includeGitignored()}
            onChange={(checked) =>
              void cfg.patch({ tools: { search: { include_gitignored: checked } } }, "include_gitignored")
            }
            hideLabel
          >
            Include gitignored
          </ToggleSwitch>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">Include hidden files by default</div>
            <div class="text-11-regular opacity-75">Includes dotfiles/folders (`.git/` stays excluded).</div>
          </div>
          <ToggleSwitch
            checked={includeHidden()}
            onChange={(checked) =>
              void cfg.patch({ tools: { search: { include_hidden: checked } } }, "include_hidden")
            }
            hideLabel
          >
            Include hidden
          </ToggleSwitch>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">Code Intel indexes gitignored dirs</div>
            <div class="text-11-regular opacity-75">Off by default so `node_modules`/`target` do not exhaust RAM.</div>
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
            Code intel gitignored
          </ToggleSwitch>
        </div>
        <div class="escape-ctrl-row">
          <div>
            <div class="text-13-medium">Whole-file read default</div>
            <div class="text-11-regular opacity-75">Return full files when `offset`/`limit` are omitted.</div>
          </div>
          <ToggleSwitch
            checked={wholeDefault()}
            onChange={(checked) => void cfg.patch({ tools: { read: { whole_default: checked } } }, "whole_default")}
            hideLabel
          >
            Whole-file read
          </ToggleSwitch>
        </div>
      </div>

      <div class="escape-ctrl-card">
        <div class="escape-ctrl-card-head">
          <div class="text-14-medium">Ordered Permission Rules (last match wins)</div>
          <button
            type="button"
            class="escape-ctrl-btn"
            onClick={() => void saveRules([{ action: "*", resource: "*", effect: "allow" }])}
          >
            Reset to Allow All
          </button>
        </div>
        <For each={rules()}>
          {(rule, idx) => (
            <div class="escape-ctrl-row">
              <div class="flex flex-wrap items-center gap-2 text-12-regular">
                <span class="escape-ctrl-badge">#{idx() + 1}</span>
                <span class="escape-ctrl-badge">{rule.action}</span>
                <span class="opacity-60">on</span>
                <span class="escape-ctrl-badge">{rule.resource}</span>
                <span class="escape-ctrl-badge">{rule.effect}</span>
              </div>
              <div class="flex items-center gap-1">
                <button type="button" class="escape-ctrl-btn" onClick={() => moveRule(idx(), -1)}>
                  ↑
                </button>
                <button type="button" class="escape-ctrl-btn" onClick={() => moveRule(idx(), 1)}>
                  ↓
                </button>
                <button type="button" class="escape-ctrl-btn escape-ctrl-btn-danger" onClick={() => removeRule(idx())}>
                  Remove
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
              placeholder="action (e.g. read, shell, *)"
              value={newAction()}
              onInput={(e) => setNewAction(e.currentTarget.value)}
            />
            <TextInput
              type="text"
              class="w-48"
              placeholder="resource (e.g. *.env, *)"
              value={newResource()}
              onInput={(e) => setNewResource(e.currentTarget.value)}
            />
            <select
              class="escape-ctrl-select"
              value={newEffect()}
              onChange={(e) => setNewEffect(e.currentTarget.value as "allow" | "ask" | "deny")}
            >
              <option value="allow">allow</option>
              <option value="ask">ask</option>
              <option value="deny">deny</option>
            </select>
            <button type="button" class="escape-ctrl-btn escape-ctrl-btn-primary" onClick={addRule}>
              Add rule
            </button>
          </div>
        </div>
      </div>

      <div class="escape-ctrl-card">
        <div class="escape-ctrl-card-head">
          <div class="text-14-medium">Live Rule Tester</div>
        </div>
        <div class="escape-ctrl-row">
          <div class="flex flex-wrap items-center gap-2">
            <TextInput
              type="text"
              class="w-28"
              placeholder="agent"
              value={testAgent()}
              onInput={(e) => setTestAgent(e.currentTarget.value)}
            />
            <TextInput
              type="text"
              class="w-28"
              placeholder="action"
              value={testAction()}
              onInput={(e) => setTestAction(e.currentTarget.value)}
            />
            <TextInput
              type="text"
              class="w-64"
              placeholder="resource"
              value={testResource()}
              onInput={(e) => setTestResource(e.currentTarget.value)}
            />
            <button type="button" class="escape-ctrl-btn escape-ctrl-btn-primary" onClick={() => void runTest()}>
              Evaluate
            </button>
          </div>
        </div>
        <Show when={testResult()}>
          {(text) => <div class="px-4 py-2 text-12-medium">{text()}</div>}
        </Show>
      </div>
    </div>
  )
}
