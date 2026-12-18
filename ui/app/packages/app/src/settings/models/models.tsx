import { type Component, Show, createEffect, createMemo, createResource, createSignal, onCleanup, type JSX } from "solid-js"
import { Button } from "@escape/ui/button"
import { Icon } from "@escape/ui/icon"
import { IconButton } from "@escape/ui/icon-button"
import { matchesModelSearch } from "@/providers/models/search"
import { useLanguage } from "@/runtime/i18n/language"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { SettingsSearchField } from "@/settings/search-field"
import {
  modelRef,
  ModelsSaveError,
  useAgentOptions,
  useModelsRegistry,
  type AgentOption,
  type ModelsConfigPatch,
  type RegistryModel,
} from "./api"
import {
  addToChain,
  applyChainMove,
  chainCandidates,
  CHAIN_SEARCH_LIMIT,
  type ChainSearchCommand,
  healthRemaining,
  MAX_CHAIN,
  removeFromChain,
  searchKey,
  searchState,
} from "./chain"
import { ModelsCatalogColumn } from "./models-catalog"
import { ModelsHealthAndLimits } from "./models-health"
import {
  ModelProvidersSchema,
  SYSTEM_ROLE_NAMES,
  clearKey,
  invalidModelRef,
  parseNumber,
  type ModelGroup,
} from "./models-helpers"
import { ModelsPolicyControls } from "./models-policy"

import "@/settings/settings.css"

export { ModelProvidersSchema }

