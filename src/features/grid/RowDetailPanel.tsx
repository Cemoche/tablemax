import { Copy, Search, X } from "lucide-react";
import { type ReactNode, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { softDisabled } from "../../lib/softDisabled";
import type { CellValue, DocumentPage, EditValue, ObjectRef, ResultSet, TableInfo } from "../../lib/types";
import { ROW_DETAILS_MAX, ROW_DETAILS_MIN, useChrome } from "../../stores/chrome";
import { ResizeEdge } from "../chrome/ResizeEdge";
import { copyText } from "../sidebar/sqlActions";
import { type EditCell, type GridModel, type MenuAction, menuActions } from "./editModel";
import { cellText } from "./editing";
import { lineCount, normalizeLineEnds, restoreLineEnds } from "./lineEnds";
import type { FkLink } from "./fkLinks";
import { prettyJson } from "./prettyJson";
import { useSyncRef } from "../../lib/useSyncRef";

interface Props {
  workspaceId: string;
  /**
   * The table the row comes from; null for a SQL tab's result (#115): no key to load a
   * whole value by, and no table info, so every field is read-only.
   */
  object: ObjectRef | null;
  /** The loaded page (or SQL result) the model is built on; null while the tab loads or after a failed load. */
  data: ResultSet | null;
  info: TableInfo | null;
  /** Null until the page and the table info are there: the panel shows no row then. */
  model: GridModel | null;
  /** Display row of `model`, null when no row is selected. */
  row: number | null;
  /** Absent for a read-only source (a SQL result), as the next three. */
  onChange?: (row: number, col: number, value: EditValue) => void;
  /** A cell action of the grid's menu (Set NULL, Set empty string, Set DEFAULT, Revert cell). */
  onAction?: (action: MenuAction, row: number, col: number) => void;
  /** The foreign key links of a cell (each field offers to open them). */
  linksAt?: (row: number, col: number) => FkLink[];
  onOpenLink?: (link: FkLink) => void;
  onClose: () => void;
  /**
   * Hands the focus back to the grid: Escape in the panel, or the panel going away while
   * it holds the focus (closed by its button or by Ctrl+Space typed in a field).
   */
  onEscape: () => void;
}

/** The panel never takes more than this share of the content area (a small window keeps its grid). */
const MAX_SHARE = 0.6;

/** The menu actions a field offers (the row actions stay in the grid's menu). */
const FIELD_ACTIONS: readonly MenuAction[] = ["setNull", "setEmpty", "setDefault", "revertCell"];

type Full = { s: "loading" } | { s: "ready"; value: CellValue } | { s: "failed"; message: string };

/**
 * The whole values of the long-text cells of a loaded row (cell_value), per
 * `<rowKeyId>\0<column>`; forgotten when the page is reloaded. A failed load is tried
 * again by `retry` (or when the row is selected again).
 */
function useFullValues(
  workspaceId: string,
  object: ObjectRef | null,
  data: ResultSet,
  model: GridModel,
  row: number | null,
): { values: Record<string, Full>; retry: () => void } {
  const [attempt, setAttempt] = useState(0);
  const [state, setState] = useState<{ data: ResultSet; values: Record<string, Full> }>({
    data,
    values: {},
  });
  const started = useRef<{ data: ResultSet; ids: Set<string> }>({ data, ids: new Set() });
  const r = row === null ? undefined : model.rows[row];
  const loaded = r?.kind === "row" ? r : null;
  const keyId = loaded?.keyId ?? null;
  const index = loaded?.index ?? -1;
  const key = loaded?.key ?? null;

  useEffect(() => {
    if (!object || !key || keyId === null) return;
    if (started.current.data !== data) started.current = { data, ids: new Set() };
    const put = (id: string, full: Full) =>
      setState((prev) => {
        if (started.current.data !== data) return prev; // the page was reloaded since
        const values = prev.data === data ? prev.values : {};
        return { data, values: { ...values, [id]: full } };
      });
    data.columns.forEach((c, i) => {
      if (data.rows[index]?.[i]?.t !== "longText") return;
      const id = `${keyId}\u0000${c.name}`;
      if (started.current.ids.has(id)) return;
      started.current.ids.add(id);
      put(id, { s: "loading" });
      ipc.cellValue(workspaceId, object, key, c.name).then(
        (value) => put(id, { s: "ready", value }),
        (e) => {
          if (started.current.data === data) started.current.ids.delete(id);
          put(id, { s: "failed", message: toAppError(e).message });
        },
      );
    });
    // `key` is identified by keyId.
  }, [workspaceId, object, data, keyId, index, attempt]);

  return {
    values: state.data === data ? state.values : {},
    retry: () => setAttempt((n) => n + 1),
  };
}

/** What a field shows for `value`: JSON indented, NULL as an empty field with a placeholder. */
function shown(value: CellValue | "default", full: Full | undefined): { text: string; placeholder?: string } {
  if (value === "default") return { text: "", placeholder: strings.grid.defaultText };
  if (value.t === "null") return { text: "", placeholder: strings.grid.nullText };
  if (value.t === "json") return { text: prettyJson(value.v) };
  if (value.t === "longText") {
    if (full?.s === "ready") return shown(full.value, undefined);
    return { text: `${value.v.preview}…` };
  }
  return { text: cellText(value) };
}

/**
 * The right panel of a table tab or a SQL tab: the selected row as a vertical form (column, type,
 * value), narrowed by "Search for field…". Shown whenever the window's switch is on, also
 * while the page loads or after a failed load (no row then). Long text and cut JSON are
 * loaded in full; editable fields follow the grid's rules and go through the same store
 * actions, so an edit here is the same pending change as one in the grid. With several
 * rows selected it shows the active cell's row (else the first selected one), as the
 * grid's selection reports it. Opening it never takes the focus: the grid keeps it and the
 * panel follows the row under the keys. A SQL tab shows the selected row of its results
 * here too (#115), read-only: `object` and `info` null, no edit callbacks.
 */
export function RowDetailPanel(p: Props) {
  const [query, setQuery] = useState("");
  return (
    <DetailFrame
      label={strings.grid.rowDetails}
      onEscape={p.onEscape}
      header={
        <>
          <div className="flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-md border border-pill-border bg-search px-2 focus-within:focus-ring-inset">
            <Search aria-hidden size={14} strokeWidth={1.6} className="shrink-0 text-icon-dim" />
            <input
              type="search"
              aria-label={strings.grid.rowDetailsSearchLabel}
              placeholder={strings.grid.rowDetailsSearch}
              value={query}
              spellCheck={false}
              onChange={(e) => setQuery(e.target.value)}
              className="min-w-0 flex-1 bg-transparent text-sm text-text outline-none placeholder:text-text-2"
            />
          </div>
          <CloseButton label={strings.grid.rowDetailsClose} onClose={p.onClose} />
        </>
      }
    >
      {p.data && p.model && p.row !== null && p.model.rows[p.row] ? (
        <RowFields {...p} data={p.data} model={p.model} row={p.row} query={query} />
      ) : (
        <p className="pt-6 text-center text-text-2">{strings.grid.rowDetailsEmpty}</p>
      )}
    </DetailFrame>
  );
}

function CloseButton({ label, onClose }: { label: string; onClose: () => void }) {
  return (
    <button
      type="button"
      aria-label={label}
      {...tip(label)}
      onClick={onClose}
      className="flex size-7 shrink-0 items-center justify-center rounded-md text-icon outline-none hover:bg-seg-sel focus-visible:focus-ring"
    >
      <X aria-hidden size={15} strokeWidth={1.6} />
    </button>
  );
}

/**
 * The right panel's frame (row details, a document's detail): its width (stored, resizable,
 * never more than MAX_SHARE of the content area), its header and Escape back to the grid.
 */
function DetailFrame({
  label,
  header,
  onEscape,
  children,
}: {
  label: string;
  header: ReactNode;
  onEscape: () => void;
  children: ReactNode;
}) {
  const stored = useChrome((s) => s.rowDetailsWidth);
  const setStored = useChrome((s) => s.setRowDetailsWidth);
  const saveWidth = useChrome((s) => s.saveRowDetailsWidth);
  const asideRef = useRef<HTMLElement>(null);
  // The share of the content area it may take (the stored width stays for a wider window).
  const [cap, setCap] = useState<number | null>(null);
  useLayoutEffect(() => {
    const parent = asideRef.current?.parentElement;
    if (!parent) return;
    const measure = () => {
      const w = parent.getBoundingClientRect().width;
      setCap(w > 0 ? Math.max(ROW_DETAILS_MIN, Math.floor(w * MAX_SHARE)) : null);
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(parent);
    return () => ro.disconnect();
  }, []);
  const max = cap === null ? ROW_DETAILS_MAX : Math.min(ROW_DETAILS_MAX, cap);
  const width = Math.min(stored, max);
  const onEscapeRef = useRef(onEscape);
  useSyncRef(onEscapeRef, onEscape);
  // Going away with the focus inside (its × button, Ctrl+Space in a field): the focus would
  // fall to the page, so it goes back to the grid. Layout cleanup: the panel is still there.
  useLayoutEffect(() => {
    const aside = asideRef.current;
    return () => {
      if (aside?.contains(document.activeElement)) onEscapeRef.current();
    };
  }, []);

  return (
    <aside
      ref={asideRef}
      aria-label={label}
      style={{ width }}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || e.defaultPrevented) return;
        e.preventDefault();
        e.stopPropagation();
        onEscape();
      }}
      className="relative flex max-w-[60%] shrink-0 flex-col border-l border-sep bg-side text-sm text-text"
    >
      <ResizeEdge
        side="left"
        width={width}
        min={ROW_DETAILS_MIN}
        max={max}
        label={strings.grid.rowDetailsResize}
        setWidth={(px) => setStored(Math.min(px, max))}
        saveWidth={saveWidth}
      />
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-sep px-2">{header}</div>
      <div className="min-h-0 flex-1 overflow-auto px-3 py-2">{children}</div>
    </aside>
  );
}

