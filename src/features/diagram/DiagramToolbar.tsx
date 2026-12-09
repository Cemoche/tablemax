import { KeyRound, LayoutGrid, RotateCw, Scan, Table2, ZoomIn, ZoomOut } from "lucide-react";
import type { ReactNode } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { onToolbarKey } from "../../lib/toolbarKeys";
import { tip } from "../../lib/tooltip";
import { usePaneFocused } from "../workspace/paneContext";
import { MAX_ZOOM, MIN_ZOOM } from "./metrics";

const C = strings.diagram.canvas;
const L = strings.diagram.layout;

/** A button of the tab's toolbar (spec §5.2: 24 px controls in a 36 px bar), as the SQL tab's. */
const btn =
  "flex h-6 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel aria-pressed:bg-seg-sel aria-disabled:text-icon-dim aria-disabled:hover:bg-btn focus-visible:focus-ring";
const ICON = { size: 15, strokeWidth: 1.7, "aria-hidden": true } as const;
/** A zoom this close to a bound is at it (the zoom is a product of factors). */
const EPSILON = 1e-9;

export interface DiagramToolbarProps {
  /** The zoom the view settled on. */
  zoom: number;
  keysOnly: boolean;
  /**
   * The table "Open Data" opens, as its safe label (`safeLabel`): said after the button's
   * name by a screen reader. Null: nothing to open (none selected, or a table that is missing).
   */
  openName: string | null;
  onZoomOut: () => void;
  onZoomIn: () => void;
  /** Back to 100 %. */
  onZoomReset: () => void;
  onFit: () => void;
  onKeysOnly: () => void;
  onRefresh: () => void;
  /** Forgets the saved positions, lays the diagram out again and fits it. */
  onResetLayout: () => void;
  /** A layout is running: Reset layout is off, with its reason. */
  laying?: boolean;
  onOpen: () => void;
  /** Task 11's find field and neighbours controls, before the view group. */
  find?: ReactNode;
  /** Tasks 11 and 14's panel and export buttons, at the end. */
  side?: ReactNode;
}

/**
 * The diagram tab's toolbar (plan Task 9): zoom out, the zoom level (pressing it goes back to
 * 100 %), zoom in, Fit, Keys only (a toggle), Refresh, and Open Data for the selected table.
 * A WAI-ARIA toolbar like the SQL tab's (← / →, Home / End through `onToolbarKey`); every
 * button has a name and a tooltip, its focus ring, and stays focusable when it is off
 * (`softDisabled`). The buttons carry `data-focus-key`, so the tab can give the focus back to
 * the same one when the toolbar comes back (a reread, a new layout).
 */
export function DiagramToolbar(props: DiagramToolbarProps) {
  const { zoom, keysOnly, openName } = props;
  const paneFocused = usePaneFocused();
  const reloadShortcut = formatShortcut(useEffectiveShortcut("workspace.reload"));
  const percent = C.zoomPercent(zoom);
  return (
    <div role="toolbar" aria-label={C.toolbar} onKeyDown={onToolbarKey} className="flex min-w-0 items-center gap-1.5">
      {props.find}
      <div role="group" aria-label={C.viewGroup} className="flex shrink-0 items-center gap-1">
        <button
          type="button"
          data-focus-key="zoomOut"
          aria-label={C.zoomOut}
          className={btn}
          {...tip(C.zoomOut)}
          {...softDisabled(zoom <= MIN_ZOOM + EPSILON, props.onZoomOut)}
        >
          <ZoomOut {...ICON} />
        </button>
        <button
          type="button"
          data-focus-key="zoom"
          aria-label={C.zoomReset(percent)}
          className={`${btn} w-14 tabular-nums`}
          onClick={props.onZoomReset}
          {...tip(C.zoomResetHint)}
        >
          {percent}
        </button>
        <button
          type="button"
          data-focus-key="zoomIn"
          aria-label={C.zoomIn}
          className={btn}
          {...tip(C.zoomIn)}
          {...softDisabled(zoom >= MAX_ZOOM - EPSILON, props.onZoomIn)}
        >
          <ZoomIn {...ICON} />
        </button>
        <button type="button" data-focus-key="fit" className={btn} onClick={props.onFit} {...tip(C.fitHint)}>
          <Scan {...ICON} />
          {C.fit}
        </button>
        <button
          type="button"
          data-focus-key="keysOnly"
          aria-pressed={keysOnly}
          className={btn}
          onClick={props.onKeysOnly}
          {...tip(C.keysOnlyHint)}
        >
          <KeyRound {...ICON} />
          {C.keysOnly}
        </button>
        <button
          type="button"
          data-focus-key="refresh"
          aria-label={C.refresh}
          className={btn}
          onClick={props.onRefresh}
          // The key acts on the focused pane's tab: shown only there.
          {...tip(C.refreshHint, paneFocused ? reloadShortcut : null)}
        >
          <RotateCw {...ICON} />
        </button>
        <button
          type="button"
          data-focus-key="resetLayout"
          className={btn}
          {...tip(props.laying ? L.resetBusy : L.resetHint)}
          {...softDisabled(props.laying === true, props.onResetLayout)}
        >
          <LayoutGrid {...ICON} />
          {L.reset}
        </button>
      </div>
      <button
        type="button"
        data-focus-key="open"
        className={btn}
        {...tip(C.openDataHint)}
        {...softDisabled(openName === null, props.onOpen)}
      >
        <Table2 {...ICON} />
        {C.openData}
        {/* A text node: a name never becomes markup. */}
        {openName !== null && <span className="sr-only">{C.openDataOf(openName)}</span>}
      </button>
      {props.side}
    </div>
  );
}
