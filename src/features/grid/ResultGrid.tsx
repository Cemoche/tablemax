import { useMemo, useState } from "react";
import { strings } from "../../lib/strings";
import type { Dialect, ObjectRef, ResultSet } from "../../lib/types";
import { CopyNotice } from "./CopyNotice";
import { DataGrid, type DataGridProps } from "./DataGrid";
import { buildGridModel } from "./editModel";
import { GridContextMenu, type MenuItem, joinMenuGroups } from "./GridContextMenu";
import { type CellBlock, blockAt } from "./gridSelection";
import { QuickLook } from "./QuickLook";
import { useSelectionCopy } from "./useSelectionCopy";

/** A query result has no table: its INSERT copies name one for the user to replace. */
const RESULT_TABLE: ObjectRef = { schema: null, name: strings.grid.resultInsertTable };

interface Props extends Pick<DataGridProps, "onSelectRow" | "onToggleDetails" | "focusRequest"> {
  data: ResultSet;
  /** The connection's dialect, for the SQL INSERT copy (not offered without one). */
  dialect?: Dialect;
}

/**
 * The grid of a SQL tab's result set: read-only, not sortable, with the read-only part of
 * a table's cell menu (#155): Quick Look, Copy rows, Copy rows as … (SQL INSERT into a
 * placeholder table name) and Copy selected cells, from a right click or the menu keys.
 */
export function ResultGrid({ data, dialect, ...grid }: Props) {
  const model = useMemo(() => buildGridModel(data, null, undefined, false, null), [data]);
  const copy = useSelectionCopy(model, dialect ?? null, RESULT_TABLE, undefined, { openTableHint: true });
  const [menu, setMenu] = useState<{
    data: ResultSet;
    row: number;
    col: number | null;
    x: number;
    y: number;
    block: CellBlock;
    shownCols: number[];
  } | null>(null);
  const [quickLook, setQuickLook] = useState<{ data: ResultSet; row: number; col: number } | null>(null);
  // Both belong to the result they were opened on: another result (a new run, another
  // "Result N") closes them.
  const openMenu = menu?.data === data ? menu : null;
  const openQuickLook = quickLook?.data === data ? quickLook : null;

  const items: MenuItem[] = openMenu
    ? joinMenuGroups([
        openMenu.col === null
          ? []
          : [
              {
                label: strings.grid.menu.quickLook,
                shortcut: "Enter",
                onSelect: () => setQuickLook({ data, row: openMenu.row, col: openMenu.col! }),
              },
            ],
        copy.menuItems(openMenu.block, openMenu.shownCols),
      ])
    : [];
  const quickValue = openQuickLook ? data.rows[openQuickLook.row]?.[openQuickLook.col] : undefined;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {copy.notice && <CopyNotice notice={copy.notice} onDismiss={copy.dismiss} />}
      <div className="min-h-0 flex-1">
        <DataGrid
          data={data}
          sortable={false}
          {...grid}
          onQuickLook={(row, col) => setQuickLook({ data, row, col })}
          onCopyCells={copy.copyCells}
          onSelectionChange={copy.selectionChanged}
          onContextMenu={(row, col, x, y, selection, shownCols) =>
            setMenu({
              data,
              row,
              col,
              x,
              y,
              block: blockAt(selection ?? null, row, col, data.columns.length),
              shownCols,
            })
          }
        />
      </div>
      {openMenu && items.length > 0 && (
        <GridContextMenu
          x={openMenu.x}
          y={openMenu.y}
          label={strings.grid.resultMenuLabel}
          items={items}
          onClose={() => setMenu(null)}
        />
      )}
      {openQuickLook && quickValue !== undefined && (
        <QuickLook
          column={data.columns[openQuickLook.col]?.name ?? ""}
          value={quickValue}
          onClose={() => setQuickLook(null)}
        />
      )}
    </div>
  );
}
