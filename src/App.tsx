import { useEffect, useRef, useState } from "react";
import { SettingsDialog } from "./features/settings/SettingsDialog";
import { useFontShortcuts } from "./features/settings/useFontShortcuts";
import { UpdateDialog } from "./features/updates/UpdateDialog";
import { UpdateQuestion } from "./features/updates/UpdateQuestion";
import { installBrowserKeyGuard, installContextMenuGuard } from "./lib/browserDefaults";
import { useAction } from "./lib/keymap";
import { isWindows } from "./lib/platform";
import { useMenuActions } from "./lib/useMenuActions";
import { ConnectPrompt } from "./features/connections/ConnectPrompt";
import { ConnectionForm } from "./features/connections/ConnectionForm";
import { ImportDialog } from "./features/connections/ImportDialog";
import { ConnectionList } from "./features/connections/ConnectionList";
import { RepairNotice } from "./features/connections/RepairNotice";
import { DataFolderNotice } from "./features/connections/DataFolderNotice";
import { SessionSkippedNotice } from "./features/chrome/SessionSkippedNotice";
import { WelcomePane } from "./features/connections/WelcomePane";
import { flowPrompts, flowTarget, lowersSsl, useConnectFlow } from "./features/connections/useConnectFlow";
import { sqliteFileDraft } from "./features/connections/connectionDraft";
import { isHostKeyChanged, toAppError } from "./lib/errors";
import * as ipc from "./lib/ipc";
import { AppToolbar } from "./features/chrome/AppToolbar";
import { ResizeHandles } from "./features/chrome/ResizeHandles";
import { TooltipLayer } from "./features/chrome/TooltipLayer";
import { CommandPalette } from "./features/palette/CommandPalette";
import { useWindowTitle } from "./features/workspace/useWindowTitle";
import { OpenConnectionsColumn } from "./features/chrome/OpenConnectionsColumn";
import { type SettingsSectionRequest, useChrome, useOnRequest } from "./stores/chrome";
import { CloseConfirm } from "./features/workspace/CloseConfirm";
import { QueryTabConnectConfirm } from "./features/workspace/QueryTabConnectConfirm";
import { ReconnectConfirm } from "./features/workspace/ReconnectConfirm";
import { ConfirmDialog } from "./features/workspace/ConfirmDialog";
import { WorkspaceView } from "./features/workspace/WorkspaceView";
import { TransferDialogs } from "./features/transfer/TransferDialogs";
import { strings } from "./lib/strings";
import type { AppError, ConnectionConfig } from "./lib/types";
import { tabStops } from "./lib/useModalFocus";
import { useConnections } from "./stores/connections";
import { useFlags } from "./stores/flags";
import { restoreSession, startSessionAutosave } from "./stores/session";
import { useUpdates } from "./stores/updates";
import { useWorkspaces } from "./stores/workspaces";
import { useSyncRef } from "./lib/useSyncRef";

type View = "connections" | "workspace";

