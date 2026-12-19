import { Database, LayoutList, SlidersHorizontal, X } from "lucide-react";
import { useId } from "react";
import { useAction, useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { usePendingChanges } from "../../stores/pendingChanges";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { iconColorClass } from "./swatch";
import { TlsIndicator, liveSecurity, riskOf, tlsRiskLabel } from "./TlsIndicator";

const C = strings.connectionsColumn;

const focusRing =
  "outline-none focus-visible:focus-ring-inset";

interface Props {
  /** True while the connections screen (not a workspace) is shown. */
  connectionsActive: boolean;
  onShowConnections: () => void;
  onSelectWorkspace: (id: string) => void;
}

interface TileProps {
  workspace: Workspace;
  current: boolean;
  busy: boolean;
  onSelect: () => void;
}

/**
 * One open workspace (#104): an outlined database icon in the connection's live color on a
 * neutral tile, its name in small text below on two lines at most; the current one has a
 * light panel behind it. An unencrypted or unverified remote connection gets the TLS
 * indicator on the icon's corner (#602).
 */
function Tile({ workspace: w, current, busy, onSelect }: TileProps) {
  const reasonId = useId();
  const riskId = useId();
  const cfg = useConnections((s) => s.items.find((c) => c.id === w.connectionId));
  const color = cfg?.color ?? w.color;
  const risk = riskOf(cfg, liveSecurity(w));
  const closeWorkspace = useWorkspaces((s) => s.closeWorkspace);
  return (
    <li className="group relative">
      <button
        type="button"
        data-workspace-tile=""
        aria-label={w.name}
        aria-current={current ? "true" : undefined}
        aria-describedby={risk ? riskId : undefined}
        {...tipIfCut(w.name)}
        onClick={onSelect}
        className={`flex w-full flex-col items-center gap-1 rounded-lg px-1 pt-2 pb-1.5 ${focusRing} ${
          current ? "bg-sel" : "hover:bg-seg-sel"
        }`}
      >
        <span
          data-tile-icon=""
          aria-hidden
          className={`relative flex size-9 items-center justify-center rounded-lg border border-pill-border bg-pill ${iconColorClass(color)}`}
        >
          <Database size={20} strokeWidth={1.6} />
        </span>
        {risk && (
          // On the icon's corner, out of the flow: the tile keeps its size (#602).
          <span data-tile-tls="" className="absolute top-8 left-1/2 ml-2 flex rounded-full bg-pill p-px">
            <TlsIndicator risk={risk} />
          </span>
        )}
        <span className="line-clamp-2 w-full text-center text-xs leading-tight break-words text-text">
          {w.name}
        </span>
      </button>
      <button
        type="button"
        aria-label={C.close(w.name)}
        {...tip(busy ? strings.grid.closeWhileCommitting : C.close(w.name))}
        // A running commit is a reason to read: focusable, does nothing (review #109).
        aria-describedby={busy ? reasonId : undefined}
        {...softDisabled(busy, () => {
          // The workspace is already gone from the UI; a failed backend close (e.g. a lost
          // connection) has nothing left to report to.
          closeWorkspace(w.id).catch(() => {});
        })}
        className={`absolute top-0.5 right-0.5 flex size-4.5 items-center justify-center rounded-full bg-pill text-icon opacity-0 group-hover:opacity-100 focus-visible:opacity-100 aria-disabled:text-icon-dim ${focusRing}`}
      >
        <X aria-hidden size={11} strokeWidth={2} />
      </button>
      {risk && (
        // The tile's description (its name stays the workspace's).
        <span id={riskId} hidden>
          {tlsRiskLabel(risk)}
        </span>
      )}
      {busy && (
        <span id={reasonId} hidden>
          {strings.grid.closeWhileCommitting}
        </span>
      )}
    </li>
  );
}

/**
 * The column of open connections on the far left (spec §2.3, 80 px): the Connections
 * button, a tile per open workspace and, at the bottom, the settings (#104).
 * Ctrl+Shift+[ / ] (and Ctrl+Shift+PageUp / PageDown) go to the previous / next
 * workspace, wrapping around.
 */
export function OpenConnectionsColumn({ connectionsActive, onShowConnections, onSelectWorkspace }: Props) {
  const workspaces = useWorkspaces((s) => s.workspaces);
  const activeId = useWorkspaces((s) => s.activeWorkspaceId);
  const committing = usePendingChanges((s) => s.committing);

  const cycle = (step: 1 | -1) => {
    const n = workspaces.length;
    if (n === 0) return;
    const at = connectionsActive ? -1 : workspaces.findIndex((w) => w.id === activeId);
    const next = at < 0 ? (step === 1 ? 0 : n - 1) : (at + step + n) % n;
    onSelectWorkspace(workspaces[next].id);
  };
  useAction("workspace.next", () => cycle(1));
  useAction("workspace.previous", () => cycle(-1));
  const settingsKey = formatShortcut(useEffectiveShortcut("settings.open"));

  return (
    <nav aria-label={C.label} className="flex w-20 shrink-0 flex-col border-r border-sep bg-win">
      <div className="flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto px-1.5 py-2">
        <button
          type="button"
          aria-pressed={connectionsActive}
          {...tip(C.connections)}
          onClick={onShowConnections}
          className={`flex flex-col items-center gap-1 rounded-lg px-1 py-1.5 text-text-2 aria-pressed:bg-sel aria-pressed:text-text hover:bg-seg-sel ${focusRing}`}
        >
          <LayoutList aria-hidden size={18} strokeWidth={1.6} />
          <span className="text-xs">{C.connections}</span>
        </button>
        <div aria-hidden className="mx-2 my-1 border-t border-sep" />
        <ul className="flex flex-col gap-1">
          {workspaces.map((w) => (
            <Tile
              key={w.id}
              workspace={w}
              current={!connectionsActive && w.id === activeId}
              // A running commit must finish before its workspace can close.
              busy={w.tabs.some((t) => committing[t.id] === true)}
              onSelect={() => onSelectWorkspace(w.id)}
            />
          ))}
        </ul>
      </div>
      <div className="flex shrink-0 justify-center py-2">
        <button
          type="button"
          aria-label={strings.settings.open}
          {...tip(strings.settings.open, settingsKey)}
          onClick={() => useChrome.getState().requestSettings()}
          className={`flex size-8 items-center justify-center rounded-lg text-icon hover:bg-seg-sel ${focusRing}`}
        >
          <SlidersHorizontal aria-hidden size={17} strokeWidth={1.6} />
        </button>
      </div>
    </nav>
  );
}
