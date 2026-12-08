// Pieces shared by BarChart and LineChart: series styles, markers, legend, label fitting.
import { strings } from "../../../lib/strings";
import { tipIfCut } from "../../../lib/tooltip";
import type { BandScale } from "./scale";
import type { ChartSeries } from "./types";

/** One colour token per series, written in full so that Tailwind finds the class names. */
export const SERIES_FILL = ["fill-chart-1", "fill-chart-2", "fill-chart-3", "fill-chart-4", "fill-chart-5", "fill-chart-6"];
export const SERIES_STROKE = [
  "stroke-chart-1",
  "stroke-chart-2",
  "stroke-chart-3",
  "stroke-chart-4",
  "stroke-chart-5",
  "stroke-chart-6",
];
/** Series a chart draws: one per colour token (`ChartData` promises no more). */
export const MAX_SERIES = SERIES_FILL.length;

/** A line series' marker, so that series differ without their colour. */
export type MarkerShape = "circle" | "square" | "triangle" | "diamond" | "cross" | "plus";
export const MARKERS: MarkerShape[] = ["circle", "square", "triangle", "diamond", "cross", "plus"];
/** A line series' dash: solid for the first three, then three different patterns. */
export const DASHES: (string | undefined)[] = [undefined, undefined, undefined, "6 3", "2 3", "8 3 2 3"];
/** Markers are drawn while a series has at most this many points. */
export const MAX_MARKED_POINTS = 100;

/** Estimated width of a character of the 11 px chart text (no layout pass in a pure render). */
export const CHAR_PX = 6.5;
/** Space kept between two axis labels. */
const LABEL_GAP = 6;
const LEGEND_LINE = 16;
/**
 * Characters kept of a label or series name before anything measures or draws it: a chart
 * never shows more, and a huge database value must not cost time (#419 review).
 */
export const MAX_LABEL_CHARS = 200;

/** `text` cut to `MAX_LABEL_CHARS`, with an ellipsis when cut (never inside a surrogate pair). */
export function clipText(text: string): string {
  if (text.length <= MAX_LABEL_CHARS) return text;
  const cut = text.slice(0, MAX_LABEL_CHARS);
  return (/[\uD800-\uDBFF]$/.test(cut) ? cut.slice(0, -1) : cut) + strings.charts.ellipsis;
}

/**
 * The series a chart draws: the first `MAX_SERIES`, their first `maxPoints` points, names and
 * category labels cut by `clipText`. The charts are fed database data: they bound it
 * themselves.
 */
export function boundSeries(series: ChartSeries[], maxPoints: number): ChartSeries[] {
  return series.slice(0, MAX_SERIES).map((s) => ({
    name: clipText(s.name),
    points: s.points.slice(0, maxPoints).map((p) => (typeof p.x === "string" ? { x: clipText(p.x), y: p.y } : p)),
  }));
}

/** Smallest and largest finite number of `values` ([0, 0] when none), without spreading them. */
export function extent(values: Iterable<unknown>): [number, number] {
  let lo = Infinity;
  let hi = -Infinity;
  for (const v of values) {
    if (typeof v !== "number" || !Number.isFinite(v)) continue;
    if (v < lo) lo = v;
    if (v > hi) hi = v;
  }
  return lo <= hi ? [lo, hi] : [0, 0];
}

/** Estimated width of `text` (cut by `clipText` first: this counts UTF-16 units). */
export const textWidth = (text: string) => text.length * CHAR_PX;

/** `text` shortened with an ellipsis to fit `px` ("" when not even two characters fit). */
export function fitLabel(text: string, px: number): string {
  if (textWidth(text) <= px) return text;
  const chars = Math.floor(px / CHAR_PX);
  if (chars < 2) return "";
  const cut = text.slice(0, chars - 1);
  return (/[\uD800-\uDBFF]$/.test(cut) ? cut.slice(0, -1) : cut) + strings.charts.ellipsis;
}

/**
 * Category labels under the axis: every one centred under its band when they fit, else one
 * every few bands, starting at its band's left edge, so that no two overlap.
 */
