import type { ChartData } from "./types";

/** One X position of a chart and each series' value there (`undefined`: no point there). */
export interface ChartRow {
  x: string | number;
  ys: (number | null | undefined)[];
}

/**
 * The X positions of a chart, shared by every series: the bar groups, the line chart's
 * categories, the data table's rows. Points are matched by X and by rank among equal X (the
 * second "North" of each series is the second "North" row, see `ChartPoint`); categories keep
 * their first-seen order, numbers and times go in ascending order. `index[s][j]` is the row
 * of point j of series s.
 */
export function chartRows(data: ChartData): { rows: ChartRow[]; index: number[][] } {
  const n = data.series.length;
  const rows: ChartRow[] = [];
  // The rows of each X by rank, keyed by the value itself (no key string built per point).
  const byX = new Map<string | number, number[]>();
  const index: number[][] = data.series.map(() => []);
  data.series.forEach((s, si) => {
    const seen = new Map<string | number, number>();
    s.points.forEach((p, j) => {
      const rank = seen.get(p.x) ?? 0;
      seen.set(p.x, rank + 1);
      let ranks = byX.get(p.x);
      if (!ranks) byX.set(p.x, (ranks = []));
      let row = ranks[rank];
      if (row === undefined) {
        row = ranks[rank] = rows.length;
        rows.push({ x: p.x, ys: new Array<number | null | undefined>(n).fill(undefined) });
      }
      rows[row].ys[si] = p.y;
      index[si][j] = row;
    });
  });
  if (data.xKind === "category") return { rows, index };
  // Ascending X; a value that is not a number (should not happen) goes last.
  const order = rows.map((_, i) => i);
  const num = (i: number) => (typeof rows[i].x === "number" && Number.isFinite(rows[i].x) ? (rows[i].x as number) : Infinity);
  order.sort((a, b) => num(a) - num(b) || a - b);
  const moved = new Array<number>(rows.length);
  order.forEach((from, to) => (moved[from] = to));
  return { rows: order.map((i) => rows[i]), index: index.map((s) => s.map((r) => moved[r])) };
}
