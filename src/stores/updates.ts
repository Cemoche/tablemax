/**
 * Updates as the page sees them (distribution plan, Task 13): the question of the second
 * launch, the manual check ("Check Now", the palette's and the macOS menu's "Check for
 * Updates…"), and the update dialog's state, from the announcement to the restart. Every
 * request is made by Rust (`updates.rs`); the page only calls the `update_*` commands.
 *
 * The install never runs while this window has work at stake without the user's word
 * (`pendingWork`, asked by `UpdateDialog`), and the session is written first (`flushSession`).
 */
import { create } from "zustand";
import { toAppError } from "../lib/errors";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { UpdateEvent, UpdateInfo, UpdateStatus } from "../lib/types";
import { flushSession, windowCloseTotals } from "./session";
import { useSettings } from "./settings";
import { useWorkspaces } from "./workspaces";

/** Where an update stands once the dialog shows it. */
export type DownloadState =
  | { kind: "idle" }
  | { kind: "downloading"; downloaded: number; total: number | null }
  | { kind: "ready" }
  | { kind: "installing" }
  | { kind: "failed"; message: string; step: "download" | "install" };

/** What the update dialog shows; null: no dialog. */
export type UpdateDialogState =
  | { kind: "checking" }
  | { kind: "upToDate"; version: string }
  | { kind: "checkFailed"; message: string }
  | { kind: "available"; info: UpdateInfo; download: DownloadState };

/** The outcome of a manual check. */
export type CheckOutcome =
  | { kind: "upToDate"; version: string }
  | { kind: "available"; info: UpdateInfo }
  | { kind: "failed"; message: string };

/** What a restart would lose or interrupt in this window. */
export interface PendingWork {
  /** Table tabs with pending changes. */
  tabs: number;
  /** A commit runs, or its outcome is not known. */
  unsure: boolean;
  queries: number;
  /** SQL tabs holding a session (a transaction may be open in it). */
  sessions: number;
  transfers: number;
}

interface UpdatesState {
  /** The last `update_status` read; null before the first. */
  status: UpdateStatus | null;
  /** The question of the second launch is on screen. */
  question: boolean;
  dialog: UpdateDialogState | null;
  /** Reads the status; asks the question when the backend says so, once per session. */
  loadStatus: () => Promise<void>;
  /** "Check Automatically" / "Don't Check" (or the Settings checkbox): saves the policy. */
  answerQuestion: (policy: "auto" | "off") => Promise<void>;
  /** Escape: closes the question without an answer (asked again at the next launch). */
  dismissQuestion: () => void;
  /**
   * A manual check. With `dialog` the dialog shows it from the start (checking, up to date,
   * failed); without (Settings' Check Now) only a found update opens it.
   */
  checkNow: (opts: { dialog: boolean }) => Promise<CheckOutcome>;
  /** An update found by the automatic check: shown unless the dialog already shows something. */
  announce: (info: UpdateInfo) => void;
  skip: () => Promise<void>;
  remindLater: () => void;
  startDownload: () => Promise<void>;
  cancelDownload: () => void;
  /** Writes the session, then installs (the app restarts). Ask `pendingWork` first. */
  install: () => Promise<void>;
  close: () => void;
}

/** The question was shown in this page already: never twice in a session. */
let asked = false;
/** Numbers the manual checks: one whose dialog was closed meanwhile shows nothing. */
let checkSeq = 0;

/** Tests only: a fresh session. */
export function __resetUpdatesForTests(): void {
  asked = false;
  checkSeq = 0;
  useUpdates.setState({ status: null, question: false, dialog: null });
}

/** This window's pending work, for the warning before the restart. */
export function pendingWork(): PendingWork {
  let totals: ReturnType<typeof windowCloseTotals> | null = null;
  try {
    totals = windowCloseTotals();
  } catch {
    // Unreadable: warn as unsure, never install silently.
  }
  let sessions = 0;
  for (const w of useWorkspaces.getState().workspaces) {
    for (const t of w.tabs) if (t.kind === "query" && t.sqlSessionId) sessions += 1;
  }
  return {
    tabs: totals?.tabs ?? 0,
    unsure: totals === null || totals.unsure,
    queries: totals?.queries ?? 0,
    sessions,
    transfers: totals?.transfers ?? 0,
  };
}

/** Anything a restart would lose or interrupt. */
export const hasPendingWork = (w: PendingWork) =>
  w.tabs > 0 || w.unsure || w.queries > 0 || w.sessions > 0 || w.transfers > 0;

const U = strings.updates;

