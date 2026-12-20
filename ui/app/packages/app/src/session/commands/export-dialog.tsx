import { For, type JSX } from "solid-js"
import { Button } from "@escape/ui/button"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@escape/ui/dialog"
import { useDialog } from "@escape/ui/context/dialog"
import { useLanguage } from "@/runtime/i18n/language"
import { SESSION_EXPORT_MODES, type SessionExportMode } from "./export"

export type SessionExportDialogHandle = {
  show: (element: () => JSX.Element) => void
}

function SessionExportDialog(props: { onSelect: (mode: SessionExportMode) => void | Promise<void> }) {
  const dialog = useDialog()
  const language = useLanguage()

  return (
    <Dialog fit>
      <DialogHeader hideClose>
        <DialogTitleGroup
          title={language.t("session.export.dialog.title")}
          description={language.t("session.export.dialog.description")}
        />
      </DialogHeader>
      <DialogBody>
        <div class="flex flex-col gap-1.5 min-w-[280px]" data-testid="session-export-mode-dialog">
          <For each={SESSION_EXPORT_MODES}>
            {(mode, index) => (
              <button
                type="button"
                data-testid={`session-export-mode-${mode}`}
                class="flex flex-col items-start gap-0.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2 text-left transition-colors hover:bg-v2-overlay-simple-overlay-hover focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-strong"
                onClick={() => {
                  dialog.close()
                  void props.onSelect(mode)
                }}
              >
                <span class="text-12-medium text-v2-text-text-strong">
                  {`${index() + 1}. ${language.t(`session.export.mode.${mode}.title`)}`}
                </span>
                <span class="text-11-regular text-v2-text-text-muted">
                  {language.t(`session.export.mode.${mode}.description`)}
                </span>
              </button>
            )}
          </For>
        </div>
      </DialogBody>
      <DialogFooter>
        <Button variant="ghost" onClick={() => dialog.close()}>
          {language.t("common.cancel")}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}

export function openSessionExportDialog(
  dialog: SessionExportDialogHandle,
  onSelect: (mode: SessionExportMode) => void | Promise<void>,
) {
  dialog.show(() => <SessionExportDialog onSelect={onSelect} />)
}