function App() {
  const items = useConnections((s) => s.items);
  const load = useConnections((s) => s.load);
  const [view, setView] = useState<View>("connections");
  /** The row selected in the connection list. */
  const [selectedId, setSelectedId] = useState<string | null>(null);
  /**
   * The form shown on the connections screen in place of the list: a saved connection,
   * or null for a new one (`draft`: its starting values, Open SQLite file…); no form shows
   * the list. `seq` remounts the form for each new opening (fresh state, focus on its
   * first field), not after a save. `caFocus` counts the requests to focus its CA… button
   * ("Provide the CA certificate" after a refused certificate, #588).
   */
  const [form, setForm] = useState<{
    connection: ConnectionConfig | null;
    draft?: ConnectionConfig;
    seq: number;
    caFocus?: number;
  } | null>(null);
  const formSeq = useRef(0);
  /** The open form holds unsaved edits (ConnectionForm's onDirtyChange). */
  const formDirty = useRef(false);
  /** An action that would drop the form's unsaved edits, waiting for Discard. */
  const [discardAsk, setDiscardAsk] = useState<{ run: () => void; name: string; focus: Element | null } | null>(
    null,
  );
  const [importDialog, setImportDialog] = useState(false);
  // What the webview would do by itself as a browser (lib/browserDefaults.ts): its context
  // menu (Reload, Back…) everywhere, and WebView2's browser keys (F5, Ctrl+P, Ctrl+F…) on
  // Windows. Either could reload the page and drop pending edits.
  useEffect(() => {
    const stopMenu = installContextMenuGuard(window);
    const stopKeys = isWindows() ? installBrowserKeyGuard(window) : () => {};
    return () => {
      stopMenu();
      stopKeys();
    };
  }, []);
  /** Experimental features (`TABLEMAX_EXPERIMENTAL`), all off until the backend says otherwise. */
  const flags = useFlags();
  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const f = await ipc.appFlags();
        if (live && f) useFlags.setState(f);
      } catch {
        // Left off: an experimental feature never shows by mistake.
      }
    })();
    return () => {
      live = false;
    };
  }, []);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // The section the dialog opens on (null: General).
  const [settingsSection, setSettingsSection] = useState<SettingsSectionRequest | null>(null);
  const openSettings = (section: SettingsSectionRequest | null) => {
    setSettingsSection(section);
    setSettingsOpen(true);
  };
  const listSearch = useRef<HTMLInputElement>(null);
  /** Where the focus goes once the list is back on screen: its search, or the selected row. */
  const pendingFocus = useRef<"search" | "row" | null>(null);
  /** Runs `action`, which drops the open form, at once, or after Discard if it has unsaved edits. */
  const unlessDirty = (action: () => void) => {
    if (form && formDirty.current) {
      setDiscardAsk({ run: action, name: form.connection?.name ?? "", focus: document.activeElement });
    } else action();
  };
  const dropForm = () => {
    formDirty.current = false;
    setForm(null);
  };
  /**
   * A fresh form on the connections screen (null: a new connection); the same connection's
   * form stays. `focusCa`: its CA… button takes the focus (#588).
   */
  const showForm = (cfg: ConnectionConfig | null, focusCa = false) => {
    if (cfg && form?.connection?.id === cfg.id) {
      setView("connections");
      if (focusCa) setForm((f) => f && { ...f, caFocus: (f.caFocus ?? 0) + 1 });
      return;
    }
    unlessDirty(() => {
      if (cfg) setSelectedId(cfg.id);
      // A connect error of the previous form is not about this one (#597).
      setLoadError(null);
      formDirty.current = false;
      formSeq.current += 1;
      setForm({ connection: cfg, seq: formSeq.current, ...(focusCa ? { caFocus: 1 } : {}) });
      setView("connections");
    });
  };
  /**
   * Open SQLite file… (welcome pane, palette; #117): the SQLite file picker, then a new
   * connection's form on the chosen file, unsaved — Connect saves and opens it, like any
   * new connection; nothing is written before. Cancelling the picker changes nothing; a
   * picker failure shows on the connections screen. A form with edits is asked about first.
   */
  const openSqliteFile = () =>
    unlessDirty(async () => {
      let path: string | null;
      try {
        path = await ipc.filePick("sqlite");
      } catch (e) {
        setLoadError(toAppError(e).message);
        return;
      }
      if (path === null) return;
      setLoadError(null);
      formDirty.current = false;
      formSeq.current += 1;
      setForm({ connection: null, draft: sqliteFileDraft(path), seq: formSeq.current });
      setView("connections");
    });
  /** The form's back button: the list, the focus on the selected row (else the search). */
  const closeForm = () =>
    unlessDirty(() => {
      dropForm();
      pendingFocus.current = "row";
    });
  const workspaces = useWorkspaces((s) => s.workspaces);
  const activeWorkspaceId = useWorkspaces((s) => s.activeWorkspaceId);
  const openWorkspace = useWorkspaces((s) => s.openWorkspace);
  const setActiveWorkspace = useWorkspaces((s) => s.setActiveWorkspace);
  const activeWorkspace = workspaces.find((w) => w.id === activeWorkspaceId) ?? null;
  const showWorkspace = view === "workspace" && activeWorkspace !== null;
  useWindowTitle(showWorkspace ? activeWorkspace : null);
  const [loadError, setLoadError] = useState<string | null>(null);
  /** Why the last connect of a disconnected (restored) workspace failed. */
  const [connectError, setConnectError] = useState<{ connectionId: string; message: string } | null>(
    null,
  );
  const connectRequest = useWorkspaces((s) => s.connectRequest);
  /** Connection of the workspace on screen (null on the connections view), read when a connect fails. */
  const shownConnection = useRef<string | null>(null);
  useSyncRef(shownConnection, showWorkspace ? activeWorkspace.connectionId : null);
  /**
   * Connections whose Connect was cancelled (#608): an open that the backend finished before
   * the cancel reached it is closed when its answer lands (one that reconnected a restored
   * workspace in place stays, as it was before).
   */
  const cancelledOpens = useRef(new Set<string>());
  // Each open is bound to its connection; a newer open supersedes a pending one.
  const openFlow = useConnectFlow(
    async (s, cfg: ConnectionConfig) => {
      const existed = useWorkspaces.getState().workspaces.some((w) => w.connectionId === cfg.id);
      await openWorkspace(cfg.id, s.password, s.sshSecret, s.acceptFingerprint);
      if (cancelledOpens.current.delete(cfg.id)) {
        const late = existed ? undefined : useWorkspaces.getState().workspaces.find((w) => w.connectionId === cfg.id);
        if (late) await useWorkspaces.getState().closeWorkspace(late.id);
        return false;
      }
      return true;
    },
    {
      // A refused TLS (#588), on the user's click only: the saved connection, as it is in the
      // store now (another window may have changed it since the flow started), takes the lower
      // mode through the ordinary save, then it connects again. A weaker mode does not take
      // the stored DB password along (#597, `store::secret_follows`): the save asks for it, once,
      // and the answer goes on to the connect; the SSH secret ignores the database's TLS. Its
      // clean form shows the saved mode.
      lowerSsl: async (mode, s, cfg) => {
        const current = useConnections.getState().items.find((c) => c.id === cfg.id) ?? cfg;
        const lowered = { ...current, ssl: { ...current.ssl, mode } };
        const saved = await useConnections.getState().save(lowered, s.password, s.sshSecret);
        if (!formDirty.current) setForm((f) => (f && f.connection?.id === saved.id ? { ...f, connection: saved } : f));
        return saved;
      },
      canLower: lowersSsl,
      provideCa: (cfg) => showForm(cfg, true),
      // "No password" in the password prompt (#608): the saved connection takes the None
      // password mode through the ordinary save (the user's explicit choice; nothing is
      // stored), then it connects without one, and never asks again.
      noPassword: async (s, cfg) => {
        const current = useConnections.getState().items.find((c) => c.id === cfg.id) ?? cfg;
        const saved = await useConnections.getState().save({ ...current, passwordMode: "none" }, null, s.sshSecret);
        if (!formDirty.current) setForm((f) => (f && f.connection?.id === saved.id ? { ...f, connection: saved } : f));
        return saved;
      },
    },
  );

  // Mod+, opens the settings (a modifier combo, so it is fine while typing; not over a modal).
  useAction("settings.open", () => openSettings(null));
  // The macOS menu's "Settings…" (event `menu-action`): the same action, by its id.
  // "Check for Updates…" of the same menu: a manual check, answered in the update dialog.
  useMenuActions({
    "settings.open": () => openSettings(null),
    "updates.check": () => void useUpdates.getState().checkNow({ dialog: true }),
  });
  // The gears of the toolbar (connections screen) and of the sidebar footer.
  useOnRequest(
    useChrome((s) => s.settingsRequest),
    () => openSettings(useChrome.getState().settingsSection),
  );
  useFontShortcuts();
  // Spec §5.3 / §5.5: Ctrl+N a new connection's form, Ctrl+Shift+K the connection list,
  // from anywhere (a workspace included).
  useAction("connection.new", () => showForm(null));
  /** Ctrl+Shift+K and the palette's Show connections: the list, its search focused. */
  const showConnections = () =>
    unlessDirty(() => {
      dropForm();
      setView("connections");
      // The list already on screen takes the focus now; otherwise once it is rendered.
      if (listSearch.current) listSearch.current.focus();
      else pendingFocus.current = "search";
    });
  useAction("connection.open", showConnections);
  useEffect(() => {
    const want = pendingFocus.current;
    if (!want || !listSearch.current) return;
    pendingFocus.current = null;
    const row = want === "row" ? document.querySelector<HTMLElement>('[role="option"][aria-selected="true"]') : null;
    (row ?? listSearch.current).focus();
  });

  // Connections first (a restored workspace takes its name and color from its
  // connection), then the last session, disconnected: nothing connects at startup.
  // Without the connections the session is neither restored nor overwritten.
  useEffect(() => {
    let live = true;
    const stopAutosave = startSessionAutosave();
    load().then(
      async () => {
        await restoreSession();
        if (live && useWorkspaces.getState().activeWorkspaceId) setView("workspace");
      },
      (e) => setLoadError(toAppError(e).message),
    );
    return () => {
      live = false;
      stopAutosave();
    };
  }, [load]);

  // An already open workspace is just activated (openWorkspace never prompts for it);
  // otherwise missing secrets and unknown host keys are asked for by the flow.
  const open = async (
    cfg: ConnectionConfig,
    password: string | null = null,
    sshSecret: string | null = null,
    after: AppError | null = null,
  ) => {
    setLoadError(null);
    setConnectError(null);
    cancelledOpens.current.delete(cfg.id);
    try {
      const initial = { password, sshSecret, acceptFingerprint: null };
      if (await openFlow.start(initial, cfg, flowTarget(cfg), after)) {
        // A form with unsaved edits (another connection opened from the palette) stays
        // for when the user comes back to the connections screen.
        if (!formDirty.current) setForm(null);
        setView("workspace");
        return true;
      }
      return false;
    } catch (e) {
      const message = toAppError(e).message;
      // A restored workspace stays in place, disconnected: its view shows the error.
      // Started from the connections view (list, form), the error shows there too.
      const ws = useWorkspaces.getState().workspaces.find((w) => w.connectionId === cfg.id);
      const disconnected = ws !== undefined && ws.status !== "connected";
      if (disconnected) setConnectError({ connectionId: cfg.id, message });
      if (!disconnected || shownConnection.current !== cfg.id) setLoadError(message);
      return false;
    }
  };

  /**
   * Cancel of the form's Connect (#608): the flow ends at once (its prompt included) and the
   * backend stops the open where it is, leaving nothing open.
   */
  const cancelOpen = (connectionId: string) => {
    cancelledOpens.current.add(connectionId);
    openFlow.abort();
    void ipc.workspaceOpenCancel(connectionId).catch(() => {});
  };

  /**
   * Reconnect on a connected workspace (#123): in place, no prompt (the secrets it was opened
   * with, else the keyring). A failure leaves it disconnected. An error the connect flow
   * prompts for (a secret no longer in the keyring, an unknown host key) runs that flow at
   * once; any other is shown, a changed host key with its warning, and the next Reconnect
   * runs the flow.
   */
  const reconnectLive = async (wsId: string, connectionId: string) => {
    setConnectError(null);
    try {
      await useWorkspaces.getState().reconnectWorkspace(wsId);
    } catch (e) {
      const err = toAppError(e);
      const cfg = useConnections.getState().items.find((c) => c.id === connectionId);
      if (cfg && flowPrompts(err, flowTarget(cfg), cfg)) {
        // At its prompt: the secrets just refused are not tried again first (#597).
        void open(cfg, null, null, err);
        return;
      }
      const message = isHostKeyChanged(err) ? strings.ssh.hostKeyChanged(err.message, err.host, err.offending) : err.message;
      setConnectError({ connectionId, message });
    }
  };

  // Activating a disconnected workspace (one of its tabs, the workspace itself or its
  // Reconnect button) runs the same flow as opening it, prompts included.
  useEffect(() => {
    if (!connectRequest) return;
    useWorkspaces.getState().clearConnectRequest();
    const ws = useWorkspaces.getState().workspaces.find((w) => w.id === connectRequest.workspaceId);
    if (ws && connectRequest.live) {
      void reconnectLive(ws.id, ws.connectionId);
      return;
    }
    const cfg = ws && useConnections.getState().items.find((c) => c.id === ws.connectionId);
    // A SQL tab asked for while disconnected (#371) opens once this connect succeeded; a
    // failed, cancelled or superseded connect drops it (the request ends with this connect).
    if (cfg) void open(cfg).then((ok) => useWorkspaces.getState().settleQueryTab(cfg.id, ok));
    else if (ws) useWorkspaces.getState().settleQueryTab(ws.connectionId, false);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- runs once per request
  }, [connectRequest]);

  const shownConnectError =
    showWorkspace && connectError?.connectionId === activeWorkspace.connectionId ? connectError.message : null;

  return (
    <div className="flex h-screen flex-col bg-bg text-fg">
      <AppToolbar
        workspace={showWorkspace ? activeWorkspace : null}
        connectError={shownConnectError}
        onEditConnection={(cfg) => showForm(cfg)}
      />
      {/* Above every view: a data folder that cannot be written is said at start (#593). */}
      <DataFolderNotice />
      <SessionSkippedNotice />
      <div className="flex min-h-0 flex-1">
        {workspaces.length > 0 && (
          <OpenConnectionsColumn
            connectionsActive={!showWorkspace}
            onShowConnections={() => setView("connections")}
            onSelectWorkspace={(id) => {
              setActiveWorkspace(id);
              setView("workspace");
            }}
          />
        )}
        {showWorkspace ? (
          <main className="min-w-0 flex-1">
            <WorkspaceView
              key={activeWorkspace.id}
              workspace={activeWorkspace}
              connectError={shownConnectError}
            />
          </main>
        ) : form ? null : (
          <>
            <WelcomePane
              onCreate={() => showForm(null)}
              onImport={() => setImportDialog(true)}
              onOpenSqlite={openSqliteFile}
            />
            <main className="flex min-w-0 flex-1 flex-col">
              {loadError && <p className="bg-content px-4 py-2 text-danger-text">{loadError}</p>}
              <RepairNotice />
              <ConnectionList
                items={items}
                selectedId={selectedId}
                searchRef={listSearch}
                onSelect={(cfg) => setSelectedId(cfg.id)}
                onOpen={(cfg) => open(cfg)}
                onEdit={(cfg) => showForm(cfg)}
                onNew={() => showForm(null)}
              />
            </main>
          </>
        )}
        {/* The form stays mounted (hidden) behind a workspace: its unsaved edits wait there. */}
        {form && (
          <main hidden={showWorkspace} className="min-w-0 flex-1 overflow-y-auto bg-content">
            {loadError && <p className="mx-auto w-[620px] max-w-full px-5 pt-3 text-danger-text">{loadError}</p>}
            <ConnectionForm
              key={form.seq}
              connection={form.connection}
              draft={form.draft}
              caFocusRequest={form.caFocus}
              active={!showWorkspace}
              sqlserver={flags.sqlserver}
              redis={flags.redis}
              clickhouse={flags.clickhouse}
              onDirtyChange={(dirty) => {
                formDirty.current = dirty;
              }}
              onSaved={(cfg) => {
                // Clean at once: open() reads the flag right after a Connect's save.
                formDirty.current = false;
                setSelectedId(cfg.id);
                setForm((f) => f && { ...f, connection: cfg });
              }}
              onDeleted={() => {
                setSelectedId(null);
                dropForm();
                pendingFocus.current = "search";
              }}
              onConnect={async (c, password, sshSecret) => {
                await open(c, password, sshSecret);
              }}
              onCancelConnect={cancelOpen}
              // A connect error above the form is about settings the user has now changed (#597).
              onStale={() => setLoadError(null)}
              onClose={closeForm}
            />
          </main>
        )}
      </div>
      {settingsOpen && (
        <SettingsDialog initialSection={settingsSection ?? undefined} onClose={() => setSettingsOpen(false)} />
      )}
      {/* After the settings: an update found by their Check Now shows above them. */}
      <UpdateQuestion />
      <UpdateDialog />
      {importDialog && <ImportDialog onClose={() => setImportDialog(false)} />}
      <TransferDialogs />
      <ReconnectConfirm />
      <QueryTabConnectConfirm />
      {discardAsk && (
        <ConfirmDialog
          title={strings.connections.discardTitle}
          message={strings.connections.discardMessage(discardAsk.name)}
          confirmLabel={strings.connections.discardOk}
          cancelLabel={strings.connections.discardCancel}
          // Asked from the palette, the element that had the focus (its field) is gone:
          // Cancel goes back to the form whose edits it kept.
          fallbackFocus={() => {
            const formEl = document.querySelector<HTMLElement>("form[data-connection-form]");
            return formEl ? tabStops(formEl)[0] : null;
          }}
          onConfirm={() => {
            setDiscardAsk(null);
            discardAsk.run();
          }}
          onCancel={() => {
            setDiscardAsk(null);
            if (discardAsk.focus instanceof HTMLElement) discardAsk.focus.focus();
          }}
        />
      )}
      <CommandPalette
        onOpenConnection={(cfg) => void open(cfg)}
        onNewConnection={() => showForm(null)}
        onShowConnections={showConnections}
        onOpenSqliteFile={openSqliteFile}
        onShowWorkspace={() => setView("workspace")}
      />
      <ConnectPrompt
        flow={openFlow}
        connectionName={openFlow.context?.name ?? ""}
        // Asked after "connect without verifying / encryption": why the saved one is not used (#597).
        note={openFlow.afterLowering && openFlow.prompt?.kind === "password" ? strings.form.passwordWeakerTls : null}
      />
      <ResizeHandles />
      {/* Last in the document: the window question stacks above every other root overlay. */}
      <CloseConfirm />
      <TooltipLayer />
    </div>
  );
}

export default App;
