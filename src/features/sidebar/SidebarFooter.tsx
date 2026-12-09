import { ChevronDown, Plus } from "lucide-react";
import { useRef, useState } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { useFlags } from "../../stores/flags";
import { type Workspace, capabilitiesOf, useQueryTabKind, useWorkspaces } from "../../stores/workspaces";
import { databaseTipText, useStatsTip } from "../documents/statsTip";
import { ContextMenu, type MenuAnchor, restoreFocusOnClose } from "./ContextMenu";

const S = strings.sidebar;
const T = strings.collectionStructure.tip;

const iconButton =
  "flex h-6.5 w-7 items-center justify-center text-icon outline-none hover:bg-seg-sel disabled:text-icon-dim focus-visible:focus-ring-inset";

/** Reloads the sidebar's lists and rebuilds the catalog (the toolbar's Reload minus the table page). */
export function refreshSidebar(ws: Workspace) {
  useChrome.getState().requestReload(ws.id);
  void useCatalog.getState().refreshCatalog(ws.id, ws.currentSchema);
}

/**
 * A document workspace's database picker shows the selected database's statistics in its
 * tooltip, read when the pointer rests on it (`useStatsTip`) and cancelled when it leaves
 * (the database's reads are its own: no tab shares them). Nothing without the `mongodb`
 * flag and the documents capability.
 */
function useDatabaseStatsTip(workspace: Workspace) {
  const mongodb = useFlags((f) => f.mongodb);
  const tips = useStatsTip();
  const { id, currentSchema: db } = workspace;
  if (!mongodb || !capabilitiesOf(workspace).documents || !db) return undefined;
  const key = JSON.stringify([id, db]);
  return {
    label: `${T.database(db)}\n${tips.text(key) ?? T.loading}`,
    enter: () =>
      tips.enter(
        key,
        () => ipc.databaseStats(id, db).then(databaseTipText),
        () => void ipc.documentsCancel(id, { schema: db, name: "" }).catch(() => {}),
      ),
    leave: () => tips.leave(key),
  };
}

/**
 * The bottom of the sidebar (spec §2.3): [+ | ⌄] (new SQL tab; a menu with New SQL query
 * and Refresh) and the schema picker. The settings live at the bottom of the connections
 * column (#104). `schemaPicker` off: the tab above has its own (the key sidebar's databases).
 */
export function SidebarFooter({ workspace, schemaPicker = true }: { workspace: Workspace; schemaPicker?: boolean }) {
  const setSchema = useWorkspaces((s) => s.setSchema);
  // A new query tab: a SQL editor, or the command console of a key-value workspace.
  const queryKind = useQueryTabKind(workspace);
  const queryTabs = queryKind !== null;
  const newQueryLabel = queryKind === "console" ? strings.console.newConsole : S.newQuery;
  const [menu, setMenu] = useState<MenuAnchor | null>(null);
  const more = useRef<HTMLButtonElement>(null);
  const newQuery = () => useWorkspaces.getState().openQueryTab(workspace.id);
  const newQueryKey = formatShortcut(useEffectiveShortcut("query.new"));
  const dbTip = useDatabaseStatsTip(workspace);

  return (
    <div className="flex h-10 shrink-0 items-center gap-1.5 border-t border-sep px-2">
      <div className="flex shrink-0 items-center overflow-hidden rounded-md border border-pill-border bg-btn">
        {queryTabs && (
          <button type="button" aria-label={newQueryLabel} {...tip(newQueryLabel, newQueryKey)} onClick={newQuery} className={iconButton}>
            <Plus aria-hidden size={15} strokeWidth={1.6} />
          </button>
        )}
        <button
          ref={more}
          type="button"
          aria-label={S.more}
          {...tip(S.more)}
          aria-haspopup="menu"
          aria-expanded={menu !== null}
          onClick={() => {
            const r = more.current?.getBoundingClientRect();
            setMenu(menu ? null : { x: r?.left ?? 0, y: r?.top ?? 0 });
          }}
          className={`${iconButton} ${queryTabs ? "border-l border-pill-border" : ""}`}
        >
          <ChevronDown aria-hidden size={14} strokeWidth={1.6} />
        </button>
      </div>
      {schemaPicker && (
        <select
          aria-label={S.schema}
          {...tip(dbTip?.label ?? S.schema)}
          onPointerEnter={dbTip?.enter}
          onPointerLeave={dbTip?.leave}
          onFocus={dbTip?.enter}
          onBlur={dbTip?.leave}
          value={workspace.currentSchema ?? ""}
          disabled={workspace.schemas.length === 0}
          onChange={(e) => setSchema(workspace.id, e.target.value)}
          className="h-6.5 min-w-0 flex-1 rounded-md border border-pill-border bg-btn px-1.5 font-mono text-sm text-text outline-none focus-visible:focus-ring"
        >
          {workspace.schemas.map((s) => (
            <option key={s} value={s}>
              {s}
            </option>
          ))}
        </select>
      )}
      {menu && (
        <ContextMenu
          label={S.more}
          anchor={menu}
          trigger={more}
          items={[
            ...(queryTabs ? [{ label: newQueryLabel, run: newQuery }] : []),
            { label: S.refresh, run: () => refreshSidebar(workspace) },
          ]}
          onClose={(reason, pressed) => {
            setMenu(null);
            restoreFocusOnClose(reason, () => more.current?.focus(), pressed);
          }}
        />
      )}
    </div>
  );
}
