import { Badge } from "@opencode/ui/badge"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { For, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { accountRoles, type ProviderAccount } from "./accounts"
import { AccountNameInput } from "./account-name"

export function ProviderAccountMenu(props: {
  providerID: string
  providerName: string
  accounts: ProviderAccount[]
  active: ProviderAccount | undefined
  renamingID: string | undefined
  busy: boolean
  onStartRename: (id: string) => void
  onCloseRename: () => void
  onRename: (account: ProviderAccount, label: string) => Promise<boolean>
  onActivate: (account: ProviderAccount) => Promise<unknown>
  onMakePrimary: (credentialID: string) => Promise<unknown>
  onRemove: (account: ProviderAccount) => Promise<unknown>
  onConnect: (providerID: string) => void
  onAddBackupKey: (providerID: string) => void
}) {
  const renaming = () => props.accounts.find((account) => account.id === props.renamingID)

  return (
    <Show
      when={renaming()}
      fallback={<ProviderAccountMenuTrigger {...props} />}
    >
      {(account) => (
        <AccountNameInput
          value={account().label}
          class="settings-provider-account-input"
          onSave={(label) => props.onRename(account(), label)}
          onClose={props.onCloseRename}
        />
      )}
    </Show>
  )
}

function ProviderAccountMenuTrigger(props: {
  providerID: string
  providerName: string
  accounts: ProviderAccount[]
  active: ProviderAccount | undefined
  renamingID: string | undefined
  busy: boolean
  onStartRename: (id: string) => void
  onActivate: (account: ProviderAccount) => Promise<unknown>
  onMakePrimary: (credentialID: string) => Promise<unknown>
  onRemove: (account: ProviderAccount) => Promise<unknown>
  onConnect: (providerID: string) => void
  onAddBackupKey: (providerID: string) => void
}) {
  const language = useLanguage()
  const roles = () => accountRoles(props.accounts, props.active?.id)

  return (
    <div class="settings-provider-account-actions">
      <Menu placement="bottom-end" gutter={6}>
        <Menu.Trigger
          as={Button}
          size="normal"
          variant="ghost-muted"
          class="settings-provider-account-trigger"
          aria-label={language.t("settings.providers.account.manage", { provider: props.providerName })}
        >
          <span>{props.active?.label}</span>
          <Icon name="chevron-down" size="small" />
        </Menu.Trigger>
        <Menu.Portal>
          <Menu.Content class="settings-provider-account-menu" onEscapeKeyDown={(event) => event.stopPropagation()}>
            <Menu.Group>
              <Menu.GroupLabel>{language.t("settings.providers.account.group")}</Menu.GroupLabel>
              <Menu.RadioGroup
                class="settings-provider-account-list"
                value={roles().primary?.id}
                onChange={(credentialID) => {
                  const account = props.accounts.find((item) => item.id === credentialID)
                  if (account) void props.onActivate(account)
                }}
              >
                <For each={props.accounts}>
                  {(account) => (
                    <Menu.RadioItem
                      value={account.id}
                      closeOnSelect
                      disabled={props.busy}
                      badge={
                        account.id === roles().primary?.id ? undefined : (
                          <Badge variant="subtle">{language.t("settings.providers.account.backup")}</Badge>
                        )
                      }
                    >
                      <span class="settings-provider-account-label">{account.label}</span>
                    </Menu.RadioItem>
                  )}
                </For>
              </Menu.RadioGroup>
            </Menu.Group>
            <Show when={roles().backups.length > 0}>
              <Menu.Separator />
              <Menu.Group>
                <Menu.GroupLabel>{language.t("settings.providers.account.backup")}</Menu.GroupLabel>
                <For each={roles().backups}>
                  {(account) => (
                    <Menu.Item
                      disabled={props.busy}
                      badge={account.label}
                      onSelect={() => void props.onMakePrimary(account.id)}
                    >
                      <Icon name="arrow-up" size="small" class="shrink-0" />
                      {language.t("settings.providers.account.makePrimary")}
                    </Menu.Item>
                  )}
                </For>
              </Menu.Group>
            </Show>
            <Menu.Separator />
            <Menu.Item disabled={props.busy} onSelect={() => props.onConnect(props.providerID)}>
              <Icon name="plus" size="small" class="shrink-0" />
              {language.t("settings.providers.account.addBackup")}
            </Menu.Item>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
      <Menu placement="bottom-end" gutter={6}>
        <Menu.Trigger
          as={IconButton}
          variant="ghost-muted"
          size="large"
          icon={<Icon name="outline-dots" />}
          disabled={props.busy || props.accounts.length === 0}
          aria-label={language.t("dialog.provider.accounts.options", { account: props.active?.label ?? "" })}
        />
        <Menu.Portal>
          <Menu.Content onCloseAutoFocus={(event) => props.renamingID && event.preventDefault()}>
            <Show
              when={props.accounts.length > 1}
              fallback={
                <>
                  <Menu.Item onSelect={() => { if (props.active) props.onStartRename(props.active.id) }}>
                    {language.t("common.rename")}
                  </Menu.Item>
                  <Menu.Item
                    onSelect={() => {
                      if (props.active) void props.onRemove(props.active)
                    }}
                  >
                    {language.t("dialog.provider.accounts.remove")}
                  </Menu.Item>
                </>
              }
            >
              <For each={props.accounts}>
                {(account, index) => (
                  <>
                    <Show when={index() > 0}>
                      <Menu.Separator />
                    </Show>
                    <Menu.Group>
                      <Menu.GroupLabel>{account.label}</Menu.GroupLabel>
                      <Menu.Item disabled={props.busy} onSelect={() => props.onStartRename(account.id)}>
                        {language.t("common.rename")}
                      </Menu.Item>
                      <Menu.Item disabled={props.busy} onSelect={() => void props.onRemove(account)}>
                        {language.t("dialog.provider.accounts.remove")}
                      </Menu.Item>
                    </Menu.Group>
                  </>
                )}
              </For>
            </Show>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
    </div>
  )
}
