import en from "./en"

type Keys = keyof typeof en

import { no_01 } from "./no-01"
import { no_02 } from "./no-02"
import { no_03 } from "./no-03"

export const dict = {
  ...no_01,
  ...no_02,
  ...no_03,
} satisfies Partial<Record<Keys, string>>