/** The fields of the selected row whose name matches `query`. */
function RowFields(
  p: Props & { data: ResultSet; model: GridModel; row: number; query: string },
) {
  const full = useFullValues(p.workspaceId, p.object, p.data, p.model, p.row);
  // Fields are keyed by record and page: a reload starts them afresh (no draft carried over).
  const [page, setPage] = useState({ data: p.data, n: 0 });
  if (page.data !== p.data) setPage({ data: p.data, n: page.n + 1 });
  const r = p.model.rows[p.row];
  const tableEditable = p.model.editable;
  const keyIssue = r.kind === "row" ? r.keyIssue : null;
  const q = p.query.trim().toLowerCase();
  const cols = p.model.columns
    .map((name, col) => ({ name, col }))
    .filter((c) => q === "" || c.name.toLowerCase().includes(q));
  const rowKeyId = r.kind === "row" ? r.keyId : null;
  const id = r.kind === "insert" ? `insert:${r.tempId}` : rowKeyId !== null ? `key:${rowKeyId}` : `index:${r.index}`;
  // Whole values load by the row's key: without one (a SQL result, a table without a key)
  // a cut value shows what was loaded, and says so.
  const canLoad = p.object !== null && rowKeyId !== null;

  return (
    <>
      {keyIssue && <p className="mb-2 text-muted">{keyIssue}</p>}
      {cols.length === 0 && <p className="pt-6 text-center text-text-2">{strings.grid.rowDetailsNoMatch}</p>}
      {cols.map(({ name, col }) => (
        <Field
          // By position too: a query may return the same name twice.
          key={`${page.n}\u0000${id}\u0000${col}\u0000${name}`}
          name={name}
          type={p.info?.columns.find((c) => c.name === name)?.typeName ?? p.data.columns[col]?.typeName ?? ""}
          cell={p.model.cell(p.row, col)}
          full={rowKeyId === null ? undefined : full.values[`${rowKeyId}\u0000${name}`]}
          partial={!canLoad && p.model.cell(p.row, col).truncated}
          onRetry={full.retry}
          actions={menuActions(p.model, p.row, col).filter((a) => FIELD_ACTIONS.includes(a))}
          showReason={tableEditable && !keyIssue}
          links={p.linksAt?.(p.row, col) ?? []}
          onOpenLink={(l) => p.onOpenLink?.(l)}
          onChange={(v) => p.onChange?.(p.row, col, v)}
          onAction={(a) => p.onAction?.(a, p.row, col)}
        />
      ))}
    </>
  );
}

