import { ChevronDown, ChevronRight } from "lucide-react";
import { type KeyboardEvent, type RefObject, useEffect, useMemo, useRef, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { firstRowsSql } from "../../lib/sqlIdent";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { ColumnInfo, DbObject, DbRoutine } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useSettings } from "../../stores/settings";
import { useSidebar } from "../../stores/sidebar";
import { useDiagramViews } from "../../stores/diagramViews";
import { type Workspace, capabilitiesOf, sqlDialect, useWorkspaces } from "../../stores/workspaces";
import { useTransfers } from "../../stores/transfers";
import { ContextMenu, type MenuAnchor, type MenuItem, restoreFocusOnClose } from "../sidebar/ContextMenu";
import { ObjectIcon } from "../sidebar/ObjectIcon";
import { SidebarSearch, nameMatches } from "../sidebar/SidebarSearch";
import { copyText } from "../sidebar/sqlActions";
import { collectionTip, tipLabel, useStatsTip } from "../documents/statsTip";
import { type TreeApi, treeRowHeight, useVirtualTree } from "../sidebar/virtualTree";
import { StatusText } from "../chrome/StatusText";
import { exportSupported, importSupported } from "../transfer/exportSupport";
import { TableActionDialog, type TableActionKind } from "../structure/TableActionDialog";
import { useSyncRef } from "../../lib/useSyncRef";

export { type TreeApi, treeRowHeight };

const S = strings.sidebar;

type Entry = { type: "object"; object: DbObject } | { type: "routine"; routine: DbRoutine };

/** The columns of an opened table or view, loaded on first open (#104). */
type ColumnsState =
  | { state: "loading" }
  | { state: "error"; message: string }
  | { state: "loaded"; columns: ColumnInfo[] };

type Row =
  | { type: "section"; key: string; label: string; count: number; expanded: boolean }
  /** A table or view: it opens to its columns. */
  | { type: "object"; object: DbObject; expanded: boolean }
  | { type: "routine"; routine: DbRoutine }
  /** A column of the opened object `parent` (its entry key). */
  | { type: "column"; parent: string; column: ColumnInfo }
  /** Its columns are loading, or failed to load. */
  | { type: "columnsStatus"; parent: string; label: string; failed: boolean };

/** How long the tables wait for the functions shown above them (#154). */
export const FUNCTIONS_GRACE_MS = 250;

const entryName = (e: Entry) => (e.type === "object" ? e.object.name : e.routine.name);
const entryKey = (e: Entry) =>
  e.type === "object" ? `o:${e.object.kind}:${e.object.name}` : `r:${e.routine.kind}:${e.routine.name}`;
const rowKey = (r: Row) =>
  r.type === "section"
    ? `s:${r.key}`
    : r.type === "column"
      ? `c:${r.parent}:${r.column.name}`
      : r.type === "columnsStatus"
        ? `cs:${r.parent}`
        : entryKey(r);

/**
 * The sidebar's Items tab: the schema's functions, tables and views in a virtualized tree
 * (only the rows in view are in the DOM, so thousands of objects stay fast), with the
 * search box and its options. A click opens a preview tab, a double click a permanent one.
 */
