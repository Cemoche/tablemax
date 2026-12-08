// The diagram's colours and fonts, read from the design tokens at run time (like the grid's
// `gridTheme.ts`): a canvas cannot use CSS classes.

import { useEffect, useMemo, useState } from "react";
import { useSettings } from "../../stores/settings";
import { type ReadVar, readCssVar } from "../grid/gridTheme";

export interface DiagramTheme {
  /** The canvas behind everything (`--content`). */
  bg: string;
  /** A table's header (`--grid-head`). */
  headerBg: string;
  /** A table's rows (`--row-a`). */
  bodyBg: string;
  /** Table and column names (`--text`). */
  text: string;
  /** Column types, badges, notes (`--text-2`). */
  text2: string;
  /** Table borders and links (`--diagram-line`). */
  line: string;
  /** The links and border of the selected or hovered table (`--accent-control`). */
  lineActive: string;
  /** The header of a table the search found (`--diagram-match`). */
  match: string;
  /** The focus ring's outer band (`--accent`) and inner band (`--focus-ring-inner`). */
  focus: string;
  focusInner: string;
  /** CSS fonts of a table name and of a column row. */
  fontName: string;
  fontRow: string;
}

/** CSS system colours and fonts, used only when a token is missing (never a hardcoded palette). */
const FALLBACK_BG = "Canvas";
const FALLBACK_FG = "CanvasText";
const FALLBACK_FONT = "system-ui, sans-serif";
const FALLBACK_NAME_SIZE = "13px";
const FALLBACK_ROW_SIZE = "12px";

/** The theme from the tokens; a missing token falls back to the nearest one, then to a system colour. */
export function buildDiagramTheme(readVar: ReadVar = readCssVar): DiagramTheme {
  const v = (name: string, fallback: string) => readVar(name) || fallback;
  const bg = v("--content", FALLBACK_BG);
  const text = v("--text", FALLBACK_FG);
  const text2 = v("--text-2", text);
  const headerBg = v("--grid-head", bg);
  const family = v("--font-ui", FALLBACK_FONT);
  return {
    bg,
    headerBg,
    bodyBg: v("--row-a", bg),
    text,
    text2,
    line: v("--diagram-line", text),
    lineActive: v("--accent-control", text),
    match: v("--diagram-match", headerBg),
    focus: v("--accent", text),
    focusInner: v("--focus-ring-inner", bg),
    fontName: `600 ${v("--text-md", FALLBACK_NAME_SIZE)} ${family}`,
    fontRow: `${v("--text-sm", FALLBACK_ROW_SIZE)} ${family}`,
  };
}

/**
 * The theme, read again when the OS colour scheme or `data-theme` changes and when the
 * interface size changes (a new object each time: the canvas redraws).
 */
export function useDiagramTheme(readVar: ReadVar = readCssVar): DiagramTheme {
  const theme = useSettings((s) => s.settings.theme);
  const scale = useSettings((s) => s.settings.interfaceScale);
  const [rev, setRev] = useState(0);
  useEffect(() => {
    const onChange = () => setRev((r) => r + 1);
    const observer = new MutationObserver(onChange);
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    const mq =
      typeof window.matchMedia === "function" ? window.matchMedia("(prefers-color-scheme: dark)") : null;
    mq?.addEventListener("change", onChange);
    return () => {
      observer.disconnect();
      mq?.removeEventListener("change", onChange);
    };
  }, []);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  return useMemo(() => buildDiagramTheme(readVar), [readVar, rev, theme, scale]);
}
