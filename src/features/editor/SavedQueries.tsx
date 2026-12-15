import { FileCode } from "lucide-react";
import { type MouseEvent, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useSavedQueries } from "../../stores/savedQueries";
import { type Workspace } from "../../stores/workspaces";
import { ContextMenu, type MenuAnchor, keyboardMenuAnchor, restoreFocusOnClose } from "../sidebar/ContextMenu";
import { SidebarSearch } from "../sidebar/SidebarSearch";
import { copyText, insertSql, runActiveTab } from "../sidebar/sqlActions";
import { ConfirmDialog, NameDialog } from "./Dialogs";
import { StatusText } from "../chrome/StatusText";

const S = strings.savedQueries;
const M = strings.sqlMenu;

/**
 * The sidebar's Queries tab: the connection's saved queries. A click opens one (in a new
 * linked SQL tab, or the tab already linked); the context menu runs, copies, inserts it
 * in the SQL tab on screen, renames or deletes it (confirmed).
 */
export function SavedQueries({ workspace }: { workspace: Workspace }) {
  const connectionId = workspace.connectionId;
  const list = useSavedQueries((s) => s.lists[connectionId]);
  const [search, setSearch] = useState("");
  const [loadError, setLoadError] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [renameError, setRenameError] = useState<string | null>(null);
  /** A rename in flight: the dialog's button is off, another press is dropped. */
  const [renameBusy, setRenameBusy] = useState(false);
  const [deleting, setDeleting] = useState<string | null>(null);
  /** After a delete: the row to focus ("" = the list itself, when no row is left to take it). */
  const [handoff, setHandoff] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const rows = useRef(new Map<string, HTMLButtonElement>());
  /** The open menu and its row's button (the focus goes back there on close). */
  const [menu, setMenu] = useState<{ name: string; anchor: MenuAnchor; trigger: HTMLElement } | null>(null);

  useEffect(() => {
    let live = true;
    useSavedQueries
      .getState()
      .load(connectionId)
      .then(
        () => live && setLoadError(false),
        () => live && setLoadError(true),
      );
    return () => {
      live = false;
    };
  }, [connectionId]);

  const shown = useMemo(() => {
    const q = search.trim().toLowerCase();
    return (list ?? []).filter((x) => !q || x.name.toLowerCase().includes(q));
  }, [list, search]);

  // The row that was deleted took the focus with it: it goes to the row now in its place.
  useLayoutEffect(() => {
    if (handoff === null) return;
    (rows.current.get(handoff) ?? listRef.current)?.focus();
    setHandoff(null);
  }, [handoff, shown]);

  const fail = (e: unknown) => setNotice(S.actionFailed(toAppError(e).message));
  const read = (name: string) => ipc.savedQueryRead(connectionId, name);

  const open = (name: string) => {
    setNotice(null);
    return useSavedQueries.getState().open(workspace.id, name).catch(fail);
  };

  const rename = async (to: string) => {
    if (!renaming) return;
    if (to === renaming) return setRenaming(null);
    if (renameBusy) return;
    setRenameBusy(true);
    try {
      await useSavedQueries.getState().rename(connectionId, renaming, to);
      setRenaming(null);
      setRenameError(null);
    } catch (e) {
      setRenameError(toAppError(e).message);
    } finally {
      setRenameBusy(false);
    }
  };

  const remove = async () => {
    const name = deleting;
    setDeleting(null);
    if (!name) return;
    try {
      await useSavedQueries.getState().remove(connectionId, name);
      const at = shown.findIndex((x) => x.name === name);
      setHandoff((shown[at + 1] ?? shown[at - 1])?.name ?? "");
    } catch (e) {
      fail(e);
    }
  };

  const menuItems = (name: string) => [
    {
      label: M.run,
      run: () => {
        setNotice(null);
        useSavedQueries
          .getState()
          .open(workspace.id, name)
          .then(() => runActiveTab(workspace.id), fail);
      },
    },
    { label: M.copy, run: () => void read(name).then(copyText).catch(fail) },
    { label: M.insert, run: () => void read(name).then((sql) => insertSql(workspace.id, sql), fail) },
    {
      label: M.rename,
      run: () => {
        setRenameError(null);
        setRenaming(name);
      },
    },
    { label: M.delete, run: () => setDeleting(name) },
  ];

  return (
    <section aria-label={S.label} className="flex min-h-0 flex-1 flex-col">
      <SidebarSearch label={S.search} placeholder={S.searchPlaceholder} value={search} onChange={setSearch} />
      <div ref={listRef} tabIndex={-1} className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-1 outline-none focus-visible:focus-ring-inset">
        {loadError && <p className="px-1.5 py-1 text-danger-text">{S.loadFailed}</p>}
        {notice && (
          <p role="alert" className="px-1.5 py-1 text-danger-text">
            {notice}
          </p>
        )}
        <StatusText
          text={
            list?.length === 0 && !loadError ? S.empty : list && list.length > 0 && shown.length === 0 ? S.noMatch : null
          }
          className="px-1.5 py-1 text-text-2"
        />
        {shown.length > 0 && (
          <ul>
            {shown.map((q) => (
              <li key={q.name}>
                <button
                  type="button"
                  ref={(el) => {
                    if (el) rows.current.set(q.name, el);
                    else rows.current.delete(q.name);
                  }}
                  aria-label={S.open(q.name)}
                  {...tip(q.name)}
                  onClick={() => void open(q.name)}
                  onContextMenu={(e: MouseEvent<HTMLButtonElement>) => {
                    e.preventDefault();
                    setMenu({ name: q.name, anchor: { x: e.clientX, y: e.clientY }, trigger: e.currentTarget });
                  }}
                  onKeyDown={(e) => {
                    const anchor = keyboardMenuAnchor(e);
                    if (anchor) setMenu({ name: q.name, anchor, trigger: e.currentTarget });
                  }}
                  className="flex h-6 w-full items-center gap-1.5 rounded-md px-1.5 text-left whitespace-nowrap text-text outline-none hover:bg-seg-sel focus-visible:focus-ring-inset"
                >
                  <FileCode aria-hidden size={14} strokeWidth={1.5} className="shrink-0 text-text-2" />
                  <span className="min-w-0 truncate">{q.name}</span>
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
      {menu && (
        <ContextMenu
          label={S.menuLabel}
          anchor={menu.anchor}
          items={menuItems(menu.name)}
          onClose={(reason, pressed) => {
            setMenu(null);
            const { trigger } = menu;
            restoreFocusOnClose(
              reason,
              () => {
                if (trigger.isConnected) trigger.focus();
              },
              pressed,
            );
          }}
        />
      )}
      {renaming !== null && (
        <NameDialog
          title={S.renameTitle}
          label={S.nameLabel}
          initial={renaming}
          confirm={S.renameConfirm}
          cancel={S.cancel}
          error={renameError}
          busy={renameBusy}
          onSubmit={(name) => void rename(name)}
          onCancel={() => setRenaming(null)}
        />
      )}
      {deleting !== null && (
        <ConfirmDialog
          title={S.deleteTitle}
          body={S.deleteBody(deleting)}
          confirm={S.deleteConfirm}
          cancel={S.cancel}
          danger
          onConfirm={() => void remove()}
          onCancel={() => setDeleting(null)}
        />
      )}
    </section>
  );
}