export const useUpdates = create<UpdatesState>((set, get) => {
  /** The status again (after a check or an answer); errors leave the last one. */
  const refreshStatus = async () => {
    try {
      const s = await ipc.updateStatus();
      if (s) set({ status: s });
      return s ?? null;
    } catch {
      return null;
    }
  };

  /** Changes the download of the update the dialog shows, if it still shows `version`. */
  const setDownload = (version: string, download: DownloadState) => {
    const d = get().dialog;
    if (d?.kind === "available" && d.info.version === version) set({ dialog: { ...d, download } });
  };

  const downloadOf = () => {
    const d = get().dialog;
    return d?.kind === "available" ? d.download : null;
  };

  return {
    status: null,
    question: false,
    dialog: null,

    loadStatus: async () => {
      const s = await refreshStatus();
      if (s?.askNow && !asked) {
        asked = true;
        set({ question: true });
      }
    },

    answerQuestion: async (policy) => {
      asked = true;
      set({ question: false });
      try {
        await useSettings.getState().update({ updateCheck: policy });
      } finally {
        await refreshStatus();
      }
    },

    dismissQuestion: () => set({ question: false }),

    checkNow: async ({ dialog }) => {
      // An update being downloaded or installed stays on screen.
      const busy = downloadOf();
      if (dialog && busy && busy.kind !== "idle") {
        const d = get().dialog as { info: UpdateInfo };
        return { kind: "available", info: d.info };
      }
      const seq = ++checkSeq;
      if (dialog) set({ dialog: { kind: "checking" } });
      let outcome: CheckOutcome;
      try {
        const info = await ipc.updateCheck(true);
        if (info) outcome = { kind: "available", info };
        else {
          const s = (await refreshStatus()) ?? get().status;
          outcome = { kind: "upToDate", version: s?.currentVersion ?? "" };
        }
      } catch (e) {
        outcome = { kind: "failed", message: toAppError(e).message };
      }
      if (outcome.kind === "available") void refreshStatus();
      // Closed while it ran: its answer is not shown.
      if (dialog && seq !== checkSeq) return outcome;
      if (outcome.kind === "available") {
        set({ dialog: { kind: "available", info: outcome.info, download: { kind: "idle" } } });
      } else if (dialog) {
        set({
          dialog:
            outcome.kind === "upToDate"
              ? { kind: "upToDate", version: outcome.version }
              : { kind: "checkFailed", message: outcome.message },
        });
      }
      return outcome;
    },

    announce: (info) => {
      const d = get().dialog;
      if (d && d.kind !== "checking") return;
      checkSeq += 1;
      set({ dialog: { kind: "available", info, download: { kind: "idle" } } });
    },

    skip: async () => {
      const d = get().dialog;
      if (d?.kind !== "available") return;
      if (d.download.kind === "downloading") get().cancelDownload();
      get().close();
      try {
        await ipc.updateSkip(d.info.version);
      } catch {
        // The next automatic check announces it again: nothing lost.
      }
    },

    remindLater: () => {
      if (downloadOf()?.kind === "downloading") get().cancelDownload();
      get().close();
    },

    startDownload: async () => {
      const d = get().dialog;
      if (d?.kind !== "available" || d.info.install.kind !== "inPlace") return;
      const version = d.info.version;
      setDownload(version, { kind: "downloading", downloaded: 0, total: null });
      const onEvent = (e: UpdateEvent) => {
        if (e.event === "progress") {
          setDownload(version, { kind: "downloading", downloaded: e.data.downloaded, total: e.data.total });
        } else if (e.event === "ready") setDownload(version, { kind: "ready" });
        else if (e.event === "cancelled") setDownload(version, { kind: "idle" });
        else setDownload(version, { kind: "failed", message: U.downloadFailed(e.data.error.message), step: "download" });
      };
      try {
        await ipc.updateDownload(onEvent);
      } catch (e) {
        setDownload(version, { kind: "failed", message: U.downloadFailed(toAppError(e).message), step: "download" });
      }
    },

    cancelDownload: () => {
      void ipc.updateCancel()?.catch(() => {});
    },

    install: async () => {
      const d = get().dialog;
      if (d?.kind !== "available") return;
      const version = d.info.version;
      setDownload(version, { kind: "installing" });
      let saved = false;
      try {
        saved = await flushSession();
      } catch {
        saved = false;
      }
      if (!saved) {
        setDownload(version, { kind: "failed", message: U.sessionSaveFailed, step: "install" });
        return;
      }
      try {
        // The app restarts (on Windows the installer closes it): this page ends here.
        await ipc.updateInstall();
      } catch (e) {
        setDownload(version, { kind: "failed", message: U.installFailed(toAppError(e).message), step: "install" });
      }
    },

    close: () => {
      checkSeq += 1;
      set({ dialog: null });
    },
  };
});
