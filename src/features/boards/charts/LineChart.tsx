import { strings } from "../../../lib/strings";
import { MAX_WIDGET_ROWS } from "../limits";
import {
  boundSeries,
  categoryLabels,
  DASHES,
  extent,
  Legend,
  legendHeight,
  Marker,
  MARKERS,
  MAX_MARKED_POINTS,
  SERIES_STROKE,
  textWidth,
} from "./parts";
import { chartRows } from "./rows";
import { bandScale, formatTick, linearScale, timeScale } from "./scale";
import type { ChartProps } from "./types";

const TOP = 8;
const AXIS_H = 18;
const RIGHT = 12;

const isNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
/** Path coordinates to a hundredth of a pixel: a shorter `d`, the same drawing. */
const round = (v: number) => Math.round(v * 100) / 100;

interface XAxis {
  /** Pixel of a row (`null`: that X cannot be placed). */
  at(row: number): number | null;
  labels: { key: number; x: number; anchor: "middle" | "start" | "end"; text: string }[];
}

/**
 * One line per series over categories, numbers or times (`ChartData.xKind`); `y: null`
 * breaks the line. Series differ by colour, by marker (up to `MAX_MARKED_POINTS` points) and,
 * after the third, by dash. An image for assistive technology, named by its summary, followed
 * by the legend; the data table is `ChartTable`.
 */
export function LineChart({ data, width, height, title }: ChartProps) {
  // The first MAX_WIDGET_ROWS points of each series: a widget result has no more rows, and
  // "Time of refresh" keeps MAX_SAMPLES (fewer).
  const series = boundSeries(data.series, MAX_WIDGET_ROWS);
  const { rows, index } = chartRows({ ...data, series });
  const names = series.map((s) => s.name);
  const legend = legendHeight(names, "line", width);
  const svgHeight = Math.max(0, height - legend);

  const bottom = Math.max(TOP + 1, svgHeight - AXIS_H);
  const y = linearScale(extent(rows.flatMap((r) => r.ys)), [bottom, TOP]);
  const yLabels = y.ticks.map(formatTick);
  const left = yLabels.reduce((w, l) => Math.max(w, textWidth(l)), 0) + 10;
  const right = Math.max(left + 1, width - RIGHT);
  const x = xAxis(data.xKind, rows.map((r) => r.x), [left, right], width);

  const lines = series.map((s, si) => {
    const points = s.points
      .map((p, j) => ({ row: index[si][j], y: p.y }))
      .sort((a, b) => a.row - b.row)
      .map((p) => {
        const px = x.at(p.row);
        return px !== null && isNumber(p.y) ? { x: px, y: y.map(p.y) } : null;
      });
    // One subpath per run between gaps; a lone point is a zero-length segment (a dot, with
    // round caps), so that it shows even without markers.
    const runs: { x: number; y: number }[][] = [[]];
    for (const p of points) {
      if (p) runs[runs.length - 1].push(p);
      else if (runs[runs.length - 1].length) runs.push([]);
    }
    const d = runs
      .filter((r) => r.length)
      .map((r) => (r.length === 1 ? [r[0], r[0]] : r).map((p, i) => `${i ? "L" : "M"}${round(p.x)},${round(p.y)}`).join(""))
      .join("");
    return { d, marked: runs.flat() };
  });

  return (
    <div className="flex flex-col" style={{ width, height }}>
      <svg
        role="img"
        aria-label={strings.charts.label(title, strings.charts.lineSummary(rows.length, series.length))}
        width={width}
        height={svgHeight}
        className="block shrink-0"
      >
        {y.ticks.map((t, i) => (
          <line
            key={i}
            x1={left}
            x2={right}
            y1={y.map(t)}
            y2={y.map(t)}
            className={i === 0 ? "stroke-chart-axis" : "stroke-chart-grid"}
            data-axis={i === 0 ? "x" : undefined}
            strokeWidth={1}
            shapeRendering="crispEdges"
          />
        ))}
        {y.ticks.map((t, i) => (
          <text
            key={i}
            data-tick="y"
            x={left - 6}
            y={y.map(t)}
            dy="0.35em"
            textAnchor="end"
            className="fill-text-2 text-xs tabular-nums"
          >
            {yLabels[i]}
          </text>
        ))}
        {x.labels.map((l) => (
          <text key={l.key} data-tick="x" x={l.x} y={bottom + 13} textAnchor={l.anchor} className="fill-text-2 text-xs">
            {l.text}
          </text>
        ))}
        {lines.map((l, si) => (
          <path
            key={si}
            data-line={si}
            d={l.d}
            className={`${SERIES_STROKE[si]} fill-none`}
            strokeWidth={2}
            strokeLinejoin="round"
            strokeLinecap="round"
            strokeDasharray={DASHES[si]}
          />
        ))}
        {lines.map((l, si) =>
          l.marked.length > MAX_MARKED_POINTS
            ? null
            : l.marked.map((p, j) => (
                <Marker key={`${si}:${j}`} shape={MARKERS[si]} series={si} x={p.x} y={p.y} data={{ "data-series": si, "data-x": p.x }} />
              )),
        )}
      </svg>
      <Legend names={names} kind="line" height={legend} />
    </div>
  );
}

/** The X axis of a line chart: where each row goes and the labels under the plot. */
function xAxis(kind: ChartProps["data"]["xKind"], xs: (string | number)[], range: [number, number], width: number): XAxis {
  if (kind === "category") {
    const labels = xs.map(String);
    const band = bandScale(labels, range);
    return {
      at: (row) => band.at(row) + band.bandwidth / 2,
      labels: categoryLabels(labels, band, width).map((l) => ({ key: l.i, ...l })),
    };
  }
  let map: (v: number) => number;
  let ticks: { at: number; text: string }[];
  if (kind === "time") {
    const s = timeScale(extent(xs), range);
    map = s.map;
    ticks = s.ticks.map((t) => ({ at: t.at, text: t.label }));
  } else {
    const s = linearScale(extent(xs), range, { spacing: 70 });
    map = s.map;
    ticks = s.ticks.map((v) => ({ at: v, text: formatTick(v) }));
  }
  return {
    at: (row) => (isNumber(xs[row]) ? map(xs[row] as number) : null),
    // Centred on their tick; at an edge, from the tick inwards, so that the first label does
    // not run under the value axis' labels nor the last one out of the chart.
    labels: ticks.map((t, i) => {
      const x = map(t.at);
      const half = textWidth(t.text) / 2;
      const anchor = x - half < range[0] ? "start" : x + half > width ? "end" : "middle";
      return { key: i, x, anchor, text: t.text };
    }),
  };
}
