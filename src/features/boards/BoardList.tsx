import { Copy, Pencil, Plus, Trash2 } from "lucide-react";
import { type KeyboardEvent, useCallback, useEffect, useId, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { moveMenuFocus } from "../../lib/menuFocus";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { Board, BoardSummary } from "../../lib/types";
import { ConfirmDialog } from "../workspace/ConfirmDialog";
import { BOARD_VERSION, MAX_NAME_CHARS } from "./limits";
import { inUnfocusedPane } from "../workspace/focusActiveTab";
import { MAX_BOARDS_LISTED, listedRows, loadBoard, readBoard, readSummaries, summaryOf } from "./boardRead";

const S = strings.boards;
const iconButton =
  "flex size-6 shrink-0 items-center justify-center rounded-md text-icon outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-icon-dim aria-disabled:hover:bg-transparent";

/** A board's name as the list and its messages show it. */
export const shownName = (board: Pick<BoardSummary, "name">) => board.name || S.unnamed;

/** The first of `candidate(1)`, `candidate(2)`… that no board of `taken` has. */
function freeName(taken: readonly BoardSummary[], candidate: (n: number) => string): string {
  const names = new Set(taken.map((b) => b.name));
  for (let n = 1; ; n++) {
    const name = candidate(n);
    if (!names.has(name)) return name;
  }
}

/** "<name> copy", "<name> copy 2"…: the name is cut so the whole fits a board name. */
function copyNameOf(name: string, taken: readonly BoardSummary[]): string {
  return freeName(taken, (n) => {
    const room = MAX_NAME_CHARS - [...S.copyName("", n)].length;
    return S.copyName([...name].slice(0, Math.max(1, room)).join("").trim(), n);
  });
}

interface Props {
  connectionId: string;
  /** The board the tab shows. */
  selectedId: string | null;
  /**
   * The board to show: one picked (a click, Enter), one just made, the one after a deleted
   * board (null when none is left), or the board shown again once it was renamed here.
   */
  onSelect: (board: BoardSummary | null) => void;
  /** Each time the list was read: its boards, or null when it could not be. */
  onBoards?: (boards: BoardSummary[] | null) => void;
  /** The list is read again when this changes (the board shown was saved). */
  reloadKey?: unknown;
  /**
   * The list as its tab last read it: shown at once, and not read again at mount (only when
   * `reloadKey` changes, or by a change made here). None: the list is read at mount.
   */
  initialBoards?: BoardSummary[] | null;
}

/**
 * The boards of a connection, by name: a listbox (↑ / ↓, Home / End move, Enter or Space
 * shows the board, F2 renames it in place, Delete asks to delete it) under its actions (New
 * Board, and Rename, Duplicate, Delete for the board shown). Every change is saved at once
 * and announced; nothing here runs a query.
 */
export function BoardList({ connectionId, selectedId, onSelect, onBoards, reloadKey, initialBoards = null }: Props) {
  const [boards, setBoards] = useState<BoardSummary[] | null>(initialBoards);
  /** The `reloadKey` the list shown was read for (none: it is to read). */
  const readFor = useRef<{ key: unknown } | null>(initialBoards ? { key: reloadKey } : null);
  const [loadError, setLoadError] = useState<string | null>(null);
  /** The last change, announced (`role="status"`), and the last failure (`role="alert"`). */
  const [said, setSaid] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<BoardSummary | null>(null);
  /** The option that is the list's Tab stop (the one last focused; else the board shown). */
  const [stop, setStop] = useState<string | null>(null);
  /** A change is being saved: another one is not started. */
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const listRef = useRef<HTMLUListElement>(null);
  const requests = useRef(0);
  /** The read asked last: one that it overtook hands back its list instead of its own. */
  const latest = useRef<Promise<BoardSummary[] | null> | null>(null);
  /** The option to focus once it is rendered (after a rename or a delete from the keyboard). */
  const focusNext = useRef<string | null>(null);
  /** False once unmounted: a change that ends later tells the tab nothing. */
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const callbacks = useRef({ onSelect, onBoards });
  callbacks.current = { onSelect, onBoards };
  const select = (board: BoardSummary | null) => {
    if (alive.current) callbacks.current.onSelect(board);
  };

  /**
   * Reads the list: its boards, or null when it could not be read (the list then says why).
   * A read overtaken by a newer one changes nothing itself and answers with the newer read's
   * list: being overtaken is not a failure (null only once the list is unmounted).
   */
  const load = useCallback((): Promise<BoardSummary[] | null> => {
    const request = ++requests.current;
    const read = (async (): Promise<BoardSummary[] | null> => {
      try {
        const list = readSummaries(await ipc.boardsList(connectionId));
        if (request !== requests.current) return latest.current;
        setBoards(list);
        setLoadError(null);
        callbacks.current.onBoards?.(list);
        return list;
      } catch (e) {
        if (request !== requests.current) return latest.current;
        setBoards(null);
        setLoadError(toAppError(e).message);
        callbacks.current.onBoards?.(null);
        return null;
      }
    })();
    latest.current = read;
    return read;
  }, [connectionId]);

  useEffect(() => {
    // The list its tab handed over stands for the read of this key.
    if (readFor.current && Object.is(readFor.current.key, reloadKey)) return;
    readFor.current = null;
    void load();
    return () => {
      // Overtaken by the read of the next run of this effect, if any (none: unmounted).
      requests.current++;
      latest.current = null;
    };
  }, [load, reloadKey]);

  useEffect(() => {
    const id = focusNext.current;
    if (id === null) return;
    const option = [...(listRef.current?.querySelectorAll<HTMLElement>("[role='option']") ?? [])].find(
      (el) => el.dataset.boardId === id,
    );
    if (!option) return;
    focusNext.current = null;
    // Only a focus the list lost (its row or its field went away) comes back: never one the
    // user took elsewhere meanwhile, nor into the pane that is not the focused one.
    const active = document.activeElement;
    const lost = !active || active === document.body || listRef.current?.contains(active);
    if (lost && !inUnfocusedPane(option)) option.focus();
  });

  /** One change of the list at a time; its failure is said, never thrown. */
  const run = async (change: () => Promise<void>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    try {
      await change();
    } catch (e) {
      setError(S.actionFailed(toAppError(e).message));
      // What the store holds now is the truth.
      await load();
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  /** Saves a board that is not stored yet and shows it. */
  const add = async (board: Board, done: (name: string) => string) => {
    const outcome = await ipc.boardSave(board);
    const id = outcome?.v?.id;
    const saved = typeof id === "string" ? readBoard(outcome.v, connectionId, id) : "unreadable";
    if (typeof saved === "string") throw { kind: "invalid", message: S.unreadable };
    // The list first: the tab only shows a board its list holds. The board is there whatever
    // the read gives (a list that could not be read says so itself).
    const list = await load();
    const made = list?.find((b) => b.id === saved.id) ?? summaryOf(saved);
    setSaid(done(shownName(made)));
    setStop(made.id);
    select(made);
  };

  const create = () =>
    run(async () => {
      // On the list as the store has it now (another workspace may have added boards); a
      // list that cannot be read says so itself, and nothing is created blind.
      const list = await load();
      if (!list) return;
      const name = freeName(list, S.defaultName);
      await add({ id: "", connectionId, name, version: BOARD_VERSION, locked: false, widgets: [], updatedAt: 0 }, S.created);
    });

  const duplicate = (source: BoardSummary) =>
    run(async () => {
      const board = await loadBoard(connectionId, source.id);
      const list = await load();
      if (!list) return;
      const widgets = board.widgets.map((w) => ({ ...w, id: crypto.randomUUID() }));
      await add({ ...board, id: "", name: copyNameOf(board.name || S.unnamed, list), widgets, updatedAt: 0 }, S.duplicated);
    });

  const rename = (target: BoardSummary, name: string) =>
    run(async () => {
      const board = await loadBoard(connectionId, target.id);
      const outcome = await ipc.boardSave({ ...board, name });
      const stored = readBoard(outcome?.v, connectionId, target.id);
      const list = await load();
      // The board as the store has it now, even when the list could not be read again.
      const now = list?.find((b) => b.id === target.id) ?? (typeof stored === "string" ? undefined : summaryOf(stored));
      // Saved elsewhere since it was read: the stored board stays as it is, and it is said.
      setSaid(outcome?.t === "changed" ? S.changedElsewhere : S.renamed(now ? shownName(now) : name));
      // The board shown is read again by its tab (its name, its `updatedAt`).
      if (now && target.id === selectedId) select(now);
    });

  const remove = (target: BoardSummary) =>
    run(async () => {
      const before = boards ?? [];
      const at = before.findIndex((b) => b.id === target.id);
      await ipc.boardDelete(target.id);
      // The board after it takes its place (the one before it, for the last). The tab is
      // told before the list is read again: it never holds a board its list has not.
      const neighbour = before[at + 1] ?? before[at - 1] ?? null;
      if (target.id === selectedId) select(neighbour);
      // A row deleted from the keyboard leaves the focus on its neighbour.
      if (listRef.current?.contains(document.activeElement)) focusNext.current = neighbour?.id ?? null;
      setStop(neighbour?.id ?? null);
      setSaid(S.deleted(shownName(target)));
      await load();
    });

  // Uniqueness and lookups are on every board; only the rows drawn are cut.
  const { rows: list, cut } = listedRows(boards ?? [], selectedId);
  const selected = list.find((b) => b.id === selectedId) ?? null;
  const tabStop = list.find((b) => b.id === stop) ?? selected ?? list[0] ?? null;
  const options = () => [...(listRef.current?.querySelectorAll<HTMLElement>("[role='option']") ?? [])];

  const onOptionKeyDown = (e: KeyboardEvent<HTMLLIElement>, board: BoardSummary) => {
    if (e.target !== e.currentTarget) return;
    if (moveMenuFocus(e, options())) {
      e.preventDefault();
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      onSelect(board);
    } else if (e.key === "F2") {
      e.preventDefault();
      if (!busyRef.current) setRenaming(board.id);
    } else if (e.key === "Delete") {
      e.preventDefault();
      if (!busyRef.current) setDeleting(board);
    }
  };

  const off = selected === null || busy;
  const hint = (label: string) => tip(selected === null ? S.selectFirst : label);

  return (
    <section aria-label={S.listLabel} className="flex h-full min-h-0 w-56 max-w-[45%] shrink-0 flex-col border-r border-sep bg-side">
      <div className="flex h-8 shrink-0 items-center gap-0.5 border-b border-sep px-1.5">
        <button
          type="button"
          {...softDisabled(busy, () => void create())}
          className="flex h-6 min-w-0 items-center gap-1 rounded-md px-1.5 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-text-2 aria-disabled:hover:bg-transparent"
        >
          <Plus aria-hidden="true" size={14} className="shrink-0" />
          <span className="truncate">{S.newBoard}</span>
        </button>
        <span className="flex-1" />
        <button
          type="button"
          aria-label={S.rename}
          {...hint(S.rename)}
          {...softDisabled(off, () => selected && setRenaming(selected.id))}
          className={iconButton}
        >
          <Pencil aria-hidden="true" size={14} />
        </button>
        <button
          type="button"
          aria-label={S.duplicate}
          {...hint(S.duplicate)}
          {...softDisabled(off, () => selected && void duplicate(selected))}
          className={iconButton}
        >
          <Copy aria-hidden="true" size={14} />
        </button>
        <button
          type="button"
          aria-label={S.delete}
          {...hint(S.delete)}
          {...softDisabled(off, () => selected && setDeleting(selected))}
          className={iconButton}
        >
          <Trash2 aria-hidden="true" size={14} />
        </button>
      </div>
      {/* Always there, so a message that arrives is announced. */}
      <p role="status" className="sr-only">
        {said}
      </p>
      {error && (
        <p role="alert" className="shrink-0 px-2.5 py-1 text-danger-text">
          {error}
        </p>
      )}
      <div className="min-h-0 flex-1 overflow-y-auto px-1.5 py-1">
        {boards === null && loadError === null && <p className="px-1.5 py-1 text-text-2">{S.loading}</p>}
        {loadError !== null && (
          <div className="flex flex-col items-start gap-1.5 px-1.5 py-1">
            <p role="alert" className="text-danger-text">
              {S.listFailed(loadError)}
            </p>
            <button
              type="button"
              onClick={() => void load()}
              className="rounded-sm border border-border px-2 py-0.5 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring"
            >
              {S.retry}
            </button>
          </div>
        )}
        {boards !== null && list.length === 0 && <p className="px-1.5 py-1 text-text-2">{S.empty}</p>}
        {list.length > 0 && (
          <ul ref={listRef} role="listbox" aria-label={S.listboxLabel}>
            {list.map((b) =>
              renaming === b.id ? (
                <li key={b.id} role="presentation">
                  <RenameField
                    board={b}
                    others={(boards ?? []).filter((x) => x.id !== b.id)}
                    onDone={(name, byKey) => {
                      setRenaming(null);
                      // Leaving the field by a press elsewhere lets the focus go there.
                      if (byKey) focusNext.current = b.id;
                      if (name !== null) void rename(b, name);
                    }}
                  />
                </li>
              ) : (
                <li
                  key={b.id}
                  role="option"
                  data-board-id={b.id}
                  aria-label={S.rowLabel(shownName(b), S.widgetCount(b.widgetCount))}
                  aria-selected={b.id === selectedId}
                  tabIndex={b.id === tabStop?.id ? 0 : -1}
                  onFocus={() => setStop(b.id)}
                  onClick={() => onSelect(b)}
                  onDoubleClick={() => !busyRef.current && setRenaming(b.id)}
                  onKeyDown={(e) => onOptionKeyDown(e, b)}
                  className={`group flex h-6 cursor-default items-center gap-2 rounded-md px-1.5 text-text outline-none focus-visible:focus-ring-inset ${
                    b.id === selectedId ? "bg-sel" : "hover:bg-seg-sel"
                  }`}
                >
                  {/* A stored name is shown as text, on one line: cut, whole in its tooltip. */}
                  <span {...tipIfCut(shownName(b))} className="min-w-0 flex-1 truncate">
                    {shownName(b)}
                  </span>
                  {/* --text-2 reads 4.5:1 on the list's background only: on the selected and
                      on the hovered row the count is in --text (tokens.test.ts). */}
                  <span className={`shrink-0 text-xs ${b.id === selectedId ? "text-text" : "text-text-2 group-hover:text-text"}`}>
                    {S.widgetCount(b.widgetCount)}
                  </span>
                </li>
              ),
            )}
          </ul>
        )}
        {cut && (
          <p role="status" className="px-1.5 py-1 text-text-2">
            {S.listCut(MAX_BOARDS_LISTED)}
          </p>
        )}
      </div>
      {deleting && (
        <ConfirmDialog
          title={S.deleteTitle}
          message={S.deleteBody(shownName(deleting), deleting.widgetCount)}
          confirmLabel={S.deleteConfirm}
          cancelLabel={S.cancel}
          onConfirm={() => {
            const target = deleting;
            setDeleting(null);
            void remove(target);
          }}
          onCancel={() => setDeleting(null)}
          // The row that asked is gone once deleted: the list keeps the focus.
          fallbackFocus={() => listRef.current?.querySelector<HTMLElement>("[role='option'][tabindex='0']")}
        />
      )}
    </section>
  );
}

/**
 * A board's name while it is renamed in the list: Enter (or leaving the field) keeps a name
 * that is not empty and that no other board has, Escape cancels. A name refused stays in the
 * field with its reason.
 */
function RenameField({
  board,
  others,
  onDone,
}: {
  board: BoardSummary;
  others: readonly BoardSummary[];
  /** `name`: the new name, null to keep the old one. `byKey`: ended by Enter or Escape. */
  onDone: (name: string | null, byKey: boolean) => void;
}) {
  const [value, setValue] = useState(board.name);
  const [problem, setProblem] = useState<string | null>(null);
  const done = useRef(false);
  const errorId = useId();
  const finish = (name: string | null, byKey: boolean) => {
    if (done.current) return;
    done.current = true;
    onDone(name, byKey);
  };
  /** The name to save, null for the same name, or the reason it is refused. */
  const check = (): { name: string | null } | { problem: string } => {
    const name = value.trim();
    if (name === "") return { problem: S.nameEmpty };
    if (name === board.name) return { name: null };
    if (others.some((b) => b.name === name)) return { problem: S.nameTaken(name) };
    return { name };
  };
  return (
    <>
      <input
        aria-label={S.renameLabel}
        aria-invalid={problem !== null}
        aria-describedby={problem !== null ? errorId : undefined}
        value={value}
        maxLength={MAX_NAME_CHARS}
        autoFocus
        onFocus={(e) => e.currentTarget.select()}
        onChange={(e) => {
          setValue(e.target.value);
          setProblem(null);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            const result = check();
            if ("problem" in result) setProblem(result.problem);
            else finish(result.name, true);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            finish(null, true);
          }
        }}
        onBlur={() => {
          const result = check();
          finish("problem" in result ? null : result.name, false);
        }}
        className="h-6 w-full min-w-0 rounded-md bg-search px-1.5 text-text outline-none focus-visible:focus-ring-inset"
      />
      {problem !== null && (
        <p id={errorId} role="alert" className="px-1.5 py-0.5 text-xs text-danger-text">
          {problem}
        </p>
      )}
    </>
  );
}
