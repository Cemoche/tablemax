import { ChevronDown, ChevronRight } from "lucide-react";
import { type KeyboardEvent, type MouseEvent, useMemo, useRef, useState } from "react";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import { useSettings } from "../../stores/settings";
import { type TreeApi, treeRowHeight, useVirtualTree } from "../sidebar/virtualTree";
import { formatSize } from "../transfer/format";
import { CHILD_PAGE, type Child, childrenOf, rootSpan, shownText, type Span, valueInfo, type ValueInfo } from "./ejsonTree";
import type { DocEntry } from "./useLoadedDocs";
import type { MenuRequest } from "./ValueMenu";

const S = strings.documents;
const INDENT = 14;

/** A document's text read lazily: each level's children and each value's info, computed once. */
class DocText {
  readonly root: Span | null;
  private kids = new Map<string, { children: Child[]; total: number }>();
  private infos = new Map<number, ValueInfo>();
  constructor(readonly src: string) {
    this.root = rootSpan(src);
  }
  children(span: Span, limit: number) {
    const k = `${span.start}:${limit}`;
    let c = this.kids.get(k);
    if (!c) {
      c = childrenOf(this.src, span, limit);
      this.kids.set(k, c);
    }
    return c;
  }
  info(span: Span): ValueInfo {
    let i = this.infos.get(span.start);
    if (!i) {
      i = valueInfo(this.src, span);
      this.infos.set(span.start, i);
    }
    return i;
  }
}

type RowKind = "doc" | "value" | "load" | "loading" | "failed" | "more" | "noText";

interface Row {
  key: string;
  kind: RowKind;
  /** 0 for a document. */
  depth: number;
  doc: number;
  /** The row's name as typed (a field name, an index); "" for special rows. */
  name: string;
  /** `name` is an array index. */
  index: boolean;
  /** "… N more": the key of the node whose children it continues. */
  of?: string;
  span: Span | null;
  /** The row of the node it is under; -1 for a document. */
  parent: number;
  /** A container (a document with its text, an object, an array) that opens. */
  expandable: boolean;
  /** "… N more": how many are hidden; failed: the message. */
  hidden?: number;
  message?: string;
}

/**
 * A row's key: its parent's plus its name, quoted (unique: JSON escapes every quote). Built by
 * concatenation, so 200 levels cost no path copies; the path is read back up the parents.
 */
const childKey = (parent: string, name: string) => `${parent}/${JSON.stringify(name)}`;

/** The names from the document's root to row `i`, and which of them are array indexes. */
function pathOf(rows: Row[], i: number): { path: string[]; inArray: boolean[] } {
  const path: string[] = [];
  const inArray: boolean[] = [];
  for (let r = i; r >= 0 && rows[r].kind === "value"; r = rows[r].parent) {
    path.push(rows[r].name);
    inArray.push(rows[r].index);
  }
  return { path: path.reverse(), inArray: inArray.reverse() };
}

interface Props {
  docs: DocEntry[];
  /** What is open is forgotten when this changes (the page shown), not when a document loads. */
  resetKey: unknown;
  /** The page's first document number, minus one. */
  offset: number;
  onLoad: (id: string) => void;
  onMenu: (req: MenuRequest) => void;
}

/**
 * The tree view of a page of documents (spec §3 "Arbre"): each document opens field by
 * field, each value with its BSON type; a level is read from the text only when it is opened,
 * at most CHILD_PAGE children at a time ("… N more" shows the next ones), and only the rows
 * in view are in the DOM: a 16 MiB document, a 100,000-element array or 200 levels never
 * freeze it. Names and values are text nodes, hidden and bidi characters written as escapes,
 * cut to a row. ARIA tree: arrows, Home / End, Right / Left open and close, Enter acts, the
 * ContextMenu key or Shift+F10 opens the value menu.
 */
