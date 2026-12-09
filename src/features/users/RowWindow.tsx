import { useState } from "react";
import { strings } from "../../lib/strings";
import { softDisabled } from "../../lib/softDisabled";

const S = strings.users;

const focusRing = "outline-none focus-visible:focus-ring";
export const smallButton = `h-6 shrink-0 rounded-md border border-pill-border bg-btn px-2 text-sm text-text hover:bg-seg-sel aria-disabled:text-icon-dim aria-disabled:hover:bg-btn ${focusRing}`;
export const note = "text-sm text-text-2";

/**
 * The part of a long list that is drawn: `size` items from `start`. It starts at the top of
 * each new list (`items` compared by identity: memoize it) and moves by a whole window.
 */
export function useRowWindow<T>(items: readonly T[], size: number) {
  const [drawn, setDrawn] = useState<{ start: number; of: readonly T[] }>({ start: 0, of: items });
  const start = drawn.of === items ? Math.min(drawn.start, Math.max(0, items.length - 1)) : 0;
  const end = Math.min(items.length, start + size);
  return {
    start,
    end,
    total: items.length,
    previous: () => setDrawn({ start: Math.max(0, start - size), of: items }),
    next: () => setDrawn({ start: end < items.length ? end : start, of: items }),
  };
}

/**
 * "Showing X to Y of N", with Previous and Next, when not every item is drawn. The text is a
 * polite live region: Previous / Next change what is drawn, and a screen reader hears which
 * rows it now shows. The buttons stay in place (off at either end, still focusable) so the
 * keyboard is not thrown out.
 */
export function RowWindowNav({ window: w }: { window: ReturnType<typeof useRowWindow> }) {
  if (w.total <= w.end - w.start) return null;
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-2 py-1">
      <p role="status" className={`min-w-0 flex-1 ${note}`}>
        {S.rowsShown(w.start + 1, w.end, w.total)}
      </p>
      <button type="button" className={smallButton} {...softDisabled(w.start === 0, w.previous)}>
        {S.previousRows}
      </button>
      <button type="button" className={smallButton} {...softDisabled(w.end >= w.total, w.next)}>
        {S.nextRows}
      </button>
    </div>
  );
}
