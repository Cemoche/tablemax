import { PanelRight } from "lucide-react";
import { type KeyboardEvent, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { GraphNote, SchemaGraph } from "../../lib/types";
import { DIAGRAM_PANEL_MAX, DIAGRAM_PANEL_MIN, useDiagramViews } from "../../stores/diagramViews";
import { ResizeEdge } from "../chrome/ResizeEdge";
import { TOOLBAR_BUTTON } from "./DiagramToolbar";
import { safeLabel } from "./draw";
import { nodesById, relationsOf, tableColumns } from "./find";
import type { DiagramEdge, DiagramModel, DiagramNode } from "./types";

const P = strings.diagram.panel;

/** The height of a row of the list (fixed: the list is virtualized). */
export const ROW_PX = 24;
/** Rows mounted above and below the ones in view. */
const OVERSCAN = 8;
/** The list's height before it is measured. */
const FALLBACK_PX = 400;

/** A node's name as the panel shows it: bounded and cleaned like the drawing's. */
export function nodeLabel(n: DiagramNode): string {
  const name = safeLabel(n.name);
  return n.kind === "external" ? `${safeLabel(n.schema, 64)}.${name}` : name;
}

export interface DiagramPanelProps {
  /**
   * The model of every table (not only those the neighbours view draws): the list, the
   * relationships and the details are complete in every view.
   */
  model: DiagramModel;
  /** The read: the details list every column from it (not the boxes' capped or keys-only rows). */
  graph: SchemaGraph | null;
  /** The ids the list shows, in order (the find field's matches, or every table). */
  ids: readonly string[];
  selected: string | null;
  notes: readonly GraphNote[];
  /** Selects a table and brings it to the middle of the view. */
  onPick: (id: string) => void;
  onOpenData: (id: string) => void;
  onOpenStructure: (id: string) => void;
  onNeighbours: (id: string) => void;
}

/**
 * The "Tables" panel (plan Task 11), on the right of the canvas: everything the canvas shows,
 * readable without it. A list of the tables (a listbox, virtualized at a fixed row height,
 * each option with its place in the set; arrows, Home / End, Page Up / Down and Enter), then
 * the selected table's columns as a table, its relationships both ways (a button each: the
 * other table is selected and centred), Open Data, Open Structure and Show Neighbours; then
 * the notes of the read. Its width is the user's (the left edge), kept on the machine.
 */
export function DiagramPanel(props: DiagramPanelProps) {
  const { model, selected } = props;
  const width = useDiagramViews((s) => s.panel.width);
  const node = selected !== null ? nodesById(model).get(selected) : undefined;
  return (
    <aside
      aria-label={P.label}
      style={{ width }}
      className="relative flex h-full min-h-0 shrink-0 flex-col border-l border-grid-sep bg-side text-sm"
    >
      <ResizeEdge
        side="left"
        width={width}
        min={DIAGRAM_PANEL_MIN}
        max={DIAGRAM_PANEL_MAX}
        label={P.resize}
        setWidth={useDiagramViews.getState().setPanelWidth}
        saveWidth={useDiagramViews.getState().savePanelWidth}
      />
      <TableList {...props} />
      <div className="max-h-[55%] min-h-0 shrink-0 overflow-auto border-t border-grid-sep">
        {node ? <Details {...props} node={node} /> : <p className="p-2 text-text-2">{P.noSelection}</p>}
        {props.notes.length > 0 && (
          <section className="p-2">
            <h3 className="font-semibold">{P.notes}</h3>
            <ul aria-label={P.notes} className="mt-1 flex flex-col gap-1">
              {props.notes.map((n, i) => (
                // Text nodes: a name or a message never becomes markup.
                <li key={i} className="break-words text-text-2">
                  <span className="text-text">{safeLabel(n.table)}</span>: {n.message}
                </li>
              ))}
            </ul>
          </section>
        )}
      </div>
    </aside>
  );
}

function TableList({ model, ids, selected, onPick }: DiagramPanelProps) {
  const box = useRef<HTMLDivElement>(null);
  const base = useId();
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(FALLBACK_PX);
  /** The active row's table: by id, so a new filter keeps it where it now is. */
  const [activeId, setActiveId] = useState<string | null>(null);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const measure = () => {
      const h = el.getBoundingClientRect().height;
      setHeight(h > 0 ? h : FALLBACK_PX);
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  // The active row follows the selection; a table the list no longer has gives the first row.
  useLayoutEffect(() => {
    if (selected !== null) setActiveId(selected);
  }, [selected]);
  const count = ids.length;
  const activeAt = useMemo(() => (activeId === null ? -1 : ids.indexOf(activeId)), [ids, activeId]);
  const at = activeAt >= 0 ? activeAt : 0;

  const first = Math.max(0, Math.floor(scrollTop / ROW_PX) - OVERSCAN);
  const last = Math.min(count, Math.ceil((scrollTop + height) / ROW_PX) + OVERSCAN);
  const optionId = (i: number) => `${base}-o${i}`;

  const moveTo = (i: number) => {
    const next = Math.max(0, Math.min(count - 1, i));
    setActiveId(ids[next]);
    const el = box.current;
    if (!el) return;
    // Keep the active row in view.
    const top = next * ROW_PX;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + ROW_PX > el.scrollTop + height) el.scrollTop = top + ROW_PX - height;
    setScrollTop(el.scrollTop);
  };
  const page = Math.max(1, Math.floor(height / ROW_PX) - 1);
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (count === 0 || e.ctrlKey || e.metaKey || e.altKey) return;
    const target =
      e.key === "ArrowDown"
        ? at + 1
        : e.key === "ArrowUp"
          ? at - 1
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? count - 1
              : e.key === "PageDown"
                ? at + page
                : e.key === "PageUp"
                  ? at - page
                  : null;
    if (target !== null) {
      e.preventDefault();
      moveTo(target);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      onPick(ids[at]);
    }
  };

  const byId = nodesById(model);
  const rows = [];
  // The rows in view, and the active row wherever it is (its id is the listbox's active descendant).
  const shown = [];
  for (let i = first; i < last; i++) shown.push(i);
  if (count > 0 && (at < first || at >= last)) shown.push(at);
  for (const i of shown) {
    const id = ids[i];
    const n = byId.get(id);
    if (!n) continue;
    const label = nodeLabel(n);
    const kind = n.kind === "external" ? P.external : n.kind === "missing" ? P.missing : null;
    rows.push(
      <div
        key={id}
        id={optionId(i)}
        role="option"
        aria-selected={id === selected}
        aria-setsize={count}
        aria-posinset={i + 1}
        onClick={() => {
          setActiveId(id);
          onPick(id);
        }}
        style={{ top: i * ROW_PX, height: ROW_PX }}
        className={`absolute inset-x-0 flex cursor-default items-center gap-1 truncate px-2 ${
          id === selected ? "bg-seg-sel" : "hover:bg-surface-2"
        } ${i === at ? "group-focus-visible:focus-ring-inset" : ""}`}
        {...tipIfCut(label)}
      >
        <span className="truncate">{label}</span>
        {kind && <span className="shrink-0 text-text-2">({kind})</span>}
      </div>,
    );
  }

  return (
    <div
      ref={box}
      role="listbox"
      aria-label={P.list}
      tabIndex={0}
      data-focus-key="tables"
      aria-activedescendant={count > 0 ? optionId(at) : undefined}
      onKeyDown={onKeyDown}
      onScroll={(e) => setScrollTop(e.currentTarget.scrollTop)}
      className="group relative min-h-0 flex-1 overflow-auto outline-none focus-visible:focus-ring-inset"
    >
      {count === 0 ? (
        <p className="p-2 text-text-2">{P.noMatch}</p>
      ) : (
        <div style={{ height: count * ROW_PX }} className="relative">
          {rows}
        </div>
      )}
    </div>
  );
}

