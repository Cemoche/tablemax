import type { EditorView } from "@codemirror/view";
import { ChevronDown, CircleStop, Play, Save, WandSparkles } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import * as ipc from "../../lib/ipc";
import { isConfirmationRequired, parseConfirmationIndices, toAppError } from "../../lib/errors";
import { useAction, useEffectiveShortcut } from "../../lib/keymap";
import { registerPendingFlush } from "../../lib/pendingFlush";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import { onToolbarKey } from "../../lib/toolbarKeys";
import { tip } from "../../lib/tooltip";
import { autoLimitTexts, limitMenuValues, useAutoLimit, useAutoLimitOf } from "../../stores/autoLimit";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useTransfers } from "../../stores/transfers";
import { buildGridModel } from "../grid/editModel";
import { MenuButton } from "../grid/MenuButton";
import { RowDetailPanel } from "../grid/RowDetailPanel";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { refreshSidebar } from "../sidebar/SidebarFooter";
import { resultExportSupported } from "../transfer/exportSupport";
import { usePaneFocused } from "../workspace/paneContext";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { runHasResults, useQueryRuns } from "../../stores/queryRuns";
import { useSavedQueries } from "../../stores/savedQueries";
import { useSettings } from "../../stores/settings";
import { type Tab, type Workspace, capabilitiesOf, sqlDialect, useWorkspaces } from "../../stores/workspaces";
import { useCatalogCompletion } from "./useCatalogCompletion";
import { ConfirmDialog, NameDialog } from "./Dialogs";
import { runEditorCommand } from "./editorCommands";
import { resultExport, setsOf } from "./resultExport";
import { changesSchema } from "./schemaChange";
import { ResultsPanel, type ShownRow } from "./ResultsPanel";
import { type EditorSelection, type RunMode, SqlEditor, insertAtCursor } from "./SqlEditor";
import { type Statement, delimiterAt, splitBatches, splitStatements, statementAt } from "./splitStatements";
import { useSyncRef } from "../../lib/useSyncRef";

const SAVE_DEBOUNCE_MS = 300;

/**
 * A toolbar button (spec §5.2: controls 24–26 px in a 36 px bar), without its text colour:
 * Tailwind orders `.text-text` after `.text-danger-text`, so one colour per button (#129).
 */
const btnBase =
  "flex h-6 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm outline-none hover:bg-seg-sel focus-visible:focus-ring aria-expanded:bg-seg-sel disabled:text-icon-dim disabled:hover:bg-btn";
const btn = `${btnBase} text-text`;

/**
 * The narrow forms of the toolbar (#899), decided by its own width (a container query on the
 * bar, `@container/sqlbar`), not the window's: a split pane can be 136 px wide in a wide
 * window. Under 32rem the text of Beautify, Save and Run Current (about 440 px with the
 * limit menu) no longer fits: each shows its icon, its name stays as its accessible name
 * (visually hidden) and in its tooltip. Narrower still, the bar's controls wrap onto a second
 * row (the bar grows) instead of sticking out of the pane.
 */
const NARROW_LABEL = "@max-[32rem]/sqlbar:sr-only";
const NARROW_ICON = "hidden shrink-0 @max-[32rem]/sqlbar:block";

/** No element has the focus (its owner was just removed): a new editor may take it. */
function focusIsIdle(): boolean {
  const el = document.activeElement;
  return !el || el === document.body || el.hasAttribute("data-tab-content");
}

/** History refresh after a run: the backend records the batch just after it ends. */
const HISTORY_SETTLE_MS = 500;

type QueryTabT = Extract<Tab, { kind: "query" }>;

/** The tab as it is in the store now (props may lag behind an action). */
function currentTab(wsId: string, tabId: string): QueryTabT | null {
  const t = useWorkspaces
    .getState()
    .workspaces.find((w) => w.id === wsId)
    ?.tabs.find((x) => x.id === tabId);
  return t?.kind === "query" ? t : null;
}

