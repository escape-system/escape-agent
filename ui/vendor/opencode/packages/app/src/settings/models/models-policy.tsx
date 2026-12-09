import { For, Show, createEffect, onCleanup, type Component } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { TextInput } from "@opencode/ui/text-input"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { modelRef, type AgentOption, type RegistryModel } from "./api"
import { MAX_CHAIN, type ChainSearchCommand, type ChainSearchState } from "./chain"
import { Highlighted, NoteTextarea } from "./models-helpers"

export const ModelsPolicyControls: Component<{
  saving: boolean
  organizerRef: string
  heavyRef: string
  sortedModels: RegistryModel[]
  scope: string
  primaryAgents: AgentOption[]
  subagents: AgentOption[]
  systemRoles: AgentOption[]
  activeAgent?: AgentOption
  scopeAgent?: AgentOption
  agentChainDefined: boolean
  pinnedRef?: string
  scopeChain: string[]
  chainQuery: string
  chainOpen: boolean
  chainFull: boolean
  chainRows: ChainSearchState
  chainCounts: { candidates: number; added: number; hidden: number }
  activeOption?: string
  focusRef: string
  focusModel?: RegistryModel
  focusNote: string
  noteAt: (ref: string) => string | undefined
  nameAt: (ref: string) => string
  legacyNote: (ref: string) => string | undefined
  onSaveOrganizerModel: (ref: string) => void
  onSaveHeavyModel: (ref: string) => void
  onSetScope: (scope: string) => void
  onMoveChain: (index: number, delta: number) => void
  onDropFromChain: (ref: string) => void
  onAppendToChain: (ref: string) => void
  onSaveNoteFor: (ref: string, value: string) => void
  onSaveNote: (value: string) => void
  onSetChainQuery: (q: string) => void
  onSetChainOpen: (open: boolean) => void
  onSetChainActive: (index: number) => void
  onRunChainCommand: (cmd: ChainSearchCommand) => void
}> = (props) => {
  const language = useLanguage()
  const ext = useExtText()
  let chainInput: HTMLInputElement | undefined
  const chainRowRefs = new Map<string, HTMLElement>()

  createEffect(() => {
    const rows = props.chainRows
    if (!props.chainOpen || rows.activeIndex < 0) return
    chainRowRefs.get(`settings-models-chain-option-${rows.activeIndex}`)?.scrollIntoView({ block: "nearest" })
  })

  const refOf = (m: RegistryModel) => modelRef(m.providerID, m.id)

  return (
    <>
      <div
        data-testid="settings-models-organizer"
        class="flex flex-col gap-1.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2.5"
      >
        <label class="text-12-medium text-v2-text-text-base" for="settings-models-organizer-select">
          {language.t("settings.models.organizer.title")}
        </label>
        <span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.organizer.description")}</span>
        <select
          id="settings-models-organizer-select"
          data-testid="settings-models-organizer-select"
          class="h-7 w-full rounded border border-v2-border-border-base bg-v2-background-bg-base px-2 text-12-regular text-v2-text-text-base"
          value={props.organizerRef}
          disabled={props.saving}
          onChange={(event) => props.onSaveOrganizerModel(event.currentTarget.value)}
        >
          <option value="">{language.t("settings.models.organizer.inherit")}</option>
          <For each={props.sortedModels}>
            {(model) => (
              <option value={refOf(model)}>
                {model.name} ({model.providerID})
              </option>
            )}
          </For>
        </select>
      </div>

      <div
        data-testid="settings-models-heavy"
        class="flex flex-col gap-1.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2.5"
      >
        <label class="text-12-medium text-v2-text-text-base" for="settings-models-heavy-select">
          {ext("models.heavy.title")}
        </label>
        <span class="text-12-regular text-v2-text-text-muted">{ext("models.heavy.description")}</span>
        <select
          id="settings-models-heavy-select"
          data-testid="settings-models-heavy-select"
          class="h-7 w-full rounded border border-v2-border-border-base bg-v2-background-bg-base px-2 text-12-regular text-v2-text-text-base"
          value={props.heavyRef}
          disabled={props.saving}
          onChange={(event) => props.onSaveHeavyModel(event.currentTarget.value)}
        >
          <option value="">{ext("models.heavy.inherit")}</option>
          <For each={props.sortedModels}>
            {(model) => (
              <option value={refOf(model)}>
                {model.name} ({model.providerID})
              </option>
            )}
          </For>
        </select>
      </div>

      <div class="flex flex-col gap-1.5">
        <label class="text-12-regular text-v2-text-text-muted" for="settings-models-scope">
          {language.t("settings.models.scope.label")}
        </label>
        <select
          id="settings-models-scope"
          class="h-7 w-full rounded border border-v2-border-border-base bg-v2-background-bg-base px-2 text-12-regular text-v2-text-text-base"
          value={props.scope}
          onChange={(event) => props.onSetScope(event.currentTarget.value)}
        >
          <option value="">{language.t("settings.models.scope.global")}</option>
          <Show when={props.primaryAgents.length > 0}>
            <optgroup label={language.t("settings.models.scope.group.primary")}>
              <For each={props.primaryAgents}>{(agent) => <option value={agent.name}>{agent.name}</option>}</For>
            </optgroup>
          </Show>
          <Show when={props.subagents.length > 0}>
            <optgroup label={language.t("settings.models.scope.group.subagent")}>
              <For each={props.subagents}>{(agent) => <option value={agent.name}>{agent.name}</option>}</For>
            </optgroup>
          </Show>
          <Show when={props.systemRoles.length > 0}>
            <optgroup label={language.t("settings.models.scope.group.system")}>
              <For each={props.systemRoles}>{(role) => <option value={role.name}>{role.name}</option>}</For>
            </optgroup>
          </Show>
        </select>
        <Show when={props.activeAgent}>
          {(agent) => (
            <span class="text-12-regular text-v2-text-text-faint">
              {language.t("settings.models.agent.mode", { mode: agent().mode })}
            </span>
          )}
        </Show>
        <Show when={props.scopeAgent?.hidden}>
          <span class="text-12-regular text-v2-text-text-faint">{language.t("settings.models.scope.systemNote")}</span>
        </Show>
        <Show when={props.scope && !props.agentChainDefined}>
          <span data-testid="settings-models-inherits-global" class="text-12-regular text-v2-text-text-faint">
            {language.t("settings.models.scope.inherits", { role: props.scope })}
          </span>
        </Show>
        <Show when={props.pinnedRef}>
          {(ref) => (
            <div class="flex flex-col gap-0.5 rounded border border-v2-border-border-base px-2 py-1" data-component="settings-models-pinned">
              <span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.agent.pinned")}</span>
              <bdi class="truncate text-12-regular text-v2-text-text-base">{ref()}</bdi>
              <span class="text-12-regular text-v2-text-text-faint">{language.t("settings.models.agent.pinnedHint")}</span>
            </div>
          )}
        </Show>
      </div>

      <div class="flex flex-col gap-1.5">
        <h3 class="text-12-medium text-v2-text-text-base">{language.t("settings.models.chain.title")}</h3>
        <span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.chain.description")}</span>
        <Show when={props.scope}>
          {(agent) => (
            <span class="text-12-regular text-v2-text-text-muted">
              {language.t("settings.models.chain.forAgent", { agent: agent() })}
            </span>
          )}
        </Show>
        <span class="text-12-regular text-v2-text-text-faint">
          {language.t("settings.models.chain.count", { count: props.scopeChain.length, max: MAX_CHAIN })}
          {" · "}
          {language.t("settings.models.chain.hops")}
        </span>
        <Show
          when={props.scopeChain.length > 0}
          fallback={
            <span class="text-12-regular text-v2-text-text-muted">
              {props.scope && !props.agentChainDefined
                ? language.t("settings.models.chain.emptyAgent")
                : language.t("settings.models.chain.empty")}
            </span>
          }
        >
          <ol class="flex flex-col gap-1">
            <For each={props.scopeChain}>
              {(ref, index) => (
                <li class="flex flex-col gap-1 rounded border border-v2-border-border-base px-2 py-1">
                  <div class="flex items-center gap-1">
                    <span class="shrink-0 text-12-regular text-v2-text-text-faint">{index() + 1}.</span>
                    <span class="flex min-w-0 flex-1 flex-col">
                      <bdi class="truncate text-12-regular text-v2-text-text-base">{props.nameAt(ref)}</bdi>
                      <bdi class="truncate text-12-regular text-v2-text-text-faint">{ref}</bdi>
                      <Show when={props.legacyNote(ref)}>
                        {(legacy) => (
                          <span data-testid="settings-models-legacy-note" class="truncate text-12-regular text-v2-text-text-faint" title={legacy()}>
                            {language.t("settings.models.notes.legacy", { agent: props.scope })}
                          </span>
                        )}
                      </Show>
                    </span>
                    <Show when={props.noteAt(ref)}>
                      {(note) => (
                        <span
                          class="flex shrink-0 text-v2-icon-icon-muted"
                          title={note()}
                          aria-label={language.t("settings.models.note.indicator", { note: note() })}
                        >
                          <Icon name="outline-text" size="small" />
                        </span>
                      )}
                    </Show>
                    <IconButton
                      size="small"
                      variant="ghost-muted"
                      icon={<Icon name="outline-arrow-left" size="small" />}
                      aria-label={language.t("settings.models.chain.moveUp", { model: ref })}
                      disabled={props.saving || index() === 0}
                      onClick={() => props.onMoveChain(index(), -1)}
                    />
                    <IconButton
                      size="small"
                      variant="ghost-muted"
                      icon={<Icon name="outline-arrow-right" size="small" />}
                      aria-label={language.t("settings.models.chain.moveDown", { model: ref })}
                      disabled={props.saving || index() === props.scopeChain.length - 1}
                      onClick={() => props.onMoveChain(index(), 1)}
                    />
                    <IconButton
                      size="small"
                      variant="ghost-muted"
                      icon={<Icon name="outline-trash" size="small" />}
                      aria-label={language.t("settings.models.chain.remove", { model: ref })}
                      disabled={props.saving}
                      onClick={() => props.onDropFromChain(ref)}
                    />
                  </div>
                  <Show keyed when={`${ref}|${props.noteAt(ref) ?? ""}`}>
                    {(_key) => (
                      <NoteTextarea
                        value={props.noteAt(ref) ?? ""}
                        label={language.t("settings.models.chain.note", { model: props.nameAt(ref) })}
                        placeholder={language.t("settings.models.chain.notePlaceholder")}
                        disabled={props.saving}
                        onCommit={(value) => props.onSaveNoteFor(ref, value)}
                      />
                    )}
                  </Show>
                </li>
              )}
            </For>
          </ol>
        </Show>
        <span class="text-12-medium text-v2-text-text-muted" id="settings-models-chain-label">
          {language.t("settings.models.chain.addScope")}
        </span>
        <div class="relative">
          <TextInput
            ref={(el) => {
              chainInput = el
            }}
            type="search"
            class="w-full"
            value={props.chainQuery}
            placeholder={language.t("settings.models.chain.addPlaceholder")}
            aria-label={language.t("settings.models.chain.addPlaceholder")}
            role="combobox"
            aria-expanded={props.chainOpen && props.chainRows.rows.length > 0}
            aria-controls="settings-models-chain-listbox"
            aria-autocomplete="list"
            aria-activedescendant={props.chainOpen ? props.activeOption : undefined}
            showClearButton={!!props.chainQuery}
            clearIcon="circle-xmark"
            clearLabel={language.t("settings.models.chain.addClear")}
            onClearClick={() => {
              props.onSetChainQuery("")
              chainInput?.focus({ preventScroll: true })
            }}
            spellcheck={false}
            autocorrect="off"
            autocomplete="off"
            autocapitalize="off"
            onInput={(event) => {
              props.onSetChainQuery(event.currentTarget.value)
              props.onSetChainOpen(true)
            }}
            onFocus={() => props.onSetChainOpen(true)}
            onBlur={() => props.onSetChainOpen(false)}
            onKeyDown={(event) => {
              if (event.isComposing) return
              const key = event.key
              if (key === "ArrowDown" || key === "ArrowUp") {
                event.preventDefault()
                props.onSetChainOpen(true)
                props.onRunChainCommand(key === "ArrowDown" ? "next" : "previous")
                return
              }
              if (key === "Home" || key === "End") {
                event.preventDefault()
                props.onSetChainOpen(true)
                props.onRunChainCommand(key === "Home" ? "first" : "last")
                return
              }
              if (key === "Enter") {
                event.preventDefault()
                props.onRunChainCommand("enter")
                return
              }
              if (key === "Escape") {
                event.preventDefault()
                if (props.chainQuery) props.onSetChainQuery("")
                else props.onSetChainOpen(false)
                return
              }
              if (key === "Tab") props.onSetChainOpen(false)
            }}
          />
          <div class="flex flex-wrap items-baseline justify-between gap-2 pt-1">
            <span data-testid="settings-models-chain-count" class="text-12-regular text-v2-text-text-muted">
              {language.t("settings.models.chain.addResults", { count: props.chainCounts.candidates })}
              {props.chainCounts.added > 0
                ? ` · ${language.t("settings.models.chain.addResultsAdded", { count: props.chainCounts.added })}`
                : ""}
            </span>
            <span
              data-testid="settings-models-chain-cap"
              data-full={props.chainFull ? "" : undefined}
              classList={{
                "text-12-regular": true,
                "text-v2-state-fg-warning": props.chainFull,
                "text-v2-text-text-faint": !props.chainFull,
              }}
            >
              {props.chainFull
                ? language.t("settings.models.chain.full", { max: MAX_CHAIN })
                : language.t("settings.models.chain.cap", { count: props.scopeChain.length, max: MAX_CHAIN })}
            </span>
          </div>
          <Show when={props.chainOpen}>
            <div class="absolute inset-x-0 top-full z-20 mt-1 max-h-64 overflow-y-auto rounded border border-v2-border-border-base bg-v2-background-bg-layer-01 py-1 shadow-lg">
              <div
                id="settings-models-chain-listbox"
                role="listbox"
                aria-label={language.t("settings.models.chain.addPlaceholder")}
                aria-describedby="settings-models-chain-label"
              >
                <Show
                  when={props.chainRows.rows.length > 0}
                  fallback={
                    <span class="block px-2 py-1 text-12-regular text-v2-text-text-muted">
                      {props.chainQuery.trim()
                        ? language.t("settings.models.chain.addEmpty", { query: props.chainQuery.trim() })
                        : language.t("settings.models.chain.addAllAdded")}
                    </span>
                  }
                >
                  <For each={props.chainRows.rows}>
                    {(row, index) => {
                      const id = () => `settings-models-chain-option-${index()}`
                      const active = () => props.chainRows.activeIndex === index()
                      const disabled = () => row.disabled || props.chainFull || (props.saving && row.group === "candidate")
                      return (
                        <>
                          <Show when={row.group === "added" && index() === props.chainRows.enabled}>
                            <div
                              data-component="settings-models-chain-separator"
                              role="presentation"
                              class="mt-1 flex items-center gap-2 border-t border-v2-border-border-muted px-2 pt-1.5 pb-1 text-12-regular text-v2-text-text-faint"
                            >
                              {language.t("settings.models.chain.addSeparator", { count: props.chainCounts.added })}
                            </div>
                          </Show>
                          <div
                            data-component="settings-models-chain-option"
                            data-group={row.group}
                            data-active={active() ? "" : undefined}
                            ref={(el) => {
                              chainRowRefs.set(id(), el)
                              onCleanup(() => chainRowRefs.delete(id()))
                            }}
                          >
                            <button
                              type="button"
                              id={id()}
                              role="option"
                              tabIndex={-1}
                              aria-selected={active()}
                              aria-disabled={disabled()}
                              data-active={active() ? "" : undefined}
                              classList={{
                                "flex w-full min-w-0 flex-col items-start gap-0 rounded px-2 py-1 text-start text-12-regular": true,
                                "text-v2-text-text-base": !row.disabled,
                                "text-v2-text-text-faint": row.disabled,
                                "bg-v2-overlay-simple-overlay-hover": active(),
                                "hover:bg-v2-overlay-simple-overlay-hover": !disabled(),
                                "opacity-60": row.disabled && !props.chainFull,
                                "cursor-not-allowed": disabled(),
                              }}
                              title={`${row.model.name} — ${row.ref}`}
                              onMouseDown={(e) => e.preventDefault()}
                              onMouseEnter={() => props.onSetChainActive(index())}
                              onClick={() => {
                                if (!disabled()) {
                                  props.onAppendToChain(row.ref)
                                  chainInput?.focus({ preventScroll: true })
                                }
                              }}
                            >
                              <bdi class="w-full min-w-0 truncate">
                                <Highlighted text={row.model.name} query={props.chainQuery} />
                              </bdi>
                              <bdi class="w-full min-w-0 truncate text-12-regular text-v2-text-text-faint">
                                <Highlighted text={row.ref} query={props.chainQuery} />
                              </bdi>
                            </button>
                            <Show when={disabled() && (props.chainFull || row.disabled)}>
                              <span class="block px-2 pb-1 text-12-regular text-v2-text-text-faint">
                                {props.chainFull
                                  ? language.t("settings.models.chain.full", { max: MAX_CHAIN })
                                  : language.t("settings.models.chain.alreadyAdded")}
                              </span>
                            </Show>
                          </div>
                        </>
                      )
                    }}
                  </For>
                </Show>
              </div>
              <Show when={props.chainRows.hidden > 0}>
                <div data-testid="settings-models-chain-hint" class="border-t border-v2-border-border-muted px-2 pt-1.5 pb-1 text-12-regular text-v2-text-text-muted">
                  {language.t("settings.models.chain.addMore", {
                    shown: props.chainRows.enabled,
                    total: props.chainCounts.candidates,
                  })}
                </div>
              </Show>
            </div>
          </Show>
        </div>
      </div>

      <div class="flex flex-col gap-1.5">
        <h3 class="text-12-medium text-v2-text-text-base">{language.t("settings.models.notes.title")}</h3>
        <span class="text-12-regular text-v2-text-text-faint">
          <bdi>{props.focusRef || language.t("settings.models.notes.noModel")}</bdi>
        </span>
        <Show
          when={props.focusModel}
          fallback={<span class="text-12-regular text-v2-text-text-muted">{language.t("settings.models.notes.noModel")}</span>}
        >
          <Show when={props.legacyNote(props.focusRef)}>
            {(legacy) => (
              <span data-testid="settings-models-legacy-note" class="text-12-regular text-v2-text-text-faint" title={legacy()}>
                {language.t("settings.models.notes.legacy", { agent: props.scope })}
              </span>
            )}
          </Show>
          <Show keyed when={`${props.focusRef}|`}>
            {(_key) => (
              <NoteTextarea
                value={props.focusNote}
                label={language.t("settings.models.notes.title")}
                placeholder={language.t("settings.models.notes.placeholder")}
                disabled={props.saving}
                onCommit={props.onSaveNote}
              />
            )}
          </Show>
          <span class="text-12-regular text-v2-text-text-faint">{language.t("settings.models.notes.hint")}</span>
        </Show>
      </div>
    </>
  )
}
