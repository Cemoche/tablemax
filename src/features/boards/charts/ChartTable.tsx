import { strings } from "../../../lib/strings";
import { chartRows } from "./rows";
import { formatTime, groupDigits } from "./scale";
import type { ChartData } from "./types";

const formatNumber = (v: number) => groupDigits(String(v));

/**
 * A chart's data as a real table, the chart's equivalent for screen readers and for reading
 * exact values ("Show data"): one row per X position (as on the chart's axis), the X column,
 * then one column per series, every value in full. The caption names it for assistive
 * technology; the widget's title already shows above it.
 */
export function ChartTable({ data, caption }: { data: ChartData; caption: string }) {
  const { rows } = chartRows(data);
  const xText = (x: string | number) =>
    typeof x !== "number" ? x : data.xKind === "time" ? formatTime(x) : data.xKind === "number" ? formatNumber(x) : String(x);
  return (
    <table className="w-full border-collapse text-sm">
      <caption className="sr-only">{caption}</caption>
      <thead>
        <tr className="border-b border-sep">
          <th scope="col" className="px-2 py-1 text-left font-medium">
            {data.xLabel}
          </th>
          {data.series.map((s, i) => (
            <th key={i} scope="col" className="px-2 py-1 text-right font-medium">
              {s.name}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.map((r, i) => (
          <tr key={i} className="border-b border-grid-sep">
            <th scope="row" className="px-2 py-0.5 text-left font-normal">
              {xText(r.x)}
            </th>
            {r.ys.map((y, j) => (
              <td key={j} className="px-2 py-0.5 text-right font-mono tabular-nums">
                {typeof y === "number" ? formatNumber(y) : strings.charts.noValue}
              </td>
            ))}
          </tr>
        ))}
      </tbody>
    </table>
  );
}