export function ObjectSidebar({ workspace }: { workspace: Workspace }) {
  const openTableTab = useWorkspaces((s) => s.openTableTab);
  const [objects, setObjects] = useState<DbObject[]>([]);
  const [routines, setRoutines] = useState<DbRoutine[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [reload, setReload] = useState(0);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  /** Tables and views opened in the tree, by entry key, and their columns (cached). */
  const [opened, setOpened] = useState<Record<string, DbObject>>({});
  const [columns, setColumns] = useState<Record<string, ColumnsState>>({});
  const columnsRef = useRef(columns);
  useSyncRef(columnsRef, columns);
  /** Bumped by a reload or another schema: late answers of older loads are ignored. */
  const columnsGen = useRef(0);
  /** Keys whose columns are being loaded (this generation). */
  const inflight = useRef(new Set<string>());
  /** Keys a reload marked: loaded again from the database, their old columns shown meanwhile. */
  const staleKeys = useRef(new Set<string>());
  /**
   * The open menu, and the row it came from by key (its index as a fallback): the focus
   * goes back to that row on close, even if the rows moved meanwhile.
   */
  const [menu, setMenu] = useState<{ entry: Entry; anchor: MenuAnchor; row: number } | null>(null);
  const menuRef = useRef(menu);
  useSyncRef(menuRef, menu);
  /** The row last clicked; until another tab is shown, it wins over the active tab's object. */
  const [selected, setSelected] = useState<string | null>(null);
  /** The open Truncate… / Drop… dialog (structure editing, Task 16). */
  const [tableAction, setTableAction] = useState<{ object: DbObject; kind: TableActionKind } | null>(null);
  const tree = useRef<TreeApi | null>(null);
  /** Counts the Export… requests: a late table_info reply of an older one is dropped. */
  const exportRequest = useRef(0);
  const { id, currentSchema, database, activeTabId } = workspace;
  const caps = capabilitiesOf(workspace);
  const { match, showTables, showViews } = useSidebar(
    useShallow((s) => ({ match: s.match, showTables: s.showTables, showViews: s.showViews })),
  );
  const fontSize = useSettings((s) => s.settings.dataFontSize);
  const rowHeight = treeRowHeight(fontSize);
  const objectTip = useObjectStatsTip(workspace);

  // The toolbar's Reload (Mod+R) and the footer's Refresh reload the lists; they rebuild
  // the catalog themselves.
  useOnRequest(
    useChrome((s) => s.reloads[id] ?? 0),
    () => setReload((n) => n + 1),
  );

  // The functions sit above the tables (#154). The tables wait for them at most
  // FUNCTIONS_GRACE_MS after their own answer, so both usually land together and the tree
  // does not shift under the pointer; a slow or stuck function list never holds the tables
  // back (Functions then comes in above them when it lands). A failed one hides Functions.
  useEffect(() => {
    let stale = false;
    let functionsDone = !caps.routines;
    let listed: { list: DbObject[]; error: string | null } | null = null;
    let grace: ReturnType<typeof setTimeout> | undefined;
    const showObjects = () => {
      if (stale || !listed) return;
      clearTimeout(grace);
      setObjects(listed.list);
      setError(listed.error);
      setLoading(false);
      listed = null;
    };
    setLoading(true);
    setError(null);
    if (caps.routines) {
      ipc
        .routinesList(id, currentSchema)
        .catch((): DbRoutine[] => [])
        .then((fns) => {
          if (stale) return;
          functionsDone = true;
          setRoutines(fns);
          showObjects();
        });
    }
    ipc
      .objectsList(id, currentSchema)
      .then(
        (list) => ({ list, error: null }),
        (e: unknown) => ({ list: [] as DbObject[], error: toAppError(e).message }),
      )
      .then((result) => {
        if (stale) return;
        listed = result;
        if (functionsDone) showObjects();
        else grace = setTimeout(showObjects, FUNCTIONS_GRACE_MS);
      });
    return () => {
      stale = true;
      clearTimeout(grace);
    };
  }, [id, caps.routines, currentSchema, database, reload]);

  // The lists reload or change under an open menu: it closes (#40), and the focus goes back
  // to its row when the menu had it.
  const dropMenu = () => {
    const open = menuRef.current;
    if (!open) return;
    setMenu(null);
    restoreFocusOnClose("outside", () => tree.current?.focusKey(entryKey(open.entry), open.row));
  };
  const dropMenuRef = useRef(dropMenu);
  useSyncRef(dropMenuRef, dropMenu);

  // Another schema or database: nothing stays open, nothing is kept.
  useEffect(() => {
    dropMenuRef.current();
    columnsGen.current += 1;
    inflight.current.clear();
    staleKeys.current.clear();
    setOpened({});
    setColumns({});
  }, [id, currentSchema, database]);
  // A reload (Refresh, Mod+R): every loaded entry is stale. The columns stay on screen and
  // load again from the database (refresh=true) once the object list is back; every
  // other load reads the backend's cache, shared with the grid tabs (refresh=false).
  useEffect(() => {
    if (reload === 0) return;
    dropMenuRef.current();
    columnsGen.current += 1;
    inflight.current.clear();
    staleKeys.current = new Set(Object.keys(columnsRef.current));
  }, [reload]);
  // Objects gone after a reload are closed, and forgotten.
  useEffect(() => {
    if (loading) return;
    const present = new Set(objects.map((object) => entryKey({ type: "object", object })));
    const gone = (o: Record<string, unknown>) => Object.keys(o).some((k) => !present.has(k));
    for (const k of staleKeys.current) if (!present.has(k)) staleKeys.current.delete(k);
    setOpened((o) => (gone(o) ? Object.fromEntries(Object.entries(o).filter(([k]) => present.has(k))) : o));
    setColumns((c) => (gone(c) ? Object.fromEntries(Object.entries(c).filter(([k]) => present.has(k))) : c));
  }, [objects, loading]);
  useEffect(() => {
    // The stale ones wait for the object list, so a dropped table is never asked for.
    const present = loading ? null : new Set(objects.map((object) => entryKey({ type: "object", object })));
    for (const [key, object] of Object.entries(opened)) {
      if (inflight.current.has(key)) continue;
      const stale = staleKeys.current.has(key);
      if (stale ? present === null || !present.has(key) : columns[key]) continue;
      inflight.current.add(key);
      const gen = columnsGen.current;
      const done = (next: ColumnsState) => {
        if (gen !== columnsGen.current) return;
        inflight.current.delete(key);
        staleKeys.current.delete(key);
        setColumns((c) => ({ ...c, [key]: next }));
      };
      if (!columns[key]) setColumns((c) => ({ ...c, [key]: { state: "loading" } }));
      ipc
        .tableInfo(id, { schema: object.schema, name: object.name }, stale)
        .then((info) => done({ state: "loaded", columns: info.columns }))
        .catch((e) => done({ state: "error", message: toAppError(e).message }));
    }
  }, [opened, columns, objects, loading, id]);

  const toggleObject = (object: DbObject) => {
    const key = entryKey({ type: "object", object });
    setOpened((o) => {
      const next = { ...o };
      if (next[key]) delete next[key];
      else next[key] = object;
      return next;
    });
    // A failed load is tried again at the next open, also one that failed after its row
    // was closed (#154).
    if (columns[key]?.state === "error")
      setColumns((c) => {
        const next = { ...c };
        delete next[key];
        return next;
      });
  };

  const { tables, views, shownRoutines } = useMemo(() => {
    const q = query.trim().toLowerCase();
    const keep = <T extends { name: string }>(l: T[]) => l.filter((o) => nameMatches(o.name, q, match));
    const objs = keep(objects);
    return {
      tables: showTables ? objs.filter((o) => o.kind === "table") : [],
      views: showViews ? objs.filter((o) => o.kind === "view") : [],
      shownRoutines: caps.routines ? keep(routines) : [],
    };
  }, [objects, routines, query, match, showTables, showViews, caps.routines]);

  const rows = useMemo(() => {
    const out: Row[] = [];
    const section = (key: string, label: string, entries: Row[], show: boolean) => {
      if (!show) return;
      const expanded = !collapsed[key];
      out.push({ type: "section", key, label, count: entries.length, expanded });
      if (!expanded) return;
      for (const entry of entries) {
        out.push(entry);
        if (entry.type !== "object" || !entry.expanded) continue;
        const parent = entryKey(entry);
        const loaded = columns[parent];
        if (!loaded || loaded.state === "loading")
          out.push({ type: "columnsStatus", parent, label: S.columnsLoading, failed: false });
        else if (loaded.state === "error")
          out.push({ type: "columnsStatus", parent, label: S.columnsFailed(loaded.message), failed: true });
        else for (const column of loaded.columns) out.push({ type: "column", parent, column });
      }
    };
    const objectRows = (list: DbObject[]): Row[] =>
      list.map((object) => ({
        type: "object",
        object,
        expanded: opened[entryKey({ type: "object", object })] !== undefined,
      }));
    // Functions, Tables, Views, as TablePlus (#154); Functions only when the engine has
    // some in this schema.
    section(
      "routines",
      S.routines,
      shownRoutines.map((routine) => ({ type: "routine", routine })),
      caps.routines && routines.length > 0,
    );
    section("tables", S.tables, objectRows(tables), showTables);
    section("views", S.views, objectRows(views), showViews);
    return out;
  }, [tables, views, shownRoutines, routines.length, collapsed, opened, columns, showTables, showViews, caps.routines]);

  // The active table tab's object is the selected row until another row is clicked.
  // Another tab shown: the selection follows it again.
  useEffect(() => setSelected(null), [activeTabId]);
  const activeTab = workspace.tabs.find((t) => t.id === activeTabId);
  const activeObject =
    activeTab?.kind === "table"
      ? objects.find((o) => o.name === activeTab.object.name && o.schema === activeTab.object.schema)
      : undefined;
  const activeKey = activeObject ? entryKey({ type: "object", object: activeObject }) : null;
  const selectedKey = selected ?? activeKey;

  const refresh = () => {
    setReload((n) => n + 1);
    // Rebuild the catalog (backend cache and palette store); never blocks the UI.
    void useCatalog.getState().refreshCatalog(id, currentSchema);
  };

  const fail = (e: unknown) => setNotice(S.copyFailed(toAppError(e).message));

  const menuItems = (entry: Entry): MenuItem[] => {
    const copyName = {
      label: S.menu.copyName,
      run: () => {
        setNotice(null);
        copyText(entryName(entry)).catch(fail);
      },
    };
    const refreshItem = { label: S.menu.refresh, run: refresh };
    if (entry.type === "routine") return [copyName, refreshItem];
    const o = entry.object;
    const ref = { schema: o.schema, name: o.name };
    const scripts: MenuItem[] = [
      ...(caps.ddl
        ? [
            {
              label: S.menu.create,
              ariaLabel: S.menu.copyCreate,
              indent: true,
              run: () => {
                setNotice(null);
                ipc.tableDdl(id, ref).then(copyText).catch(fail);
              },
            },
          ]
        : []),
      ...(caps.sqlEditor
        ? [
            {
              label: S.menu.selectTop,
              ariaLabel: S.menu.copySelectTop,
              indent: true,
              run: () => void copyText(firstRowsSql(sqlDialect(workspace), o.schema, o.name, 100)).catch(fail),
            },
          ]
        : []),
    ];
    return [
      { label: S.menu.openNewTab, run: () => openTableTab(id, ref) },
      {
        label: S.menu.openStructure,
        run: () => {
          openTableTab(id, ref);
          const ws = useWorkspaces.getState().workspaces.find((w) => w.id === id);
          if (ws?.activeTabId) useChrome.getState().setTableView(ws.activeTabId, "structure");
        },
      },
      // ER diagrams (Task 11): the diagram of the table's schema, on the table and its neighbours.
      ...(caps.diagrams && o.kind === "table" && (o.schema ?? currentSchema) !== null
        ? [
            {
              label: S.menu.showInDiagram,
              run: () => {
                const schema = o.schema ?? currentSchema;
                if (schema === null) return;
                const tabId = useWorkspaces.getState().openDiagramTab(id, schema);
                useDiagramViews.getState().focusTable(tabId, o.name, true);
              },
            },
          ]
        : []),
      // Import / export (Task 8): every row and every column of the table or view.
      ...(exportSupported(workspace.dialect) && !caps.documents
        ? [
            {
              label: S.menu.export,
              run: () => {
                setNotice(null);
                // Only the latest Export… answers: an older, slower reply is dropped.
                const request = ++exportRequest.current;
                ipc
                  .tableInfo(id, ref, false)
                  .then((info) => {
                    if (request !== exportRequest.current) return;
                    const names = info.columns.map((c) => c.name);
                    useTransfers.getState().openExport({
                      workspaceId: id,
                      title: o.name,
                      source: { kind: "table", object: ref, columns: [], filters: [], combine: "and", sort: null },
                      columns: names,
                      checked: names,
                      tableSource: info.kind === "table",
                    });
                  })
                  .catch((e: unknown) => request === exportRequest.current && setNotice(S.exportFailed(toAppError(e).message)));
              },
            },
          ]
        : []),
      // Import / export (Task 12): a CSV file into a table (a view takes no rows).
      ...(o.kind === "table" && importSupported(workspace.dialect, caps)
        ? [{ label: S.menu.importCsv, run: () => useTransfers.getState().openImport({ workspaceId: id, object: ref }) }]
        : []),
      copyName,
      ...(scripts.length > 0 ? [{ heading: S.menu.copyScriptAs }, ...scripts] : []),
      // Structure editing (Task 16): a table only, where the engine edits structure.
      ...(caps.structureEditing && o.kind === "table" && workspace.dialect !== null
        ? [
            { label: strings.tableActions.menu.truncate, run: () => setTableAction({ object: o, kind: "truncate" }) },
            { label: strings.tableActions.menu.drop, run: () => setTableAction({ object: o, kind: "drop" }) },
          ]
        : []),
      refreshItem,
    ];
  };

  const nothing = objects.length === 0 && routines.length === 0;
  const nothingShown = tables.length + views.length + shownRoutines.length === 0;

  return (
    <section aria-label={S.itemsLabel} className="flex min-h-0 flex-1 flex-col">
      <SidebarSearch
        label={S.searchLabel}
        placeholder={S.search}
        value={query}
        onChange={setQuery}
        withOptions
      />
      {error && <p className="px-3 py-1 text-danger-text">{error}</p>}
      {notice && (
        <p role="alert" className="px-3 py-1 text-danger-text">
          {notice}
        </p>
      )}
      <StatusText
        text={loading ? S.loading : !error && nothingShown ? (nothing ? S.empty : S.noMatch) : null}
        className="px-3 py-1 text-text-2"
      />
      <Tree
        apiRef={tree}
        rows={rows}
        rowHeight={rowHeight}
        fontSize={fontSize}
        selectedKey={selectedKey}
        onToggle={(key) => setCollapsed((c) => ({ ...c, [key]: !c[key] }))}
        onToggleObject={toggleObject}
        onSelect={(entry, permanent) => {
          setSelected(entryKey(entry));
          if (entry.type === "object") {
            const o = entry.object;
            openTableTab(id, { schema: o.schema, name: o.name }, { preview: !permanent });
          }
        }}
        onMenu={(entry, anchor, row) => {
          setSelected(entryKey(entry));
          setMenu({ entry, anchor, row });
        }}
        objectTip={objectTip}
      />
      {menu && (
        <ContextMenu
          label={S.menuLabel}
          anchor={menu.anchor}
          items={menuItems(menu.entry)}
          onClose={(reason, pressed) => {
            setMenu(null);
            const { entry, row } = menu;
            restoreFocusOnClose(reason, () => tree.current?.focusKey(entryKey(entry), row), pressed);
          }}
        />
      )}
      {tableAction && workspace.dialect !== null && (
        <TableActionDialog
          workspaceId={id}
          object={{ schema: tableAction.object.schema, name: tableAction.object.name }}
          kind={tableAction.kind}
          dialect={workspace.dialect}
          onClose={() => setTableAction(null)}
        />
      )}
    </section>
  );
}

/** The statistics tooltip of a tree's objects (document collections and views). */
interface ObjectTip {
  label: (object: DbObject) => string;
  enter: (object: DbObject) => void;
  leave: (object: DbObject) => void;
}

/**
 * A document workspace's collections and views show their statistics in their tooltip (the
 * Structure tab's numbers without opening a tab), read when the pointer rests on the row
 * (`useStatsTip`: after the tooltip's delay, one read at a time, kept briefly). Leaving the
 * row cancels the read, unless a tab of that collection is open: the cancel of a
 * collection's reads would stop its tab's too (that read then ends at its time limit).
 * Nothing without the documents capability.
 */
function useObjectStatsTip(workspace: Workspace): ObjectTip | undefined {
  const tips = useStatsTip();
  const { id } = workspace;
  if (!capabilitiesOf(workspace).documents) return undefined;
  const key = (o: DbObject) => JSON.stringify([id, o.schema, o.name]);
  return {
    label: (o) => tipLabel(o.name, tips.text(key(o))),
    enter: (o) => {
      const object = { schema: o.schema, name: o.name };
      tips.enter(
        key(o),
        () => ipc.collectionInfo(id, object).then(collectionTip),
        () => {
          const ws = useWorkspaces.getState().workspaces.find((w) => w.id === id);
          const open = ws?.tabs.some(
            (t) => t.kind === "table" && t.object.schema === o.schema && t.object.name === o.name,
          );
          if (!open) void ipc.documentsCancel(id, object).catch(() => {});
        },
      );
    },
    leave: (o) => tips.leave(key(o)),
  };
}

interface TreeProps {
  apiRef: RefObject<TreeApi | null>;
  rows: Row[];
  rowHeight: number;
  fontSize: number;
  selectedKey: string | null;
  onToggle: (key: string) => void;
  /** Opens or closes a table or view on its columns. */
  onToggleObject: (object: DbObject) => void;
  /**
   * Click (preview) or double click / Enter (permanent) on an object; a click on a routine
   * only selects it (its double click and Enter open its menu).
   */
  onSelect: (entry: Entry, permanent: boolean) => void;
  onMenu: (entry: Entry, anchor: MenuAnchor, row: number) => void;
  /** Objects' tooltips with their statistics; without it, the name when it is cut. */
  objectTip?: ObjectTip;
}

/** Level, set size, position and parent row of each row (the tree is virtualized). */
interface RowMeta {
  level: 1 | 2 | 3;
  setSize: number;
  posInSet: number;
  /** The section row of an object or routine; the object row of a column. */
  parent: number | null;
}

function rowMeta(rows: Row[]): RowMeta[] {
  const sections = rows.filter((r) => r.type === "section").length;
  const meta: RowMeta[] = [];
  let section = -1;
  let sectionPos = 0;
  let childPos = 0;
  let object = -1;
  let columnPos = 0;
  let columnCount = 0;
  rows.forEach((r, i) => {
    if (r.type === "section") {
      section = i;
      childPos = 0;
      meta.push({ level: 1, setSize: sections, posInSet: ++sectionPos, parent: null });
    } else if (r.type === "column" || r.type === "columnsStatus") {
      meta.push({ level: 3, setSize: columnCount, posInSet: ++columnPos, parent: object >= 0 ? object : null });
    } else {
      const head = rows[section];
      if (r.type === "object") {
        object = i;
        columnPos = 0;
        columnCount = 0;
        for (let j = i + 1; j < rows.length && (rows[j].type === "column" || rows[j].type === "columnsStatus"); j++)
          columnCount++;
      }
      meta.push({
        level: 2,
        setSize: head?.type === "section" ? head.count : 0,
        posInSet: ++childPos,
        parent: section >= 0 ? section : null,
      });
    }
  });
  return meta;
}

const isChild = (r: Row | undefined) => r?.type === "column" || r?.type === "columnsStatus";

/**
 * The tree (ARIA tree pattern): fixed-height rows, only those in view (plus some)
 * rendered, so `aria-setsize` / `aria-posinset` tell where each row sits. A single Tab
 * stop (roving tabindex); Up / Down, Home / End, Right (expand, then first child), Left
 * (collapse, or back to the section), Enter (open), Space (preview), Shift+F10 (menu).
 */
function Tree({ apiRef, rows, rowHeight, fontSize, selectedKey, onToggle, onToggleObject, onSelect, onMenu, objectTip }: TreeProps) {
  const meta = useMemo(() => rowMeta(rows), [rows]);
  const { scroller, indices, focusRow, moveFocus, rowProps, onScroll, height } = useVirtualTree({
    apiRef,
    count: rows.length,
    rowHeight,
    keyAt: (index) => rowKey(rows[index]),
    indexOfKey: (key) => rows.findIndex((r) => rowKey(r) === key),
    selectedKey,
  });

  const menuAt = (row: Entry, index: number, el: HTMLElement) => {
    const r = el.getBoundingClientRect();
    onMenu(row, { x: r.left, y: r.bottom }, index);
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const target = e.target as HTMLElement;
    const at = Number(target.dataset.rowIndex);
    const row = rows[at];
    if (!Number.isFinite(at) || !row) return;
    const m = meta[at];
    if (moveFocus(e.key, at)) {
      e.preventDefault();
      return;
    }
    switch (e.key) {
      case "ArrowRight":
        if (row.type === "section") {
          if (!row.expanded) onToggle(row.key);
          else if (rows[at + 1] && rows[at + 1].type !== "section") focusRow(at + 1);
        } else if (row.type === "object") {
          if (!row.expanded) onToggleObject(row.object);
          else if (isChild(rows[at + 1])) focusRow(at + 1);
        }
        break;
      case "ArrowLeft":
        if (row.type === "section") {
          if (row.expanded) onToggle(row.key);
        } else if (row.type === "object" && row.expanded) onToggleObject(row.object);
        else if (m.parent !== null) focusRow(m.parent);
        break;
      case "Enter":
      case " ":
        if (row.type === "section") onToggle(row.key);
        else if (row.type === "routine") {
          // No routine tab yet: Enter (like a double click) opens its menu, Space selects it.
          if (e.key === "Enter") menuAt(row, at, target);
          else onSelect(row, false);
        } else if (row.type === "object") onSelect(row, e.key === "Enter");
        break;
      case "ContextMenu":
      case "F10":
        if (row.type === "section" || isChild(row) || (e.key === "F10" && !e.shiftKey)) return;
        if (row.type === "object" || row.type === "routine") menuAt(row, at, target);
        break;
      default:
        return;
    }
    e.preventDefault();
  };

  const rowClass = (selected: boolean) =>
    `absolute inset-x-1.5 flex items-center gap-1.5 rounded-md px-1.5 text-left whitespace-nowrap outline-none focus-visible:focus-ring-inset ${
      selected ? "bg-sel" : "hover:bg-seg-sel"
    }`;

  const shown = indices.map((index) => {
    const row = rows[index];
    const m = meta[index];
    const common = {
      role: "treeitem",
      "aria-level": m.level,
      "aria-setsize": m.setSize,
      "aria-posinset": m.posInSet,
      ...rowProps(index),
    } as const;
    if (row.type === "section") {
      const Chevron = row.expanded ? ChevronDown : ChevronRight;
      // A plain row with a chevron (#104): no bold small caps, no count.
      return (
        <div
          key={rowKey(row)}
          {...common}
          aria-label={row.label}
          aria-expanded={row.expanded}
          onClick={() => onToggle(row.key)}
          className={`${rowClass(false)} text-text`}
        >
          <Chevron aria-hidden size={13} strokeWidth={1.8} className="shrink-0 text-icon" />
          <span>{row.label}</span>
        </div>
      );
    }
    if (row.type === "column") {
      const { name, typeName } = row.column;
      return (
        <div
          key={rowKey(row)}
          {...common}
          aria-label={name}
          {...tipIfCut(`${name} ${typeName}`)}
          data-column-row={name}
          className={`${rowClass(false)} cursor-default pl-14 text-text`}
        >
          <span className="min-w-0 truncate">
            {name} <span className="text-text-2">{typeName}</span>
          </span>
        </div>
      );
    }
    if (row.type === "columnsStatus") {
      return (
        <div
          key={rowKey(row)}
          {...common}
          aria-label={row.label}
          {...tipIfCut(row.label)}
          className={`${rowClass(false)} cursor-default pl-14 font-sans ${row.failed ? "text-danger-text" : "text-text-2"}`}
        >
          <span className="min-w-0 truncate">{row.label}</span>
        </div>
      );
    }
    const name = entryName(row);
    const selected = selectedKey === entryKey(row);
    const stats = row.type === "object" ? objectTip : undefined;
    return (
      <div
        key={rowKey(row)}
        {...common}
        aria-label={name}
        aria-selected={selected}
        {...(stats && row.type === "object" ? tip(stats.label(row.object)) : tipIfCut(name))}
        onPointerEnter={stats && row.type === "object" ? () => stats.enter(row.object) : undefined}
        onPointerLeave={stats && row.type === "object" ? () => stats.leave(row.object) : undefined}
        // The tree's own focus tracking (`rowProps`) first, then the tooltip's read.
        onFocus={() => {
          common.onFocus();
          if (stats && row.type === "object") stats.enter(row.object);
        }}
        onBlur={stats && row.type === "object" ? () => stats.leave(row.object) : undefined}
        data-object-row={row.type === "object" ? name : undefined}
        onClick={() => onSelect(row, false)}
        onDoubleClick={(e) => {
          if (row.type === "object") onSelect(row, true);
          else menuAt(row, index, e.currentTarget);
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          onMenu(row, { x: e.clientX, y: e.clientY }, index);
        }}
        aria-expanded={row.type === "object" ? row.expanded : undefined}
        className={`${rowClass(selected)} ${row.type === "object" ? "pl-4" : "pl-8.5"} text-text`}
      >
        {row.type === "object" && (
          // Mouse only: the row itself carries aria-expanded (Right / Left from the keyboard).
          <span
            aria-hidden
            data-chevron=""
            onClick={(e) => {
              e.stopPropagation();
              onToggleObject(row.object);
            }}
            onDoubleClick={(e) => e.stopPropagation()}
            className="-my-1 flex shrink-0 items-center self-stretch text-icon"
          >
            {row.expanded ? (
              <ChevronDown size={13} strokeWidth={1.8} />
            ) : (
              <ChevronRight size={13} strokeWidth={1.8} />
            )}
          </span>
        )}
        <ObjectIcon kind={row.type === "object" ? row.object.kind : row.routine.kind} />
        <span className="min-w-0 truncate">{name}</span>
      </div>
    );
  });

  return (
    <div
      ref={scroller}
      role="tree"
      aria-label={S.treeLabel}
      data-tree=""
      onScroll={onScroll}
      onKeyDown={onKeyDown}
      style={{ fontSize }}
      className="relative min-h-0 flex-1 overflow-y-auto pb-1 font-mono"
    >
      <div style={{ height }} className="relative">
        {shown}
      </div>
    </div>
  );
}
