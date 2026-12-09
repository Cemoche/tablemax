import { Component, type ErrorInfo, type ReactNode } from "react";
import { strings } from "../../lib/strings";
import { useWorkspaces } from "../../stores/workspaces";
import { focusActiveTab } from "./focusActiveTab";

const S = strings.workspace;

/** Longest error message the panel shows; a longer one is cut and ends with "…". */
export const TAB_ERROR_MAX_CHARS = 400;

/** The text of whatever was thrown, cut to `TAB_ERROR_MAX_CHARS`. */
function messageOf(error: unknown): string {
  let text: string;
  if (error instanceof Error) text = error.message;
  else if (error === undefined || error === null) text = "";
  else text = String(error);
  if (text.trim() === "") return S.tabFailedUnknown;
  return text.length > TAB_ERROR_MAX_CHARS ? `${text.slice(0, TAB_ERROR_MAX_CHARS)}…` : text;
}

interface Props {
  workspaceId: string;
  tabId: string;
  children: ReactNode;
}

/**
 * Around a tab's content (WorkspaceView, keyed by the tab): an exception while it renders
 * shows a panel in place of that content, with the message (a text node, bounded) and Close
 * tab, instead of unmounting the whole window to a blank page. The error is still logged
 * (console.error); no store is touched, and Close tab goes through the store's `closeTab`, which
 * asks first when the tab has pending changes. A tab that is shown again (another tab, then
 * back) mounts a new boundary and tries its content again.
 */
export class TabErrorBoundary extends Component<Props, { message: string | null }> {
  state = { message: null as string | null };

  static getDerivedStateFromError(error: unknown) {
    return { message: messageOf(error) };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error(S.tabFailedLog, error, info.componentStack ?? "");
  }

  private close = () => {
    const { workspaceId, tabId } = this.props;
    const store = useWorkspaces.getState();
    store.closeTab(workspaceId, tabId);
    // Closed (no "Discard pending changes?" waiting): the next tab takes the focus the button had.
    const after = useWorkspaces.getState();
    const open = after.workspaces.find((w) => w.id === workspaceId)?.tabs.some((t) => t.id === tabId) ?? false;
    if (!open && !after.closeRequest) focusActiveTab();
  };

  render() {
    const { message } = this.state;
    if (message === null) return this.props.children;
    return (
      <div role="alert" className="flex min-w-0 flex-col items-start gap-2 p-5">
        <p className="font-semibold">{S.tabFailed}</p>
        <p data-testid="tab-error-message" className="max-w-full font-mono text-sm break-words whitespace-pre-wrap text-danger-text">
          {message}
        </p>
        <p className="text-muted">{S.tabFailedHint}</p>
        <button
          type="button"
          onClick={this.close}
          className="rounded-sm border border-border px-3 py-1 hover:bg-surface-2 outline-none focus-visible:focus-ring"
        >
          {S.tabFailedClose}
        </button>
      </div>
    );
  }
}
