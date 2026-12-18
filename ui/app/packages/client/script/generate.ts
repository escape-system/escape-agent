import { NodeFileSystem } from "@effect/platform-node"
import { compile, emitEffectImported, emitEffectShape, emitPromise, write } from "@escape/httpapi-codegen"
import {
  ClientApi,
  clientNamespace,
  effectOmitEndpoints,
  groupNames,
  promiseOmitEndpoints,
} from "@escape/protocol/client"
import { Agent } from "@escape/schema/agent"
import { Command } from "@escape/schema/command"
import { Config } from "@escape/schema/config"
import { Credential } from "@escape/schema/credential"
import { Event } from "@escape/schema/event"
import { EventLog } from "@escape/schema/event-log"
import { FileDiff } from "@escape/schema/file-diff"
import { FileSystem } from "@escape/schema/filesystem"
import { Form } from "@escape/schema/form"
import { Generate } from "@escape/schema/generate"
import { Instruction } from "@escape/schema/instruction"
import { InstructionEntry } from "@escape/schema/instruction-entry"
import { Integration } from "@escape/schema/integration"
import { Location } from "@escape/schema/location"
import { Mcp } from "@escape/schema/mcp"
import { Model } from "@escape/schema/model"
import { Money } from "@escape/schema/money"
import { Permission } from "@escape/schema/permission"
import { PermissionSaved } from "@escape/schema/permission-saved"
import { Plugin } from "@escape/schema/plugin"
import { Project } from "@escape/schema/project"
import { Worktree } from "@escape/schema/worktree"
import { AgentAttachment, FileAttachment, Prompt, PromptMention } from "@escape/schema/prompt"
import { PromptInput } from "@escape/schema/prompt-input"
import { Provider } from "@escape/schema/provider"
import { Pty } from "@escape/schema/pty"
import { PtyTicket } from "@escape/schema/pty-ticket"
import { Question } from "@escape/schema/question"
import { Reference } from "@escape/schema/reference"
import { AbsolutePath, RelativePath } from "@escape/schema/schema"
import { Schedule } from "@escape/schema/schedule"
import { Session } from "@escape/schema/session"
import { SessionMessage } from "@escape/schema/session-message"
import { SessionInbox } from "@escape/schema/session-inbox"
import { Shell } from "@escape/schema/shell"
import { Skill } from "@escape/schema/skill"
import { Snapshot } from "@escape/schema/snapshot"
import { UsageLimits } from "@escape/schema/usage-limits"
import { Vcs } from "@escape/schema/vcs"
import { WebSearch } from "@escape/schema/websearch"
import { Workspace } from "@escape/schema/workspace"
import { Effect, Schema } from "effect"
import { fileURLToPath } from "url"

