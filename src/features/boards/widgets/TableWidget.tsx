import { useMemo } from "react";
import type { ResultSet } from "../../../lib/types";
import { DataGrid } from "../../grid/DataGrid";
import { MAX_WIDGET_ROWS } from "../limits";

/**
 * The body of a table widget: the result in the read-only grid (virtualized, keyboard, copy,
 * Quick Look), not sortable (the query orders its rows). The backend cuts a widget result at
 * `MAX_WIDGET_ROWS`; the grid never gets more, whatever arrives.
 */
export function TableWidget({ result }: { result: ResultSet }) {
  const data = useMemo(
    () => (result.rows.length > MAX_WIDGET_ROWS ? { ...result, rows: result.rows.slice(0, MAX_WIDGET_ROWS) } : result),
    [result],
  );
  return (
    <div className="h-full min-h-0 min-w-0 overflow-hidden">
      <DataGrid data={data} sortable={false} />
    </div>
  );
}
