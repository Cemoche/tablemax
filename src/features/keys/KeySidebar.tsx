import { ChevronDown, ChevronRight, Clock, RefreshCw } from "lucide-react";
import { type KeyboardEvent, type RefObject, memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { KeyEntry } from "../../lib/types";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { KEY_CAP, useKeyBrowser } from "../../stores/keyBrowser";
import { useSettings } from "../../stores/settings";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { ContextMenu, type MenuAnchor, type MenuItem, restoreFocusOnClose } from "../sidebar/ContextMenu";
import { SidebarSearch } from "../sidebar/SidebarSearch";
import { copyText } from "../sidebar/sqlActions";
import { type TreeApi, treeRowHeight, useTypeahead, useVirtualTree } from "../sidebar/virtualTree";
import { keyLabel, visibleText } from "./keyLabel";
import { keyClipboardText } from "./keyName";
import { type TreeRow, buildKeyTree, flattenTree, rowId } from "./keyTree";
import { useKeyScan } from "./useKeyScan";

const S = strings.keySidebar;

/** The types of the filter (what Redis' TYPE answers). */
export const KEY_TYPES = ["string", "hash", "list", "set", "zset", "stream"] as const;
/** The search goes to the server this long after the last character typed. */
export const SEARCH_DELAY_MS = 300;
/** The default of `RedisSettings.separator` (store.rs). */
const DEFAULT_SEPARATOR = ":";
/** Pixels a level is pushed right (the tree is at most `MAX_TREE_DEPTH` + 1 levels deep). */
const INDENT = 14;
/** A type name is the server's: shown bounded. */
const KIND_MAX = 32;
const NONE: ReadonlySet<string> = new Set();

const fieldClass =
  "h-7 min-w-0 rounded-md border border-pill-border bg-btn px-1.5 font-mono text-sm text-text outline-none focus-visible:focus-ring";
const buttonClass =
  "flex h-6 shrink-0 items-center rounded-md border border-pill-border bg-btn px-2 text-xs text-text outline-none hover:bg-seg-sel aria-disabled:text-icon-dim focus-visible:focus-ring";

/**
 * The Items tab of a key-value workspace (Redis): the database picker with key counts, the
 * search and the type filter (both sent to the server), the namespace tree of the keys loaded
 * so far (virtualized), and the loading controls. A click opens a key in a preview tab, a
 * double click or Enter in a permanent one, in the focused pane like the object tree.
 *
 * Key names are bytes chosen by whoever filled the database: they are only ever rendered as
 * text, through `keyLabel`, and every action uses the `KeyEntry` of the scan, never a label.
 */
export function KeySidebar({ workspace }: { workspace: Workspace }) {
  const { id, currentSchema: schema, activeTabId } = workspace;
  const openTableTab = useWorkspaces((s) => s.openTableTab);
  const setSchema = useWorkspaces((s) => s.setSchema);
  const separator = useConnections(
    (s) => s.items.find((c) => c.id === workspace.connectionId)?.redis?.separator ?? DEFAULT_SEPARATOR,
  );
  const scan = useKeyScan(id, schema);
  const expanded = useKeyBrowser((s) => (schema !== null && s.scans[id]?.schema === schema ? s.scans[id].expanded : NONE));
  const fontSize = useSettings((s) => s.settings.dataFontSize);
  /** What a copy has to say: it failed, or the name went as its escaped form. */
  const [notice, setNotice] = useState<{ text: string; failed: boolean } | null>(null);
  /** The open menu and the row it came from (the focus goes back to it). */
  const [menu, setMenu] = useState<{ entry: KeyEntry; anchor: MenuAnchor; row: number } | null>(null);
  const menuRef = useRef(menu);
  useEffect(() => {
    menuRef.current = menu;
  }, [menu]);
  /** The row last clicked; until another tab is shown, it wins over the active tab's key. */
  const [selected, setSelected] = useState<string | null>(null);
  const tree = useRef<TreeApi | null>(null);

  // What is typed is sent once the typing pauses: every search is a scan on the server.
  const [typed, setTyped] = useState(scan.search);
  const sendSearch = useRef(scan.setSearch);
  useEffect(() => {
    sendSearch.current = scan.setSearch;
  });
  useEffect(() => {
    const timer = setTimeout(() => sendSearch.current(typed), SEARCH_DELAY_MS);
    return () => clearTimeout(timer);
  }, [typed]);

  // The toolbar's Reload (Mod+R) and the footer's Refresh scan again from the start.
  useOnRequest(
    useChrome((s) => s.reloads[id] ?? 0),
    () => scan.refresh(),
  );

  // Another database: its menu closes, the focus back on the tree if the menu had it.
  useEffect(() => {
    const open = menuRef.current;
    if (!open) return;
    setMenu(null);
    restoreFocusOnClose("outside", () => tree.current?.focusKey(`k:${open.entry.key}`, open.row));
  }, [id, schema]);

  const root = useMemo(() => buildKeyTree(scan.keys, separator), [scan.keys, separator]);
  const rows = useMemo(() => flattenTree(root, expanded), [root, expanded]);

  // The active tab's key is the selected row until another row is clicked.
  useEffect(() => setSelected(null), [activeTabId]);
  const activeTab = workspace.tabs.find((t) => t.id === activeTabId);
  const activeKey =
    activeTab?.kind === "table" && activeTab.object.schema === schema ? `k:${activeTab.object.name}` : null;

  // Stable handlers: a page that only moves the count does not draw the tree again.
  const open = useCallback(
    (entry: KeyEntry, permanent: boolean) => {
      if (schema !== null) openTableTab(id, { schema, name: entry.key }, { preview: !permanent });
    },
    [id, schema, openTableTab],
  );
  const toggle = useCallback(
    (path: string, shown: boolean) => {
      if (schema !== null) useKeyBrowser.getState().setExpanded(id, schema, path, shown);
    },
    [id, schema],
  );
  const openRow = useCallback(
    (entry: KeyEntry, permanent: boolean) => {
      setSelected(`k:${entry.key}`);
      open(entry, permanent);
    },
    [open],
  );
  const menuRow = useCallback((entry: KeyEntry, anchor: MenuAnchor, row: number) => {
    setSelected(`k:${entry.key}`);
    setMenu({ entry, anchor, row });
  }, []);

  if (schema === null) return <section aria-label={S.label} className="flex min-h-0 flex-1 flex-col" />;

  const menuItems = (entry: KeyEntry): MenuItem[] => [
    {
      label: S.menu.copyName,
      run: () => {
        // The name itself when it is text; else its escaped form, and a line that says so.
        const { text, exact } = keyClipboardText(entry.key);
        setNotice(null);
        copyText(text).then(
          () => {
            if (!exact) setNotice({ text: S.copiedEscaped, failed: false });
          },
          (e) => setNotice({ text: strings.sidebar.copyFailed(toAppError(e).message), failed: true }),
        );
      },
    },
    { label: S.menu.openNewTab, run: () => open(entry, true) },
  ];

  const databases = [...workspace.schemas];
  for (const db of scan.keyspace ?? []) if (!databases.includes(db.schema)) databases.push(db.schema);
  if (!databases.includes(schema)) databases.push(schema);
  const keysOf = (name: string) => scan.keyspace?.find((db) => db.schema === name)?.keys ?? null;

  const filtered = scan.search !== "" || scan.kind !== null;
  const more = !scan.done && !scan.capped;
  const state = scan.loading
    ? scan.loaded === 0
      ? S.loading
      : S.scanning
    : scan.capped
      ? S.capped(KEY_CAP)
      : scan.error
        ? null
        : scan.done
          ? scan.loaded > 0
            ? S.scanDone
            : filtered
              ? S.noMatch
              : S.noKeys
          : scan.loaded === 0 && filtered
            ? S.noMatchYet
            : null;

  return (
    <section aria-label={S.label} className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-1.5 px-2.5 pb-1.5">
        <select
          aria-label={S.database}
          {...tip(S.database)}
          value={schema}
          onChange={(e) => setSchema(id, e.target.value)}
          className={`${fieldClass} flex-1`}
        >
          {databases.map((name) => (
            <option key={name} value={name}>
              {S.databaseOption(name, keysOf(name))}
            </option>
          ))}
        </select>
        <select
          aria-label={S.type}
          {...tip(S.type)}
          value={scan.kind ?? ""}
          onChange={(e) => scan.setKind(e.target.value || null)}
          className={`${fieldClass} w-24 shrink-0`}
        >
          <option value="">{S.allTypes}</option>
          {KEY_TYPES.map((t) => (
            <option key={t} value={t}>
              {t}
            </option>
          ))}
        </select>
      </div>
      <SidebarSearch label={S.searchLabel} placeholder={S.search} value={typed} onChange={setTyped} />
      {scan.keyspaceError && <p className="px-3 py-1 text-danger-text">{S.databasesFailed(scan.keyspaceError)}</p>}
      {scan.error && (
        <p role="alert" className="px-3 py-1 text-danger-text">
          {S.scanFailed(scan.error)}
        </p>
      )}
      {notice && (
        <p role="alert" className={`px-3 py-1 ${notice.failed ? "text-danger-text" : "text-text-2"}`}>
          {notice.text}
        </p>
      )}
      <KeyTree
        apiRef={tree}
        rows={rows}
        rowHeight={treeRowHeight(fontSize)}
        fontSize={fontSize}
        selectedKey={selected ?? activeKey}
        onToggle={toggle}
        onOpen={openRow}
        onMenu={menuRow}
      />
      <div className="flex shrink-0 flex-col gap-1 border-t border-sep px-2.5 py-1.5">
        {/* While keys load, the count moves under the eyes but is not read out page after
            page: the live region then only says that a scan runs, and gives the count once,
            when the loading ends (the end of the scan, Stop, the cap, an error). */}
        <div className="text-xs text-text-2">
          {scan.loading && scan.loaded > 0 && <p data-key-progress="">{S.loaded(scan.loaded, scan.total)}</p>}
          <div role="status">
            {!scan.loading && <p>{S.loaded(scan.loaded, scan.total)}</p>}
            {state && <p>{state}</p>}
          </div>
        </div>
        <div className="flex items-center gap-1">
          <button
            type="button"
            {...tip(more ? S.loadMoreHint : S.nothingMore)}
            {...softDisabled(!more || scan.loading, scan.loadMore)}
            className={buttonClass}
          >
            {S.loadMore}
          </button>
          <button
            type="button"
            {...tip(more ? S.loadAllHint(KEY_CAP) : S.nothingMore)}
            {...softDisabled(!more || scan.loadingAll, scan.loadAll)}
            className={buttonClass}
          >
            {S.loadAll}
          </button>
          <button
            type="button"
            {...tip(scan.loading ? S.stopHint : S.notLoading)}
            {...softDisabled(!scan.loading, scan.stop)}
            className={buttonClass}
          >
            {S.stop}
          </button>
          <button
            type="button"
            aria-label={S.refresh}
            {...tip(S.refresh)}
            onClick={scan.refresh}
            className={`${buttonClass} ml-auto`}
          >
            <RefreshCw aria-hidden size={13} strokeWidth={1.6} />
          </button>
        </div>
      </div>
      {menu && (
        <ContextMenu
          label={S.menuLabel}
          anchor={menu.anchor}
          items={menuItems(menu.entry)}
          onClose={(reason, pressed) => {
            setMenu(null);
            const { entry, row } = menu;
            restoreFocusOnClose(reason, () => tree.current?.focusKey(`k:${entry.key}`, row), pressed);
          }}
        />
      )}
    </section>
  );
}

interface KeyTreeProps {
  apiRef: RefObject<TreeApi | null>;
  rows: TreeRow[];
  rowHeight: number;
  fontSize: number;
  selectedKey: string | null;
  /** Opens or closes the namespace of path `path`. */
  onToggle: (path: string, open: boolean) => void;
  /** Click or Space (preview), double click or Enter (permanent) on a key. */
  onOpen: (entry: KeyEntry, permanent: boolean) => void;
  onMenu: (entry: KeyEntry, anchor: MenuAnchor, row: number) => void;
}

/**
 * The key tree (ARIA tree pattern), on the windowing and focus of the object tree
 * (`useVirtualTree`): Up / Down, Home / End, Right (open, then first child), Left (close, or
 * back to the namespace), Enter (open the key for good), Space (preview), Shift+F10 (menu),
 * and type-ahead on the names.
 */
const KeyTree = memo(function KeyTree({
  apiRef,
  rows,
  rowHeight,
  fontSize,
  selectedKey,
  onToggle,
  onOpen,
  onMenu,
}: KeyTreeProps) {
  const indexOfKey = useCallback(
    (key: string) => {
      const folder = key.startsWith("f:");
      const path = key.slice(2);
      return rows.findIndex((r) => (r.node.key === null) === folder && r.node.path === path);
    },
    [rows],
  );
  const { scroller, indices, focusRow, moveFocus, rowProps, onScroll, height } = useVirtualTree({
    apiRef,
    count: rows.length,
    rowHeight,
    keyAt: (index) => rowId(rows[index].node),
    indexOfKey,
    selectedKey,
  });
  const typeahead = useTypeahead(
    rows.length,
    (index, prefix) => rows[index].node.name.slice(0, prefix.length).toLowerCase() === prefix,
  );

  const menuAt = (entry: KeyEntry, index: number, el: HTMLElement) => {
    const r = el.getBoundingClientRect();
    onMenu(entry, { x: r.left, y: r.bottom }, index);
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const target = e.target as HTMLElement;
    const at = Number(target.dataset.rowIndex);
    const row = rows[at];
    if (!Number.isFinite(at) || !row) return;
    const typing = [...e.key].length === 1 && !e.ctrlKey && !e.altKey && !e.metaKey;
    if (!typing) typeahead.reset();
    if (moveFocus(e.key, at)) {
      e.preventDefault();
      return;
    }
    const { key: entry, path } = row.node;
    switch (e.key === " " && typeahead.active() ? "" : e.key) {
      case "ArrowRight":
        if (entry !== null) break;
        if (!row.expanded) onToggle(path, true);
        else if (rows[at + 1]?.parent === at) focusRow(at + 1);
        break;
      case "ArrowLeft":
        if (entry === null && row.expanded) onToggle(path, false);
        else if (row.parent >= 0) focusRow(row.parent);
        break;
      case "Enter":
      case " ":
        if (entry === null) onToggle(path, !row.expanded);
        else onOpen(entry, e.key === "Enter");
        break;
      case "ContextMenu":
      case "F10":
        if (entry === null || (e.key === "F10" && !e.shiftKey)) return;
        menuAt(entry, at, target);
        break;
      default: {
        if (!typing) return;
        const found = typeahead.next(e.key, at);
        if (found >= 0) focusRow(found);
      }
    }
    e.preventDefault();
  };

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
        {indices.map((index) => (
          <KeyRow
            key={rowId(rows[index].node)}
            row={rows[index]}
            index={index}
            selected={selectedKey === rowId(rows[index].node)}
            place={rowProps(index)}
            onToggle={onToggle}
            onOpen={onOpen}
            onMenu={onMenu}
          />
        ))}
      </div>
    </div>
  );
});

