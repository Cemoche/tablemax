import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import type { KeyEntry } from "../../lib/types";
import { useKeyBrowser } from "../../stores/keyBrowser";

const NO_KEYS: KeyEntry[] = [];
/**
 * While Load all runs, the keys the tree shows are brought up to date this often at most:
 * a page then costs its own keys, and the tree is rebuilt a few times, not once per page.
 */
export const TREE_REFRESH_MS = 500;

/**
 * The keys of database `schema` of a key-value workspace, loaded page by page with SCAN
 * (`ipc.keysScan`, one bounded step per call; never KEYS). The keys live in `useKeyBrowser`
 * (they survive the sidebar being hidden); this hook drives the loading while it is mounted:
 *
 * - the first page when the database is first shown, then `loadMore` (one page) or `loadAll`
 *   (page after page to the end of the scan, `KEY_CAP` keys, `stop` or an error). During
 *   `loadAll`, `loaded` follows every page; `keys` (what the tree shows) every
 *   `TREE_REFRESH_MS` at most, and at the end;
 * - another search, type or database, and `refresh`, start from zero;
 * - a page in flight is not waited for when the scan changes, `stop` is called, the hook
 *   unmounts (sidebar hidden, workspace closed or disconnected) or the database changes: its
 *   answer is dropped (request id here, scan id in the store), and nothing is asked after it.
 */
export function useKeyScan(workspaceId: string, schema: string | null) {
  const scan = useKeyBrowser((s) => {
    const have = s.scans[workspaceId];
    return have && have.schema === schema ? have : null;
  });
  const keyspace = useKeyBrowser((s) => s.keyspaces[workspaceId] ?? null);
  const [loading, setLoading] = useState(false);
  const [loadingAll, setLoadingAll] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [keyspaceError, setKeyspaceError] = useState<string | null>(null);
  /** Bumped to disown the page in flight and end its chain. */
  const request = useRef(0);
  const keyspaceRequest = useRef(0);

  const idle = useCallback(() => {
    request.current++;
    setLoading(false);
    setLoadingAll(false);
    // What Load all had loaded and not yet shown.
    useKeyBrowser.getState().flush(workspaceId);
  }, [workspaceId]);

  const run = useCallback(
    async (all: boolean) => {
      if (schema === null) return;
      const mine = ++request.current;
      setLoading(true);
      setLoadingAll(all);
      setError(null);
      let shown = Date.now();
      try {
        for (;;) {
          const now = useKeyBrowser.getState().scans[workspaceId];
          if (!now || now.schema !== schema || now.done || now.capped) break;
          const page = await ipc.keysScan(workspaceId, schema, {
            cursor: now.cursor,
            search: now.search,
            kind: now.kind,
          });
          // Stopped, replaced, unmounted: a late page is dropped, and so is one of another scan.
          if (request.current !== mine) return;
          const show = !all || Date.now() - shown >= TREE_REFRESH_MS;
          if (!useKeyBrowser.getState().addPage(workspaceId, now.scanId, page, show)) break;
          if (!all) break;
          if (show) shown = Date.now();
        }
      } catch (e) {
        if (request.current !== mine) return;
        setError(toAppError(e).message);
      }
      if (request.current !== mine) return;
      useKeyBrowser.getState().flush(workspaceId);
      setLoading(false);
      setLoadingAll(false);
    },
    [workspaceId, schema],
  );

  const loadKeyspace = useCallback(async () => {
    const mine = ++keyspaceRequest.current;
    try {
      const list = await ipc.keyspaceList(workspaceId);
      if (keyspaceRequest.current !== mine) return;
      useKeyBrowser.getState().setKeyspace(workspaceId, list);
      setKeyspaceError(null);
    } catch (e) {
      if (keyspaceRequest.current === mine) setKeyspaceError(toAppError(e).message);
    }
  }, [workspaceId]);

  // The database counts: once per workspace shown, and at each refresh.
  useEffect(() => {
    void loadKeyspace();
    return () => {
      keyspaceRequest.current++;
    };
  }, [loadKeyspace]);

  // A database shown: its first page, unless its keys are already there (the sidebar was
  // hidden and shown again). Hidden or another database: the page in flight is disowned.
  useEffect(() => {
    if (schema === null) return;
    const store = useKeyBrowser.getState();
    const have = store.scans[workspaceId];
    if (!have || have.schema !== schema) store.begin(workspaceId, schema);
    const now = useKeyBrowser.getState().scans[workspaceId];
    if (now && now.cursor === "0" && !now.done) void run(false);
    return idle;
  }, [workspaceId, schema, run, idle]);

  /** Starts over with `filter` (the current one when absent) and loads the first page. */
  const restart = useCallback(
    (filter?: { search: string; kind: string | null }) => {
      if (schema === null) return;
      useKeyBrowser.getState().begin(workspaceId, schema, filter);
      void run(false);
    },
    [workspaceId, schema, run],
  );

  const search = scan?.search ?? "";
  const kind = scan?.kind ?? null;
  const keys = scan?.keys ?? NO_KEYS;
  const more = scan !== null && !scan.done && !scan.capped;
  const total = schema === null ? null : (keyspace?.find((db) => db.schema === schema)?.keys ?? null);

  return {
    /** The keys to show, sorted by name; a new array whenever they change (see `TREE_REFRESH_MS`). */
    keys,
    /** Keys loaded so far (during `loadAll`, some are not in `keys` yet). */
    loaded: scan?.loaded ?? 0,
    /** Keys of the database (DBSIZE), whatever the filter; null while unknown. */
    total,
    /** The databases with their key counts; null until loaded. */
    keyspace,
    loading,
    /** `loadAll` is running. */
    loadingAll,
    done: scan?.done ?? false,
    /** `KEY_CAP` keys are held and the scan had more. */
    capped: scan?.capped ?? false,
    error,
    keyspaceError,
    loadMore: () => {
      if (more && !loading) void run(false);
    },
    loadAll: () => {
      if (more && !loadingAll) void run(true);
    },
    refresh: () => {
      void loadKeyspace();
      restart();
    },
    /** Ends `loadAll` (and disowns the page in flight). */
    stop: idle,
    search,
    setSearch: (text: string) => {
      if (text !== search) restart({ search: text, kind });
    },
    kind,
    setKind: (next: string | null) => {
      if (next !== kind) restart({ search, kind: next });
    },
  };
}
