import { useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import { useChrome } from "../../stores/chrome";
import { type Tab, type Workspace, capabilitiesOf } from "../../stores/workspaces";
import { usePaneFocused } from "../workspace/paneContext";
import { useSchemaGraph } from "./useSchemaGraph";

const S = strings.diagram.tab;

export type DiagramTabData = Extract<Tab, { kind: "diagram" }>;

const button =
  "rounded-sm border border-border px-3 py-1 hover:bg-surface-2 outline-none focus-visible:focus-ring";

/**
 * The content of an ER diagram tab (plan 2026-12-08 ER diagrams, Task 8): it reads the schema's
 * graph and says where the read is; the canvas of Task 9 takes the place of the counts.
 *
 * It asks the backend nothing unless its workspace is connected and draws diagrams
 * (`Capabilities.diagrams`): a tab restored on a connection that does not (another driver,
 * the experimental flag removed) says so. A workspace that is not connected shows its one
 * Reconnect in place of every tab (WorkspaceView); nothing is added here.
 */
export function DiagramTab({ workspace, tab }: { workspace: Workspace; tab: DiagramTabData }) {
  if (workspace.status !== "connected") return null;
  if (!capabilitiesOf(workspace).diagrams) {
    return (
      <div className="flex flex-col items-start gap-1 p-5">
        <p className="font-semibold">{S.unavailable}</p>
        <p className="text-muted">{S.unavailableHint}</p>
      </div>
    );
  }
  return <SchemaRead workspaceId={workspace.id} tabId={tab.id} schema={tab.schema} />;
}

/**
 * The read of the tab's schema (kept per tab in `useDiagramGraphs`: coming back to the tab
 * reads nothing again): "Reading schema…" with Cancel, the backend's error as it is
 * (the table cap included) or "Cancelled" with Retry, then the counts with Reload. One
 * button for the three, so the focus stays on it from one state to the next. The toolbar's
 * Reload (`workspace.reload`) reads again through `reloads[tabId]`; it acts on the focused
 * pane's active tab, so only that pane's button shows its key.
 */
function SchemaRead({ workspaceId, tabId, schema }: { workspaceId: string; tabId: string; schema: string }) {
  const reloadKey = useChrome((s) => s.reloads[tabId] ?? 0);
  const { graph, loading, error, cancelled, cancel, retry } = useSchemaGraph(workspaceId, schema, reloadKey, tabId);
  const paneFocused = usePaneFocused();
  const reloadShortcut = formatShortcut(useEffectiveShortcut("workspace.reload"));
  const counts = !loading && !error && !cancelled && graph ? S.counts(graph.tables.length, graph.links.length) : null;
  const status = loading ? S.reading : cancelled ? S.cancelled : (counts ?? "");
  // Cancel while it reads, Reload once it has, else Retry (cancelled, failed).
  const label = loading ? S.cancel : counts !== null ? S.reload : S.retry;

  return (
    <div className="flex min-w-0 flex-col items-start gap-2 p-5">
      {/* Always there, so a change of its text is announced. */}
      <p role="status">{status}</p>
      {!loading && error && (
        // The message may quote a schema or table name of any length: three lines at most,
        // the whole of it in the tooltip.
        <p role="alert" className="line-clamp-3 max-w-full break-words text-danger-text" {...tipIfCut(error.message)}>
          {error.message}
        </p>
      )}
      <button
        type="button"
        onClick={loading ? cancel : retry}
        className={button}
        {...tip(counts !== null && paneFocused ? S.reload : null, reloadShortcut)}
      >
        {label}
      </button>
    </div>
  );
}
