import { Network, Search } from "lucide-react";
import { useEffect, useRef } from "react";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useDiagramViews } from "../../stores/diagramViews";
import { TOOLBAR_BUTTON } from "./DiagramToolbar";
import { useSyncRef } from "../../lib/useSyncRef";

const P = strings.diagram.panel;

export interface FindFieldProps {
  /** The diagram tab whose find requests (`requestFind`) the field takes. */
  tabId: string;
  query: string;
  onQuery: (query: string) => void;
  /** Enter: the first table found is selected and centred. */
  onEnter: () => void;
}

/**
 * The toolbar's "Find table" field (plan Task 11): it filters the "Tables" panel's list and
 * marks the tables found on the canvas; Enter selects and centres the first one, Escape
 * empties it. A find request of the tab (Task 12: letters typed on the canvas) fills it and
 * gives it the focus. The search itself is memoised on the model (`matchesOf`): a keystroke
 * reads the table names, never the links, and builds no model.
 */
export function FindField({ tabId, query, onQuery, onEnter }: FindFieldProps) {
  const input = useRef<HTMLInputElement>(null);
  const request = useDiagramViews((s) => s.views.get(tabId)?.findRequest ?? null);
  const seen = useRef(request?.n ?? 0);
  const onQueryRef = useRef(onQuery);
  useSyncRef(onQueryRef, onQuery);
  useEffect(() => {
    if (!request || request.n === seen.current) return;
    seen.current = request.n;
    onQueryRef.current(request.text);
    input.current?.focus();
  }, [request]);

  return (
    <div className="flex h-6 w-44 min-w-24 shrink items-center gap-1.5 rounded-md border border-pill-border bg-search px-2 focus-within:focus-ring-inset">
      <Search aria-hidden size={14} strokeWidth={1.6} className="shrink-0 text-icon-dim" />
      <input
        ref={input}
        type="search"
        data-focus-key="find"
        aria-label={P.find}
        placeholder={P.findPlaceholder}
        value={query}
        onChange={(e) => onQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            onEnter();
          } else if (e.key === "Escape" && query) {
            e.stopPropagation();
            onQuery("");
          }
        }}
        className="min-w-0 flex-1 bg-transparent text-sm text-text outline-none placeholder:text-text-2"
      />
    </div>
  );
}

export interface NeighboursControlsProps {
  /** The neighbours view is shown. */
  on: boolean;
  depth: 1 | 2;
  /** A table to show the neighbours of (the selection); null: the button is off. */
  canShow: boolean;
  onToggle: () => void;
  onDepth: (depth: 1 | 2) => void;
}

/**
 * "Neighbours" (a toggle: pressed, only the selected table and its neighbours are shown;
 * pressed again, every table) and, while it is on, the depth: 1 or 2 links away.
 */
export function NeighboursControls({ on, depth, canShow, onToggle, onDepth }: NeighboursControlsProps) {
  return (
    <>
      <button
        type="button"
        data-focus-key="neighbours"
        aria-pressed={on}
        className={TOOLBAR_BUTTON}
        {...tip(on ? P.allTablesHint : P.neighboursHint)}
        {...softDisabled(!on && !canShow, onToggle)}
      >
        <Network size={15} strokeWidth={1.7} aria-hidden />
        {P.neighbours}
      </button>
      {on && (
        <select
          data-focus-key="depth"
          aria-label={P.depth}
          value={depth}
          onChange={(e) => onDepth(e.target.value === "2" ? 2 : 1)}
          className="h-6 shrink-0 rounded-md border border-pill-border bg-btn px-1 text-sm text-text outline-none focus-visible:focus-ring"
        >
          <option value={1}>{P.depthOption(1)}</option>
          <option value={2}>{P.depthOption(2)}</option>
        </select>
      )}
    </>
  );
}
