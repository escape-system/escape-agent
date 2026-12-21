import { Badge } from "@escape/ui/badge"
import { Button } from "@escape/ui/button"
import { ProviderIcon } from "@escape/ui/provider-icon"
import { For, Show } from "solid-js"
import { ProviderModelIcon } from "@/providers/models/provider-group"
import { type useProviders } from "@/providers/catalog/providers"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { SettingsList } from "@/settings/list"

type ProviderItem = ReturnType<ReturnType<typeof useProviders>["popular"]>[number]

const PROVIDER_NOTES = [
  { match: (id: string) => id === "opencode", key: "dialog.provider.opencode.note" },
  { match: (id: string) => id === "opencode-go", key: "dialog.provider.opencodeGo.tagline" },
  { match: (id: string) => id === "anthropic", key: "dialog.provider.anthropic.note" },
  { match: (id: string) => id.startsWith("github-copilot"), key: "dialog.provider.copilot.note" },
  { match: (id: string) => id === "openai", key: "dialog.provider.openai.note" },
  { match: (id: string) => id === "google", key: "dialog.provider.google.note" },
  { match: (id: string) => id === "openrouter", key: "dialog.provider.openrouter.note" },
  { match: (id: string) => id === "malibu", key: "dialog.provider.malibu.note" },
  { match: (id: string) => id === "opendesign", key: "dialog.provider.opendesign.note" },
  { match: (id: string) => id === "nous", key: "dialog.provider.nous.note" },
  { match: (id: string) => id === "vercel", key: "dialog.provider.vercel.note" },
] as const

export function PopularProvidersSection(props: {
  items: ProviderItem[]
  onConnect: (providerID?: string) => void
  antigravityAcp?: { show: boolean; onConnect: () => void }
}) {
  const language = useLanguage()
  const ext = useExtText()
  const note = (id: string) => PROVIDER_NOTES.find((item) => item.match(id))?.key

  return (
    <div class="settings-section">
      <h3 class="settings-section-title">{language.t("settings.providers.section.popular")}</h3>
      <SettingsList variant="catalog">
        <Show when={props.antigravityAcp?.show}>
          <div class="settings-provider-row" data-component="antigravity-acp-popular-row">
            <div class="settings-provider-lead">
              <ProviderIcon id="google" class="settings-provider-icon shrink-0" />
              <div class="settings-provider-copy">
                <div class="settings-provider-main">
                  <span class="settings-provider-name">{ext("acp.provider.name")}</span>
                </div>
                <p class="settings-provider-description">{ext("acp.provider.note")}</p>
              </div>
            </div>
            <Button size="normal" variant="neutral" icon="plus" onClick={() => props.antigravityAcp?.onConnect()}>
              {language.t("common.connect")}
            </Button>
          </div>
        </Show>
        <For each={props.items}>
          {(item) => (
            <div class="settings-provider-row">
              <div class="settings-provider-lead">
                <ProviderModelIcon provider={item} class="settings-provider-icon shrink-0" />
                <div class="settings-provider-copy">
                  <div class="settings-provider-main">
                    <span class="settings-provider-name">{item.name}</span>
                    <Show when={item.id === "opencode" || item.id === "opencode-go"}>
                      <Badge>{language.t("dialog.provider.tag.recommended")}</Badge>
                    </Show>
                  </div>
                  <Show when={note(item.id)}>
                    {(key) => <p class="settings-provider-description">{language.t(key())}</p>}
                  </Show>
                </div>
              </div>
              <Button size="normal" variant="neutral" icon="plus" onClick={() => props.onConnect(item.id)}>
                {language.t("common.connect")}
              </Button>
            </div>
          )}
        </For>
      </SettingsList>

      <button type="button" class="settings-providers-view-all" onClick={() => props.onConnect()}>
        {language.t("dialog.provider.viewAll")}
      </button>
    </div>
  )
}
