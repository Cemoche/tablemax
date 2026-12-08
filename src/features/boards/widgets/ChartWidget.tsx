import { useLayoutEffect, useRef, useState } from "react";
import { strings } from "../../../lib/strings";
import { BarChart } from "../charts/BarChart";
import { ChartTable } from "../charts/ChartTable";
import { LineChart } from "../charts/LineChart";
import type { ChartData } from "../charts/types";

const toggleClass =
  "h-6 shrink-0 rounded-md px-2 text-xs text-text-2 outline-none hover:bg-seg-sel hover:text-text focus-visible:focus-ring-inset";

interface Props {
  kind: "bar" | "line";
  /** The widget title: the start of the chart's and of the data table's accessible names. */
  title: string;
  data: ChartData;
}

/**
 * The body of a bar or line widget: the chart at the size of its frame (measured here, the
 * charts take pixels), or, after "Show data", the same data as a real table. The chart and
 * its legend never grow the widget; the table scrolls inside it, in a region the keyboard
 * can reach and scroll.
 */
export function ChartWidget({ kind, title, data }: Props) {
  const [showData, setShowData] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const measured = (w: number, h: number) => {
      const next = { width: Math.max(0, Math.floor(w)), height: Math.max(0, Math.floor(h)) };
      setSize((s) => (s.width === next.width && s.height === next.height ? s : next));
    };
    measured(el.clientWidth, el.clientHeight);
    const observer = new ResizeObserver((entries) => {
      const rect = entries[entries.length - 1]?.contentRect;
      if (rect) measured(rect.width, rect.height);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const Chart = kind === "bar" ? BarChart : LineChart;
  const caption = strings.widgets.chartData(title);
  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col">
      <div className="flex shrink-0 justify-end px-1">
        {/* One button whose label changes: it keeps the focus across the switch. */}
        <button type="button" className={toggleClass} onClick={() => setShowData((v) => !v)}>
          {showData ? strings.widgets.showChart : strings.widgets.showData}
        </button>
      </div>
      {/* The measured box: its content is laid over it, so nothing inside changes its size. */}
      <div ref={box} className="relative min-h-0 min-w-0 flex-1 overflow-hidden">
        {showData ? (
          <div
            role="region"
            aria-label={caption}
            tabIndex={0}
            className="absolute inset-0 overflow-auto outline-none focus-visible:focus-ring-inset"
          >
            <ChartTable data={data} caption={caption} />
          </div>
        ) : (
          size.width > 0 &&
          size.height > 0 && (
            <div className="absolute inset-0 overflow-hidden">
              <Chart data={data} width={size.width} height={size.height} title={title} />
            </div>
          )
        )}
      </div>
    </div>
  );
}