interface FieldProps {
  name: string;
  type: string;
  cell: EditCell;
  full: Full | undefined;
  /** The value is cut and cannot be loaded in full: only its start is shown. */
  partial: boolean;
  actions: MenuAction[];
  /** Say why this column is read-only (not when the whole table or row is). */
  showReason: boolean;
  links: FkLink[];
  onOpenLink: (link: FkLink) => void;
  onChange: (value: EditValue) => void;
  onAction: (action: MenuAction) => void;
  onRetry: () => void;
}

/** The pending value a field shows, as written back. */
const editValueOf = (v: CellValue | "default"): EditValue =>
  v === "default" ? { t: "default" } : v.t === "null" ? { t: "null" } : { t: "text", v: cellText(v) };

function Field({
  name,
  type,
  cell,
  full,
  partial,
  actions,
  showReason,
  links,
  onOpenLink,
  onChange,
  onAction,
  onRetry,
}: FieldProps) {
  const id = useId();
  /** What the user typed, while the field has the focus (the store has it too). */
  const [draft, setDraft] = useState<string | null>(null);
  /**
   * What the field held before this round of typing: typing that text back restores it.
   * `raw` is the stored text, line ends as stored; `text` is it as the textarea holds it (#438).
   */
  const start = useRef<{ raw: string; text: string; value: EditValue | null } | null>(null);
  const view = shown(cell.value, full);
  const waiting = cell.truncated && full?.s !== "ready";
  const editable = cell.editable && !waiting;
  // Locked (a commit started): the field shows what is pending, never a keystroke the store
  // refused in the moment before the lock reached it.
  if (!editable && draft !== null) setDraft(null);
  /**
   * How the loaded JSON or long text is shown (indented, or loaded in full), unlike its
   * stored text: typing it back reverts the cell, whatever was typed in between.
   */
  const loaded = cell.loaded;
  const loadedText = useMemo(
    () =>
      loaded?.t === "json" || (loaded?.t === "longText" && full?.s === "ready")
        ? normalizeLineEnds(shown(loaded, full).text)
        : null,
    [loaded, full],
  );
  const noValue = cell.value === "default" || cell.value.t === "null";
  // Set NULL when the field holds a value, Set empty string when it holds none.
  const offered = actions.filter((a) =>
    a === "setNull" ? cell.value === "default" || cell.value.t !== "null" : a === "setEmpty" ? noValue : true,
  );

  const change = (text: string) => {
    // A textarea hands its text back with every line end as "\n": the line ends the value
    // had are put back (#438), so a CRLF value is never silently rewritten.
    start.current ??= {
      raw: view.text,
      text: normalizeLineEnds(draft ?? view.text),
      value: cell.edited ? editValueOf(cell.value) : null,
    };
    const from = start.current;
    setDraft(text);
    if (text === loadedText) onAction("revertCell");
    else if (from && text === from.text) {
      // Back to the start: the loaded value (revert, so JSON is never rewritten) or the
      // pending value it had (e.g. an empty string set on a NULL column stays '').
      if (from.value) onChange(from.value);
      else onAction("revertCell");
    } else onChange({ t: "text", v: restoreLineEnds(from.raw, text) });
  };

  const text = draft ?? normalizeLineEnds(view.text);
  return (
    <div className="mb-3">
      <div className="flex items-baseline gap-2">
        <label htmlFor={id} className="font-semibold break-all">
          {name}
        </label>
        <span className="truncate text-xs text-muted">{type}</span>
        {cell.edited && <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-warning" />}
        {links.length > 0 && (
          <span className="ml-auto flex min-w-0 shrink-0 gap-1">
            {links.map((l, i) => (
              <button
                key={`${i}\u0000${l.fk.name}`}
                type="button"
                aria-label={strings.grid.openReferencedIn(l.object.name)}
                {...tip(strings.grid.openReferencedIn(l.object.name))}
                onClick={() => onOpenLink(l)}
                className="max-w-40 truncate rounded-sm px-1 text-xs text-accent-text hover:bg-surface-2 outline-none focus-visible:focus-ring"
              >
                {strings.grid.fkLinkButton(l.object.name)}
              </button>
            ))}
          </span>
        )}
      </div>
      <textarea
        id={id}
        value={text}
        placeholder={view.placeholder}
        readOnly={!editable}
        rows={Math.min(12, Math.max(1, lineCount(text)))}
        spellCheck={false}
        onChange={(e) => change(e.target.value)}
        onBlur={() => {
          setDraft(null);
          start.current = null;
        }}
        // NULL / DEFAULT placeholders: italic (#144), dim where --text-2 reads 4.5:1, in the
        // field's text on --modified where it does not (#145, as the grid on change fills).
        className={`mt-1 block w-full resize-y rounded-sm border border-border px-2 py-1 font-mono outline-none placeholder:italic focus-visible:focus-ring-inset ${
          cell.edited ? "bg-pending-edit placeholder:text-fg" : "bg-surface placeholder:text-muted"
        } ${editable || cell.edited ? "text-fg" : "text-muted"}`}
      />
      {full?.s === "loading" && <p className="text-xs text-muted">{strings.grid.editorLoading}</p>}
      {partial && <p className="text-xs text-muted">{strings.grid.quickLook.partial}</p>}
      {full?.s === "failed" && (
        <p className="flex items-baseline gap-2 text-xs text-danger-text">
          <span className="min-w-0 break-words">{strings.grid.editorLoadFailed(full.message)}</span>
          <button
            type="button"
            onClick={onRetry}
            className="shrink-0 rounded-sm border border-border px-1.5 text-fg hover:bg-surface-2 outline-none focus-visible:focus-ring"
          >
            {strings.grid.retry}
          </button>
        </p>
      )}
      {showReason && cell.reason && <p className="text-xs text-muted">{cell.reason}</p>}
      {offered.length > 0 && (
        <div className="mt-1 flex flex-wrap gap-1">
          {offered.map((a) => (
            <button
              key={a}
              type="button"
              onClick={() => {
                setDraft(null);
                onAction(a);
              }}
              className="rounded-sm border border-border px-1.5 text-xs hover:bg-surface-2 outline-none focus-visible:focus-ring"
            >
              {strings.grid.menu[a]}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

// ---- The document variant (a collection tab of a document connection, read only). ----

/** A document's text past this many characters is not drawn (copy gives it whole). */
export const DOCUMENT_RENDER_MAX = 256 * 1024;

interface DocumentDetailProps {
  /** The page shown; null while the tab loads its first page. */
  page: DocumentPage | null;
  /** The selected document's index in `page`, null when none is selected. */
  row: number | null;
  /** The document the tab loaded last (`documentGet`, relaxed JSON), whichever it is. */
  detail: { id: string; s: "loading" } | { id: string; s: "ready"; text: string } | { id: string; s: "failed"; message: string } | null;
  /** Asks the tab for document `id` (one read at a time, the last asked wins); `retry` after a failure. */
  onWant: (id: string, retry?: boolean) => void;
  onClose: () => void;
  /** Hands the focus back to the grid (Escape, or the panel going away with the focus inside). */
  onEscape: () => void;
}

type DocText = { s: "loading" } | { s: "ready"; text: string } | { s: "failed"; message: string };

/** `text` cut to `max` UTF-16 units, never inside a surrogate pair. */
function headOf(text: string, max: number): string {
  if (text.length <= max) return text;
  const c = text.charCodeAt(max - 1);
  return text.slice(0, c >= 0xd800 && c <= 0xdbff ? max - 1 : max);
}

/**
 * The detail of a collection tab's selected document: the whole document in relaxed
 * Extended JSON, read only. The page's own text when it carries one; a document the page
 * deferred (too large, `ejson: null`) is asked of the tab (`onWant`, `documentGet`) once the
 * panel shows it, never before; the tab runs one such read at a time and drops a late one.
 * Text nodes only; past DOCUMENT_RENDER_MAX characters the rest is not drawn (a 16 MiB
 * document) and Copy document gives the whole text. An `_id` the backend cannot load the
 * document by shows the backend's message.
 */
export function DocumentDetailPanel(p: DocumentDetailProps) {
  const d = strings.documents.detail;
  const doc = p.page && p.row !== null ? p.page.docs[p.row] : undefined;
  const id = p.page && p.row !== null ? (p.page.ids[p.row] ?? "") : "";
  const own = doc?.ejson ?? null;
  const wantsLoad = doc !== undefined && own === null && id !== "";
  const onWant = useRef(p.onWant);
  useSyncRef(onWant, p.onWant);
  useEffect(() => {
    if (wantsLoad) onWant.current(id);
  }, [wantsLoad, id, p.page]);
  const loaded = p.detail && p.detail.id === id ? p.detail : null;
  const text: DocText | null =
    doc === undefined ? null : own !== null ? { s: "ready", text: own } : wantsLoad ? (loaded ?? { s: "loading" }) : null;
  const [copy, setCopy] = useState<{ ok: boolean; message: string } | null>(null);
  const full = text?.s === "ready" ? text.text : null;
  useEffect(() => setCopy(null), [full]);
  const doCopy = () => {
    if (full === null) return;
    copyText(full).then(
      () => setCopy({ ok: true, message: d.copied }),
      (e) => setCopy({ ok: false, message: d.copyFailed(toAppError(e).message) }),
    );
  };

  return (
    <DetailFrame
      label={d.label}
      onEscape={p.onEscape}
      header={
        <>
          <span className="min-w-0 flex-1 truncate px-1 font-semibold">{d.label}</span>
          <button
            type="button"
            {...softDisabled(full === null, doCopy)}
            className="flex h-7 shrink-0 items-center gap-1 rounded-md px-2 text-sm text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-icon-dim aria-disabled:hover:bg-transparent"
          >
            <Copy aria-hidden size={14} strokeWidth={1.6} />
            <span>{d.copy}</span>
          </button>
          <CloseButton label={d.close} onClose={p.onClose} />
        </>
      }
    >
      {copy && (
        <p role="status" className={copy.ok ? "mb-2 text-xs text-muted" : "mb-2 text-xs text-danger-text"}>
          {copy.message}
        </p>
      )}
      {doc === undefined ? (
        <p className="pt-6 text-center text-text-2">{d.empty}</p>
      ) : own === null && id === "" ? (
        <p className="text-muted">{d.noId}</p>
      ) : text?.s === "loading" ? (
        <p className="text-muted">{d.loading}</p>
      ) : text?.s === "failed" ? (
        <div role="alert" className="text-danger-text">
          <p className="break-words">{d.failed(text.message)}</p>
          <button
            type="button"
            onClick={() => p.onWant(id, true)}
            className="mt-1 rounded-sm border border-border px-1.5 text-xs text-fg hover:bg-surface-2 outline-none focus-visible:focus-ring"
          >
            {strings.grid.retry}
          </button>
        </div>
      ) : full !== null ? (
        <>
          {full.length > DOCUMENT_RENDER_MAX && (
            <p className="mb-2 text-xs text-muted">{d.cut(DOCUMENT_RENDER_MAX, full.length)}</p>
          )}
          <pre
            data-testid="document-text"
            className="font-mono text-xs break-all whitespace-pre-wrap text-text select-text"
          >
            {headOf(full, DOCUMENT_RENDER_MAX)}
          </pre>
        </>
      ) : null}
    </DetailFrame>
  );
}