const promiseContract = compile(ClientApi, {
  groupNames,
  omitEndpoints: promiseOmitEndpoints,
  namespace: clientNamespace,
  aliases: true,
})
const effectContract = compile(ClientApi, {
  groupNames,
  omitEndpoints: effectOmitEndpoints,
  namespace: clientNamespace,
  aliases: true,
})
const effectTypeReferences = [
  ...namespaceTypes("Agent", "@escape/schema/agent", Agent),
  ...namespaceTypes("Command", "@escape/schema/command", Command),
  ...namespaceTypes("Config", "@escape/schema/config", Config),
  ...namespaceTypes("Credential", "@escape/schema/credential", Credential),
  ...namespaceTypes("Event", "@escape/schema/event", Event),
  ...namespaceTypes("EventLog", "@escape/schema/event-log", EventLog),
  ...namespaceTypes("FileDiff", "@escape/schema/file-diff", FileDiff),
  ...namespaceTypes("FileSystem", "@escape/schema/filesystem", FileSystem),
  ...namespaceTypes("Form", "@escape/schema/form", Form),
  ...namespaceTypes("Generate", "@escape/schema/generate", Generate),
  ...namespaceTypes("Instruction", "@escape/schema/instruction", Instruction),
  ...namespaceTypes("InstructionEntry", "@escape/schema/instruction-entry", InstructionEntry),
  ...namespaceTypes("Integration", "@escape/schema/integration", Integration),
  typeReference("Location.PublicRef", "@escape/schema/location", Location.PublicRef),
  typeReference("Location.PublicInfo", "@escape/schema/location", Location.PublicInfo),
  ...namespaceTypes("Mcp", "@escape/schema/mcp", Mcp),
  ...namespaceTypes("Model", "@escape/schema/model", Model),
  ...namespaceTypes("Money", "@escape/schema/money", Money),
  ...namespaceTypes("Permission", "@escape/schema/permission", Permission),
  ...namespaceTypes("PermissionSaved", "@escape/schema/permission-saved", PermissionSaved),
  ...namespaceTypes("Plugin", "@escape/schema/plugin", Plugin),
  ...namespaceTypes("Project", "@escape/schema/project", Project),
  ...namespaceTypes("Worktree", "@escape/schema/worktree", Worktree),
  ...namespaceTypes("PromptInput", "@escape/schema/prompt-input", PromptInput),
  ...namespaceTypes("Provider", "@escape/schema/provider", Provider),
  ...namespaceTypes("Pty", "@escape/schema/pty", Pty),
  ...namespaceTypes("PtyTicket", "@escape/schema/pty-ticket", PtyTicket),
  ...namespaceTypes("Question", "@escape/schema/question", Question),
  ...namespaceTypes("Reference", "@escape/schema/reference", Reference),
  ...namespaceTypes("Schedule", "@escape/schema/schedule", Schedule),
  ...namespaceTypes("Session", "@escape/schema/session", Session),
  ...namespaceTypes("SessionMessage", "@escape/schema/session-message", SessionMessage),
  ...namespaceTypes("SessionInbox", "@escape/schema/session-inbox", SessionInbox),
  ...namespaceTypes("Shell", "@escape/schema/shell", Shell),
  ...namespaceTypes("Skill", "@escape/schema/skill", Skill),
  ...namespaceTypes("Snapshot", "@escape/schema/snapshot", Snapshot),
  ...namespaceTypes("UsageLimits", "@escape/schema/usage-limits", UsageLimits),
  ...namespaceTypes("Vcs", "@escape/schema/vcs", Vcs),
  ...namespaceTypes("WebSearch", "@escape/schema/websearch", WebSearch),
  ...namespaceTypes("Workspace", "@escape/schema/workspace", Workspace),
  typeReference("Prompt", "@escape/schema/prompt", Prompt),
  typeReference("PromptMention", "@escape/schema/prompt", PromptMention),
  typeReference("FileAttachment", "@escape/schema/prompt", FileAttachment),
  typeReference("AgentAttachment", "@escape/schema/prompt", AgentAttachment),
  typeReference("AbsolutePath", "@escape/schema/schema", AbsolutePath),
  typeReference("RelativePath", "@escape/schema/schema", RelativePath),
]

await Effect.runPromise(
  Effect.all(
    [
      write(
        emitPromise(promiseContract, {
          mutableOutputs: true,
        }),
        fileURLToPath(new URL("../src/promise/generated", import.meta.url)),
      ),
      write(
        emitEffectImported(effectContract, {
          module: "../../contract",
          api: "ClientApi",
          shapeModule: "../api/api.js",
        }),
        fileURLToPath(new URL("../src/effect/generated", import.meta.url)),
      ),
      write(
        emitEffectShape(effectContract, {
          typeReferences: effectTypeReferences,
          outputTypes: {
            "event.subscribe": {
              name: "OpenCodeEvent",
              import: 'import type { OpenCodeEvent } from "@escape/protocol/groups/event"',
            },
          },
        }),
        fileURLToPath(new URL("../src/effect/api", import.meta.url)),
      ),
    ],
    { concurrency: 3, discard: true },
  ).pipe(Effect.provide(NodeFileSystem.layer)),
)

function namespaceTypes(namespace: string, module: string, values: object) {
  return Object.entries(values).flatMap(([name, schema]) =>
    Schema.isSchema(schema) ? [typeReference(`${namespace}.${name}`, module, schema)] : [],
  )
}

function typeReference(name: string, module: string, schema: Schema.Top) {
  return {
    schema,
    name,
    import: `import type { ${name.split(".")[0]} } from ${JSON.stringify(module)}`,
  }
}
