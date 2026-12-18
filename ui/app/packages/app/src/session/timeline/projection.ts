import { createReactiveTimelineProjection } from "@escape/session-ui/timeline/projection"

export { reuseTimelineRows } from "@escape/session-ui/timeline/projection"

export function createTimelineProjection(input: Parameters<typeof createReactiveTimelineProjection>[0]) {
  return createReactiveTimelineProjection(input)
}
