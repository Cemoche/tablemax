// The data a chart draws, whatever produced it (widgetData.ts builds it from a result or from
// "Time of refresh" samples). Spec 2026-12-08-tablemax-metrics-boards-design.md, decision M9:
// a later chart engine would take the same shape.

/** How X reads: labels in their order, numbers, or times. */
export type XKind = "category" | "number" | "time";

/**
 * One point of a series; `y: null` is a gap (NULL in the result).
 *
 * `x` is the label for `category`, a number for `number`, and for `time` milliseconds since
 * the epoch of the **wall-clock time read as UTC**: the charts format times in UTC, so a
 * value without a zone (`timestamp`, `datetime`) shows as written, never shifted by the
 * machine's zone. A real instant (the end of a refresh) goes through `wallClock()`
 * (`scale.ts`) first, to show the local time.
 *
 * `category` charts pair points by position: the k-th point labelled "North" of every series
 * shares the k-th "North" category, so a repeated label keeps its own bar and table row.
 */
export interface ChartPoint {
  x: string | number;
  y: number | null;
}

export interface ChartSeries {
  name: string;
  points: ChartPoint[];
}

/** At most six series (one colour token each, `--chart-1` … `--chart-6`): the caller cuts. */
export interface ChartData {
  xKind: XKind;
  /** The X column's name: the first header of the data table. */
  xLabel: string;
  series: ChartSeries[];
}

/** Props shared by `BarChart` and `LineChart`: the size is the widget's, measured by it. */
export interface ChartProps {
  data: ChartData;
  /** Whole chart, legend included, in CSS pixels. */
  width: number;
  height: number;
  /** The widget title, the start of the chart's accessible name ("" for none). */
  title: string;
}