const keyOf = (r: { pk: boolean; fk: boolean }) => [r.pk ? P.pk : "", r.fk ? P.fk : ""].filter(Boolean).join(", ");

const smallButton =
  "rounded-sm px-1 text-left text-accent-text hover:underline outline-none focus-visible:focus-ring break-words";

function Details({
  model,
  graph,
  node,
  onPick,
  onOpenData,
  onOpenStructure,
  onNeighbours,
}: DiagramPanelProps & { node: DiagramNode }) {
  const label = nodeLabel(node);
  const relations = relationsOf(model, node.id);
  const byId = nodesById(model);
  // Every column of a table of the schema, from the read; the box's rows otherwise.
  const full = node.kind === "table" && graph ? tableColumns(graph, node.name) : undefined;
  const rows = full
    ? full.table.columns.map((c) => ({
        name: c.name,
        type: c.typeName,
        pk: full.pk.has(c.name),
        fk: full.fk.has(c.name),
        nullable: c.nullable,
      }))
    : node.rows;
  const more = full ? 0 : node.moreRows;
  const relation = (e: DiagramEdge, other: string) => {
    const n = byId.get(other);
    const text = P.relation(n ? nodeLabel(n) : safeLabel(other), safeLabel(e.name), e.columns.map((c) => safeLabel(c)).join(", "));
    return (
      <li key={`${e.id}:${other}`}>
        <button type="button" data-focus-key="panel-relation" className={smallButton} onClick={() => onPick(other)}>
          {text}
        </button>
      </li>
    );
  };
  const openable = node.kind !== "missing";
  return (
    <section aria-label={P.details(label)} className="flex flex-col gap-2 p-2">
      <h3 className="truncate font-semibold" {...tipIfCut(label)}>
        {label}
      </h3>
      <div className="flex flex-wrap gap-1">
        <button
          type="button"
          data-focus-key="panel-openData"
          className={TOOLBAR_BUTTON}
          {...softDisabled(!openable, () => onOpenData(node.id))}
        >
          {P.openData}
          {/* A text node: a name never becomes markup. */}
          <span className="sr-only">{P.of(label)}</span>
        </button>
        <button
          type="button"
          data-focus-key="panel-openStructure"
          className={TOOLBAR_BUTTON}
          {...softDisabled(!openable, () => onOpenStructure(node.id))}
        >
          {P.openStructure}
          <span className="sr-only">{P.of(label)}</span>
        </button>
        <button
          type="button"
          data-focus-key="panel-neighbours"
          className={TOOLBAR_BUTTON}
          onClick={() => onNeighbours(node.id)}
        >
          {P.showNeighbours}
        </button>
      </div>
      {rows.length > 0 && (
        <table aria-label={P.columns} className="w-full table-fixed border-collapse">
          <thead>
            <tr className="text-left text-text-2">
              <th scope="col" className="w-[38%] font-normal">
                {P.colName}
              </th>
              <th scope="col" className="w-[32%] font-normal">
                {P.colType}
              </th>
              <th scope="col" className="font-normal">
                {P.colKey}
              </th>
              <th scope="col" className="font-normal">
                {P.colNullable}
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r, i) => (
              <tr key={i}>
                <td className="truncate" {...tipIfCut(r.name)}>
                  {safeLabel(r.name)}
                </td>
                <td className="truncate text-text-2" {...tipIfCut(r.type)}>
                  {safeLabel(r.type)}
                </td>
                <td>{keyOf(r)}</td>
                <td>{r.nullable ? P.yes : P.no}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {more > 0 && <p className="text-text-2">{P.moreColumns(more)}</p>}
      <h4 className="font-semibold">{P.references}</h4>
      {relations.references.length > 0 ? (
        <ul aria-label={P.references}>{relations.references.map((e) => relation(e, e.to))}</ul>
      ) : (
        <p className="text-text-2">{P.none}</p>
      )}
      <h4 className="font-semibold">{P.referencedBy}</h4>
      {relations.referencedBy.length > 0 ? (
        <ul aria-label={P.referencedBy}>{relations.referencedBy.map((e) => relation(e, e.from))}</ul>
      ) : (
        <p className="text-text-2">{P.none}</p>
      )}
    </section>
  );
}

/** The toolbar's button that shows or hides the panel (the same choice for every diagram tab). */
export function PanelToggle() {
  const shown = useDiagramViews((s) => s.panel.shown);
  return (
    <button
      type="button"
      data-focus-key="panel"
      aria-pressed={shown}
      aria-label={P.toggle}
      className={TOOLBAR_BUTTON}
      onClick={() => useDiagramViews.getState().setPanelShown(!shown)}
      {...tip(P.toggleHint)}
    >
      <PanelRight size={15} strokeWidth={1.7} aria-hidden />
    </button>
  );
}