/** Read from the store (not props) so a just-opened session is seen immediately. */
function currentSessionId(wsId: string, tabId: string): string | null {
  const t = useWorkspaces
    .getState()
    .workspaces.find((w) => w.id === wsId)
    ?.tabs.find((x) => x.id === tabId);
  return t?.kind === "query" ? t.sqlSessionId : null;
}

function tabExists(wsId: string, tabId: string): boolean {
  return !!useWorkspaces
    .getState()
    .workspaces.find((w) => w.id === wsId)
    ?.tabs.some((t) => t.id === tabId);
}

interface Props {
  workspace: Workspace;
  tab: Extract<Tab, { kind: "query" }>;
}

export function QueryTab({ workspace, tab }: Props) {
  const wsId = workspace.id;
  const tabId = tab.id;
  const dialect = sqlDialect(workspace);
  const [text, setText] = useState(tab.sql);
  const textRef = useRef(tab.sql);
  const selRef = useRef<EditorSelection>({ from: 0, to: 0, head: 0 });
  const saveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  /** A batch the backend refused until confirmed; Run resends these exact texts (as shown). */
  const [pending, setPending] = useState<{ stmts: string[]; written: string[]; flagged: number[] } | null>(null);
  const run = useQueryRuns((s) => s.runs[tabId]);
  const running = run?.running ?? false;
  const limit = useAutoLimitOf(tabId);
  const autoLimitRows = useSettings((s) => s.settings.autoLimitValue);
  const [notice, setNotice] = useState<string | null>(null);
  const viewRef = useRef<EditorView | null>(null);
  const connectionId = workspace.connectionId;
  // Name dialog of a first save (error: the backend's refusal); replace confirmation.
  const [saveDialog, setSaveDialog] = useState<{ error: string | null } | null>(null);
  const [replaceName, setReplaceName] = useState<string | null>(null);
  // A save in flight: the dialog's Save is off and another press is dropped (no double write).
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  const linkedName = tab.savedName ?? null;
  const modified = !!linkedName && typeof tab.savedSql === "string" && tab.savedSql !== text;

  // The sidebar's History reloads when a run ends (and once more when the backend's write
  // of the batch has surely landed).
  const wasRunning = useRef(running);
  // A cancel that did not stop the statement (refused, or still running at the backend's
  // deadline) is said in the notice area while that run lasts (#437).
  const cancelNotice = useRef<string | null>(null);
  useEffect(() => {
    const ended = wasRunning.current && !running;
    wasRunning.current = running;
    if (!ended) return;
    // A cancel failure was about the run that just ended.
    if (cancelNotice.current !== null) {
      const stale = cancelNotice.current;
      cancelNotice.current = null;
      setNotice((n) => (n === stale ? null : n));
    }
    const bump = () => useChrome.getState().bumpHistory(connectionId);
    bump();
    const t = setTimeout(bump, HISTORY_SETTLE_MS);
    return () => clearTimeout(t);
  }, [running, connectionId]);

  // Completion catalog of the current schema; other schemas already in the store are
  // offered as `schema.table`.
  const completionSource = useCatalogCompletion(workspace);

  const env = useLiveEnv(workspace);

  const flush = useCallback(() => {
    if (saveTimer.current) {
      clearTimeout(saveTimer.current);
      saveTimer.current = null;
    }
    useWorkspaces.getState().updateTab(wsId, tabId, { sql: textRef.current });
  }, [wsId, tabId]);

  // A remount (the tab changed pane) starts from the text the old editor flushed into the
  // store on its way out (its cleanup runs before this effect), not from the older prop.
  useEffect(() => {
    const sql = currentTab(wsId, tabId)?.sql;
    if (sql === undefined || sql === textRef.current) return;
    textRef.current = sql;
    setText(sql);
  }, [wsId, tabId]);

  // Persist pending text when the tab unmounts (tab switch / close).
  useEffect(
    () => () => {
      if (saveTimer.current) flush();
    },
    [flush],
  );

  // The window close pushes the debounced text into the store before saving the session.
  useEffect(
    () =>
      registerPendingFlush(() => {
        if (saveTimer.current) flush();
      }),
    [flush],
  );

  const onChange = (v: string) => {
    if (notice) setNotice(null);
    textRef.current = v;
    setText(v);
    if (saveTimer.current) clearTimeout(saveTimer.current);
    saveTimer.current = setTimeout(flush, SAVE_DEBOUNCE_MS);
  };

  /** A lost SQL session is unusable: close it and forget it so the next Run reconnects. */
  const dropLostSession = (sid: string) => {
    void ipc.sqlSessionClose(sid)?.catch(() => {});
    if (currentSessionId(wsId, tabId) === sid) {
      useWorkspaces.getState().updateTab(wsId, tabId, { sqlSessionId: null });
    }
  };

  /**
   * `stmts`: the texts to send, Auto LIMIT already applied (`autoLimitTexts`); `written`: the
   * same texts before it (what an export of a result runs again, `QueryRun.written`).
   */
  const execute = async (stmts: string[], confirmed = false, written: string[] = stmts) => {
    const runs = useQueryRuns.getState();
    if (stmts.length === 0 || runs.runs[tabId]?.running) return;
    flush();
    const previous = runs.runs[tabId];
    runs.start(tabId, stmts, written);
    let sessionId = currentSessionId(wsId, tabId);
    try {
      if (!sessionId) {
        // A connection that switches database (PostgreSQL, SQL Server): the tab stays on the
        // database of its first session, even after the workspace switched database (a lost
        // session reopens there).
        const current = useWorkspaces.getState().workspaces.find((w) => w.id === wsId)?.database ?? null;
        const database = capabilitiesOf(workspace).databaseSwitch
          ? (currentTab(wsId, tabId)?.database ?? current)
          : null;
        const opened = await ipc.sqlSessionOpen(wsId, database);
        if (!tabExists(wsId, tabId)) {
          // Tab closed while the session was opening: nothing owns it any more.
          void ipc.sqlSessionClose(opened)?.catch(() => {});
          useQueryRuns.getState().drop(tabId);
          return;
        }
        sessionId = opened;
        useWorkspaces.getState().updateTab(wsId, tabId, {
          sqlSessionId: sessionId,
          ...(database !== null && { database }),
        });
      }
      const sid = sessionId;
      // A CREATE / ALTER / DROP / RENAME that went through: the sidebar and the completion
      // catalog reload once the batch ends (#40), also when the tab is no longer shown. A
      // tab pinned to the database the workspace left (PostgreSQL switch) reloads the
      // workspace's current one: a wasted reload, harmless.
      let schemaChanged = false;
      await ipc.sqlExecute(
        sid,
        stmts,
        (e) => {
          useQueryRuns.getState().applyEvent(tabId, e);
          if (e.event === "statementFailed" && e.data.error.kind === "connectionLost") {
            dropLostSession(sid);
          }
          if (e.event === "statementFinished" && changesSchema(stmts[e.data.index] ?? "", dialect)) {
            schemaChanged = true;
          }
          if (e.event === "batchFinished" && schemaChanged) {
            const ws = useWorkspaces.getState().workspaces.find((w) => w.id === wsId);
            if (ws?.status === "connected") refreshSidebar(ws);
          }
        },
        confirmed,
      );
    } catch (e) {
      const err = toAppError(e);
      if (isConfirmationRequired(err)) {
        if (!tabExists(wsId, tabId)) {
          // Tab closed while the batch was in flight: nothing to restore or ask about.
          useQueryRuns.getState().drop(tabId);
          return;
        }
        // Nothing ran: put the previous results back and ask first.
        useQueryRuns.getState().restore(tabId, previous);
        setPending({ stmts, written, flagged: parseConfirmationIndices(err.message, stmts.length) });
        return;
      }
      useQueryRuns.getState().preflightFailed(tabId, err);
      if (err.kind === "connectionLost" && sessionId) dropLostSession(sessionId);
    }
  };

  const runMode = (mode: RunMode) => {
    // Auto LIMIT is applied once, here: the texts sent are the ones a confirmation shows and resends.
    const send = (stmts: Statement[]) =>
      void execute(
        autoLimitTexts(tabId, stmts, dialect),
        false,
        stmts.map((s) => s.text),
      );
    if (dialect === "sqlServer") {
      // The unit sent is the batch, whole (the text between two GO lines, as SSMS does):
      // T-SQL needs no `;` between statements, and variables live for a batch. Each text is
      // classified by safe mode and run by the server as it is shown in a confirmation.
      const { from, to, head } = selRef.current;
      if (mode === "all" || from !== to) {
        const { batches, error } = splitBatches(mode === "all" ? textRef.current : textRef.current.slice(from, to));
        setNotice(error);
        if (!error) send(batches);
        return;
      }
      // Run Current: the statement under the cursor (cut at `;`, never inside a block).
      setNotice(null);
      const one = statementAt(splitStatements(textRef.current, dialect), head);
      return send(one ? [one] : []);
    }
    const all = splitStatements(textRef.current, dialect);
    if (mode === "all") return send(all);
    const { from, to, head } = selRef.current;
    if (from !== to) {
      // A selection inside a `DELIMITER //` region splits with that delimiter.
      const delimiter = delimiterAt(textRef.current, from, dialect);
      return send(splitStatements(textRef.current.slice(from, to), dialect, { delimiter }));
    }
    const one = statementAt(all, head);
    send(one ? [one] : []);
  };
  const runModeRef = useRef(runMode);
  useSyncRef(runModeRef, runMode);

  // ---- Sidebar requests: insert at the cursor (one undo step), run the whole tab. ----
  const insertSql = (sql: string) => {
    const view = viewRef.current;
    if (view) return insertAtCursor(view, sql);
    const { from, to } = selRef.current;
    const cur = textRef.current;
    onChange(cur.slice(0, from) + sql + cur.slice(to));
  };
  const insertRef = useRef(insertSql);
  useSyncRef(insertRef, insertSql);
  // Taken from the store (not the rendered value), so a request is consumed once, also
  // when the tab mounts after it (a tab just opened) or effects run twice (StrictMode).
  const insertRequest = useChrome((s) => s.editorInserts[tabId]);
  useEffect(() => {
    const sql = useChrome.getState().takeInsert(tabId);
    if (sql !== null) insertRef.current(sql);
  }, [insertRequest, tabId]);
  const runRequest = useChrome((s) => s.runRequests[tabId]);
  useEffect(() => {
    if (useChrome.getState().takeRun(tabId)) runModeRef.current("all");
  }, [runRequest, tabId]);

  // ---- Saved queries: Mod+S saves (asks for a name the first time). ----
  const saveAs = async (name: string, confirmed = false) => {
    if (!confirmed) {
      let list = useSavedQueries.getState().lists[connectionId];
      if (!list) {
        try {
          await useSavedQueries.getState().load(connectionId);
          list = useSavedQueries.getState().lists[connectionId];
        } catch {
          // Unknown: the write below reports real problems.
        }
      }
      // Case-insensitive: on some file systems `Report` and `report` are one file. The
      // replacement keeps the existing spelling, so it is the same file everywhere (and
      // the name the confirmation shows).
      const existing = list?.find((q) => q.name.toLowerCase() === name.toLowerCase());
      if (existing) {
        setReplaceName(existing.name);
        return;
      }
    }
    try {
      flush();
      await useSavedQueries.getState().saveTab(wsId, tabId, name, textRef.current);
      setReplaceName(null);
      setSaveDialog(null);
    } catch (e) {
      setReplaceName(null);
      setSaveDialog({ error: toAppError(e).message });
    }
  };

  const saveAsOnce = async (name: string, confirmed = false) => {
    if (savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    try {
      await saveAs(name, confirmed);
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };

  const save = async () => {
    flush();
    const name = currentTab(wsId, tabId)?.savedName;
    if (!name) {
      setSaveDialog({ error: null });
      return;
    }
    try {
      await useSavedQueries.getState().saveTab(wsId, tabId, name, textRef.current);
    } catch (e) {
      setNotice(strings.savedQueries.saveFailed(toAppError(e).message));
    }
  };

  // Mounted only for the active SQL tab: in a table tab Mod+S stays the grid's commit.
  useAction("query.save", () => void save());
  const saveShortcut = useEffectiveShortcut("query.save");
  const runShortcut = useEffectiveShortcut("editor.run");
  const runAllShortcut = useEffectiveShortcut("editor.runAll");
  const formatKeys = useEffectiveShortcut("editor.format");
  const limitText = limit === null ? strings.query.noLimit : strings.query.limitRows(limit);
  const setLimit = (rows: number | null) => useAutoLimit.getState().setAutoLimit(tabId, rows);
  // Running disables the button that was pressed: the focus goes to the editor, not <body>.
  const runFromToolbar = (mode: RunMode) => {
    runMode(mode);
    viewRef.current?.focus();
  };

  const cancel = () => {
    const sid = currentSessionId(wsId, tabId);
    const runId = useQueryRuns.getState().runs[tabId]?.id;
    if (!sid) return;
    void ipc.sqlCancel(sid)?.catch((e: unknown) => {
      // Answered after the run ended (or for another one): nothing left to stop.
      const now = useQueryRuns.getState().runs[tabId];
      if (now?.id !== runId || !now.running || currentSessionId(wsId, tabId) !== sid) return;
      const text = strings.query.cancelFailed(toAppError(e).message);
      cancelNotice.current = text;
      setNotice(text);
    });
  };

  // ---- Row details (#115): the window's one panel, showing the results grid's row, read-only. ----
  const detailsOpen = useChrome((s) => s.rowDetailsOpen);
  // Shown while the run has rows (or is running): no flicker on a re-run; none before a run
  // or for statements without rows, where the toolbar's button is off too.
  // Split view: the panel shows in the focused pane only.
  const paneFocused = usePaneFocused();
  const paneFocusedRef = useRef(paneFocused);
  useSyncRef(paneFocusedRef, paneFocused);
  const detailsShown = detailsOpen && runHasResults(run) && paneFocused;
  const [shownRow, setShownRow] = useState<ShownRow | null>(null);
  const detailsData = shownRow?.data ?? null;
  const detailsModel = useMemo(
    () => (detailsData ? buildGridModel(detailsData, null, undefined, false, null) : null),
    [detailsData],
  );
  /** Bumped to put the focus back in the results grid (Escape in the row details). */
  const [gridFocus, setGridFocus] = useState(0);
  const toggleDetails = useCallback(() => useChrome.getState().toggleRowDetails(), []);

  // ---- Export of a result (import / export plan, Task 11): the whole result, run again. ----
  const exportable = resultExportSupported(dialect) && !capabilitiesOf(workspace).documents;
  const exportResult = (index: number) => {
    const req = resultExport(wsId, currentSessionId(wsId, tabId), useQueryRuns.getState().runs[tabId], index);
    if ("reason" in req) setNotice(req.reason);
    else useTransfers.getState().openExport(req);
  };
  // The palette's Export Result…: the result on screen, else the run's first one.
  useOnRequest(useChrome((s) => s.exports[tabId] ?? 0), () => {
    const now = useQueryRuns.getState().runs[tabId];
    if (!exportable || !now) return;
    const shown = shownRow?.data;
    const at =
      now.results.find((r) => shown !== undefined && setsOf(r.outcome).includes(shown)) ??
      now.results.find((r) => setsOf(r.outcome).length > 0);
    if (at) exportResult(at.index);
  });

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div
        role="toolbar"
        aria-label={strings.query.toolbarLabel}
        onKeyDown={onToolbarKey}
        className="@container/sqlbar flex min-h-9 shrink-0 flex-wrap items-center gap-x-1.5 gap-y-1 border-b border-grid-sep bg-bottom px-2 py-1"
      >
        <MenuButton
          label={strings.query.limitButton(limitText)}
          title={
            dialect === "sqlServer"
              ? strings.sqlServer.editor.autoTopHint(limit ?? autoLimitRows)
              : strings.query.autoLimitHint(limit ?? autoLimitRows)
          }
          menuLabel={strings.query.limitMenu}
          className={btn}
          items={[
            { label: strings.query.noLimit, checked: limit === null, onSelect: () => setLimit(null) },
            // Presets 100 / 500 / 1000 and the settings' value, for this tab (#156).
            ...limitMenuValues(autoLimitRows, limit).map((rows) => ({
              label: strings.query.limitRows(rows),
              checked: limit === rows,
              onSelect: () => setLimit(rows),
            })),
          ]}
        >
          {limitText}
          <ChevronDown aria-hidden size={13} strokeWidth={1.8} />
        </MenuButton>
        <button
          type="button"
          className={btn}
          {...tip(strings.query.beautifyHint, formatShortcut(formatKeys))}
          aria-keyshortcuts={ariaShortcut(formatKeys)}
          onClick={() => runEditorCommand(tabId, "format")}
        >
          <WandSparkles aria-hidden size={14} strokeWidth={1.6} />
          <span className={NARROW_LABEL}>{strings.query.beautify}</span>
        </button>
        {/* Mounted empty: a live region announces what changes in it, not its own arrival. */}
        <span role="status" className="min-w-0 truncate text-sm text-warning">
          {notice}
        </span>
        <span className="ml-auto flex min-w-0 items-center gap-1 text-sm">
          {linkedName && (
            <span className="truncate text-muted" {...tip(strings.savedQueries.linked(linkedName))}>
              <span aria-hidden="true">{linkedName}</span>
              {/* The tooltip's wording for assistive tech, always there (review #109). */}
              <span className="sr-only">{strings.savedQueries.linked(linkedName)}</span>
            </span>
          )}
          {modified && (
            <span
              role="img"
              aria-label={strings.savedQueries.modified}
              {...tip(strings.savedQueries.modified)}
              className="text-warning"
            >
              {strings.savedQueries.modifiedDot}
            </span>
          )}
        </span>
        <button
          type="button"
          className={btn}
          {...tip(strings.savedQueries.saveHint, formatShortcut(saveShortcut))}
          onClick={() => void save()}
        >
          <Save aria-hidden size={14} strokeWidth={1.6} className={NARROW_ICON} />
          <span className={NARROW_LABEL}>{strings.savedQueries.save}</span>
        </button>
        {running && (
          <button type="button" className={`${btnBase} text-danger-text`} onClick={cancel}>
            <CircleStop aria-hidden size={14} strokeWidth={1.6} />
            {strings.query.cancel}
          </button>
        )}
        <div className="flex">
          <button
            type="button"
            className={`${btn} rounded-r-none`}
            {...tip(strings.query.runCurrentHint, formatShortcut(runShortcut))}
            aria-keyshortcuts={ariaShortcut(runShortcut)}
            onClick={() => runFromToolbar("current")}
            disabled={running}
          >
            <Play aria-hidden size={13} strokeWidth={1.8} />
            <span className={NARROW_LABEL}>{strings.query.runCurrent}</span>
          </button>
          <MenuButton
            label={strings.query.runMenu}
            title={strings.query.runMenu}
            menuLabel={strings.query.runMenuLabel}
            align="end"
            disabled={running}
            className={`${btn} -ml-px rounded-l-none px-1`}
            items={[
              { label: strings.query.runCurrent, shortcut: runShortcut, onSelect: () => runFromToolbar("current") },
              { label: strings.query.runAll, shortcut: runAllShortcut, onSelect: () => runFromToolbar("all") },
            ]}
          >
            <ChevronDown aria-hidden size={13} strokeWidth={1.8} />
          </MenuButton>
        </div>
      </div>
      <div className="flex min-h-0 flex-1">
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="min-h-0 flex-1 basis-1/2">
            <SqlEditor
              onView={(v) => {
                viewRef.current = v;
                // The tab became active from the keyboard (its opener went with the old
                // tab): typing and Ctrl+Space go to the editor at once.
                if (!v) return;
                // Opened by the user (Ctrl+T, palette): the editor takes the focus even
                // when the palette or the tab bar still holds it (#39).
                const wanted = useWorkspaces.getState().focusTabId === tab.id;
                if (wanted) useWorkspaces.getState().clearFocusTab();
                // A modal that holds the focus keeps it. An idle focus is not taken from
                // the other pane of a split (both panes mount their tabs at once).
                const inModal = document.activeElement?.closest('[role="dialog"], [aria-modal="true"]');
                if ((wanted && !inModal) || (focusIsIdle() && paneFocusedRef.current)) v.focus();
              }}
              tabId={tab.id}
              value={text}
              onChange={onChange}
              dialect={dialect}
              onRun={(m) => runModeRef.current(m)}
              completionSource={completionSource}
              onNotice={setNotice}
              onSelectionChange={(s) => {
                selRef.current = s;
              }}
            />
          </div>
          <div className="min-h-0 flex-1 basis-1/2 border-t border-border">
            <ResultsPanel
              run={run}
              dialect={dialect}
              onShownRow={setShownRow}
              onToggleDetails={toggleDetails}
              focusRequest={gridFocus}
              onExport={exportable ? exportResult : undefined}
            />
          </div>
        </div>
        {/* Right of the editor and the results, as right of a table tab's grid. */}
        {detailsShown && (
          <RowDetailPanel
            workspaceId={wsId}
            object={null}
            data={detailsData}
            info={null}
            model={detailsModel}
            row={shownRow?.row ?? null}
            onClose={() => useChrome.getState().setRowDetails(false)}
            onEscape={() => {
              // Back to the results grid; the editor when no grid is shown (the Message view).
              if (detailsData) setGridFocus((n) => n + 1);
              else viewRef.current?.focus();
            }}
          />
        )}
      </div>
      {saveDialog && (
        <NameDialog
          title={strings.savedQueries.saveTitle}
          label={strings.savedQueries.nameLabel}
          initial=""
          confirm={strings.savedQueries.saveConfirm}
          cancel={strings.savedQueries.cancel}
          error={saveDialog.error}
          busy={saving}
          onSubmit={(name) => void saveAsOnce(name)}
          onCancel={() => setSaveDialog(null)}
        />
      )}
      {replaceName !== null && (
        <ConfirmDialog
          title={strings.savedQueries.replaceTitle}
          body={strings.savedQueries.replaceBody(replaceName)}
          confirm={strings.savedQueries.replaceConfirm}
          cancel={strings.savedQueries.cancel}
          onConfirm={() => void saveAsOnce(replaceName, true)}
          onCancel={() => setReplaceName(null)}
        />
      )}
      {pending && (
        <ConfirmRunDialog
          connectionName={workspace.name}
          envTag={env.envTag}
          safeMode={env.mode}
          statements={pending.stmts}
          flagged={pending.flagged}
          onCancel={() => setPending(null)}
          onRun={() => {
            const { stmts, written } = pending;
            setPending(null);
            void execute(stmts, true, written);
          }}
        />
      )}
    </div>
  );
}
