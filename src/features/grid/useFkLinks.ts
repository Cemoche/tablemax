import { useMemo } from "react";
import { strings } from "../../lib/strings";
import type { Dialect, ObjectRef, ResultSet, TableInfo } from "../../lib/types";
import type { GridModel } from "./editModel";
import { type FkLink, fkBlockedAt, fkLinksAt } from "./fkLinks";
import type { MenuItem } from "./GridContextMenu";
import { openReferenced } from "./tableNavigation";

interface Args {
  workspaceId: string;
  tabId: string;
  object: ObjectRef;
  dialect: Dialect;
  info: TableInfo | null;
  data: ResultSet | null;
  model: GridModel | null;
}

const NO_LINKS: FkLink[] = [];

/**
 * The foreign key links of the grid's cells (loaded rows only: a new row references
 * nothing yet) and opening them in the same tab.
 */
export function useFkLinks({ workspaceId, tabId, object, dialect, info, data, model }: Args) {
  // The grid asks for every cell at every draw (#44): each cell's links are computed once
  // per page, model and table, and only for the columns of a key.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- a new cache for each of them
  const cache = useMemo(() => new Map<string, FkLink[]>(), [info, data, model, dialect]);
  const keyColumns = useMemo(() => new Set(info?.foreignKeys.flatMap((fk) => fk.columns)), [info]);

  /** The row's values and the column's name, when the cell is a loaded row's cell of a key. */
  const cellOf = (row: number, col: number) => {
    const r = model?.rows[row];
    const name = model?.columns[col];
    if (!info || !data || !model || r?.kind !== "row" || name === undefined || !keyColumns.has(name)) return null;
    return { info, columns: model.columns, values: data.rows[r.index], name };
  };

  const linksAt = (row: number, col: number): FkLink[] => {
    const k = `${row}:${col}`;
    const hit = cache.get(k);
    if (hit) return hit;
    const c = cellOf(row, col);
    const links = c ? fkLinksAt(c.info, dialect, c.columns, c.values, c.name) : NO_LINKS;
    cache.set(k, links);
    return links;
  };

  /** False when refused (changes pending: the tab says so). */
  const open = (link: FkLink) => openReferenced(workspaceId, tabId, object, link.object, link.filters);

  /**
   * "Open referenced row", one entry per referenced table when the column is in several keys;
   * a key whose value cannot be matched (binary, json, cut) gets a disabled entry saying why.
   */
  const menuItems = (row: number, col: number | null): MenuItem[] => {
    if (col === null) return [];
    const links = linksAt(row, col);
    const c = cellOf(row, col);
    const blocked = c ? fkBlockedAt(c.info, dialect, c.columns, c.values, c.name) : [];
    const several = links.length + blocked.length > 1;
    return [
      ...links.map((l) => ({
        label: several ? strings.grid.openReferencedIn(l.object.name) : strings.grid.menu.openReferenced,
        onSelect: () => void open(l),
      })),
      ...blocked.map((b) => {
        const why = strings.grid.fkBlocked[b.reason];
        return {
          label: several ? strings.grid.openReferencedInBlocked(b.object.name, why) : strings.grid.openReferencedBlocked(why),
          disabled: true,
          reachable: true,
          onSelect: () => {},
        };
      }),
    ];
  };

  return { linksAt, open, menuItems };
}
