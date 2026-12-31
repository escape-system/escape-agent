import { For, Match, Show, Switch, createMemo, createSignal, type Component } from "solid-js"
import { Switch as ToggleSwitch } from "@escape/ui/switch"
import { TextInput } from "@escape/ui/text-input"
import { useLanguage } from "@/runtime/i18n/language"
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
  const language = useLanguage()
  const [search, setSearch] = createSignal("")
  const [activeSection, setActiveSection] = createSignal<string>("all")
  const [showPaths, setShowPaths] = createSignal(false)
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

  const sourceOf = (field: ConfigFieldSchema) => cfg.state()?.sources?.[field.path] ?? "default"

  const runMigrate = async () => {
    const report = await cfg.migrateLegacy(false)
    if (report) setMigrationReport(report)
  }

  return (
    <div class="flex flex-col gap-4" data-testid="settings-config-center">
      <div class="settings-tab-header">
        <div class="settings-tab-heading">
          <h2 class="settings-tab-title">{language.t("settings.control.title")}</h2>
          <p class="settings-tab-description">{language.t("settings.control.description")}</p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="escape-ctrl-btn"
            aria-pressed={showPaths()}
            onClick={() => setShowPaths((prev) => !prev)}
          >
            {showPaths() ? language.t("settings.control.hideKeys") : language.t("settings.control.showKeys")}
          </button>
          <button
            type="button"
            class="escape-ctrl-btn"
            disabled={cfg.saving()}
            onClick={() => void cfg.reload()}
          >
            {language.t("settings.control.reload")}
          </button>
        </div>
      </div>

      <div class="escape-ctrl-status">
        <div class="flex flex-wrap items-center gap-2.5 text-12-regular">
          <span class="inline-flex items-center font-medium">
            <span class="escape-ctrl-live-dot" />
            {language.t("settings.control.liveRevision", { revision: String(cfg.state()?.revision ?? 0) })}
          </span>
          <span class="opacity-65">
            {cfg.state()?.lastReloadSource ?? "startup"} ({formatTime(cfg.state()?.lastReloadAt)})
          </span>
        </div>
        <Show when={showPaths() && cfg.state()?.globalPath}>
          {(path) => (
            <span class="escape-ctrl-badge max-w-full truncate" title={path()}>
              {path()}
            </span>
          )}
        </Show>
      </div>

      <Show when={cfg.toast()}>
        {(msg) => (
          <div role="status" class="escape-ctrl-notice" data-tone="ok">
            {msg()}
          </div>
        )}
      </Show>

      <Show when={cfg.error() ?? cfg.queryError()}>
        {(msg) => (
          <div role="alert" class="escape-ctrl-notice" data-tone="error">
            {msg()}
          </div>
        )}
      </Show>

      <Show when={cfg.state()?.legacy?.available}>
        <div class="escape-ctrl-card" data-testid="legacy-migrate-banner">
          <div class="escape-ctrl-card-head">
            <div class="min-w-0">
              <div class="text-13-medium">{language.t("settings.control.legacy.title")}</div>
              <div class="text-12-regular opacity-70">{language.t("settings.control.legacy.description")}</div>
            </div>
            <button
              type="button"
              class="escape-ctrl-btn escape-ctrl-btn-primary shrink-0"
              disabled={cfg.saving()}
              onClick={() => void runMigrate()}
            >
              {language.t("settings.control.legacy.import")}
            </button>
          </div>
          <Show when={migrationReport()}>
            {(report) => (
              <div class="px-4 py-2.5 text-12-regular opacity-80">
                {language.t("settings.control.legacy.summary", {
                  copied: report().copiedFiles.join(", ") || language.t("common.none"),
                  config: report().migratedConfig ?? language.t("settings.control.legacy.skipped"),
                  skipped: report().skippedFiles.join(", ") || language.t("common.none"),
                })}
              </div>
            )}
          </Show>
        </div>
      </Show>

      <Show when={(cfg.state()?.diagnostics?.length ?? 0) > 0}>
        <div class="escape-ctrl-card">
          <div class="escape-ctrl-card-head">
            <span class="text-13-medium">
              {language.t("settings.control.diagnostics", { count: String(cfg.state()?.diagnostics?.length ?? 0) })}
            </span>
          </div>
          <For each={cfg.state()?.diagnostics ?? []}>
            {(diag) => (
              <div class="escape-ctrl-row text-12-regular">
                <span class="escape-ctrl-badge">{diag.path}</span>
                <span class="min-w-0 flex-1 opacity-85">{diag.message}</span>
              </div>
            )}
          </For>
        </div>
      </Show>

      <div class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div class="escape-ctrl-pills min-w-0 flex-1">
          <button
            type="button"
            class="escape-ctrl-pill"
            data-active={activeSection() === "all"}
            onClick={() => setActiveSection("all")}
          >
            {language.t("settings.control.all")}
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
        <TextInput
          type="search"
          class="w-full sm:w-64 shrink-0"
          placeholder={language.t("settings.control.filterPlaceholder")}
          value={search()}
          onInput={(e) => setSearch(e.currentTarget.value)}
        />
      </div>

      <Show
        when={!cfg.loading()}
        fallback={<div class="py-6 text-13-regular opacity-70">{language.t("settings.control.loading")}</div>}
      >
        <For each={filteredSections()}>
          {(group) => (
            <div class="escape-ctrl-card">
              <div class="escape-ctrl-card-head">
                <div class="min-w-0">
                  <div class="text-14-medium">{group.section.label}</div>
                  <div class="text-12-regular opacity-70">{group.section.description}</div>
                </div>
                <button
                  type="button"
                  class="escape-ctrl-btn shrink-0"
                  disabled={cfg.saving()}
                  onClick={() => void cfg.resetPaths([], group.section.id)}
                >
                  {language.t("settings.control.resetSection")}
                </button>
              </div>
              <For each={group.fields}>
                {(field) => (
                  <div class="escape-ctrl-row" data-field={field.path}>
                    <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                      <div class="flex flex-wrap items-center gap-2">
                        <span class="text-13-medium">{field.label}</span>
                        <Show when={showPaths()}>
                          <span class="escape-ctrl-badge">{field.path}</span>
                        </Show>
                        <Show when={sourceOf(field) !== "default"}>
                          <span class="escape-ctrl-badge" data-source={sourceOf(field)}>
                            {sourceOf(field)}
                          </span>
                        </Show>
                      </div>
                      <span class="text-12-regular opacity-70">{field.description}</span>
                    </div>
                    <div class="flex w-full sm:w-auto flex-wrap items-center justify-end gap-2">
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
                          title={language.t("settings.control.resetDefault")}
                          disabled={cfg.saving()}
                          onClick={() => void cfg.resetPaths([field.path])}
                        >
                          {language.t("common.reset")}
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
  const language = useLanguage()
  const [draft, setDraft] = createSignal<string | undefined>(undefined)
  const [jsonError, setJsonError] = createSignal<string | undefined>(undefined)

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
          class="w-full sm:w-60"
          value={draft() ?? currentText()}
          placeholder={props.field.nullable ? language.t("settings.control.defaultPlaceholder") : ""}
          onInput={(e) => setDraft(e.currentTarget.value)}
          onBlur={() => {
            const raw = draft()
            setDraft(undefined)
            if (raw === undefined) return
            const text = raw.trim()
            if (!text && props.field.nullable) {
              props.onSave(null)
              return
            }
            if (text !== currentText()) props.onSave(text)
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") e.currentTarget.blur()
            if (e.key === "Escape") {
              setDraft(undefined)
              e.currentTarget.blur()
            }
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
      <Match when={props.field.kind === "model"}>
        <TextInput
          type="text"
          class="w-full sm:w-64 font-mono"
          value={draft() ?? currentText()}
          placeholder={language.t("settings.control.modelPlaceholder")}
          aria-label={props.field.label}
          onInput={(e) => setDraft(e.currentTarget.value)}
          onBlur={() => {
            const raw = draft()
            setDraft(undefined)
            if (raw === undefined) return
            const text = raw.trim()
            if (!text && props.field.nullable) {
              props.onSave(null)
              return
            }
            if (text !== currentText()) props.onSave(text)
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") e.currentTarget.blur()
            if (e.key === "Escape") {
              setDraft(undefined)
              e.currentTarget.blur()
            }
          }}
        />
      </Match>
      <Match when={props.field.kind === "enum"}>
        <select
          class="escape-ctrl-select w-full sm:w-auto min-w-[140px]"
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
          class="w-full sm:w-28"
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
          class="w-full sm:w-64"
          placeholder={language.t("settings.control.arrayPlaceholder")}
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
        <div class="flex w-full sm:w-80 flex-col gap-1.5">
          <textarea
            rows={4}
            class="escape-ctrl-textarea"
            value={draft() ?? currentText()}
            disabled={props.disabled}
            onInput={(e) => {
              setDraft(e.currentTarget.value)
              setJsonError(undefined)
            }}
          />
          <Show when={jsonError()}>
            {(err) => <span class="text-11-regular text-red-400">{err()}</span>}
          </Show>
          <Show when={draft() !== undefined}>
            <div class="flex justify-end gap-2">
              <button
                type="button"
                class="escape-ctrl-btn"
                onClick={() => {
                  setDraft(undefined)
                  setJsonError(undefined)
                }}
              >
                {language.t("common.cancel")}
              </button>
              <button
                type="button"
                class="escape-ctrl-btn escape-ctrl-btn-primary"
                disabled={props.disabled}
                onClick={() => {
                  try {
                    const parsed = JSON.parse(draft() ?? "null")
                    setJsonError(undefined)
                    setDraft(undefined)
                    props.onSave(parsed)
                  } catch (err) {
                    setJsonError(
                      err instanceof Error ? err.message : language.t("settings.control.invalidJson"),
                    )
                  }
                }}
              >
                {language.t("settings.control.applyJson")}
              </button>
            </div>
          </Show>
        </div>
      </Match>
    </Switch>
  )
}
