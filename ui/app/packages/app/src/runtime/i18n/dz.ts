import en from "./en"

type Keys = keyof typeof en

import { dz_01 } from "./dz-01"
import { dz_02 } from "./dz-02"
import { dz_03 } from "./dz-03"

export const dict = {
  ...dz_01,
  ...dz_02,
  ...dz_03,
} satisfies Partial<Record<Keys, string>>
