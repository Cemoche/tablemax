import { create } from "zustand";

/**
 * Per-tab state of the command consoles (the query tabs of key-value workspaces), outside the
 * components so it survives tab switches and keeps receiving events while a tab is not on
 * screen. `features/console/useConsoleRun.ts` writes it; the workspaces store reads `running`
 * (a reconnect asks first about running work), like it reads `queryRuns` for SQL tabs.
 */

/** A line of the editor as it was when its batch was sent. */
export interface ConsoleLine {
  text: string;
  /** Its line number in the editor (1-based). */
  line: number;
}

export interface OutputEntry {
  id: number;
  kind: "reply" | "error" | "note";
  /** The editor line of the command when it was sent; null for a note. */
  line: number | null;
  /** The reply's type and size (`array · 3 items`); empty for a note. */
  type: string;
  /** Inert text lines (`formatReply`), each one a row of the log. */
  lines: string[];
  elapsedMs: number | null;
}

/** Something that was not sent, or a run that failed: shown in the alert region. */
export interface ConsoleProblem {
  /** The editor line it is about; null when it is about the whole batch. */
  line: number | null;
  /** The backend's text (a refusal reason, a parse error), made inert. */
  text: string;
}

/**
 * A batch the backend wants confirmed: nothing of it ran. The only place typed lines are held
 * outside the editor, and only while the confirmation is open: it is cleared when the dialog
 * closes (confirmed, cancelled, void, or its tab left the screen).
 */
export interface PendingConfirmation {
  batch: ConsoleLine[];
  /** The lines as sent; the confirmed call sends this same list again. */
  sent: string[];
  /** Indices (into `sent`) the backend wants confirmed. */
  flagged: number[];
  /** Indices (into `sent`) the backend classed `admin`. */
  dangerous: number[];
}

export interface ConsoleRunState {
  entries: OutputEntry[];
  /** Rows (one per entry head, one per line) and characters of `entries`: what the caps count. */
  rows: number;
  chars: number;
  /** Commands whose output was dropped from the start of the log to stay under the caps. */
  dropped: number;
  running: boolean;
  /** The editor line of the command the server is running. */
  runningLine: number | null;
  /** The console's database (`SELECT` moves it); null until a command told it. */
  db: number | null;
  problems: ConsoleProblem[];
  /**
   * What the alert may say about `problems`: true only when nothing of the batch can have
   * reached the server (it stopped before `console_run`, or the backend's guard refused it
   * before any event).
   */
  nothingSent: boolean;
  pending: PendingConfirmation | null;
  /** Said once to a screen reader when a batch ends. */
  announce: string;
}

export const EMPTY_CONSOLE_RUN: ConsoleRunState = {
  entries: [],
  rows: 0,
  chars: 0,
  dropped: 0,
  running: false,
  runningLine: null,
  db: null,
  problems: [],
  nothingSent: true,
  pending: null,
  announce: "",
};

export const useConsoleRuns = create<{ tabs: Record<string, ConsoleRunState> }>(() => ({ tabs: {} }));
