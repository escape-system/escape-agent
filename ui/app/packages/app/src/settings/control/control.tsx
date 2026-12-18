import { For, Match, Show, Switch, createMemo, createSignal, type Component } from "solid-js"
import { Switch as ToggleSwitch } from "@escape/ui/switch"
import { TextInput } from "@escape/ui/text-input"
import {
  getPath,
  setPathPatch,
  useLiveConfig,
  type ConfigFieldSchema,
  type MigrationReport,
} from "./api"
import "./control.css"

function formatTime(ms: number | undefined): string {
  if (!ms) return "—"
  try {
    return new Date(ms).toLocaleTimeString()
  } catch {
    return String(ms)
  }
}

export const SettingsConfigCenter: Component = () => {
  const cfg = useLiveConfig()
  const [search, setSearch] = createSignal("")
  const [activeSection, setActiveSection] = createSignal<string>("all")
  const [migrationReport, setMigrationReport] = createSignal<MigrationReport>()

  const filteredSections = createMemo(() => {
    const schema = cfg.schema()
    if (!schema) return []
    const q = search().trim().toLowerCase()
    const selected = activeSection()
    return schema.sections
      .slice()
      .sort((a, b) => a.order - b.order)
      .filter((sec) => selected === "all" || sec.id === selected)
      .map((sec) => ({
        section: sec,
        fields: schema.fields.filter((f) => {
          if (f.section !== sec.id || f.kind === "rules") return false
          if (!q) return true
          return (
            f.label.toLowerCase().includes(q) ||
            f.path.toLowerCase().includes(q) ||
            f.description.toLowerCase().includes(q)
          )
        }),
      }))
      .filter((entry) => entry.fields.length > 0)
  })

  const valueOf = (field: ConfigFieldSchema) => {
    const v = getPath(cfg.state()?.effective, field.path)
    return v === undefined ? field.default : v
  }

  const sourceOf = (field: ConfigFieldSchema) => cfg.state()?.sources[field.path] ?? "default"

  const runMigrate = async () => {
    const report = await cfg.migrateLegacy(false)
    if (report) setMigrationReport(report)
  }

  return (
    <div class="flex flex-col gap-3" data-testid="settings-config-center">
      <div class="flex flex-col gap-1">
        <h2 class="text-18-medium">Config Center</h2>
        <p class="text-12-regular opacity-75">
          Live Escape Agent configuration with zero restarts. Every edit validates against the schema, creates a backup snapshot, writes atomically, and hot-reloads immediately.
        </p>
      </div>

      <div class="escape-ctrl-status">
        <div class="flex flex-wrap items-center gap-3 text-12-regular">
          <span>
            <span class="escape-ctrl-live-dot" />
            <strong>Live · No restart</strong>
          </span>
          <span class="escape-ctrl-badge">rev #{cfg.state()?.revision ?? 0}</span>
          <span class="opacity-75">
            Last reload: {cfg.state()?.lastReloadSource ?? "startup"} ({formatTime(cfg.state()?.lastReloadAt)})
          </span>
          <Show when={cfg.state()?.globalPath}>
            {(path) => <span class="escape-ctrl-badge" title={path()}>{path()}</span>}
          </Show>
        </div>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="escape-ctrl-btn"
            disabled={cfg.saving()}
            onClick={() => void cfg.reload()}
          >
            Reload from disk
          </button>
        </div>
      </div>

      <Show when={cfg.toast()}>
        {(msg) => (
          <div
            role="status"
            class="rounded-md border border-green-500/40 bg-green-500/10 px-3 py-2 text-12-medium"
          >
            {msg()}
          </div>
        )}
      </Show>

      <Show when={cfg.error() ?? cfg.queryError()}>
        {(msg) => (
          <div
            role="alert"
            class="rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-12-regular"
          >
            {msg()}
          </div>
        )}
      </Show>

      <Show when={cfg.state()?.legacy?.available}>
        <div class="escape-ctrl-card" data-testid="legacy-migrate-banner">
          <div class="escape-ctrl-card-head">
            <div>
              <div class="text-13-medium">Legacy `~/.config/opencode` detected</div>
              <div class="text-11-regular opacity-75">
                Copy accounts, models cache, and config into Escape Agent safely (originals are never deleted).
              </div>
            </div>
            <button
              type="button"
              class="escape-ctrl-btn escape-ctrl-btn-primary"
              disabled={cfg.saving()}
              onClick={() => void runMigrate()}
            >
              Import legacy config
            </button>
          </div>
          <Show when={migrationReport()}>
            {(report) => (
              <div class="p-3 text-12-regular opacity-85">
                Copied: {report().copiedFiles.join(", ") || "none"} · Config:{" "}
                {report().migratedConfig ?? "skipped"} · Skipped: {report().skippedFiles.join(", ") || "none"}
              </div>
            )}
          </Show>
        </div>
      </Show>

      <Show when={(cfg.state()?.diagnostics.length ?? 0) > 0}>
        <div class="escape-ctrl-card">
          <div class="escape-ctrl-card-head">
            <span class="text-12-medium">Diagnostics ({cfg.state()?.diagnostics.length})</span>
          </div>
          <For each={cfg.state()?.diagnostics ?? []}>
            {(diag) => (
              <div class="escape-ctrl-row text-11-regular">
                <span class="escape-ctrl-badge">{diag.path}</span>
                <span class="opacity-85">{diag.message}</span>
              </div>
            )}
          </For>
        </div>
      </Show>

      <div class="flex flex-wrap items-center gap-2">
        <TextInput
          type="search"
          class="w-72"
          placeholder="Search settings, keys, descriptions…"
          value={search()}
          onInput={(e) => setSearch(e.currentTarget.value)}
        />
      </div>

      <div class="escape-ctrl-pills">
        <button
          type="button"
          class="escape-ctrl-pill"
          data-active={activeSection() === "all"}
          onClick={() => setActiveSection("all")}
        >
          All
        </button>
        <For each={(cfg.schema()?.sections ?? []).slice().sort((a, b) => a.order - b.order)}>
          {(sec) => (
            <button
              type="button"
              class="escape-ctrl-pill"
              data-active={activeSection() === sec.id}
              onClick={() => setActiveSection(sec.id)}
            >
              {sec.label}
            </button>
          )}
        </For>
      </div>

      <Show when={!cfg.loading()} fallback={<div class="text-12-regular opacity-70">Loading live configuration…</div>}>
        <For each={filteredSections()}>
          {(group) => (
            <div class="escape-ctrl-card">
              <div class="escape-ctrl-card-head">
                <div>
                  <div class="text-14-medium">{group.section.label}</div>
                  <div class="text-11-regular opacity-70">{group.section.description}</div>
                </div>
                <button
                  type="button"
                  class="escape-ctrl-btn"
                  disabled={cfg.saving()}
                  onClick={() => void cfg.resetPaths([], group.section.id)}
                >
                  Reset section
                </button>
              </div>
              <For each={group.fields}>
                {(field) => (
                  <div class="escape-ctrl-row" data-field={field.path}>
                    <div class="flex min-w-[220px] flex-1 flex-col gap-0.5">
                      <div class="flex flex-wrap items-center gap-2">
                        <span class="text-13-medium">{field.label}</span>
                        <span class="escape-ctrl-badge">{field.path}</span>
                        <span class="escape-ctrl-badge" data-source={sourceOf(field)}>
                          {sourceOf(field)}
                        </span>
                      </div>
                      <span class="text-11-regular opacity-75">{field.description}</span>
                    </div>
                    <div class="flex items-center gap-2">
                      <FieldControl
                        field={field}
                        value={valueOf(field)}
                        disabled={cfg.saving()}
                        onSave={(next) => void cfg.patch(setPathPatch(field.path, next), field.path)}
                      />
                      <Show when={sourceOf(field) !== "default"}>
                        <button
                          type="button"
                          class="escape-ctrl-btn"
                          title="Reset to default"
                          disabled={cfg.saving()}
                          onClick={() => void cfg.resetPaths([field.path])}
                        >
                          Reset
                        </button>
                      </Show>
                    </div>
                  </div>
                )}
              </For>
            </div>
          )}
        </For>
      </Show>
    </div>
  )
}

