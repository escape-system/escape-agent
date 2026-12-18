// TODO: Keep additional network capabilities inside Schema and Protocol as the client grows; /effect must never import
// Core or Server. Preserve these datatype exports so internal model reorganizations do not require caller migrations.
import type { Effect } from "effect"
import type { OpenCode } from "./client.js"

export * from "./generated/index"
export { OpenCode } from "./client.js"
export type {
  AgentApi,
  AppApi,
  CommandApi,
  ConfigApi,
  EventApi,
  IntegrationApi,
  ModelApi,
  PluginApi,
  ProviderApi,
  ReferenceApi,
  RpcApi,
  RpcClient,
  WebSearchApi,
  SessionApi,
  SkillApi,
} from "./api.js"
export { Agent } from "@escape/schema/agent"
export { Command } from "@escape/schema/command"
export { Config } from "@escape/schema/config"
export { Credential } from "@escape/schema/credential"
export { Event } from "@escape/schema/event"
export { EventLog } from "@escape/schema/event-log"
export { FileSystem } from "@escape/schema/filesystem"
export { Form } from "@escape/schema/form"
export { Integration } from "@escape/schema/integration"
export { Location } from "@escape/schema/location"
export { Model } from "@escape/schema/model"
export { Permission } from "@escape/schema/permission"
export { PermissionSaved } from "@escape/schema/permission-saved"
export { Project } from "@escape/schema/project"
export { Worktree } from "@escape/schema/worktree"
export { Vcs } from "@escape/schema/vcs"
export { Provider } from "@escape/schema/provider"
export { Pty } from "@escape/schema/pty"
export { Question } from "@escape/schema/question"
export { Reference } from "@escape/schema/reference"
export { WebSearch } from "@escape/schema/websearch"
export { AbsolutePath, RelativePath } from "@escape/schema/schema"
export { Session } from "@escape/schema/session"
export { SessionInbox } from "@escape/schema/session-inbox"
export { SessionMessage } from "@escape/schema/session-message"
export { Skill } from "@escape/schema/skill"
export { Prompt } from "@escape/schema/prompt"
export { PromptInput } from "@escape/schema/prompt-input"
export type { OpenCodeEvent } from "@escape/protocol/groups/event"
export type OpenCodeClient = Effect.Success<ReturnType<typeof OpenCode.make>>
