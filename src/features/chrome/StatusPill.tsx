import { useEffect, useRef, useState } from "react";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { ConnectionConfig } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { type Workspace, capabilitiesOf } from "../../stores/workspaces";
import { ConnectionPopover, engineLabel } from "./ConnectionPopover";
import { tagClass, tintClass } from "./swatch";
import { TlsIndicator, liveSecurity, riskOf, tlsRiskLabel } from "./TlsIndicator";
import { formatRate, useThroughput } from "./throughput";

const s = strings.statusPill;

/**
 * The collapsed pill (#636), under 12rem of its area (`@container/pill`): 4 px on each side
 * and 4 px between the tag, the TLS indicator and the dot, so the tag keeps its whole width.
 */
const COLLAPSED_PILL = "@max-[12rem]/pill:gap-1 @max-[12rem]/pill:px-1";

type PillState = "connected" | "connecting" | "reconnecting" | "error" | "disconnected";

/** Pill colors per state: the connection color once connected, state tokens otherwise. */
const STATE_CLASS: Record<Exclude<PillState, "connected">, { pill: string; dot: string }> = {
  connecting: { pill: "border border-pill-border bg-pill text-status-connecting", dot: "bg-status-connecting animate-pulse" },
  reconnecting: { pill: "border border-pill-border bg-pill text-status-connecting", dot: "bg-status-connecting animate-pulse" },
  error: { pill: "border border-pill-border bg-pill text-status-error", dot: "bg-status-error" },
  disconnected: { pill: "border border-pill-border bg-pill text-text-2", dot: "bg-icon-dim" },
};

/** The version number of a server version string: "16.4 (Debian …)" → "16.4", "11.4.2-MariaDB-…" → "11.4.2". */
export function shortVersion(version: string | null | undefined): string {
  return (version ?? "").trim().split(/\s/)[0].split("-")[0];
}

/**
 * `<Engine> <version> : SSH : <connection name> : <database> : <schema>.<object>`, without
 * the parts that are unknown (SSH only through a tunnel; the name once if it is the database).
 */
export function statusText(workspace: Workspace, cfg: ConnectionConfig | undefined): string {
  const engine = [engineLabel(cfg, workspace.dialect), shortVersion(workspace.serverVersion)]
    .filter(Boolean)
    .join(" ");
  const sqliteFile = cfg?.kind === "sqlite" ? (cfg.sqlitePath?.split("/").pop() ?? null) : null;
  const database = workspace.database ?? sqliteFile;
  const tab = workspace.tabs.find((t) => t.id === workspace.activeTabId);
  const where =
    tab?.kind === "table"
      ? [tab.object.schema, tab.object.name].filter(Boolean).join(".")
      : tab?.kind === "diagram"
        ? tab.schema // ER diagrams: the schema drawn, not the one the sidebar browses.
        : (workspace.currentSchema ?? "");
  // MySQL: the database is the schema, said once.
  const schema =
    tab?.kind === "table" ? tab.object.schema : tab?.kind === "diagram" ? tab.schema : workspace.currentSchema;
  const name = cfg?.name ?? workspace.name;
  const shownDatabase = database === schema ? null : database;
  const parts = [engine, cfg?.ssh ? s.ssh : null, name === shownDatabase ? null : name, shownDatabase, where];
  return parts.filter((x): x is string => !!x).join(s.separator);
}

function pillState(workspace: Workspace, connectError: string | null): PillState {
  switch (workspace.status) {
    case "connected":
      return "connected";
    case "connecting":
      // Connected before in this session: the server version is known.
      return workspace.serverVersion ? "reconnecting" : "connecting";
    default:
      return connectError ? "error" : "disconnected";
  }
}

interface Props {
  workspace: Workspace;
  /** Why the last connect of this (disconnected) workspace failed. */
  connectError?: string | null;
  onEditConnection?: (cfg: ConnectionConfig) => void;
}

/**
 * The center of the toolbar (#104): the connection's tag (`LOCAL`, `DEV`, `STAGING`, `PROD`)
 * then where the workspace is (`PostgreSQL 16.4 : SSH : Shop : shop : public.orders`) in
 * monospace on a tint of the connection's color, or its connection state. The tag never
 * shrinks (the text is cut with an ellipsis first). On its right, while connected, the live
 * network throughput of the workspace (#112: `1.2 KB/s`, counted by the backend) in a
 * fixed-width slot reserved from the start, so the pill never shifts; nothing for SQLite or
 * MongoDB, and nothing until the backend has a rate (never a guess). After the tag, the TLS
 * indicator of an unencrypted or unverified remote connection (#602). A click opens the
 * connection popover.
 */
