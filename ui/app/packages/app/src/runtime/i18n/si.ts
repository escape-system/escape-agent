import en from "./en"

type Keys = keyof typeof en

import { si_01 } from "./si-01"
import { si_02 } from "./si-02"
import { si_03 } from "./si-03"

export const dict = {
  ...si_01,
  ...si_02,
  ...si_03,
} satisfies Partial<Record<Keys, string>>
