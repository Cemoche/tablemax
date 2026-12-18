import { ArrowDown, ArrowUp } from "lucide-react";
import { type KeyboardEvent, useId, useLayoutEffect, useRef, useState } from "react";
import { formatShortcut } from "../../lib/platform";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import { StatusText } from "../chrome/StatusText";
import { cutText, visibleName } from "../documents/fieldNames";

const S = strings.transfer.export;

const button =
  "rounded-md border border-pill-border bg-btn px-2.5 py-1 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-icon-dim aria-disabled:hover:bg-btn";
const move =
  "inline-flex h-5 w-6 shrink-0 items-center justify-center rounded-sm text-text-2 outline-none focus-visible:focus-ring-inset hover:bg-seg-sel hover:text-text aria-disabled:text-icon-dim aria-disabled:hover:bg-transparent";
const check = "accent-accent-control outline-none focus-visible:focus-ring";

export interface ColumnChoice {
  name: string;
  checked: boolean;
}

interface Props {
  /** The columns in the file's order, each checked or not. */
  value: ColumnChoice[];
  onChange: (value: ColumnChoice[]) => void;
}

/**
 * The exported columns: a check box per column, All / None, and the order of the file
 * (Alt+Up / Alt+Down on a box, or the row's arrows with the mouse). Column names are server
 * data: text, hidden characters written as escapes, cut with a tooltip.
 */
export function ColumnPicker({ value, onChange }: Props) {
  const listRef = useRef<HTMLUListElement>(null);
  const hintId = useId();
  // What a move says to a screen reader: the column's new place in the file.
  const [announcement, setAnnouncement] = useState("");
  // The column whose box keeps the focus after a keyboard move (its row is re-rendered).
  const refocus = useRef<string | null>(null);
  useLayoutEffect(() => {
    const name = refocus.current;
    if (name === null) return;
    refocus.current = null;
    const box = [...(listRef.current?.querySelectorAll<HTMLInputElement>("input[type=checkbox]") ?? [])].find(
      (el) => el.dataset.column === name,
    );
    box?.focus();
  });

  const setAll = (checked: boolean) => onChange(value.map((c) => ({ ...c, checked })));
  const toggle = (i: number) => onChange(value.map((c, j) => (j === i ? { ...c, checked: !c.checked } : c)));
  const moveBy = (i: number, by: -1 | 1) => {
    const j = i + by;
    if (j < 0 || j >= value.length) return;
    const next = [...value];
    [next[i], next[j]] = [next[j], next[i]];
    onChange(next);
    setAnnouncement(S.moved(cutText(visibleName(value[i].name), 200), j + 1, value.length));
  };
  const onKey = (i: number) => (e: KeyboardEvent<HTMLInputElement>) => {
    if (!e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
    e.preventDefault();
    refocus.current = value[i].name;
    moveBy(i, e.key === "ArrowUp" ? -1 : 1);
  };

  return (
    <fieldset className="flex min-w-0 flex-col gap-1">
      <legend className="mb-1 font-medium">{S.columns}</legend>
      <div className="flex items-center gap-2">
        <button type="button" className={button} onClick={() => setAll(true)}>
          {S.selectAll}
        </button>
        <button type="button" className={button} onClick={() => setAll(false)}>
          {S.selectNone}
        </button>
        <p id={hintId} className="text-text-2">
          {S.columnsHint(formatShortcut("Alt+ArrowUp"), formatShortcut("Alt+ArrowDown"))}
        </p>
        <StatusText text={announcement} srOnly />
      </div>
      <ul ref={listRef} aria-describedby={hintId} className="max-h-48 overflow-auto rounded-sm border border-border px-2 py-1">
        {value.map((c, i) => {
          const shown = cutText(visibleName(c.name), 200);
          const up = S.moveUp(shown);
          const down = S.moveDown(shown);
          return (
            <li key={c.name} className="flex min-w-0 items-center gap-2">
              <label className="flex min-w-0 flex-1 items-center gap-2">
                <input
                  type="checkbox"
                  className={check}
                  data-column={c.name}
                  checked={c.checked}
                  onChange={() => toggle(i)}
                  onKeyDown={onKey(i)}
                />
                <span className="truncate font-mono" {...tipIfCut(shown)}>
                  {shown}
                </span>
              </label>
              <button
                type="button"
                tabIndex={-1}
                aria-label={up}
                className={move}
                {...tip(up)}
                {...softDisabled(i === 0, () => moveBy(i, -1))}
              >
                <ArrowUp aria-hidden="true" size={14} />
              </button>
              <button
                type="button"
                tabIndex={-1}
                aria-label={down}
                className={move}
                {...tip(down)}
                {...softDisabled(i === value.length - 1, () => moveBy(i, 1))}
              >
                <ArrowDown aria-hidden="true" size={14} />
              </button>
            </li>
          );
        })}
      </ul>
    </fieldset>
  );
}
