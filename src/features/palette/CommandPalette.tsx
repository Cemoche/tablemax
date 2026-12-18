import { Command } from "cmdk";
import { type KeyboardEvent, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { effectiveShortcut, isKeymapActionId, useAction } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { isModalOpen } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import type { ConnectionConfig } from "../../lib/types";
import { useFocusTrap } from "../../lib/useModalFocus";
import { resolveOpener } from "../../lib/useRestoreFocus";
import { catalogKey, useCatalog } from "../../stores/catalog";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { useSettings } from "../../stores/settings";
import { useWindowClose } from "../../stores/windowClose";
import { type Workspace, capabilitiesOf, useWorkspaces } from "../../stores/workspaces";
import { focusActiveTab, inUnfocusedPane, restoreFocus } from "../workspace/focusActiveTab";
import { tabKindLabel, tabTitle } from "../workspace/tabInfo";
import { type ActionCtx, visibleActions } from "./actions";
import { rank } from "./fuzzy";
import { StatusText } from "../chrome/StatusText";

/** At most this many items are rendered per group (a 5 000-table schema stays fluid). */
export const MAX_PER_GROUP = 200;

/** A query starting with it lists the actions (Open Anything, spec §5.5); the placeholder (strings.ts) names it. */
export const ACTION_PREFIX = ">";

type Mode = "all";
type Sub = "schema" | "database" | null;

interface Props {
  /** Opens a saved connection through App's connect flow (prompts included). */
  onOpenConnection: (cfg: ConnectionConfig) => void;
  /** Shows the new-connection form. */
  onNewConnection: () => void;
  /** Shows the connection list (as Ctrl+Shift+K). */
  onShowConnections: () => void;
  /** Open SQLite file…: the picker, then a new connection's form on the file (#117). */
  onOpenSqliteFile: () => void;
  /** Called after the palette activates something of the workspace, so App shows it. */
  onShowWorkspace: () => void;
}

// Rows of 40 px (spec §2.3, Open Anything).
const itemClass =
  "group flex h-10 cursor-pointer items-center justify-between gap-3 rounded-sm px-2 data-[selected=true]:bg-accent-strong data-[selected=true]:text-accent-contrast";
// A row's secondary label (kind, environment, shortcut) at 70 %, opaque on the selected row:
// white at 70 % over --accent-strong reads only ≈3.5:1 (#107).
const hintClass = "text-sm opacity-70 group-data-[selected=true]:opacity-100";
const headingClass =
  "[&_[cmdk-group-heading]]:px-2 [&_[cmdk-group-heading]]:py-1 [&_[cmdk-group-heading]]:text-sm [&_[cmdk-group-heading]]:text-muted";

/** The active workspace, read when needed: the closed palette subscribes to no store. */
function activeWorkspace(): Workspace | null {
  const s = useWorkspaces.getState();
  return s.workspaces.find((w) => w.id === s.activeWorkspaceId) ?? null;
}

/**
 * Open Anything (Mod+P) and the database / schema picker (Mod+K). This part holds the open
 * state and the shortcuts and reads no store while closed, so workspace, catalog and
 * connection changes do not re-render it (#41); `PaletteBody`, mounted while open, follows them.
 */
export function CommandPalette(props: Props) {
  const [mode, setMode] = useState<Mode | null>(null);
  const [query, setQuery] = useState("");
  const [sub, setSub] = useState<Sub>(null);
  const [subError, setSubError] = useState<string | null>(null);
  const [databases, setDatabases] = useState<string[] | null>(null);
  const returnFocus = useRef<Element | null>(null);
  /** The query a sub-list gives back on Escape: the actions when it was opened from them. */
  const subReturn = useRef("");
  /** Bumped by each database list request and on leaving it: a late answer is dropped (#41). */
  const subRequest = useRef(0);

  const openPalette = (m: Mode) => {
    // An open menu's item is about to vanish: its own opener is the element to come back to.
    returnFocus.current = resolveOpener();
    setQuery("");
    setSub(null);
    setSubError(null);
    setMode(m);
  };
  const close = () => {
    subRequest.current++;
    setMode(null);
    setSub(null);
    const el = returnFocus.current;
    returnFocus.current = null;
    if (!(el instanceof HTMLElement)) return;
    // Not into the pane that is not the focused one (split view): its content takes it.
    if (inUnfocusedPane(el)) focusActiveTab();
    else el.focus();
  };
  /**
   * Closes, runs the action (palette still mounted, so an action may focus its own
   * target), then gives focus back to the opener only if nothing else holds it, the opener
   * still exists and is not in the pane the action left (split view: a tab shown in the other
   * pane focuses that pane, which keeps it): a tab or object the action opened keeps its own focus.
   */
  const closeAfter = (fn: () => void) => {
    const el = returnFocus.current;
    returnFocus.current = null;
    subRequest.current++;
    setMode(null);
    setSub(null);
    fn();
    setTimeout(() => {
      const active = document.activeElement;
      if (active && active !== document.body) return;
      restoreFocus(el);
    }, 0);
  };
  const toggle = (m: Mode) => {
    if (mode === null) {
      if (!isModalOpen()) openPalette(m);
    } else if (mode === m) close();
    else {
      setMode(m);
      setSub(null);
      setQuery("");
    }
  };
  // The window's close question (it comes from outside the page) takes over: an open palette
  // closes, so no backdrop of ours covers the question that holds the focus.
  const windowQuestion = useWindowClose((s) => s.request !== null);
  useEffect(() => {
    if (!windowQuestion || mode === null) return;
    // The question holds the focus: the palette must not give it back to its opener.
    returnFocus.current = null;
    close();
  }, [windowQuestion]);
  // The palette is itself aria-modal, so its own chords must work while it is open.
  useAction("palette.all", () => toggle("all"), { allowInModal: true });
  // Mod+K: straight to the database list (PostgreSQL), else the schema list.
  useAction("database.open", () => openPicker(), { allowInModal: true });
  // The toolbar's Open anything and database buttons.
  const request = useChrome((s) => s.paletteRequest);
  useOnRequest(request?.seq ?? 0, () => {
    if (request?.kind === "database") openPicker();
    else if (mode === null) toggle("all");
  });

  const enterSub = (s: Exclude<Sub, null>, back = "") => {
    subReturn.current = back;
    setSub(s);
    setQuery("");
    setSubError(null);
    const seq = ++subRequest.current;
    const workspace = activeWorkspace();
    if (s === "database" && workspace) {
      setDatabases(null);
      ipc.databasesList(workspace.id).then(
        (names) => {
          if (seq === subRequest.current) setDatabases(names);
        },
        (e) => {
          if (seq === subRequest.current) setSubError(`${strings.palette.loadSubFailed}: ${toAppError(e).message}`);
        },
      );
    }
  };
  /** Opens the palette on the database (or schema) list of a connected workspace. */
  const openPicker = () => {
    const workspace = activeWorkspace();
    if (!workspace || workspace.status !== "connected") return;
    const target: Exclude<Sub, null> | null = capabilitiesOf(workspace).databaseSwitch
      ? "database"
      : workspace.schemas.length > 0
        ? "schema"
        : null;
    if (!target) return;
    if (mode === null) {
      if (isModalOpen()) return;
      returnFocus.current = document.activeElement;
      setMode("all");
    } else if (sub === target) {
      close();
      return;
    }
    enterSub(target);
  };
  const back = () => {
    subRequest.current++;
    setSub(null);
    setQuery(subReturn.current);
    setSubError(null);
  };

  if (mode === null) return null;
  return (
    <PaletteBody
      {...props}
      query={query}
      setQuery={setQuery}
      sub={sub}
      subError={subError}
      setSubError={setSubError}
      databases={databases}
      enterSub={enterSub}
      back={back}
      close={close}
      closeAfter={closeAfter}
    />
  );
}

interface BodyProps extends Props {
  query: string;
  setQuery: (query: string) => void;
  sub: Sub;
  subError: string | null;
  setSubError: (message: string | null) => void;
  databases: string[] | null;
  enterSub: (s: Exclude<Sub, null>, back?: string) => void;
  back: () => void;
  close: () => void;
  closeAfter: (fn: () => void) => void;
}

/** The open palette: the lists, following the workspaces, the catalog and the connections. */
function PaletteBody({
  onOpenConnection,
  onNewConnection,
  onShowConnections,
  onOpenSqliteFile,
  onShowWorkspace,
  query,
  setQuery,
  sub,
  subError,
  setSubError,
  databases,
  enterSub,
  back,
  close,
  closeAfter,
}: BodyProps) {
  const workspaces = useWorkspaces((s) => s.workspaces);
  const activeId = useWorkspaces((s) => s.activeWorkspaceId);
  const connections = useConnections((s) => s.items);
  const keymap = useSettings((s) => s.settings.keymap);
  const workspace = workspaces.find((w) => w.id === activeId) ?? null;
  const connected = workspace?.status === "connected";
  const schema = workspace?.currentSchema ?? null;
  const wsId = workspace?.id ?? null;
  const key = wsId && schema !== null ? catalogKey(wsId, schema) : null;
  const entry = useCatalog((s) => (wsId ? s.catalogs[wsId]?.[schema ?? ""] : undefined));
  const catalogError = useCatalog((s) => (key ? (s.errors[key] ?? null) : null));
  const catalogLoading = useCatalog((s) => (key ? s.loading[key] === true : false));
  // Tab stays in the palette (the shell gives the focus back on close); mounted only while open.
  const dialogRef = useRef<HTMLDivElement>(null);
  // Escape is the topmost modal's, wherever the focus is: back out of a sub-list, else close.
  useFocusTrap(dialogRef, true, () => (sub ? back() : close()));

  // The catalog loads once per (workspace, schema); only a connected workspace has one.
  useEffect(() => {
    if (connected && wsId && schema !== null) void useCatalog.getState().ensureCatalog(wsId, schema);
  }, [connected, wsId, schema]);

  const ctx: ActionCtx = {
    workspace,
    tab: workspace?.tabs.find((t) => t.id === workspace.activeTabId) ?? null,
    newConnection: onNewConnection,
    showConnections: onShowConnections,
    openSqliteFile: onOpenSqliteFile,
    pickSchema: () => enterSub("schema"),
    pickDatabase: () => enterSub("database"),
  };
  // Open Anything: objects (tables, tabs, connections) by default, the actions after ">".
  const actionMode = !sub && query.startsWith(ACTION_PREFIX);
  const actionQuery = query.slice(ACTION_PREFIX.length).trim();

  const tables = connected ? (entry?.catalog.tables ?? null) : null;
  const objects = useMemo(
    () => rank(actionMode ? [] : (tables ?? []), query, (t) => t.name, MAX_PER_GROUP),
    [tables, query, actionMode],
  );
  const tabs = useMemo(
    // By the title as shown: a key tab's label, not megabytes of key name.
    () => rank(workspace?.tabs ?? [], query, (t) => (workspace ? tabTitle(t, workspace) : t.title), MAX_PER_GROUP),
    [workspace, query],
  );
  const conns = useMemo(
    () => rank(connections, query, (c) => c.name, MAX_PER_GROUP),
    [connections, query],
  );
  const actions = actionMode ? rank(visibleActions(ctx), actionQuery, (a) => a.title, MAX_PER_GROUP).items : [];
  const schemaItems = useMemo(
    () => rank(workspace?.schemas ?? [], query, (n) => n, MAX_PER_GROUP),
    [workspace?.schemas, query],
  );
  // The current database is always in its list, with its ✓, also when the server does not
  // list it (a template database, #40).
  const currentDatabase = workspace?.database ?? null;
  const dbItems = useMemo(() => {
    const listed = databases ?? [];
    const all =
      databases !== null && currentDatabase !== null && !listed.includes(currentDatabase)
        ? [currentDatabase, ...listed]
        : listed;
    return rank(all, query, (n) => n, MAX_PER_GROUP);
  }, [databases, currentDatabase, query]);

  const run = (fn: () => void) => () => closeAfter(fn);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Backspace" && sub && query === "") {
      e.preventDefault();
      back();
    }
  };

  const objectsGroup = (
    <Command.Group heading={strings.palette.objects} className={headingClass}>
      {objects.items.map((t) => (
        <Command.Item
          key={t.name}
          value={`object:${t.name}`}
          className={itemClass}
          onSelect={run(() => {
            if (!workspace || schema === null) return;
            useWorkspaces.getState().openTableTab(workspace.id, { schema, name: t.name }, { preview: true });
            onShowWorkspace();
          })}
        >
          <span>{t.name}</span>
          <span className={hintClass}>
            {t.kind === "view" ? strings.sidebar.kinds.view : strings.sidebar.kinds.table}
          </span>
        </Command.Item>
      ))}
      {objects.total > objects.items.length && (
        <p className="px-2 py-1 text-sm text-muted">
          {strings.palette.truncated(objects.items.length, objects.total)}
        </p>
      )}
      {catalogError && (
        <p role="alert" className="px-2 py-1 text-danger-text">
          {`${strings.palette.loadFailed}: ${catalogError}`}
        </p>
      )}
      <StatusText text={catalogLoading && !tables ? strings.palette.loading : null} className="px-2 py-1 text-muted" />
    </Command.Group>
  );

  let body: ReactNode;
  let empty = false;
  if (sub) {
    const list = sub === "schema" ? schemaItems : dbItems;
    const current = sub === "schema" ? schema : (workspace?.database ?? null);
    empty = list.items.length === 0 && (sub === "schema" || databases !== null);
    body = (
      <Command.Group heading={sub === "schema" ? strings.palette.action.changeSchema : strings.palette.action.changeDatabase} className={headingClass}>
        {list.items.map((name) => (
          <Command.Item
            key={name}
            value={`${sub}:${name}`}
            className={itemClass}
            onSelect={() => {
              if (!workspace) return;
              if (sub === "schema") {
                closeAfter(() => useWorkspaces.getState().setSchema(workspace.id, name));
              } else {
                setSubError(null);
                useWorkspaces
                  .getState()
                  .switchDatabase(workspace.id, name)
                  .then(close, (e) => setSubError(`${strings.palette.switchFailed}: ${toAppError(e).message}`));
              }
            }}
          >
            <span>{name}</span>
            {name === current && <span aria-hidden="true">✓</span>}
          </Command.Item>
        ))}
        <StatusText
          text={sub === "database" && databases === null && !subError ? strings.palette.loading : null}
          className="px-2 py-1 text-muted"
        />
      </Command.Group>
    );
  } else {
    const showTabs = !actionMode && tabs.items.length > 0;
    const showConns = !actionMode && conns.items.length > 0;
    const showActions = actions.length > 0;
    const showObjects =
      !actionMode && (objects.items.length > 0 || catalogError !== null || (catalogLoading && !tables));
    empty = !showObjects && !showTabs && !showConns && !showActions;
    body = (
      <>
        {showObjects && objectsGroup}
        {showTabs && (
          <Command.Group heading={strings.palette.tabs} className={headingClass}>
            {tabs.items.map((t) => (
              <Command.Item
                key={t.id}
                value={`tab:${t.id}`}
                className={itemClass}
                onSelect={run(() => {
                  if (!workspace) return;
                  useWorkspaces.getState().activateTab(workspace.id, t.id);
                  onShowWorkspace();
                })}
              >
                <span>{workspace ? tabTitle(t, workspace) : t.title}</span>
                <span className={hintClass}>{tabKindLabel(t)}</span>
              </Command.Item>
            ))}
          </Command.Group>
        )}
        {showConns && (
          <Command.Group heading={strings.palette.connections} className={headingClass}>
            {conns.items.map((c) => (
              <Command.Item
                key={c.id}
                value={`connection:${c.id}`}
                className={itemClass}
                onSelect={run(() => onOpenConnection(c))}
              >
                <span>{c.name}</span>
                <span className={hintClass}>{strings.env[c.envTag]}</span>
              </Command.Item>
            ))}
          </Command.Group>
        )}
        {showActions && (
          <Command.Group heading={strings.palette.actions} className={headingClass}>
            {actions.map((a) => (
              <Command.Item
                key={a.id}
                value={`action:${a.id}`}
                className={itemClass}
                onSelect={() => {
                  const c: ActionCtx = {
                    ...ctx,
                    pickSchema: () => {
                      enterSub("schema", ACTION_PREFIX);
                    },
                    pickDatabase: () => {
                      enterSub("database", ACTION_PREFIX);
                    },
                  };
                  if (a.id === "schema.change" || a.id === "database.change") {
                    // Opens a sub-list: the palette stays.
                    a.run(c);
                  } else {
                    closeAfter(() => a.run(c));
                  }
                }}
              >
                <span>{a.title}</span>
                {isKeymapActionId(a.id) && effectiveShortcut(a.id, keymap) !== "" && (
                  <kbd className={`font-mono ${hintClass}`}>
                    {formatShortcut(effectiveShortcut(a.id, keymap))}
                  </kbd>
                )}
              </Command.Item>
            ))}
          </Command.Group>
        )}
      </>
    );
  }

  const placeholder = sub
    ? sub === "schema"
      ? strings.palette.schemaPlaceholder
      : strings.palette.databasePlaceholder
    : strings.palette.placeholder;

  return (
    <div
      className="fixed inset-0 z-modal flex items-start justify-center bg-bg/70 pt-[15vh]"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) close();
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={strings.palette.label}
        onKeyDown={onKeyDown}
        className="w-[36rem] max-w-[90vw] overflow-hidden rounded-sm border border-border bg-surface shadow-lg"
      >
        <Command shouldFilter={false} label={strings.palette.label}>
          <Command.Input
            autoFocus
            value={query}
            onValueChange={setQuery}
            placeholder={placeholder}
            aria-label={strings.palette.inputLabel}
            className="w-full border-b border-border bg-surface px-3 py-2 outline-none"
          />
          <Command.List className="max-h-[50vh] overflow-y-auto p-1">
            {body}
            <StatusText text={empty && !subError ? strings.palette.empty : null} className="px-2 py-3 text-muted" />
            {subError && (
              <p role="alert" className="px-2 py-1 text-danger-text">
                {subError}
              </p>
            )}
          </Command.List>
        </Command>
      </div>
    </div>
  );
}
