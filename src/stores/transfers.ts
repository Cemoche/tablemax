import { create } from "zustand";
import { toAppError } from "../lib/errors";
import * as ipc from "../lib/ipc";
import type { AppError, ExportSource, ObjectRef, TransferEvent, TransferStart } from "../lib/types";

/** Finished transfers kept (newest); running ones are never dropped. */
export const MAX_FINISHED_TRANSFERS = 20;
/**
 * Progress reaches the store at most this often per application, however many events the
 * backend sends (a 10-million-row export sends one every 200 ms per job, but a burst or a
 * second source must not render once per event).
 */
export const PROGRESS_FLUSH_MS = 250;

export type TransferStatus = "running" | "finished" | "failed" | "cancelled";

/** transfer/jobs.rs JobKind. */
export type TransferKind = "export" | "import" | "backup";

export interface Transfer {
  jobId: string;
  workspaceId: string;
  kind: TransferKind;
  /** Display title, built by the caller. May hold a table name: data, shown as text only. */
  title: string;
  fileName: string;
  /** Display only; shown once the transfer finished, never built into a link. */
  path: string;
  status: TransferStatus;
  rows: number;
  bytes: number;
  totalBytes: number | null;
  line: number | null;
  error: AppError | null;
  notes: string[];
  /** What a backup is doing (its last progress' `step`); null for an export or an import. */
  step: string | null;
  /** A backup's tool log (last stderr lines, password scrubbed), from its final event. */
  log: string[];
  startedAt: number;
  endedAt: number | null;
  /** Cancel was asked and the final event has not come yet. */
  cancelling: boolean;
  /** The cancel call itself failed (the transfer keeps running). */
  cancelError: AppError | null;
}

/**
 * A request for the export window (one at a time, per application): what to export and the
 * columns to offer. Built by the caller (sidebar, table tab); names in it are data.
 */
export interface ExportDialogRequest {
  workspaceId: string;
  /** The exported object's name, for the window and the transfer's title. */
  title: string;
  source: ExportSource;
  /** Every column the window offers, in the order proposed. */
  columns: string[];
  /** The columns checked to start with. */
  checked: string[];
  /** Rows a `page` or `rows` source holds, when known (a page's size is not its count). */
  rowCount?: number;
  /** Something the window must say about the rows (a table tab's pending changes are not in the file). */
  note?: string;
  /** A table (not a view): DROP / CREATE TABLE can be written before the INSERTs. */
  tableSource: boolean;
}

/**
 * A request for the CSV import window (Task 12): the workspace, and the table to preselect
 * (from a table's menu or tab); without it the window asks for one.
 */
export interface ImportDialogRequest {
  workspaceId: string;
  object?: ObjectRef;
}

type ProgressData = Extract<TransferEvent, { event: "progress" }>["data"];

interface TransfersState {
  /** Oldest first. Per application: not tied to a tab, a pane or the shown workspace. */
  transfers: Transfer[];
  started: (meta: { workspaceId: string; kind: TransferKind; title: string }, start: TransferStart) => void;
  applyEvent: (jobId: string, e: TransferEvent) => void;
  cancel: (jobId: string) => Promise<void>;
  dismiss: (jobId: string) => void;
  /** The export window's request, shown by `TransferDialogs`; null: no window. */
  dialog: ExportDialogRequest | null;
  /** Changes at each `openExport`: a new request is a new window (fresh state). */
  dialogKey: number;
  openExport: (req: ExportDialogRequest) => void;
  /** The import window's request; null: none. One transfer window at a time. */
  importDialog: ImportDialogRequest | null;
  openImport: (req: ImportDialogRequest) => void;
  /** Closes the transfer window, export or import. */
  closeDialog: () => void;
}

/** Progress waiting for the next flush: the newest per job. */
const pending = new Map<string, ProgressData>();
let timer: ReturnType<typeof setTimeout> | null = null;

/**
 * Is `a` newer than `b`? Within one step counters only grow (an older or equal one is
 * dropped); a backup's new step may start its byte count again, so a change of step is newer.
 */
const newer = (a: ProgressData, b: { rows: number; bytes: number; step?: string | null }) =>
  (a.step ?? null) !== (b.step ?? null) || a.rows > b.rows || (a.rows === b.rows && a.bytes > b.bytes);

function flush() {
  timer = null;
  if (pending.size === 0) return;
  const batch = new Map(pending);
  pending.clear();
  useTransfers.setState((s) => ({
    transfers: s.transfers.map((t) => {
      const p = batch.get(t.jobId);
      if (!p || t.status !== "running" || !newer(p, t)) return t;
      return { ...t, rows: p.rows, bytes: p.bytes, totalBytes: p.totalBytes, step: p.step ?? t.step };
    }),
  }));
}