export function categoryLabels(
  labels: string[],
  band: BandScale,
  right: number,
): { i: number; x: number; anchor: "middle" | "start"; text: string }[] {
  if (!labels.length || band.step <= 0) return [];
  let widest = 0;
  for (const l of labels) widest = Math.max(widest, Math.min(120, textWidth(l)));
  const every = Math.max(1, Math.ceil((widest + LABEL_GAP) / band.step));
  const out: { i: number; x: number; anchor: "middle" | "start"; text: string }[] = [];
  for (let i = 0; i < labels.length; i += every) {
    const text =
      every === 1
        ? fitLabel(labels[i], band.step - LABEL_GAP)
        : fitLabel(labels[i], Math.min(every * band.step - LABEL_GAP, right - band.at(i)));
    if (!text) continue;
    out.push(
      every === 1
        ? { i, x: band.at(i) + band.bandwidth / 2, anchor: "middle", text }
        : { i, x: band.at(i), anchor: "start", text },
    );
  }
  return out;
}

/** Height of the legend under the chart: its items wrapped on lines of `width`. */
export function legendHeight(names: string[], kind: "bar" | "line", width: number): number {
  if (!names.length) return 0;
  const room = Math.max(0, width - 8);
  let lines = 1;
  let used = 0;
  for (const name of names) {
    const w = Math.min(room, sampleWidth(kind) + 4 + textWidth(name));
    if (used > 0 && used + 12 + w > room) {
      lines += 1;
      used = w;
    } else used += (used > 0 ? 12 : 0) + w;
  }
  return lines * LEGEND_LINE + 4;
}

const sampleWidth = (kind: "bar" | "line") => (kind === "line" ? 20 : 10);

/** A marker centred on (x, y): filled shapes ringed with the background, strokes for the others. */
export function Marker({
  shape,
  series,
  x,
  y,
  size = 8,
  data,
}: {
  shape: MarkerShape;
  series: number;
  x: number;
  y: number;
  size?: number;
  /** `data-*` attributes (tests, debugging). */
  data?: Record<`data-${string}`, string | number>;
}) {
  const h = size / 2;
  const filled = `${SERIES_FILL[series]} stroke-content`;
  const stroked = `${SERIES_STROKE[series]} fill-none`;
  const common = { "data-marker": shape, ...data };
  switch (shape) {
    case "circle":
      return <circle {...common} cx={x} cy={y} r={h} className={filled} strokeWidth={1} />;
    case "square":
      return <rect {...common} x={x - h * 0.9} y={y - h * 0.9} width={size * 0.9} height={size * 0.9} className={filled} strokeWidth={1} />;
    case "triangle":
      return <path {...common} d={`M${x},${y - h}L${x + h},${y + h * 0.8}L${x - h},${y + h * 0.8}Z`} className={filled} strokeWidth={1} />;
    case "diamond":
      return <path {...common} d={`M${x},${y - h}L${x + h},${y}L${x},${y + h}L${x - h},${y}Z`} className={filled} strokeWidth={1} />;
    case "cross":
      return <path {...common} d={`M${x - h},${y - h}L${x + h},${y + h}M${x + h},${y - h}L${x - h},${y + h}`} className={stroked} strokeWidth={2} />;
    case "plus":
      return <path {...common} d={`M${x - h},${y}L${x + h},${y}M${x},${y - h}L${x},${y + h}`} className={stroked} strokeWidth={2} />;
  }
}

/** The series names in text, each after a sample of its colour (and marker and dash, for lines). */
export function Legend({ names, kind, height }: { names: string[]; kind: "bar" | "line"; height: number }) {
  const w = sampleWidth(kind);
  return (
    // role="list": WebKit drops the list role of a ul without bullets.
    <ul
      role="list"
      aria-label={strings.charts.legend}
      className="flex flex-wrap content-start gap-x-3 overflow-hidden px-1 pt-1 text-xs text-text-2"
      style={{ height }}
    >
      {names.map((name, i) => (
        <li key={i} className="flex h-4 min-w-0 max-w-full items-center gap-1">
          <svg aria-hidden="true" width={w} height={10} className="shrink-0">
            {kind === "bar" ? (
              <rect x={1} y={1} width={8} height={8} className={SERIES_FILL[i]} />
            ) : (
              <>
                <line x1={0} x2={w} y1={5} y2={5} className={SERIES_STROKE[i]} strokeWidth={2} strokeDasharray={DASHES[i]} />
                <Marker shape={MARKERS[i]} series={i} x={w / 2} y={5} size={7} />
              </>
            )}
          </svg>
          <span className="truncate" {...tipIfCut(name)}>
            {name}
          </span>
        </li>
      ))}
    </ul>
  );
}
