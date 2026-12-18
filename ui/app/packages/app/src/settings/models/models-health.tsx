import { For, Show, type Component } from "solid-js"
import { Collapsible } from "@escape/ui/collapsible"
import { useLanguage } from "@/runtime/i18n/language"
import { modelRef, type KeyHealth, type ModelHealth, type QuotaRule, type RegistryModel } from "./api"
import { CommitInput } from "./models-helpers"

export const ModelsHealthAndLimits: Component<{
  health: ModelHealth[]
  keyHealth: KeyHealth[]
  usageOpen: boolean
  isFetching: boolean
  saving: boolean
  allModels: RegistryModel[]
  focusRef: string
  quotaRule?: QuotaRule
  windowHours: number
  totalRequests: number
  totalCostUsd: number
  remainingPercent?: number
  relative: (untilMs: number) => string | undefined
  formatCost: (value: number) => string
  onUsageOpenChange: (open: boolean) => void
  onSetFocus: (ref: string) => void
  onSaveQuota: (key: "maxCostUsd" | "maxRequests", raw: string) => void
}> = (props) => {
  const language = useLanguage()
  const refOf = (m: RegistryModel) => modelRef(m.providerID, m.id)

  return (
    <>
      <div class="flex flex-col gap-1.5">
        <h3 class="text-12-medium text-v2-text-text-base">{language.t("settings.models.health.title")}</h3>
        <span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.health.description")}</span>
        <Show
          when={props.health.length > 0 || props.keyHealth.length > 0}
          fallback={<span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.health.empty")}</span>}
        >
          <ul class="flex flex-col gap-1">
            <For each={props.health}>
              {(entry) => (
                <li class="flex items-center justify-between gap-2 rounded border border-v2-border-border-base px-2 py-1">
                  <bdi class="min-w-0 truncate text-12-regular text-v2-text-text-base">{entry.reference}</bdi>
                  <span class="shrink-0 text-12-regular text-v2-text-text-muted" title={entry.message}>
                    <Show
                      when={props.relative(entry.untilMs)}
                      fallback={language.t("settings.models.unavailable.badgeNow", { kind: entry.kind })}
                    >
                      {(until) => language.t("settings.models.health.entry", { kind: entry.kind, until: until() })}
                    </Show>
                  </span>
                </li>
              )}
            </For>
            <For each={props.keyHealth}>
              {(entry) => (
                <li
                  data-testid="settings-models-key-health"
                  data-kind={entry.kind}
                  class="flex items-center justify-between gap-2 rounded border border-v2-border-border-base px-2 py-1"
                >
                  <bdi class="min-w-0 truncate text-12-regular text-v2-text-text-base">
                    {entry.providerID} · {entry.credentialID ?? language.t("settings.models.health.envKey")}
                  </bdi>
                  <span class="shrink-0 text-12-regular text-v2-text-text-muted">
                    <Show
                      when={props.relative(entry.untilMs)}
                      fallback={language.t("settings.models.health.keyNow", { kind: entry.kind })}
                    >
                      {(until) => language.t("settings.models.health.key", { kind: entry.kind, until: until() })}
                    </Show>
                  </span>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </div>

      <Collapsible
        variant="ghost"
        data-component="settings-models-limits"
        onOpenChange={(open: boolean) => props.onUsageOpenChange(open)}
      >
        <Collapsible.Trigger>
          <span>{language.t("settings.models.limits.title")}</span>
          <Show when={props.usageOpen && props.isFetching}>
            <span data-testid="settings-models-usage-refreshing" class="text-12-regular text-v2-text-text-faint">
              {language.t("settings.models.usage.refreshing")}
            </span>
          </Show>
          <Collapsible.Arrow />
        </Collapsible.Trigger>
        <Collapsible.Content>
          <div class="flex flex-col gap-3 pt-2">
            <div class="flex flex-col gap-1.5">
              <h3 class="text-12-medium text-v2-text-text-base">{language.t("settings.models.quota.title")}</h3>
              <span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.quota.description")}</span>
              <label class="text-12-regular text-v2-text-text-muted" for="settings-models-focus">
                {language.t("settings.models.focus.label")}
              </label>
              <select
                id="settings-models-focus"
                class="h-7 w-full rounded border border-v2-border-border-base bg-v2-background-bg-base px-2 text-12-regular text-v2-text-text-base"
                value={props.focusRef}
                onChange={(event) => props.onSetFocus(event.currentTarget.value)}
              >
                <For each={props.allModels}>{(model) => <option value={refOf(model)}>{model.name}</option>}</For>
              </select>
              <label class="text-12-regular text-v2-text-text-muted" for="settings-models-quota-cost">
                {language.t("settings.models.quota.maxCost")}
              </label>
              <CommitInput
                numeric
                value={props.quotaRule?.maxCostUsd !== undefined ? String(props.quotaRule.maxCostUsd) : ""}
                label={language.t("settings.models.quota.maxCost")}
                placeholder={language.t("settings.models.quota.unset")}
                disabled={props.saving}
                onCommit={(value) => props.onSaveQuota("maxCostUsd", value)}
              />
              <label class="text-12-regular text-v2-text-text-muted" for="settings-models-quota-requests">
                {language.t("settings.models.quota.maxRequests")}
              </label>
              <CommitInput
                numeric
                step="1"
                value={props.quotaRule?.maxRequests !== undefined ? String(props.quotaRule.maxRequests) : ""}
                label={language.t("settings.models.quota.maxRequests")}
                placeholder={language.t("settings.models.quota.unset")}
                disabled={props.saving}
                onCommit={(value) => props.onSaveQuota("maxRequests", value)}
              />
            </div>

            <div class="flex flex-col gap-1.5 rounded-md border border-v2-border-border-base px-3 py-2">
              <h3 class="text-12-medium text-v2-text-text-base">{language.t("settings.models.summary.title")}</h3>
              <div class="flex flex-wrap items-baseline justify-between gap-2 text-12-regular text-v2-text-text-muted">
                <span>{language.t("settings.models.summary.window")}</span>
                <span class="text-v2-text-text-base">
                  {language.t("settings.models.summary.hours", { hours: props.windowHours })}
                </span>
              </div>
              <div class="flex flex-wrap items-baseline justify-between gap-2 text-12-regular text-v2-text-text-muted">
                <span>{language.t("settings.models.summary.requests")}</span>
                <span class="text-v2-text-text-base">
                  {new Intl.NumberFormat(language.intl()).format(props.totalRequests)}
                </span>
              </div>
              <div class="flex flex-wrap items-baseline justify-between gap-2 text-12-regular text-v2-text-text-muted">
                <span>{language.t("settings.models.summary.cost")}</span>
                <span class="text-v2-text-text-base">{props.formatCost(props.totalCostUsd)}</span>
              </div>
              <div class="flex flex-wrap items-baseline justify-between gap-2 text-12-regular text-v2-text-text-muted">
                <span>{language.t("settings.models.summary.remaining")}</span>
                <span class="text-v2-text-text-base">
                  <Show when={props.remainingPercent !== undefined} fallback={language.t("settings.models.usage.unknown")}>
                    {`${Math.max(0, Math.min(100, Math.round(props.remainingPercent!)))}%`}
                  </Show>
                </span>
              </div>
              <Show when={props.saving}>
                <span class="text-12-regular text-v2-text-text-faint">{language.t("common.saving")}</span>
              </Show>
            </div>
          </div>
        </Collapsible.Content>
      </Collapsible>
    </>
  )
}