export function StatusPill({ workspace, connectError = null, onEditConnection }: Props) {
  const cfg = useConnections((st) => st.items.find((c) => c.id === workspace.connectionId));
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const envTag = cfg?.envTag ?? workspace.envTag;
  const color = cfg?.color ?? workspace.color;
  const state = pillState(workspace, connectError);
  const text =
    state === "connected"
      ? statusText(workspace, cfg)
      : state === "connecting"
        ? s.connecting(workspace.name)
        : state === "reconnecting"
          ? s.reconnecting(workspace.name)
          : state === "error"
            ? s.error(workspace.name)
            : s.disconnected(workspace.name);
  const tagLabel = s.tags[envTag] ?? s.tags.local;
  const look = state === "connected" ? tintClass(color) : STATE_CLASS[state].pill;
  const counted = state === "connected" && capabilitiesOf(workspace).throughput;
  const rate = useThroughput(workspace.id, counted);
  const rateText = rate === null ? null : formatRate(rate);
  // The rate is in the name, not a live region. Screen readers re-announce a focused
  // element whose name changes, so the name keeps the rate it had when the pill got focus
  // until it loses it (the slot itself keeps moving). The snapshot belongs to one workspace:
  // the pill is not remounted when the workspace changes, and a workspace that stops being
  // counted (disconnected) names no rate at all.
  const [focusedRate, setFocusedRate] = useState<{ workspaceId: string; text: string | null } | null>(
    null,
  );
  const nameRate = counted
    ? focusedRate?.workspaceId === workspace.id
      ? focusedRate.text
      : rateText
    : null;
  // Disconnected while focused: a later reconnect must not bring back the old snapshot.
  useEffect(() => {
    if (!counted) setFocusedRate(null);
  }, [counted]);
  // An open session shows what it negotiated; otherwise the saved mode speaks (#612).
  const risk = riskOf(cfg, liveSecurity(workspace));
  const name = [tagLabel, text, risk ? tlsRiskLabel(risk) : null, nameRate ? s.rateLabel(nameRate) : null]
    .filter(Boolean)
    .join(s.tagSeparator);

  return (
    // The pill takes the free space; the gutters on its sides stay a drag area of the title
    // bar (AppToolbar handles presses there). They give way first when the window is too
    // narrow for the whole toolbar (#623): the window buttons never leave the window.
    // Then the text is cut (ellipsis); under 12rem the pill takes its collapsed form (#636):
    // the tag, the TLS indicator and the state dot only, the text visually hidden (it stays
    // in the name and in the tooltip) and no throughput slot. The tag is never cut.
    <div data-pill-area="" className="@container/pill relative flex min-w-0 flex-1 basis-48 justify-center">
      <span aria-hidden data-pill-gutter="" className="w-4 min-w-0 shrink-[1000]" />
      <button
        ref={trigger}
        type="button"
        // "LOCAL | PostgreSQL …": the badge and the text read apart (an explicit name, since
        // name computation trims the spaces a visually hidden separator would carry).
        aria-label={name}
        aria-haspopup="dialog"
        aria-expanded={open}
        {...(state === "error" && connectError ? tip(s.errorTitle(text, connectError)) : tipIfCut(text))}
        onClick={() => setOpen((o) => !o)}
        onFocus={() => setFocusedRate({ workspaceId: workspace.id, text: rateText })}
        onBlur={() => setFocusedRate(null)}
        className={`relative flex h-8.5 w-full min-w-0 items-center justify-center-safe gap-2 overflow-hidden rounded-full pl-4 font-mono text-sm font-medium whitespace-nowrap outline-none focus-visible:focus-ring ${counted ? "pr-22" : "pr-4"} ${COLLAPSED_PILL} ${look}`}
      >
        <span
          data-pill-tag=""
          // Never cut (#636): the layout suite checks that it is always shown whole.
          data-whole=""
          className={`shrink-0 rounded-sm border border-current px-1.5 font-sans text-xs font-bold tracking-wide @max-[12rem]/pill:px-1 ${tagClass(envTag)}`}
        >
          {tagLabel}
        </span>
        {/* Discreet and permanent (#602): an icon in the pill's own text colour, named above. */}
        {risk && <TlsIndicator risk={risk} tinted={false} />}
        {state !== "connected" && <span aria-hidden className={`size-2 shrink-0 rounded-full ${STATE_CLASS[state].dot}`} />}
        <span data-pill-text="" className="min-w-0 truncate @max-[12rem]/pill:sr-only">
          {text}
        </span>
        {counted && (
          // Fixed width (8 characters, the longest rate), right-aligned, tabular figures.
          <span
            data-throughput-slot=""
            aria-hidden
            className="absolute right-4 w-[8ch] text-right text-xs tabular-nums @max-[12rem]/pill:hidden"
          >
            {rateText}
          </span>
        )}
      </button>
      <span aria-hidden data-pill-gutter="" className="w-4 min-w-0 shrink-[1000]" />
      {open && (
        <ConnectionPopover
          workspace={workspace}
          cfg={cfg}
          align="center"
          onEditConnection={onEditConnection}
          onClose={(refocus) => {
            setOpen(false);
            if (refocus) trigger.current?.focus();
          }}
        />
      )}
    </div>
  );
}