const FieldControl: Component<{
  field: ConfigFieldSchema
  value: unknown
  disabled: boolean
  onSave: (value: unknown) => void
}> = (props) => {
  const [draft, setDraft] = createSignal("")

  const currentText = () => {
    if (props.value === null || props.value === undefined) return ""
    if (Array.isArray(props.value)) return props.value.join(", ")
    if (typeof props.value === "object") return JSON.stringify(props.value, null, 2)
    return String(props.value)
  }

  return (
    <Switch
      fallback={
        <TextInput
          type="text"
          class="w-60"
          value={draft() || currentText()}
          placeholder={props.field.nullable ? "(default)" : ""}
          onInput={(e) => setDraft(e.currentTarget.value)}
          onBlur={() => {
            const text = draft().trim()
            setDraft("")
            if (!text && props.field.nullable) {
              props.onSave(null)
              return
            }
            if (text && text !== currentText()) props.onSave(text)
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") e.currentTarget.blur()
          }}
        />
      }
    >
      <Match when={props.field.kind === "bool"}>
        <ToggleSwitch
          checked={Boolean(props.value)}
          onChange={(checked) => props.onSave(checked)}
          hideLabel
        >
          {props.field.label}
        </ToggleSwitch>
      </Match>
      <Match when={props.field.kind === "enum"}>
        <select
          class="escape-ctrl-select"
          value={String(props.value ?? props.field.default ?? "")}
          disabled={props.disabled}
          onChange={(e) => props.onSave(e.currentTarget.value)}
        >
          <For each={props.field.options ?? []}>
            {(opt) => <option value={opt}>{opt}</option>}
          </For>
        </select>
      </Match>
      <Match when={props.field.kind === "integer" || props.field.kind === "number"}>
        <TextInput
          type="number"
          class="w-28"
          numeric
          min={props.field.min !== undefined ? String(props.field.min) : undefined}
          max={props.field.max !== undefined ? String(props.field.max) : undefined}
          step={props.field.kind === "integer" ? "1" : "any"}
          value={currentText()}
          onBlur={(e) => {
            const raw = e.currentTarget.value.trim()
            if (!raw && props.field.nullable) {
              props.onSave(null)
              return
            }
            const parsed = Number(raw)
            if (Number.isFinite(parsed) && parsed !== props.value) {
              props.onSave(props.field.kind === "integer" ? Math.round(parsed) : parsed)
            }
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") e.currentTarget.blur()
          }}
        />
      </Match>
      <Match when={props.field.kind === "string_array"}>
        <TextInput
          type="text"
          class="w-64"
          placeholder="comma, separated, values"
          value={currentText()}
          onBlur={(e) => {
            const next = e.currentTarget.value
              .split(",")
              .map((s) => s.trim())
              .filter(Boolean)
            if (JSON.stringify(next) !== JSON.stringify(props.value ?? [])) {
              props.onSave(next)
            }
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") e.currentTarget.blur()
          }}
        />
      </Match>
      <Match when={props.field.kind === "json"}>
        <span class="escape-ctrl-badge">Edit in JSONC tab</span>
      </Match>
    </Switch>
  )
}
