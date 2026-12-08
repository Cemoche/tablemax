import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { KeyInfo, ObjectRef } from "../../lib/types";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useWorkspaces } from "../../stores/workspaces";
import { focusActiveTab } from "../workspace/focusActiveTab";
import { KeyDeleteDialog } from "./KeyDeleteDialog";
import { KeyHeader, ttlOf } from "./KeyHeader";
import { StringViewer } from "./StringViewer";
import { cutEscaped } from "./stringFormat";

const k = strings.keyTab;

type Load =
  | { s: "loading" }
  /** `at`: when the info arrived (the TTL counts from there); `version`: bumped by each load, the value follows. */
  | { s: "ready"; info: KeyInfo; at: number; version: number }
  | { s: "notFound" }
  | { s: "failed"; message: string };

const btn =
  "rounded-sm border border-border px-2 py-0.5 text-sm hover:bg-surface-2 outline-none focus-visible:focus-ring aria-disabled:opacity-40 aria-disabled:hover:bg-transparent";

interface Props {
  workspaceId: string;
  tabId: string;
  /** The key: `{ schema: "db3", name: <escaped key> }` (spec R3). The tab is this key's, byte for byte. */
  object: ObjectRef;
}

/**
 * The tab of a Redis key: its header (`keyInfo`, read when the tab opens and on each Refresh
 * or `tab.reload`), then its value: the string viewer, or "No viewer for this type yet" (the
 * collections come with Task 10). A key that is gone (expired, deleted, a restored tab)
 * shows "Key not found" and Refresh; nothing is retried on its own.
 *
 * Requests carry an id: the answer of an older request, of another key or of a closed tab
 * is dropped. The reads of the browser have no cancel on the server (spec R19: they are
 * bounded), so dropping the answer is the whole cancellation. The tab binds no key itself:
 * `tab.reload` is the toolbar's, which targets the active tab of the focused pane.
 */
export function KeyTab({ workspaceId, tabId, object }: Props) {
  const key = JSON.stringify([workspaceId, object.schema, object.name]);
  const [state, setState] = useState<{ key: string; load: Load }>({ key, load: { s: "loading" } });
  const [refreshing, setRefreshing] = useState(true);
  const [tick, setTick] = useState(0);
  const [deleting, setDeleting] = useState(false);
  const seq = useRef(0);
  const versions = useRef(0);
  const target = useRef({ workspaceId, object });
  target.current = { workspaceId, object };
  const workspace = useWorkspaces((s) => s.workspaces.find((w) => w.id === workspaceId));
  const root = useRef<HTMLDivElement>(null);
  /** The focus was in the tab's content before the last render replaced it. */
  const hadFocus = useRef(false);

  useEffect(() => {
    const mine = ++seq.current;
    const at = target.current;
    setRefreshing(true);
    const settle = (load: Load) => {
      // Tab closed, another key, or a newer reload: this answer is no longer wanted.
      if (mine !== seq.current) return;
      hadFocus.current = !!root.current?.contains(document.activeElement);
      setRefreshing(false);
      setState({ key, load });
    };
    ipc.keyInfo(at.workspaceId, at.object).then(
      (info) =>
        // PTTL's -2 through the wire: the key is gone.
        settle(
          ttlOf(info.ttlMs).t === "gone"
            ? { s: "notFound" }
            : { s: "ready", info, at: Date.now(), version: ++versions.current },
        ),
      (e: unknown) => {
        const err = toAppError(e);
        settle(err.kind === "notFound" ? { s: "notFound" } : { s: "failed", message: err.message });
      },
    );
    return () => {
      seq.current++;
    };
  }, [key, tick]);

  const reload = useCallback(() => setTick((n) => n + 1), []);
  // The toolbar's Reload and Alt+R (tab.reload) ask through the chrome store, as for a table tab.
  useOnRequest(useChrome((s) => s.reloads[tabId] ?? 0), reload);

  // Another key's header is never shown under this one, even for a frame.
  const load: Load = state.key === key ? state.load : { s: "loading" };

  // The control that had the focus went with the state it belonged to (Refresh in the
  // header, then "Key not found"): the focus stays in the tab, on what replaced it.
  useEffect(() => {
    if (!hadFocus.current) return;
    hadFocus.current = false;
    const at = document.activeElement;
    if (at && at !== document.body) return;
    const refreshButton = root.current?.querySelector<HTMLElement>("[data-key-refresh]");
    if (refreshButton) refreshButton.focus();
    else focusActiveTab();
  }, [load.s]);

  const refresh = (
    <button
      type="button"
      data-key-refresh=""
      {...tip(refreshing ? k.refreshing : null)}
      {...softDisabled(refreshing, reload)}
      className={btn}
    >
      {k.refresh}
    </button>
  );

  return (
    <div ref={root} aria-busy={refreshing} className="flex h-full min-h-0 flex-col">
      {load.s === "loading" && (
        <p role="status" className="p-5 text-text-2">
          {k.loading}
        </p>
      )}
      {load.s === "notFound" && (
        <div className="flex flex-col items-start gap-2 p-5">
          <p role="status" className="font-semibold">
            {k.notFound}
          </p>
          <p className="max-w-full truncate font-mono text-text-2">{cutEscaped(object.name, 256)}</p>
          <p className="text-text-2">{k.notFoundHint}</p>
          {refresh}
        </div>
      )}
      {load.s === "failed" && (
        <div className="flex flex-col items-start gap-2 p-5">
          <p role="alert" className="text-danger-text">
            {k.loadFailed(load.message)}
          </p>
          {refresh}
        </div>
      )}
      {load.s === "ready" && (
        <>
          <KeyHeader
            name={object.name}
            info={load.info}
            loadedAt={load.at}
            refreshing={refreshing}
            onRefresh={reload}
            onDelete={() => setDeleting(true)}
            onExpired={reload}
          />
          <div className="min-h-0 flex-1">
            {load.info.kind === "string" ? (
              <StringViewer workspaceId={workspaceId} object={object} version={load.version} />
            ) : (
              <p role="status" className="p-5 text-text-2">
                {k.noViewer}
              </p>
            )}
          </div>
        </>
      )}
      {deleting && workspace && (
        <KeyDeleteDialog
          workspace={workspace}
          object={object}
          onCancel={() => setDeleting(false)}
          onDone={() => {
            // The tab is closing with its Delete… button: the focus goes to what the pane shows next.
            setDeleting(false);
            focusActiveTab();
          }}
        />
      )}
    </div>
  );
}
