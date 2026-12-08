import type { CellValue } from "../../lib/types";

/**
 * One "Time of refresh" reading of a line widget: when its query finished (ms since the
 * Unix epoch) and the first row of its result, as returned.
 */
export interface Sample {
  at: number;
  columns: string[];
  row: CellValue[];
}
