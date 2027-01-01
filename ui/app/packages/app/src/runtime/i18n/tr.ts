import en from "./en"
import { tr_01 } from "./tr-01"
import { tr_02 } from "./tr-02"
import { tr_03 } from "./tr-03"
import { tr_04 } from "./tr-04"
import { tr_05 } from "./tr-05"

type Keys = keyof typeof en

export const dict = {
  ...tr_01,
  ...tr_02,
  ...tr_03,
  ...tr_04,
  ...tr_05,
} satisfies Partial<Record<Keys, string>>
