import { Component, type ReactNode, useMemo } from "react";
import { strings } from "../../../lib/strings";
import { tipIfCut } from "../../../lib/tooltip";
import type { StatementOutcome, Widget } from "../../../lib/types";
import { MAX_WIDGET_ROWS } from "../limits";
import type { Sample } from "../types";
import { resolveColumns, toChartData, valueOf } from "../widgetData";
import { ChartWidget } from "./ChartWidget";
import { TableWidget } from "./TableWidget";
import { ValueWidget } from "./ValueWidget";

export interface WidgetBodyProps {
  widget: Widget;
  /** The last result of the widget's query (null: it has not answered yet). */
  outcome: StatementOutcome | null;
  /** "Time of refresh" readings of a line widget, oldest first (empty for the others). */
  samples: Sample[];
}

const messageClass = "flex min-h-0 flex-1 items-center justify-center px-3 text-center text-sm";

/**
 * What a widget shows of its result: the value, the grid, or the chart with its data table,
 * and under it the notes (rows cut, columns not found, values left out). States with nothing
 * to show are sentences: "No data yet", "No rows"… in a live region (`role="status"`), a
 * result that cannot be shown in an alert. The result comes from a database: it is only ever
 * written as text, and a body that fails to draw is replaced by a message instead of taking
 * the board down.
 *
 * No background of its own: it sits on its frame's (`--content`, the background the chart
 * colours are checked against).
 */
export function WidgetBody(props: WidgetBodyProps) {
  const { widget, outcome, samples } = props;
  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col text-sm text-text">
      <BodyBoundary watch={[widget, outcome, samples]}>
        <Body {...props} />
      </BodyBoundary>
    </div>
  );
}

function Body({ widget, outcome, samples }: WidgetBodyProps) {
  const chart = useMemo(() => toChartData(widget, outcome, samples), [widget, outcome, samples]);
  const result = outcome?.result ?? null;
  const onSamples = widget.kind === "line" && widget.options.xAxis === "refreshTime";

  let content: ReactNode = null;
  /** Nothing to show, in the live region. */
  let status = "";
  /** The result cannot be shown. */
  let alert = "";
  const notes: string[] = [];
  const drawChart = () => {
    notes.push(...chart.notes);
    if (chart.data === null) status = strings.widgets.noNumbers;
    else content = <ChartWidget kind={widget.kind === "bar" ? "bar" : "line"} title={widget.title} data={chart.data} />;
  };

  // A sampled line draws its samples, whatever the last result holds.
  if (onSamples && samples.length > 0) drawChart();
  else if (outcome === null) status = strings.widgets.noData;
  else if (result === null) alert = strings.widgets.noResultSet;
  else if (result.rows.length === 0) status = strings.widgets.noRows;
  // Rows, but no sample of them yet.
  else if (onSamples) status = strings.widgets.noData;
  else {
    if (result.truncated || result.rows.length > MAX_WIDGET_ROWS)
      notes.push(strings.widgets.truncated(Math.min(result.rows.length, MAX_WIDGET_ROWS)));
    if (widget.kind === "bar" || widget.kind === "line") drawChart();
    else if (widget.kind === "value") {
      const { missing } = resolveColumns(result, widget.options, "value");
      if (missing.length > 0) notes.push(strings.widgets.missingColumns(missing));
      const value = valueOf(result, widget.options);
      if (value === null) status = strings.widgets.noValue;
      else content = <ValueWidget value={value} />;
    } else content = <TableWidget result={result} />;
  }

  return (
    <>
      {content !== null && <div className="min-h-0 min-w-0 flex-1">{content}</div>}
      {/* Always mounted: a live region announces what changes in it, not its own arrival. */}
      <p role="status" className={status ? `${messageClass} text-text-2` : "sr-only"}>
        {status}
      </p>
      {alert && (
        <p role="alert" className={`${messageClass} text-danger-text`}>
          {alert}
        </p>
      )}
      {notes.length > 0 && (
        // role="list": WebKit drops the list role of a ul without bullets.
        <ul role="list" aria-label={strings.widgets.notes} className="shrink-0 px-2 pb-1 text-xs text-text-2">
          {notes.map((note, i) => (
            <li key={i} className="truncate" {...tipIfCut(note)}>
              {note}
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

interface BoundaryProps {
  /** What the body draws: a failed body is tried again when one of these changes. */
  watch: unknown[];
  children: ReactNode;
}

/**
 * A widget body draws whatever a database returned. If one ever throws, its widget says so
 * (`role="alert"`) and the rest of the board keeps working; the next result is drawn again.
 */
class BodyBoundary extends Component<BoundaryProps, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidUpdate(previous: BoundaryProps) {
    const { watch } = this.props;
    if (this.state.failed && (watch.length !== previous.watch.length || watch.some((w, i) => w !== previous.watch[i])))
      this.setState({ failed: false });
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <p role="alert" className={`${messageClass} text-danger-text`}>
        {strings.widgets.renderFailed}
      </p>
    );
  }
}