interface KeyRowProps extends Pick<KeyTreeProps, "onToggle" | "onOpen" | "onMenu"> {
  row: TreeRow;
  index: number;
  selected: boolean;
  /** `useVirtualTree`'s row props. */
  place: { "data-row-index": number; tabIndex: number; onFocus: () => void; style: { top: number; height: number } };
}

/**
 * One row. Its label is computed once per name (a megabyte name is cut and fingerprinted
 * there), and rendered as a text node, with inner spaces as they are.
 */
function KeyRow({ row, index, selected, place, onToggle, onOpen, onMenu }: KeyRowProps) {
  const { node, level } = row;
  const label = useMemo(() => (node.name === "" ? S.emptySegment : keyLabel(node.name)), [node.name]);
  // An empty piece is named in italics: a piece really spelled "(empty)" is not.
  const name = <span className={`min-w-0 truncate whitespace-pre ${node.name === "" ? "italic" : ""}`}>{label}</span>;
  const common = {
    role: "treeitem",
    "aria-level": level,
    "aria-setsize": row.setSize,
    "aria-posinset": row.posInSet,
    ...place,
    style: { ...place.style, paddingLeft: 6 + (level - 1) * INDENT },
    ...tipIfCut(label),
  } as const;
  const rowClass = `absolute inset-x-1.5 flex items-center gap-1.5 rounded-md px-1.5 text-left whitespace-nowrap text-text outline-none focus-visible:focus-ring-inset ${
    selected ? "bg-sel" : "hover:bg-seg-sel"
  }`;
  const entry = node.key;
  if (entry === null) {
    const Chevron = row.expanded ? ChevronDown : ChevronRight;
    return (
      <div
        {...common}
        aria-label={S.folderRow(label, node.count)}
        aria-expanded={row.expanded}
        data-folder-row=""
        onClick={() => onToggle(node.path, !row.expanded)}
        className={rowClass}
      >
        <Chevron aria-hidden size={13} strokeWidth={1.8} className="shrink-0 text-icon" />
        {name}
        <span className="ml-auto shrink-0 pl-1 font-sans text-xs text-text-2">{node.count.toLocaleString("en-US")}</span>
      </div>
    );
  }
  const kind = visibleText(entry.kind.slice(0, KIND_MAX));
  const expires = entry.ttlMs !== null;
  return (
    <div
      {...common}
      aria-label={S.keyRow(label, kind, expires)}
      aria-selected={selected}
      data-key-row=""
      onClick={() => onOpen(entry, false)}
      onDoubleClick={() => onOpen(entry, true)}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(entry, { x: e.clientX, y: e.clientY }, index);
      }}
      className={rowClass}
    >
      <span className={`w-[6ch] shrink-0 truncate text-xs ${selected ? "text-text" : "text-text-2"}`}>{kind}</span>
      {name}
      {expires && <Clock aria-hidden size={12} strokeWidth={1.8} className="ml-auto shrink-0 text-icon" />}
    </div>
  );
}