/** The newest finished transfers stay; the oldest finished ones go. */
function prune(list: Transfer[]): Transfer[] {
  const ended = list.filter((t) => t.status !== "running");
  if (ended.length <= MAX_FINISHED_TRANSFERS) return list;
  const drop = new Set(
    [...ended]
      .sort((a, b) => (a.endedAt ?? 0) - (b.endedAt ?? 0))
      .slice(0, ended.length - MAX_FINISHED_TRANSFERS)
      .map((t) => t.jobId),
  );
  return list.filter((t) => !drop.has(t.jobId));
}

export const useTransfers = create<TransfersState>((set, get) => ({
  transfers: [],
  dialog: null,
  importDialog: null,
  dialogKey: 0,

  openExport: (req) => set((s) => ({ dialog: req, importDialog: null, dialogKey: s.dialogKey + 1 })),
  openImport: (req) => set((s) => ({ importDialog: req, dialog: null, dialogKey: s.dialogKey + 1 })),
  closeDialog: () => set({ dialog: null, importDialog: null }),

  started: (meta, start) => {
    if (get().transfers.some((t) => t.jobId === start.jobId)) return;
    const t: Transfer = {
      jobId: start.jobId,
      workspaceId: meta.workspaceId,
      kind: meta.kind,
      title: meta.title,
      fileName: start.fileName,
      path: start.path,
      status: "running",
      rows: 0,
      bytes: 0,
      totalBytes: null,
      line: null,
      error: null,
      notes: [],
      step: null,
      log: [],
      startedAt: Date.now(),
      endedAt: null,
      cancelling: false,
      cancelError: null,
    };
    set((s) => ({ transfers: [...s.transfers, t] }));
  },

  applyEvent: (jobId, e) => {
    const cur = get().transfers.find((t) => t.jobId === jobId);
    // An unknown job (dismissed, pruned, never started here) and a finished one: ignored.
    if (!cur || cur.status !== "running") return;
    if (e.event === "progress") {
      const base = pending.get(jobId) ?? cur;
      if (!newer(e.data, base)) return; // out of order or duplicate: nothing to render
      pending.set(jobId, e.data);
      timer ??= setTimeout(flush, PROGRESS_FLUSH_MS);
      return;
    }
    // The final event is exact and immediate; progress still waiting for it is stale.
    pending.delete(jobId);
    const endedAt = Date.now();
    const done: Partial<Transfer> =
      e.event === "finished"
        ? { status: "finished", rows: e.data.rows, bytes: e.data.bytes, notes: e.data.notes, log: e.data.log ?? [] }
        : e.event === "failed"
          ? { status: "failed", rows: e.data.rows, line: e.data.line, error: e.data.error, log: e.data.log ?? [] }
          : { status: "cancelled", rows: e.data.rows };
    set((s) => ({
      transfers: prune(
        s.transfers.map((t) => (t.jobId === jobId ? { ...t, ...done, endedAt, cancelling: false, cancelError: null } : t)),
      ),
    }));
  },

  cancel: async (jobId) => {
    const cur = get().transfers.find((t) => t.jobId === jobId);
    if (!cur || cur.status !== "running" || cur.cancelling) return; // one call per transfer
    const patch = (p: Partial<Transfer>) =>
      set((s) => ({ transfers: s.transfers.map((t) => (t.jobId === jobId ? { ...t, ...p } : t)) }));
    patch({ cancelling: true, cancelError: null });
    try {
      await ipc.transferCancel(jobId);
    } catch (e) {
      patch({ cancelling: false, cancelError: toAppError(e) });
    }
  },

  dismiss: (jobId) => {
    const cur = get().transfers.find((t) => t.jobId === jobId);
    if (!cur || cur.status === "running") return;
    set((s) => ({ transfers: s.transfers.filter((t) => t.jobId !== jobId) }));
  },
}));

/**
 * For a command that takes an event callback: created before the call, because events can
 * arrive before the command returns the job id. Until `bind`, it keeps only what matters (the
 * newest progress and the final event), never a list; `bind(jobId)` (after `started`) replays
 * them. Events after a final one are ignored.
 */
export function transferListener(): { onEvent: (e: TransferEvent) => void; bind: (jobId: string) => void } {
  let id: string | null = null;
  let progress: TransferEvent | null = null;
  let final: TransferEvent | null = null;
  return {
    onEvent: (e) => {
      if (id !== null) {
        useTransfers.getState().applyEvent(id, e);
        return;
      }
      if (final) return;
      if (e.event !== "progress") final = e;
      else if (!progress || progress.event !== "progress" || newer(e.data, progress.data)) progress = e;
    },
    bind: (jobId) => {
      id = jobId;
      for (const e of [progress, final]) if (e) useTransfers.getState().applyEvent(jobId, e);
      progress = null;
      final = null;
    },
  };
}

/** Tests: forget the waiting progress and its timer (call with `useTransfers.setState`). */
export function __resetTransfersForTests() {
  pending.clear();
  if (timer) clearTimeout(timer);
  timer = null;
  useTransfers.setState({ transfers: [], dialog: null, importDialog: null });
}
