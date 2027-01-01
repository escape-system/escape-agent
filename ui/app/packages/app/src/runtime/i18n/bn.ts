import en from "./en"

type Keys = keyof typeof en

import { bn_01 } from "./bn-01"
import { bn_02 } from "./bn-02"
import { bn_03 } from "./bn-03"

export const dict = {
  ...bn_01,
  ...bn_02,
  ...bn_03,
} satisfies Partial<Record<Keys, string>>