export function DocumentTreeView({ docs, resetKey, offset, onLoad, onMenu }: Props) {
  const fontSize = useSettings((s) => s.settings.dataFontSize);
  const rowHeight = treeRowHeight(fontSize);
  // What is open, and how many children each open node shows: forgotten with the page.
  const [open, setOpen] = useState<{ key: unknown; expanded: Set<string>; limits: Map<string, number> }>({
    key: resetKey,
    expanded: new Set(),
    limits: new Map(),
  });
  const same = open.key === resetKey;
  const expanded = same ? open.expanded : EMPTY_SET;
  const limits = same ? open.limits : EMPTY_LIMITS;
  // One lazy reader per document text, kept while the text stays (a load elsewhere keeps it).
  const prevTexts = useRef<(DocText | null)[]>([]);
  const texts = useMemo(() => {
    const prev = prevTexts.current;
    const next = docs.map((d, i) => (d.text === null ? null : prev[i]?.src === d.text ? prev[i] : new DocText(d.text)));
    prevTexts.current = next;
    return next;
  }, [docs]);

  const rows = useMemo(() => {
    const out: Row[] = [];
    const walk = (t: DocText, doc: number, span: Span, key: string, depth: number, parent: number) => {
      const limit = limits.get(key) ?? CHILD_PAGE;
      const { children, total } = t.children(span, limit);
      const index = span.kind === "array";
      for (const c of children) {
        const k = childKey(key, c.key);
        const expandable = t.info(c.value).container;
        const at = out.length;
        out.push({ key: k, kind: "value", depth, doc, name: c.key, index, span: c.value, parent, expandable });
        if (expandable && expanded.has(k)) walk(t, doc, c.value, k, depth + 1, at);
      }
      if (total > children.length) {
        const hidden = total - children.length;
        out.push({ key: `${key}#more`, kind: "more", depth, doc, name: "", index: false, of: key, span: null, parent, expandable: false, hidden });
      }
    };
    docs.forEach((d, doc) => {
      const t = texts[doc];
      const key = String(doc);
      const root = t?.root ?? null;
      const at = out.length;
      const base = { depth: 0, doc, name: "", index: false, parent: -1 };
      out.push({ ...base, key, kind: "doc", span: root, expandable: t === null ? d.id !== "" : root !== null });
      if (!expanded.has(key)) return;
      const under = { ...base, depth: 1, parent: at, span: null, expandable: false };
      if (t && root) walk(t, doc, root, key, 1, at);
      else if (t) out.push({ ...under, key: `${key}#none`, kind: "noText" });
      else if (d.load?.s === "loading") out.push({ ...under, key: `${key}#loading`, kind: "loading" });
      else if (d.load?.s === "failed") out.push({ ...under, key: `${key}#failed`, kind: "failed", message: d.load.message });
      else out.push({ ...under, key: `${key}#load`, kind: "load" });
    });
    return out;
  }, [docs, texts, expanded, limits]);

  const index = useMemo(() => new Map(rows.map((r, i) => [r.key, i])), [rows]);
  const apiRef = useRef<TreeApi | null>(null);
  const { scroller, indices, focusRow, moveFocus, rowProps, onScroll, height } = useVirtualTree({
    apiRef,
    count: rows.length,
    rowHeight,
    keyAt: (i) => rows[i].key,
    indexOfKey: (k) => index.get(k) ?? -1,
    selectedKey: null,
  });

  const setExpanded = (key: string, on: boolean) =>
    setOpen((s) => {
      const cur = s.key === resetKey ? s.expanded : new Set<string>();
      if (cur.has(key) === on) return s;
      const next = new Set(cur);
      if (on) next.add(key);
      else next.delete(key);
      return { key: resetKey, expanded: next, limits: s.key === resetKey ? s.limits : new Map() };
    });
  const showMore = (row: Row) =>
    setOpen((s) => {
      const key = row.of ?? row.key;
      const lim = new Map(s.key === resetKey ? s.limits : []);
      lim.set(key, (lim.get(key) ?? CHILD_PAGE) + CHILD_PAGE);
      return { key: resetKey, expanded: s.key === resetKey ? s.expanded : new Set(), limits: lim };
    });

  /** Enter, a click on a special row: open / close, load, retry, show more. */
  const activate = (row: Row) => {
    if (row.kind === "load" || row.kind === "failed") onLoad(docs[row.doc].id);
    else if (row.kind === "more") showMore(row);
    else if (row.expandable) {
      const on = !expanded.has(row.key);
      setExpanded(row.key, on);
      // Opening a deferred document asks for it at once.
      if (on && row.kind === "doc" && docs[row.doc].text === null && docs[row.doc].load === undefined) {
        onLoad(docs[row.doc].id);
      }
    }
  };

  const menuFor = (i: number, x: number, y: number) => {
    const row = rows[i];
    const d = docs[row.doc];
    const t = texts[row.doc];
    const doc = { id: d.id, text: d.text };
    if (row.kind !== "value") {
      onMenu({ x, y, doc, target: null });
      return;
    }
    onMenu({
      x,
      y,
      doc,
      target: { ...pathOf(rows, i), value: t && row.span ? { src: t.src, span: row.span } : null },
    });
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>, i: number) => {
    const row = rows[i];
    const menuKey = e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey);
    if (menuKey) {
      e.preventDefault();
      const r = e.currentTarget.getBoundingClientRect();
      menuFor(i, r.x + 24, r.y + r.height);
      return;
    }
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    if (moveFocus(e.key, i)) {
      e.preventDefault();
      return;
    }
    const isOpen = expanded.has(row.key);
    if (e.key === "ArrowRight") {
      e.preventDefault();
      if (row.expandable && !isOpen) activate(row);
      else if (row.expandable) focusRow(i + 1);
    } else if (e.key === "ArrowLeft") {
      e.preventDefault();
      if (row.expandable && isOpen) setExpanded(row.key, false);
      else if (row.parent >= 0) focusRow(row.parent);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      activate(row);
    }
  };

  return (
    <div
      ref={scroller}
      role="tree"
      aria-label={S.tree.label}
      onScroll={onScroll}
      style={{ fontSize }}
      className="relative min-h-0 flex-1 overflow-auto py-1 font-mono"
    >
      <div style={{ height }} className="relative">
        {indices.map((i) => (
          <TreeRow
            key={rows[i].key}
            row={rows[i]}
            text={texts[rows[i].doc]}
            docs={docs}
            offset={offset}
            open={expanded.has(rows[i].key)}
            place={rowProps(i)}
            onClick={() => activate(rows[i])}
            onContextMenu={(e) => {
              e.preventDefault();
              menuFor(i, e.clientX, e.clientY);
            }}
            onKeyDown={(e) => onKeyDown(e, i)}
          />
        ))}
      </div>
    </div>
  );
}

