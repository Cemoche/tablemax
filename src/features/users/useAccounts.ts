import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AccountRef, AppError } from "../../lib/types";
import {
  type AccountDetailRead,
  type AccountListRead,
  readAccountDetail,
  readAccountList,
  sameAccount,
} from "./accountRows";

const unreadable = (): AppError => ({ kind: "invalid", message: strings.users.unreadable });

/** One mount of the hook: what its answers are checked against. */
interface Run {
  /** False once unmounted: nothing that answers later is applied. */
  live: boolean;
  /** The last list request; an answer to an older one is dropped. */
  listRequest: number;
  /** The last selection; a detail asked for an older one is dropped. */
  detailRequest: number;
  selected: AccountRef | null;
  /** The account whose detail is to be asked next (the last one selected). */
  wanted: AccountRef | null;
  /** A detail request is with the backend: the next one waits for its answer. */
  asking: boolean;
}

interface State {
  list: AccountListRead | null;
  loading: boolean;
  error: AppError | null;
  selected: AccountRef | null;
  detail: AccountDetailRead | null;
  detailLoading: boolean;
  detailError: AppError | null;
}

const EMPTY: State = {
  list: null,
  loading: true,
  error: null,
  selected: null,
  detail: null,
  detailLoading: false,
  detailError: null,
};

/**
 * The accounts of a workspace's server and the detail of the selected one, read through
 * `usersList` / `userDetail` (the workspace's browse connection). Read only.
 *
 * - The list is read when the hook mounts; the first account shown by default (not a system
 *   one) is selected, and its detail read. `reload` reads the list again and keeps the
 *   selection while that account is still listed.
 * - `select` shows an account at once and reads its detail. One detail request at a time:
 *   the calls share one connection and cannot be interrupted on the server, so while one is
 *   out only the last selection waits behind it (holding an arrow key asks for two details,
 *   not one per row). An answer for anything but the current selection is dropped.
 * - The list and the detail each have their own pending state and error: a detail that
 *   cannot be read leaves the list as it is, and `retryDetail` asks for it again.
 * - Unmounting abandons the requests in flight: whatever they answer is ignored. (There is
 *   no backend command to stop a browse read; they are short catalog reads.)
 * - Answers are read field by field (`readAccountList`, `readAccountDetail`): one that is
 *   not what was asked is an error, never shown.
 */
export function useAccounts(workspaceId: string) {
  const [state, setState] = useState<State>(EMPTY);
  const runRef = useRef<Run | null>(null);

  /** Sends the detail request that is wanted, unless one is out; called again when that one answers. */
  const pump = useCallback(
    (run: Run) => {
      if (!run.live || run.asking || !run.wanted) return;
      const asked = run.wanted;
      const request = run.detailRequest;
      run.wanted = null;
      run.asking = true;
      const current = () => run.live && request === run.detailRequest;
      // Only the two parts of the identity go back to the backend.
      void ipc
        .userDetail(workspaceId, { name: asked.name, host: asked.host })
        .then(
          (raw) => {
            if (!current()) return;
            const detail = readAccountDetail(raw, asked);
            setState((s) =>
              detail
                ? { ...s, detail, detailLoading: false, detailError: null }
                : { ...s, detail: null, detailLoading: false, detailError: unreadable() },
            );
          },
          (e: unknown) => {
            if (current()) setState((s) => ({ ...s, detail: null, detailLoading: false, detailError: toAppError(e) }));
          },
        )
        .finally(() => {
          run.asking = false;
          pump(run);
        });
    },
    [workspaceId],
  );

  /** Makes `account` the selection and asks for its detail (null: nothing selected). */
  const choose = useCallback(
    (run: Run, account: AccountRef | null) => {
      run.detailRequest++;
      run.selected = account;
      run.wanted = account;
      setState((s) => ({ ...s, selected: account, detail: null, detailLoading: account !== null, detailError: null }));
      pump(run);
    },
    [pump],
  );

  const load = useCallback(
    (run: Run) => {
      if (!run.live) return;
      const request = ++run.listRequest;
      const current = () => run.live && request === run.listRequest;
      setState((s) => ({ ...s, loading: true, error: null }));
      void ipc.usersList(workspaceId).then(
        (raw) => {
          if (!current()) return;
          const list = readAccountList(raw);
          if (!list) {
            setState((s) => ({ ...s, loading: false, error: unreadable() }));
            return;
          }
          setState((s) => ({ ...s, list, loading: false, error: null }));
          // The selection stays while its account is still listed; else the first one shown.
          const kept = run.selected && list.accounts.some((a) => sameAccount(a.account, run.selected));
          if (!kept) choose(run, list.accounts.find((a) => !a.system)?.account ?? null);
        },
        (e: unknown) => {
          // The last list read stays on screen under the error.
          if (current()) setState((s) => ({ ...s, loading: false, error: toAppError(e) }));
        },
      );
    },
    [workspaceId, choose],
  );

  useEffect(() => {
    const run: Run = { live: true, listRequest: 0, detailRequest: 0, selected: null, wanted: null, asking: false };
    runRef.current = run;
    setState(EMPTY);
    load(run);
    return () => {
      run.live = false;
      if (runRef.current === run) runRef.current = null;
    };
  }, [load]);

  const select = useCallback(
    (account: AccountRef) => {
      const run = runRef.current;
      if (!run?.live || sameAccount(run.selected, account)) return;
      choose(run, { name: account.name, host: account.host });
    },
    [choose],
  );

  const reload = useCallback(() => {
    if (runRef.current) load(runRef.current);
  }, [load]);

  const retryDetail = useCallback(() => {
    const run = runRef.current;
    if (run?.live && run.selected) choose(run, run.selected);
  }, [choose]);

  return { ...state, select, reload, retryDetail };
}
