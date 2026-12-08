import { strings } from "../../../lib/strings";
import { tipIfCut } from "../../../lib/tooltip";
import { MAX_WIDGET_ROWS } from "../limits";
import { chartRows } from "./rows";
import { formatTime, groupDigits } from "./scale";
import type { ChartData } from "./types";

const formatNumber = (v: number) => groupDigits(String(v));

/** A header's text: whole in the table, cut on screen past 15 rem, whole in its tooltip. */
function Cut({ text, end = false }: { text: string; end?: boolean }) {
  return (
    <span className={end ? "ml-auto block max-w-60 truncate" : "block max-w-60 truncate"} {...tipIfCut(text)}>
      {text}
    </span>
  );
}

/**
 * A chart's data as a real table, the chart's equivalent for screen readers and for reading
 * exact values ("Show data"): one row per X position (as on the chart's axis), the X column,
 * then one column per series, every value in full. The caption names it for assistive
 * technology; the widget's title already shows above it.
 */
export function ChartTable({ data, caption }: { data: ChartData; caption: string }) {
  // A widget result has at most MAX_WIDGET_ROWS rows: never more table rows than that.
  const bounded = { ...data, series: data.series.map((s) => ({ ...s, points: s.points.slice(0, MAX_WIDGET_ROWS) })) };
  const rows = chartRows(bounded).rows.slice(0, MAX_WIDGET_ROWS);
  const xText = (x: string | number) =>
    typeof x !== "number" ? x : data.xKind === "time" ? formatTime(x) : data.xKind === "number" ? formatNumber(x) : String(x);
  return (
    <table className="w-full border-collapse text-sm">
      <caption className="sr-only">{caption}</caption>
      <thead>
        <tr className="border-b border-sep">
          <th scope="col" className="px-2 py-1 text-left font-medium">
            <Cut text={data.xLabel} />
          </th>
          {data.series.map((s, i) => (
            <th key={i} scope="col" className="px-2 py-1 text-right font-medium">
              <Cut text={s.name} end />
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.map((r, i) => (
          <tr key={i} className="border-b border-grid-sep">
            <th scope="row" className="px-2 py-0.5 text-left font-normal">
              <Cut text={xText(r.x)} />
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
