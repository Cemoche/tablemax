import { strings } from "../../lib/strings";
import type { CellValue } from "../../lib/types";
import { isTruncated } from "./editing";

// A copy never puts a truncated value (the grid's preview) on the clipboard as if it were
// the value (#436): the truncated cells of a copy are loaded whole first (cell_value), within
// the caps below, or the copy is refused and nothing is written.

/** At most this many truncated cells are loaded whole for one copy (one cell_value read each). */
export const COPY_LOAD_MAX_CELLS = 100;
/**
 * At most this many characters (code points: a preview's `len`) in all over the truncated
 * values one copy loads whole. The backend refuses one value over 16 MB itself (MAX_EDIT_BYTES).
 */
export const COPY_LOAD_MAX_CHARS = 10_000_000;
/** Where the backend cuts a long text or JSON value (TEXT_PREVIEW_CHARS, value.rs). */
export const PREVIEW_CHARS = 10_000;

/** A truncated cell of a copy: its place in the copied rows, its preview, how to load it whole (null: it cannot be). */
export interface CutCell {
  at: [row: number, col: number];
  value: CellValue;
  load: (() => Promise<CellValue>) | null;
}

/**
 * Why a copy holding the truncated cells `cells` is refused before anything is loaded, else
 * null. `anyway`: the values cannot be loaded at all (no loader), so the notice offers "Copy
 * anyway" (the previews, said as such); never where they could be loaded, and never for a
 * binary value (cell_value keeps bytes a 64-byte preview: a cut hex string is not a value).
 * `openTableHint`: the grid shows a query's results (the table's grid can load the values).
 */
export function copyRefusal(cells: CutCell[], openTableHint = false): { text: string; anyway: boolean } | null {
  const r = strings.grid.copyRefused;
  const binary = cells.filter((c) => c.value.t === "bytes").length;
  if (binary > 0) return { text: r.binary(binary), anyway: false };
  const n = cells.length;
  if (cells.some((c) => c.load === null)) {
    const text = r.notLoadable(n, PREVIEW_CHARS);
    return { text: openTableHint ? `${text} ${r.openTableHint}` : text, anyway: true };
  }
  if (n > COPY_LOAD_MAX_CELLS) return { text: r.tooMany(n, COPY_LOAD_MAX_CELLS), anyway: false };
  const chars = cells.reduce((sum, c) => sum + (c.value.t === "longText" ? c.value.v.len : 0), 0);
  if (chars > COPY_LOAD_MAX_CHARS) return { text: r.tooLarge(n, COPY_LOAD_MAX_CHARS), anyway: false };
  return null;
}

/** Thrown when a newer copy (or a cancel) took over while values were loading. */
export const SUPERSEDED = Symbol("superseded");

/**
 * `rows` with every cell of `cells` replaced by its whole value, loaded one after the other
 * (a copy of 100 rows does not send 100 reads at once). Rejects with SUPERSEDED as soon as
 * `alive()` is false, and with an Error when a value comes back still truncated.
 */
export async function loadWhole(rows: CellValue[][], cells: CutCell[], alive: () => boolean): Promise<CellValue[][]> {
  const out = rows.map((r) => [...r]);
  for (const c of cells) {
    if (!alive()) throw SUPERSEDED;
    const v = await c.load!();
    if (isTruncated(v)) throw new Error(strings.grid.copyStillTruncated);
    out[c.at[0]][c.at[1]] = v;
  }
  if (!alive()) throw SUPERSEDED;
  return out;
}

/**
 * Writes `text` to the clipboard once it is known; call it inside the user's gesture.
 * WebKit (WKWebView, WebKitGTK) lets a page write the clipboard only with transient user
 * activation, which a load can outlast: a ClipboardItem given a promise is written by a
 * `clipboard.write` made during the gesture, and the engine waits for the promise. Where
 * ClipboardItem or `write` is missing, throws at once (an engine refusing promise values) or
 * rejects as unsupported (TypeError, NotSupportedError), `writeText` is tried once after the load (Chromium / WebView2
 * accept it while the window has the focus). A rejected `text` writes nothing and rejects
 * with its reason. Never throws: every failure is a rejection.
 */
export function writeWhenReady(text: Promise<string>): Promise<void> {
  const clip = navigator.clipboard as Clipboard | undefined;
  if (!clip) return text.then(() => Promise.reject(new Error(strings.sidebar.clipboardUnavailable)));
  const viaWriteText = () => text.then((t) => clip.writeText(t));
  if (typeof ClipboardItem !== "function" || typeof clip.write !== "function") return viaWriteText();
  let written: Promise<void>;
  try {
    const blob = text.then((t) => new Blob([t], { type: "text/plain" }));
    // The rejection of `blob` reaches the caller through write() or the fallback.
    blob.catch(() => {});
    written = clip.write([new ClipboardItem({ "text/plain": blob })]);
  } catch {
    return viaWriteText();
  }
  // Fallback only where the engine cannot take the item (TypeError, NotSupportedError). Not on
  // NotAllowedError: WebKit raises it when the clipboard changed during the load (its change
  // count guard), and writeText would then overwrite the newer copy. A rejected `text`
  // rejects the fallback with its own reason: nothing is written then either.
  return written.catch((e: unknown) => {
    const name = e instanceof Error || e instanceof DOMException ? e.name : "";
    return name === "TypeError" || name === "NotSupportedError" ? viaWriteText() : Promise.reject(e);
  });
}
