import { For, Show, type Component } from "solid-js"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { ProviderIcon } from "@opencode/ui/provider-icon"
import { Switch } from "@opencode/ui/switch"
import { useLanguage } from "@/runtime/i18n/language"
import { SettingsSearchEmpty } from "@/settings/search-empty"
import { modelRef, type RegistryModel } from "./api"
import { percentUsed, type ModelGroup } from "./models-helpers"

export const ModelsCatalogColumn: Component<{
  groups: ModelGroup[]
  filteredCount: number
  searching: boolean
  search: string
  saving: boolean
  focus: string
  expanded: (providerID: string) => boolean
  favorite: (model: RegistryModel) => boolean
  visible: (model: RegistryModel) => boolean
  relative: (untilMs: number) => string | undefined
  formatCost: (value: number) => string
  onFocus: (ref: string) => void
  onToggleFavorite: (model: RegistryModel) => void
  onSetVisibility: (model: RegistryModel, next: boolean) => void
  onSetGroupCollapsed: (providerID: string, collapsed: boolean) => void
  onSetAllCollapsed: (collapsed: boolean) => void
}> = (props) => {
  const language = useLanguage()
  const refOf = (model: RegistryModel) => modelRef(model.providerID, model.id)

  function ModelRow(rowProps: { model: RegistryModel }) {
    const model = rowProps.model
    const note = () => model.note
    const percent = () => percentUsed(model)
    const progress = () => {
      const value = percent()
      return value === undefined ? undefined : { percent: Math.round(value) }
    }
    const price = () => model.cost?.[0]
    const focused = () => props.focus === refOf(model)

    return (
      <div
        data-component="settings-models-row"
        data-focused={focused() ? "" : undefined}
        class="flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-v2-border-border-muted py-2 first:border-t-0"
        onClick={(event) => {
          const target = event.target
          if (target instanceof Element && target.closest("[data-row-control]")) return
          props.onFocus(refOf(model))
        }}
      >
        <div class="flex min-w-0 flex-1 flex-col gap-0.5">
          <div class="flex min-w-0 items-center gap-1.5">
            <span class="min-w-0 truncate text-12-regular text-v2-text-text-base">{model.name}</span>
            <Show when={note()}>
              {(value) => (
                <span
                  class="flex min-w-0 shrink-0 items-center gap-1 text-v2-icon-icon-muted"
                  title={value()}
                  aria-label={language.t("settings.models.note.indicator", { note: value() })}
                >
                  <Icon name="outline-text" size="small" />
                  <bdi class="max-w-40 truncate text-12-regular text-v2-text-text-muted">{value()}</bdi>
                </span>
              )}
            </Show>
            <Show when={model.unavailable}>
              {(value) => (
                <span
                  data-component="settings-models-unavailable-badge"
                  class="shrink-0 rounded-full border border-v2-state-border-warning bg-v2-state-bg-warning px-1.5 text-12-regular text-v2-state-fg-warning"
                  title={value().message ?? value().kind}
                >
                  <Show
                    when={props.relative(value().untilMs)}
                    fallback={language.t("settings.models.unavailable.badgeNow", { kind: value().kind })}
                  >
                    {(until) => language.t("settings.models.unavailable.badge", { kind: value().kind, until: until() })}
                  </Show>
                </span>
              )}
            </Show>
            <For each={model.variants ?? []}>
              {(variant) => <span class="shrink-0 text-12-regular text-v2-text-text-faint">{variant}</span>}
            </For>
          </div>
          <div class="flex flex-wrap items-center gap-2 text-12-regular text-v2-text-text-muted">
            <span class="whitespace-nowrap" aria-label={language.t("settings.models.cost.title")}>
              <Show when={price()} fallback={<span aria-hidden="true">—</span>}>
                {(cost) => (
                  <>
                    <span class="sr-only">{language.t("settings.models.cost.title")}: </span>
                    {props.formatCost(cost().input)}
                    <span aria-hidden="true"> / </span>
                    {props.formatCost(cost().output)}
                  </>
                )}
              </Show>
            </span>
            <Show when={model.usage}>
              {(usage) => <span>{language.t("settings.models.usage.requests", { requests: usage().requests })}</span>}
            </Show>
          </div>
        </div>
        <div class="flex shrink-0 items-center gap-1.5" data-row-control>
          <Show
            when={progress()}
            fallback={
              <span class="w-24 text-end text-12-regular text-v2-text-text-faint">
                {language.t("settings.models.usage.unknown")}
              </span>
            }
          >
            {(value) => (
              <div
                class="h-1.5 w-24 overflow-hidden rounded-full bg-v2-background-bg-layer-02"
                role="progressbar"
                aria-label={language.t("settings.models.usage.bar", { model: model.name })}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={value().percent}
                aria-valuetext={`${value().percent}%`}
              >
                <div
                  class="h-full rounded-full bg-v2-text-text-accent transition-all duration-300"
                  style={{ width: `${value().percent}%` }}
                />
              </div>
            )}
          </Show>
          <button
            type="button"
            class="flex size-6 items-center justify-center rounded text-12-regular text-v2-text-text-muted hover:text-v2-text-text-base focus-visible:outline focus-visible:outline-2 focus-visible:outline-v2-border-border-focus disabled:opacity-50"
            aria-pressed={props.favorite(model)}
            aria-label={language.t("settings.models.favorite.toggle", { model: model.name })}
            disabled={props.saving}
            onClick={() => props.onToggleFavorite(model)}
          >
            <span aria-hidden="true">{props.favorite(model) ? "★" : "☆"}</span>
          </button>
          <Switch checked={props.visible(model)} onChange={(next) => props.onSetVisibility(model, next)} hideLabel>
            {language.t("settings.models.visible.toggle", { model: model.name })}
          </Switch>
        </div>
      </div>
    )
  }

  return (
    <section class="flex min-w-0 flex-col gap-3" aria-label={language.t("settings.models.column.catalog")}>
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-12-medium text-v2-text-text-base">{language.t("settings.models.column.catalog")}</h3>
        <div class="flex items-center gap-1">
          <Button size="small" variant="neutral" disabled={props.groups.length === 0} onClick={() => props.onSetAllCollapsed(false)}>
            {language.t("settings.models.catalog.expandAll")}
          </Button>
          <Button size="small" variant="neutral" disabled={props.groups.length === 0} onClick={() => props.onSetAllCollapsed(true)}>
            {language.t("settings.models.catalog.collapseAll")}
          </Button>
        </div>
      </div>
      <Show
        when={props.filteredCount > 0}
        fallback={
          <Show when={props.searching} fallback={<div class="settings-models-status">{language.t("dialog.model.empty")}</div>}>
            <div class="settings-tab-search-empty">
              <SettingsSearchEmpty query={props.search} />
            </div>
          </Show>
        }
      >
        <For each={props.groups}>
          {(group) => (
            <section class="flex min-w-0 flex-col" data-component="settings-models-provider">
              <h3 class="settings-models-group-header">
                <button
                  type="button"
                  class="settings-models-group-trigger"
                  aria-expanded={props.expanded(group.providerID)}
                  onClick={() => props.onSetGroupCollapsed(group.providerID, props.expanded(group.providerID))}
                >
                  <span class="settings-models-group-chevron">
                    <Icon name="chevron-down" size="small" classList={{ collapsed: !props.expanded(group.providerID) }} />
                  </span>
                  <span class="settings-models-group-label">
                    <ProviderIcon
                      id={group.providerID === "antigravity-acp" ? "google" : group.providerID}
                      class="size-4 shrink-0"
                    />
                    <bdi class="settings-models-group-title">{group.providerID}</bdi>
                    <span class="text-12-regular text-v2-text-text-faint">
                      {language.t("settings.models.catalog.count", { count: group.models.length })}
                    </span>
                  </span>
                </button>
              </h3>
              <Show when={props.expanded(group.providerID)}>
                <div class="flex flex-col">
                  <For each={group.models}>{(model) => <ModelRow model={model} />}</For>
                </div>
              </Show>
            </section>
          )}
        </For>
      </Show>
    </section>
  )
}
