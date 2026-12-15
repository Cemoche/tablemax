import { Copy, Minus, Square } from "lucide-react";
import { Component, type ErrorInfo, type MouseEvent, type ReactNode } from "react";
import { ERROR_PANEL_BUTTON, boundedErrorText } from "../../lib/errorPanel";
import * as ipc from "../../lib/ipc";
import { reloadWindow, reloadWindowWithoutSession } from "../../lib/reloadWindow";
import { strings } from "../../lib/strings";
import { hasSystemTitleBar, hasTrafficLights } from "../../lib/windowFrame";
import { CopySavedQueries } from "./CopySavedQueries";
import { ResizeGrips } from "./ResizeHandles";

const S = strings.window;

interface State {
  /** Something under the root failed to render: the panel shows in place of the app. */
  failed: boolean;
  /** Its bounded text ("" when it had none), shown only after Show details. */
  details: string;
  showDetails: boolean;
  /** Frameless window maximized from the bar's button (the panel reads no store). */
  maximized: boolean;
}

/**
 * Around everything the root renders (`main.tsx`, inside StrictMode): an exception while any
 * of it renders — toolbar, sidebars, connection list, dialogs, the command palette, portals
 * included (they belong to the React tree that created them) — shows a panel in place of the
 * window's content instead of an empty frameless window (#581). A tab's content has its own
 * boundary (TabErrorBoundary), which catches first: a tab that fails still shows its own panel.
 *
 * Only rendering errors reach a boundary: an exception in an event handler, a timer or a
 * promise does not unmount anything and is not caught here.
 *
 * The panel depends on nothing the app sets up (no store, no context, no hook): only the
 * strings module, the IPC calls, the frame flag Rust set before the page ran, and the Tailwind
 * classes of `index.css`, which `main.tsx` imports before it renders (theme tokens included).
 * It shows a generic message by default; the error's text (bounded, a text node, selectable)
 * only after Show details, since it may quote data. Nothing restarts by itself: Reload window
 * and Close window are the user's choice, so a page that fails again at once shows this panel
 * again and stops there.
 */
export class RootErrorBoundary extends Component<{ children: ReactNode }, State> {
  state: State = { failed: false, details: "", showDetails: false, maximized: false };
  private reloading = false;

  static getDerivedStateFromError(error: unknown): Partial<State> {
    return { failed: true, details: boundedErrorText(error) };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error(S.failedLog, error, info.componentStack ?? "");
  }

  private reload = () => {
    if (this.reloading) return;
    this.reloading = true;
    void reloadWindow();
  };

  /** For a crash that comes back with the saved session: the same reload, no tabs restored. */
  private reloadWithoutSession = () => {
    if (this.reloading) return;
    this.reloading = true;
    void reloadWindowWithoutSession();
  };

  private minimize = () => void ipc.windowMinimize()?.catch(() => {});

  private toggleMaximize = () => {
    void ipc
      .windowToggleMaximize()
      ?.then((m) => this.setState({ maximized: m === true }))
      .catch(() => {});
  };

  private close = () => {
    // The system close path; the page that flushed the session on close is gone, so the
    // backend's close gate closes the window after its short fallback.
    void ipc.windowClose()?.catch(() => {});
  };

  private toggleDetails = () => this.setState((s) => ({ showDetails: !s.showDetails }));

  private drag = (e: MouseEvent<HTMLElement>) => {
    // As the toolbar: the main button, first press of a series (no maximize from here).
    if (e.button !== 0 || e.detail > 1) return;
    void ipc.windowStartDrag()?.catch(() => {});
  };

  render() {
    const { failed, details, showDetails, maximized } = this.state;
    const frameless = !hasSystemTitleBar();
    // macOS keeps its native traffic lights and borders on a frameless window.
    const ownButtons = frameless && !hasTrafficLights();
    const maximizeLabel = maximized ? S.restore : S.maximize;
    const barButton = "flex h-full w-11.5 items-center justify-center text-icon hover:bg-seg-sel outline-none focus-visible:focus-ring-inset";
    if (!failed) return this.props.children;
    return (
      <div className="fixed inset-0 flex flex-col bg-content text-text">
        {frameless && (
          <div
            data-testid="root-error-bar"
            onMouseDown={this.drag}
            className="relative flex h-13 shrink-0 items-center justify-center border-b border-sep bg-win font-semibold text-text-2 select-none"
          >
            {strings.appName}
            {ownButtons && (
              <div className="absolute inset-y-0 right-0 flex" onMouseDown={(e) => e.stopPropagation()}>
                <button type="button" aria-label={S.minimize} onClick={this.minimize} className={barButton}>
                  <Minus aria-hidden size={15} strokeWidth={1.25} />
                </button>
                <button type="button" aria-label={maximizeLabel} onClick={this.toggleMaximize} className={barButton}>
                  {maximized ? <Copy aria-hidden size={13} strokeWidth={1.25} /> : <Square aria-hidden size={13} strokeWidth={1.25} />}
                </button>
              </div>
            )}
          </div>
        )}
        {ownButtons && !maximized && <ResizeGrips />}
        <div role="alert" className="flex min-h-0 flex-1 flex-col items-start gap-3 overflow-auto p-6">
          <p className="font-semibold">{S.failed}</p>
          <p className="max-w-prose">{S.failedLost}</p>
          <p className="max-w-prose text-muted">{S.failedReloadWithoutSessionHint}</p>
          <p className="max-w-prose text-muted">{S.failedClose}</p>
          <div className="flex gap-2">
            {/* autoFocus: the first action takes the focus when the panel appears. */}
            <button type="button" autoFocus onClick={this.reload} className={ERROR_PANEL_BUTTON}>
              {S.failedReload}
            </button>
            <button type="button" onClick={this.reloadWithoutSession} className={ERROR_PANEL_BUTTON}>
              {S.failedReloadWithoutSession}
            </button>
            <button type="button" onClick={this.close} className={ERROR_PANEL_BUTTON}>
              {S.failedCloseWindow}
            </button>
            <button type="button" aria-expanded={showDetails} onClick={this.toggleDetails} className={ERROR_PANEL_BUTTON}>
              {showDetails ? S.failedHideDetails : S.failedShowDetails}
            </button>
          </div>
          <CopySavedQueries />
          {showDetails && (
            <p
              data-testid="root-error-details"
              className="max-w-full font-mono text-sm break-words whitespace-pre-wrap text-danger-text select-text"
            >
              {details || S.failedUnknown}
            </p>
          )}
        </div>
      </div>
    );
  }
}