const EMPTY_SET: Set<string> = new Set();
const EMPTY_LIMITS: Map<string, number> = new Map();

interface RowProps {
  row: Row;
  text: DocText | null;
  docs: DocEntry[];
  offset: number;
  open: boolean;
  place: { "data-row-index": number; tabIndex: number; onFocus: () => void; style: { top: number; height: number } };
  onClick: () => void;
  onContextMenu: (e: MouseEvent<HTMLDivElement>) => void;
  onKeyDown: (e: KeyboardEvent<HTMLDivElement>) => void;
}

/** What a row says: its name, its value (escaped, cut) and its type. */
function rowText(row: Row, text: DocText | null, docs: DocEntry[], offset: number) {
  switch (row.kind) {
    case "doc": {
      const d = docs[row.doc];
      const name = S.tree.document(offset + row.doc + 1);
      if (!text) return { name, value: S.json.deferred(formatSize(d.size)), type: S.types.document };
      if (!row.span) return { name, value: S.tree.noText, type: "" };
      // Its `_id` beside it, as Compass and the table show it first.
      const id = text.children(row.span, CHILD_PAGE).children.find((c) => c.key === "_id")?.value;
      return { name, value: id ? S.tree.idSummary(text.info(id).shown) : text.info(row.span).shown, type: S.types.document };
    }
    case "value": {
      const info = text && row.span ? text.info(row.span) : null;
      return { name: shownText(row.name), value: info?.shown ?? "", type: info ? S.types[info.type] : "" };
    }
    case "more":
      return { name: S.tree.more(row.hidden ?? 0), value: "", type: "" };
    case "load":
      return { name: S.load, value: "", type: "" };
    case "loading":
      return { name: S.docLoading, value: "", type: "" };
    case "failed":
      return { name: S.docLoadFailed(row.message ?? ""), value: "", type: "" };
    case "noText":
      return { name: S.tree.noText, value: "", type: "" };
  }
}

function TreeRow({ row, text, docs, offset, open, place, onClick, onContextMenu, onKeyDown }: RowProps) {
  const { name, value, type } = rowText(row, text, docs, offset);
  const Chevron = open ? ChevronDown : ChevronRight;
  const special = row.kind !== "doc" && row.kind !== "value";
  const label = [name, value, type].filter(Boolean).join(" ");
  return (
    <div
      role="treeitem"
      aria-level={row.depth + 1}
      aria-expanded={row.expandable ? open : undefined}
      aria-label={label}
      {...place}
      style={{ ...place.style, paddingLeft: 6 + row.depth * INDENT }}
      {...tipIfCut(label)}
      onClick={onClick}
      onContextMenu={onContextMenu}
      onKeyDown={onKeyDown}
      className="absolute inset-x-1 flex cursor-default items-center gap-1.5 rounded-md pr-2 whitespace-pre text-text outline-none hover:bg-seg-sel focus-visible:focus-ring-inset"
    >
      <span className="flex w-3.5 shrink-0 justify-center text-icon">
        {row.expandable && <Chevron aria-hidden size={13} strokeWidth={1.8} />}
      </span>
      <span className={`max-w-[45%] shrink-0 truncate ${special ? "font-sans text-text-2 italic" : row.kind === "doc" ? "font-sans font-semibold" : ""}`}>
        {name}
      </span>
      {value !== "" && <span className="min-w-0 flex-1 truncate text-text-2">{value}</span>}
      {type !== "" && <span className="ml-auto shrink-0 pl-2 font-sans text-xs text-text-2">{type}</span>}
    </div>
  );
}
