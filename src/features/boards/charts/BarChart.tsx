import { strings } from "../../../lib/strings";
import { MAX_BARS } from "../limits";
import { boundSeries, categoryLabels, extent, Legend, legendHeight, SERIES_FILL, textWidth } from "./parts";
import { chartRows } from "./rows";
import { bandScale, formatTick, linearScale } from "./scale";
import type { ChartProps } from "./types";

/** Space above the plot, under it for the category labels, and right of it. */
const TOP = 8;
const AXIS_H = 18;
const RIGHT = 8;

const isNumber = (v: number | null | undefined): v is number => typeof v === "number" && Number.isFinite(v);

/**
 * Grouped bars, one group per category and one bar per series in each, from the zero line
 * (always on the axis; negative values hang below it), `MAX_BARS` groups at most. An image
 * for assistive technology, named by its summary, followed by the legend; the data table is
 * `ChartTable`.
 */
export function BarChart({ data, width, height, title }: ChartProps) {
  // The first MAX_BARS categories (MAX_BARS points per series, then MAX_BARS groups).
  const series = boundSeries(data.series, MAX_BARS);
  const { rows: allRows, index } = chartRows({ ...data, series });
  const rows = allRows.slice(0, MAX_BARS);
  const names = series.map((s) => s.name);
  const legend = legendHeight(names, "bar", width);
  const svgHeight = Math.max(0, height - legend);

  const bottom = Math.max(TOP + 1, svgHeight - AXIS_H);
  const y = linearScale(extent(rows.flatMap((r) => r.ys)), [bottom, TOP], { includeZero: true });
  const yLabels = y.ticks.map(formatTick);
  const left = yLabels.reduce((w, l) => Math.max(w, textWidth(l)), 0) + 10;
  const right = Math.max(left + 1, width - RIGHT);
  const labels = rows.map((r) => String(r.x));
  const band = bandScale(labels, [left, right]);
  const zero = y.map(0);
  const n = series.length;
  const gap = n > 1 && band.bandwidth / n >= 6 ? 2 : 0;
  const barWidth = n ? Math.max(1, (band.bandwidth - gap * (n - 1)) / n) : 0;

  return (
    <div className="flex flex-col" style={{ width, height }}>
      <svg
        role="img"
        aria-label={strings.charts.label(title, strings.charts.barSummary(rows.length, n))}
        width={width}
        height={svgHeight}
        className="block shrink-0"
      >
        {y.ticks.map((t, i) =>
          t === 0 ? null : (
            <line
              key={i}
              x1={left}
              x2={right}
              y1={y.map(t)}
              y2={y.map(t)}
              className="stroke-chart-grid"
              strokeWidth={1}
              shapeRendering="crispEdges"
            />
          ),
        )}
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
        {series.map((s, si) =>
          s.points.map((p, j) => {
            if (!isNumber(p.y) || index[si][j] >= MAX_BARS) return null;
            const top = y.map(p.y);
            return (
              <rect
                key={`${si}:${j}`}
                data-series={si}
                data-category={index[si][j]}
                x={band.at(index[si][j]) + si * (barWidth + gap)}
                y={Math.min(top, zero)}
                width={barWidth}
                height={Math.abs(zero - top)}
                className={SERIES_FILL[si]}
              />
            );
          }),
        )}
        <line
          data-axis="zero"
          x1={left}
          x2={right}
          y1={zero}
          y2={zero}
          className="stroke-chart-axis"
          strokeWidth={1}
          shapeRendering="crispEdges"
        />
        {categoryLabels(labels, band, width).map((l) => (
          <text key={l.i} data-tick="x" x={l.x} y={bottom + 13} textAnchor={l.anchor} className="fill-text-2 text-xs">
            {l.text}
          </text>
        ))}
      </svg>
      <Legend names={names} kind="bar" height={legend} />
    </div>
  );
}