export const SettingsModels: Component<{
  active?: boolean
  provider?: string
  onReveal?: () => void
  headerAction?: JSX.Element
}> = (props) => {
  const language = useLanguage()
  const [usageOpen, setUsageOpen] = createSignal(false)
  const models = useModelsRegistry({ usage: () => usageOpen() })
  const agents = useAgentOptions()

  const [search, setSearch] = createSignal("")
  const [scope, setScope] = createSignal("")
  const [focus, setFocus] = createSignal("")
  const [chainQuery, setChainQuery] = createSignal("")
  const [chainActive, setChainActive] = createSignal(0)
  const [chainOpen, setChainOpen] = createSignal(false)
  const [chainPending, setChainPending] = createSignal<string[]>([])
  const [searchCollapsed, setSearchCollapsed] = createSignal<Record<string, boolean>>({})
  const [favoriteOverride, setFavoriteOverride] = createSignal<Record<string, boolean>>({})
  const [visibilityOverride, setVisibilityOverride] = createSignal<Record<string, boolean>>({})
  const [saving, setSaving] = createSignal(false)
  const [error, setError] = createSignal<string>()
  const [now, setNow] = createSignal(Date.now())

  const timer = setInterval(() => setNow(Date.now()), 30_000)
  onCleanup(() => clearInterval(timer))

  const [collapse, setCollapse, , collapseReady] = persisted(
    Persist.global("settings.models.providers"),
    ModelProvidersSchema,
    { collapsed: {} },
  )
  const [collapseState] = createResource(
    () => collapseReady.promise ?? Promise.resolve(),
    (promise) => promise.then(() => collapse),
    { initialValue: collapse },
  )

  const snapshot = () => models.query.data
  const state = () => {
    const value = snapshot()
    return value?.available ? value.registry : undefined
  }
  const unavailable = () => {
    const value = snapshot()
    return value && !value.available ? value.message : undefined
  }
  const all = () => state()?.models ?? []
  const visibleAgents = () => (agents.data ?? []).filter((agent: AgentOption) => !agent.hidden)
  const primaryAgents = () => visibleAgents().filter((agent) => agent.mode === "primary")
  const subagents = () => visibleAgents().filter((agent) => agent.mode !== "primary")
  const systemRoles = (): AgentOption[] => {
    const hiddenBuiltins = (agents.data ?? []).filter((agent: AgentOption) => agent.hidden)
    const configuredRoles = Object.keys(state()?.chains ?? {})
    const roleNames = [...new Set([...SYSTEM_ROLE_NAMES, ...configuredRoles])]
    const synthesized: AgentOption[] = roleNames
      .filter(
        (name) =>
          !hiddenBuiltins.some((agent) => agent.name === name) && !visibleAgents().some((agent) => agent.name === name),
      )
      .map((name) => ({ id: name, name, mode: "all", hidden: true }))

    return [...hiddenBuiltins, ...synthesized]
  }
  const scopeAgent = (): AgentOption | undefined =>
    [...visibleAgents(), ...systemRoles()].find((agent) => agent.name === scope())
  const activeAgent = () => visibleAgents().find((agent) => agent.name === scope())

  const refOf = (model: RegistryModel) => modelRef(model.providerID, model.id)
  const favorite = (model: RegistryModel) => favoriteOverride()[refOf(model)] ?? model.favorite
  const visible = (model: RegistryModel) => visibilityOverride()[refOf(model)] ?? model.visible
  const favorites = () => all().filter((model) => favorite(model)).map(refOf)
  const hidden = () => all().filter((model) => !visible(model)).map(refOf)

  const searching = () => search().trim().length > 0
  const collapsed = (providerID: string) => collapseState().collapsed[providerID] ?? true
  const expanded = (providerID: string) =>
    searching() ? !(searchCollapsed()[providerID] ?? false) : !collapsed(providerID)

  const setGroupCollapsed = (providerID: string, value: boolean) => {
    if (searching()) {
      setSearchCollapsed((current) => ({ ...current, [providerID]: value }))
      return
    }
    setCollapse("collapsed", providerID, value)
  }

  const setAllCollapsed = (value: boolean) => {
    if (searching()) {
      setSearchCollapsed(Object.fromEntries(groups().map((group) => [group.providerID, value])))
      return
    }
    for (const group of groups()) setGroupCollapsed(group.providerID, value)
  }

  const formatCost = (value: number) =>
    new Intl.NumberFormat(language.intl(), {
      style: "currency",
      currency: "USD",
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    }).format(value)

  const relative = (untilMs: number): string | undefined => {
    const remaining = healthRemaining(untilMs, now())
    if (!remaining) return undefined
    return new Intl.RelativeTimeFormat(language.intl(), { numeric: "auto" }).format(remaining.value, remaining.unit)
  }

  const filtered = createMemo(() => {
    const query = search().trim()
    if (!query) return all()
    return all().filter((model) =>
      matchesModelSearch(query, [model.name, model.id, model.providerID, ...(model.variants ?? [])]),
    )
  })

  const groups = createMemo<ModelGroup[]>(() => {
    const byProvider = new Map<string, RegistryModel[]>()
    for (const model of filtered()) byProvider.set(model.providerID, [...(byProvider.get(model.providerID) ?? []), model])
    return [...byProvider.entries()]
      .map(([providerID, items]) => ({
        providerID,
        models: [...items].sort((a, b) => a.name.localeCompare(b.name)),
      }))
      .sort((a, b) => a.providerID.localeCompare(b.providerID))
  })

  const scopeChain = (): string[] => {
    const value = state()
    if (!value) return []
    const agent = scope()
    return agent ? (value.chains[agent] ?? value.chain) : value.chain
  }

  const agentChainDefined = () => {
    const value = state()
    const agent = scope()
    return !!(value && agent && value.chains[agent])
  }

  const focusRef = () => focus() || (all()[0] ? refOf(all()[0]) : "")
  const focusModel = () => all().find((model) => refOf(model) === focusRef())
  const modelAt = (ref: string) => all().find((model) => refOf(model) === ref)
  const nameAt = (ref: string) => modelAt(ref)?.name ?? ref

  const pinnedRef = () => {
    const model = activeAgent()?.model
    return model ? modelRef(model.providerID, model.id) : undefined
  }
  const organizerRef = () => state()?.chains?.organizer?.[0] ?? ""
  const heavyRef = () => state()?.chains?.heavy?.[0] ?? ""
  const sortedModels = () =>
    [...all()].sort((a, b) => a.name.localeCompare(b.name) || refOf(a).localeCompare(refOf(b)))

  const quotaRule = () => {
    const value = state()
    return value?.quota.models?.[focusRef()] ?? value?.quota.default
  }

  const remainingPercent = createMemo(() => {
    const values = all().flatMap((model) =>
      model.quota?.remainingPercent !== undefined ? [model.quota.remainingPercent] : [],
    )
    return values.length > 0 ? Math.min(...values) : undefined
  })

  async function persist(patch: ModelsConfigPatch, revert?: () => void) {
    setSaving(true)
    setError(undefined)
    try {
      await models.save(patch)
    } catch (cause) {
      revert?.()
      if (cause instanceof ModelsSaveError) {
        const ref = cause.status === 400 ? invalidModelRef(cause.message) : undefined
        setError(
          ref
            ? language.t("settings.models.error.invalidModel", { model: ref })
            : language.t("settings.models.error.save", { message: cause.message }),
        )
        return
      }
      setError(
        language.t("settings.models.error.save", { message: cause instanceof Error ? cause.message : String(cause) }),
      )
    } finally {
      setSaving(false)
    }
  }

  const toggleFavorite = (model: RegistryModel) => {
    const ref = refOf(model)
    const next = !favorite(model)
    const refs = new Set(favorites())
    if (next) refs.add(ref)
    else refs.delete(ref)
    setFavoriteOverride((current) => ({ ...current, [ref]: next }))
    void persist({ favorites: [...refs] }, () => setFavoriteOverride((current) => clearKey(current, ref)))
  }

  const setVisibility = (model: RegistryModel, next: boolean) => {
    const ref = refOf(model)
    const refs = new Set(hidden())
    if (next) refs.delete(ref)
    else refs.add(ref)
    setVisibilityOverride((current) => ({ ...current, [ref]: next }))
    void persist({ hidden: [...refs] }, () => setVisibilityOverride((current) => clearKey(current, ref)))
  }

  const saveChain = (chain: string[]) => {
    const agent = scope()
    return persist(agent ? { chains: { [agent]: chain } } : { chain })
  }

  const chainFull = () => scopeChain().length >= MAX_CHAIN

  const appendToChain = (ref: string) => {
    const chain = scopeChain()
    if (!ref || chain.includes(ref) || chainPending().includes(ref) || chain.length >= MAX_CHAIN) return
    setChainPending((current) => [...current, ref])
    setChainActive(0)
    void saveChain(addToChain(chain, ref)).then(() => {
      if (!scopeChain().includes(ref)) setChainPending((current) => current.filter((item) => item !== ref))
    })
  }

  const addResults = createMemo(() => chainCandidates(all(), scopeChain(), chainQuery()))
  const pendingModels = (): RegistryModel[] => {
    const chain = new Set(scopeChain())
    const byRef = new Map(all().map((model) => [refOf(model), model]))
    return chainPending().flatMap((ref) => {
      const model = byRef.get(ref)
      return model && !chain.has(ref) ? [model] : []
    })
  }

  createEffect(() => {
    const chain = scopeChain()
    const pending = chainPending()
    const remaining = pending.filter((ref) => !chain.includes(ref))
    if (remaining.length !== pending.length) setChainPending(remaining)
  })

  const chainRows = createMemo(() => {
    const results = addResults()
    const pending = pendingModels()
    const refs = new Set([...chainPending(), ...scopeChain()])
    return searchState({
      candidates: results.candidates.filter((model) => !refs.has(refOf(model))),
      alreadyAdded: [...pending, ...results.alreadyAdded],
      activeIndex: chainActive(),
      limit: CHAIN_SEARCH_LIMIT,
    })
  })

  const chainCounts = createMemo(() => {
    const rows = chainRows()
    return {
      candidates: rows.enabled + rows.hidden,
      added: rows.rows.filter((row) => row.group === "added").length,
      hidden: rows.hidden,
    }
  })

  const activeOption = () => {
    const rows = chainRows()
    return rows.activeIndex < 0 ? undefined : `settings-models-chain-option-${rows.activeIndex}`
  }

  const runChainCommand = (command: ChainSearchCommand) => {
    const outcome = searchKey(chainRows(), command, scopeChain().length)
    setChainActive(outcome.activeIndex)
    if (outcome.add) appendToChain(outcome.add)
  }

  createEffect(() => {
    chainQuery()
    setChainActive(0)
  })

  const noteAt = (ref: string) => modelAt(ref)?.note
  const legacyNote = (ref: string): string | undefined => {
    const role = scope()
    return role ? state()?.agentNotes[role]?.[ref] : undefined
  }
  const saveQuota = (key: "maxCostUsd" | "maxRequests", raw: string) => {
    const ref = focusRef()
    if (!ref) return
    const trimmed = raw.trim()
    if (!trimmed) {
      const existing = state()?.quota.models?.[ref]
      if (!existing) return
      const otherKey = key === "maxCostUsd" ? "maxRequests" : "maxCostUsd"
      if (existing[otherKey] === undefined) {
        void persist({ quota: { models: { [ref]: null } } })
      } else {
        void persist({ quota: { models: { [ref]: { [key]: null } } } })
      }
      return
    }
    const parsed = parseNumber(trimmed)
    if (parsed === undefined) return
    const value = key === "maxRequests" ? Math.round(parsed) : parsed
    const base = state()?.quota.models?.[ref] ?? state()?.quota.default ?? {}
    void persist({ quota: { models: { [ref]: { ...base, [key]: value } } } })
  }
  const saveNoteFor = (ref: string, raw: string) => {
    if (!ref) return
    const trimmed = raw.trim()
    void persist({ notes: { [ref]: trimmed ? raw : null } })
  }

  const canRetry = () => snapshot() !== undefined && unavailable() !== undefined

  createEffect(() => {
    if (!props.active || !props.provider) return
    const provider = props.provider
    setGroupCollapsed(provider, false)
    queueMicrotask(() => props.onReveal?.())
  })

  createEffect(() => {
    const names = [...visibleAgents(), ...systemRoles()].map((agent) => agent.name)
    const current = scope()
    if (current && !names.includes(current)) setScope("")
  })

  return (
    <>
      <div class="settings-tab-header settings-tab-header--stacked">
        <div class="settings-tab-header-row">
          <div class="flex min-w-0 flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.models.title")}</h2>
            <span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.description")}</span>
          </div>
          <div class="settings-tab-header-actions">{props.headerAction}</div>
        </div>
        <div class="flex flex-col gap-1">
          <span class="text-12-medium text-v2-text-text-muted">{language.t("settings.models.catalog.scopeLabel")}</span>
          <SettingsSearchField
            value={search()}
            active={props.active ?? true}
            onInput={setSearch}
            placeholder={language.t("dialog.model.search.placeholder")}
          />
        </div>
      </div>

      <div class="settings-tab-body settings-models">
        <Show when={error()}>
          {(message) => (
            <div role="alert" data-testid="settings-models-error" class="flex items-start justify-between gap-3 rounded-md border border-v2-state-border-danger bg-v2-state-bg-danger px-3 py-2 text-12-regular text-v2-state-fg-danger">
              <span>{message()}</span>
              <IconButton size="small" variant="ghost-muted" icon={<Icon name="xmark-small" size="small" />} aria-label={language.t("common.dismiss")} onClick={() => setError(undefined)} />
            </div>
          )}
        </Show>

        <Show
          when={snapshot() !== undefined}
          fallback={<div class="settings-models-status">{language.t("common.loading")}{language.t("common.loading.ellipsis")}</div>}
        >
          <Show
            when={state()}
            fallback={
              <div role="status" data-testid="settings-models-unavailable" class="flex flex-col items-start gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2">
                <span class="text-12-medium text-v2-text-text-base">{language.t("settings.models.unavailable.title")}</span>
                <span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.unavailable.description")}</span>
                <Show when={unavailable()}>{(message) => <span class="text-12-regular text-v2-text-text-faint">{message()}</span>}</Show>
                <Show when={canRetry()}>
                  <Button size="small" variant="neutral" onClick={() => void models.query.refetch()}>{language.t("usage.retry")}</Button>
                </Show>
              </div>
            }
          >
            <div class="flex flex-col gap-6 md:grid md:grid-cols-[minmax(0,1fr)_minmax(320px,380px)] md:items-start">
              <ModelsCatalogColumn
                groups={groups()}
                filteredCount={filtered().length}
                searching={searching()}
                search={search()}
                saving={saving()}
                focus={focus()}
                expanded={expanded}
                favorite={favorite}
                visible={visible}
                relative={relative}
                formatCost={formatCost}
                onFocus={setFocus}
                onToggleFavorite={toggleFavorite}
                onSetVisibility={setVisibility}
                onSetGroupCollapsed={setGroupCollapsed}
                onSetAllCollapsed={setAllCollapsed}
              />

              <section class="flex min-w-0 flex-col gap-5" aria-label={language.t("settings.models.column.control")}>
                <ModelsPolicyControls
                  saving={saving()}
                  organizerRef={organizerRef()}
                  heavyRef={heavyRef()}
                  sortedModels={sortedModels()}
                  scope={scope()}
                  primaryAgents={primaryAgents()}
                  subagents={subagents()}
                  systemRoles={systemRoles()}
                  activeAgent={activeAgent()}
                  scopeAgent={scopeAgent()}
                  agentChainDefined={agentChainDefined()}
                  pinnedRef={pinnedRef()}
                  scopeChain={scopeChain()}
                  chainQuery={chainQuery()}
                  chainOpen={chainOpen()}
                  chainFull={chainFull()}
                  chainRows={chainRows()}
                  chainCounts={chainCounts()}
                  activeOption={activeOption()}
                  focusRef={focusRef()}
                  focusModel={focusModel()}
                  focusNote={noteAt(focusRef()) ?? ""}
                  noteAt={noteAt}
                  nameAt={nameAt}
                  legacyNote={legacyNote}
                  onSaveOrganizerModel={(ref) => void persist({ chains: { organizer: ref ? [ref] : null } })}
                  onSaveHeavyModel={(ref) => void persist({ chains: { heavy: ref ? [ref] : null } })}
                  onSetScope={setScope}
                  onMoveChain={(idx, delta) => void saveChain(applyChainMove(scopeChain(), idx, delta))}
                  onDropFromChain={(ref) => void saveChain(removeFromChain(scopeChain(), ref))}
                  onAppendToChain={appendToChain}
                  onSaveNoteFor={saveNoteFor}
                  onSaveNote={(raw) => saveNoteFor(focusRef(), raw)}
                  onSetChainQuery={setChainQuery}
                  onSetChainOpen={setChainOpen}
                  onSetChainActive={setChainActive}
                  onRunChainCommand={runChainCommand}
                />

                <ModelsHealthAndLimits
                  health={state()?.modelHealth ?? []}
                  keyHealth={state()?.keyHealth ?? []}
                  usageOpen={usageOpen()}
                  isFetching={models.query.isFetching}
                  saving={saving()}
                  allModels={all()}
                  focusRef={focusRef()}
                  quotaRule={quotaRule()}
                  windowHours={state()?.usage.windowHours ?? 0}
                  totalRequests={state()?.usage.totalRequests ?? 0}
                  totalCostUsd={state()?.usage.totalCostUsd ?? 0}
                  remainingPercent={remainingPercent()}
                  relative={relative}
                  formatCost={formatCost}
                  onUsageOpenChange={setUsageOpen}
                  onSetFocus={setFocus}
                  onSaveQuota={saveQuota}
                />
              </section>
            </div>
          </Show>
        </Show>
      </div>
    </>
  )
}
