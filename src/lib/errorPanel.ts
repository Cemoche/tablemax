import { boundedData } from "./strings";

// What the error panels share (TabErrorBoundary, RootErrorBoundary): the text of a value thrown
// while rendering, as they show it, and the look of their buttons. The text may quote data (a
// server's message, `JSON.parse` quoting its input), so it is cut, and the panels render it as
// a text node, never as markup.

/** Longest error text a panel shows; a longer one is cut by code point and ends with "…". */
export const ERROR_TEXT_MAX_CHARS = 400;

/**
 * The text of whatever was thrown, stripped of direction and control characters and cut to `ERROR_TEXT_MAX_CHARS`; "" when there is none.
 * Never throws: it runs inside `getDerivedStateFromError`, where a throw would blank the window
 * (a value whose `toString` throws, or an object without one, gives "").
 */
export function boundedErrorText(error: unknown): string {
  let text: string;
  try {
    if (error instanceof Error) text = String(error.message);
    else if (error === undefined || error === null) text = "";
    else text = String(error);
  } catch {
    text = "";
  }
  if (text.trim() === "") return "";
  return boundedData(text, ERROR_TEXT_MAX_CHARS);
}

/** The panels' action buttons (Close tab, Reload window…): plain, with the shared focus ring. */
export const ERROR_PANEL_BUTTON =
  "rounded-sm border border-border px-3 py-1 hover:bg-surface-2 outline-none focus-visible:focus-ring";
