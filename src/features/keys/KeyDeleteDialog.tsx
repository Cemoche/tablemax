import { useEffect, useId, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { safeModeBannerText } from "../../lib/safeMode";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { ObjectRef } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { usePendingChanges } from "../../stores/pendingChanges";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { tagDotClass } from "../chrome/swatch";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { keyLabel, visibleText } from "./keyLabel";
import { quoteArg } from "./stringFormat";

const d = strings.keyTab.delete;

/**
 * The longest key name (UTF-16 units) written whole in the dialog, with its exact command; a
 * longer one (a key may be megabytes long) is shown by its label.
 */
export const DELETE_NAME_SHOWN = 4096;

const btnBase =
  "rounded-sm px-3 py-1 outline-none focus-visible:focus-ring aria-disabled:opacity-40";

/** The key and the command: a long one scrolls in its box, which the keyboard reaches. */
const box =
  "max-h-24 overflow-auto rounded-sm bg-bg px-2 py-1 font-mono text-sm break-all whitespace-pre-wrap outline-none focus-visible:focus-ring-inset";

interface Props {
  workspace: Workspace;
  /** The key to delete: `{ schema: "db3", name: <escaped key> }`, its exact bytes. */
  object: ObjectRef;
  /** The key is deleted (`existed` false: it was already gone) and its tab closed. */
  onDone: (existed: boolean) => void;
  onCancel: () => void;
}

/**
 * The confirmation of a key delete (spec "Supprimer une clé"), always shown before
 * `keyDelete` is sent: it names the connection, its tag and the database, shows the exact
 * command (`UNLINK <key as redis-cli takes it>`) and, on a protected connection, the safe
 * mode. Cancel has the focus; Escape cancels. The delete is sent once: while it runs both
 * buttons are off (with the reason) and Escape does nothing. Done, the key's tab closes.
 */
export function KeyDeleteDialog({ workspace, object, onDone, onCancel }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const env = useLiveEnv(workspace);
  const titleId = useId();
  const targetId = useId();
  const modeId = useId();
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Set at the click, before the state: a second click in the same tick sends nothing. */
  const sent = useRef(false);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  const onCancelRef = useRef(onCancel);
  onCancelRef.current = onCancel;
  useEffect(() => {
    // On the document, stopped there, so Escape cancels even when the focus fell to the body
    // and no window listener sees it (as ConfirmRunDialog).
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat && !sent.current) onCancelRef.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  /** The table tabs showing this key (`schema`, `name`: its exact bytes), in either pane. */
  const keyTabs = () => {
    const tabs = useWorkspaces.getState().workspaces.find((w) => w.id === workspace.id)?.tabs ?? [];
    return tabs.filter((t) => t.kind === "table" && t.object.schema === object.schema && t.object.name === object.name);
  };
  const dirtyTabs = () => keyTabs().filter((t) => usePendingChanges.getState().count(t.id) > 0);
  /** Tabs of the key with pending changes: asked about BEFORE the delete is sent (#812). */
  const [asking, setAsking] = useState<{ tabs: number; changes: number } | null>(null);

  const confirm = () => {
    if (sent.current) return;
    if (asking === null) {
      const dirty = dirtyTabs();
      if (dirty.length > 0) {
        const { count } = usePendingChanges.getState();
        setAsking({ tabs: dirty.length, changes: dirty.reduce((n, t) => n + count(t.id), 0) });
        return;
      }
    } else {
      // Discard chosen: those tabs close now, with their changes; Cancel never reaches here.
      const ids = dirtyTabs().map((t) => t.id);
      for (const id of ids) usePendingChanges.getState().drop(id);
      useWorkspaces.getState().closeTabs(workspace.id, ids);
    }
    sent.current = true;
    setRunning(true);
    setError(null);
    // The tab's key as it was opened: the exact bytes, whatever the name looks like.
    const target = { schema: object.schema, name: object.name };
    ipc.keyDelete(workspace.id, target, true).then(
      (existed) => {
        // Gone either way: its tab, in whichever pane, has nothing left to show.
        // The tabs with pending changes were asked about before the delete (#812): what is
        // left of the key's tabs is clean, or a tab that began editing meanwhile (asked once).
        useWorkspaces.getState().closeTabs(workspace.id, keyTabs().map((t) => t.id));
        onDone(existed);
      },
      (e: unknown) => {
        sent.current = false;
        if (!live.current) return;
        setRunning(false);
        setError(toAppError(e).message);
      },
    );
  };

  // As drawn: a character that hides or reorders text is written as its bytes (`visibleText`),
  // which the command keeps byte for byte ("\xe2\x80\xae" between quotes is that character).
  // A name too long for the dialog is shown by its label (start, length, fingerprint), and
  // so is its command: never a command quoted from half a name.
  const whole = object.name.length > DELETE_NAME_SHOWN ? null : visibleText(object.name);
  const cut = whole === null;
  const shown = whole ?? keyLabel(object.name);
  const command = d.unlink(whole === null ? shown : quoteArg(whole));
  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={env.mode !== "off" ? `${targetId} ${modeId}` : targetId}
        aria-busy={running}
        className="flex max-h-[80vh] w-[32rem] max-w-[90vw] flex-col gap-2 rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 id={titleId} className="flex items-center gap-2 text-lg font-semibold">
          <span aria-hidden className={`size-2 rounded-full ${tagDotClass(env.envTag)}`} />
          {d.title}
        </h2>
        <p id={targetId} className="text-muted">{d.target(workspace.name, env.envTag.toUpperCase(), object.schema ?? "")}</p>
        {env.mode !== "off" && (
          <p id={modeId} className="rounded-sm border-l-4 border-warning bg-warning/15 px-2 py-1">
            {strings.safety.bannerMode(safeModeBannerText(env.mode))}
          </p>
        )}
        <div className="flex min-h-0 flex-col gap-1">
          <span className="text-muted">{d.key}</span>
          <pre tabIndex={0} aria-label={d.key} className={box}>
            {shown}
          </pre>
          <span className="text-muted">{d.command}</span>
          <pre tabIndex={0} aria-label={d.command} className={box}>
            {command}
          </pre>
          {cut && <p className="text-muted">{d.nameCut(object.name.length)}</p>}
        </div>
        <p className="text-muted">{d.irreversible}</p>
        {asking !== null && (
          <p role="alert" className="rounded-sm border-l-4 border-warning bg-warning/15 px-2 py-1">
            {d.discardAsk(shown, asking.tabs, asking.changes)}
          </p>
        )}
        <p role="status" className="text-muted">
          {running ? d.running : ""}
        </p>
        {error !== null && (
          <p role="alert" className="text-danger-text">
            {d.failed(error)}
          </p>
        )}
        <div className="flex justify-end gap-2">
          <button
            type="button"
            autoFocus
            {...tip(running ? d.running : null)}
            {...softDisabled(running, onCancel)}
            className={`${btnBase} border border-border hover:bg-surface-2 aria-disabled:hover:bg-transparent`}
          >
            {d.cancel}
          </button>
          <button
            type="button"
            {...tip(running ? d.running : null)}
            {...softDisabled(running, confirm)}
            className={`${btnBase} bg-danger-strong text-danger-contrast`}
          >
            {asking === null ? d.confirm : d.discardConfirm}
          </button>
        </div>
      </div>
    </div>
  );
}
