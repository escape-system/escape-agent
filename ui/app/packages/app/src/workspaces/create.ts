import type { LocationGetOutput, OpenCodeClient } from "@escape/client/promise"
import type { Data } from "@escape/client/solid"

export async function createWorktree(input: {
  api: Pick<OpenCodeClient, "location" | "worktree">
  data: Pick<Data, "location">
  directory: string
  project?: LocationGetOutput["project"]
  branch?: string
  signal?: AbortSignal
}) {
  const project =
    input.project ??
    (await input.api.location.get({ location: { directory: input.directory } }, { signal: input.signal })).project

  const created = await input.api.worktree.create(
    {
      projectID: project.id,
      from: project.canonical,
      branch: input.branch,
    },
    { signal: input.signal },
  )

  // Populate the client cache before the destination session mounts.
  await input.data.location.syncInfo({ directory: created.directory })

  return created.directory
}
