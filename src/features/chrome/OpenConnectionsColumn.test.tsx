import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ConnectionConfig } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { usePendingChanges } from "../../stores/pendingChanges";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { OpenConnectionsColumn } from "./OpenConnectionsColumn";

vi.mock("../../lib/ipc");

const C = strings.connectionsColumn;

const ws = (id: string, name: string, over: Partial<Workspace> = {}): Workspace => ({
  id,
  connectionId: `c-${id}`,
  name,
  color: "swatch-1",
  envTag: "dev",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: [],
  currentSchema: null,
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});

const saved = (id: string, color: string): ConnectionConfig => ({
  id,
  name: "PG",
  color,
  envTag: "dev",
  kind: "postgres",
  host: "h",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
});

// Node's process (vitest runs on Node); typed locally since the app has no @types/node.
type Listener = (reason: unknown) => void;
const proc = (globalThis as unknown as {
  process: { on(e: string, f: Listener): void; off(e: string, f: Listener): void };
}).process;
const unhandled: unknown[] = [];
const onUnhandled = (reason: unknown) => unhandled.push(reason);

beforeEach(() => {
  vi.resetAllMocks();
  unhandled.length = 0;
  proc.on("unhandledRejection", onUnhandled);
  useConnections.setState({ items: [] });
  usePendingChanges.setState({ committing: {} });
  useWorkspaces.setState({
    workspaces: [ws("w1", "Local PG"), ws("w2", "Staging MySQL", { color: "swatch-3" }), ws("w3", "Prod")],
    activeWorkspaceId: "w1",
  });
});

afterEach(() => {
  proc.off("unhandledRejection", onUnhandled);
});

/** Selecting a workspace activates it, as App does. */
const select = vi.fn((id: string) => useWorkspaces.setState({ activeWorkspaceId: id }));

const renderColumn = (connectionsActive = false, onShowConnections = vi.fn()) =>
  render(
    <OpenConnectionsColumn
      connectionsActive={connectionsActive}
      onShowConnections={onShowConnections}
      onSelectWorkspace={select}
    />,
  );

test("column_lists_open_workspaces_and_switches", async () => {
  const onShowConnections = vi.fn();
  renderColumn(false, onShowConnections);
  const nav = screen.getByRole("navigation", { name: C.label });
  const tiles = within(nav)
    .getAllByRole("button")
    .filter((b) => b.dataset.workspaceTile !== undefined);
  expect(tiles.map((t) => t.getAttribute("aria-label"))).toEqual(["Local PG", "Staging MySQL", "Prod"]);
  // The active workspace's tile is the current one.
  expect(screen.getByRole("button", { name: "Local PG" })).toHaveAttribute("aria-current", "true");
  expect(screen.getByRole("button", { name: "Prod" })).not.toHaveAttribute("aria-current");
  await userEvent.click(screen.getByRole("button", { name: "Staging MySQL" }));
  expect(select).toHaveBeenCalledWith("w2");
  // The Connections button shows the connection list.
  await userEvent.click(screen.getByRole("button", { name: C.connections }));
  expect(onShowConnections).toHaveBeenCalled();
});

test("on the connections screen no tile is current and Connections is pressed", () => {
  renderColumn(true);
  expect(screen.getByRole("button", { name: C.connections })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: "Local PG" })).not.toHaveAttribute("aria-current");
});

test("tile_layout: an outlined database icon in the live connection color on a neutral tile, the name below (#104)", () => {
  useConnections.setState({ items: [saved("c-w1", "swatch-5")] });
  renderColumn();
  const tile = screen.getByRole("button", { name: "Local PG" });
  const icon = tile.querySelector("[data-tile-icon]") as HTMLElement;
  // Neutral tile, the icon stroked in the connection color: no filled colored square.
  expect(icon).toHaveClass("bg-pill", "border-pill-border", "text-swatch-5-icon");
  expect(icon.className).not.toMatch(/bg-swatch/);
  expect(icon.querySelector("svg.lucide-database")).not.toBeNull();
  // The name in small text under the icon.
  const name = within(tile).getByText("Local PG");
  expect(name).toHaveClass("text-xs");
  expect(icon.compareDocumentPosition(name) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  // Without a saved connection, the color the workspace was opened with.
  const icon2 = screen.getByRole("button", { name: "Staging MySQL" }).querySelector("[data-tile-icon]");
  expect(icon2).toHaveClass("text-swatch-3-icon");
});

test("tile_active_state: the current tile gets a light panel behind it, the others only on hover (#104)", () => {
  renderColumn();
  const current = screen.getByRole("button", { name: "Local PG" });
  const other = screen.getByRole("button", { name: "Prod" });
  expect(current).toHaveClass("bg-sel");
  expect(other).not.toHaveClass("bg-sel");
  expect(other).toHaveClass("hover:bg-seg-sel");
});

test("settings_button_location: the settings button sits at the bottom of the column (#104)", async () => {
  useChrome.setState({ settingsRequest: 0 });
  renderColumn();
  const nav = screen.getByRole("navigation", { name: C.label });
  const settings = within(nav).getByRole("button", { name: strings.settings.open });
  // Last control of the column, below the tiles, with its shortcut in the tooltip.
  const all = within(nav).getAllByRole("button");
  expect(all[all.length - 1]).toBe(settings);
  expect(settings).toHaveAttribute("data-tooltip", strings.settings.open);
  expect(settings).toHaveAttribute("data-tooltip-key");
  expect(settings.querySelector("svg.lucide-sliders-horizontal")).not.toBeNull();
  await userEvent.click(settings);
  expect(useChrome.getState().settingsRequest).toBe(1);
});

test("a long name is shown on two lines at most, with the full name in the tooltip", () => {
  const long = "A very long connection name that never fits in eighty pixels";
  useWorkspaces.setState({ workspaces: [ws("w1", long)], activeWorkspaceId: "w1" });
  renderColumn();
  const tile = screen.getByRole("button", { name: long });
  expect(tile).toHaveAttribute("data-tooltip", long);
  expect(tile).toHaveAttribute("data-tooltip-overflow");
  expect(within(tile).getByText(long)).toHaveClass("line-clamp-2");
});

const press = (code: string, shift = true) => fireEvent.keyDown(window, { code, ctrlKey: true, shiftKey: shift });

test("workspace_shortcuts_cycle: Ctrl+Shift+] / [ and Ctrl+Shift+PageDown / PageUp, wrapping", () => {
  renderColumn();
  press("BracketRight");
  expect(select).toHaveBeenLastCalledWith("w2");
  press("PageDown");
  expect(select).toHaveBeenLastCalledWith("w3");
  press("BracketRight");
  expect(select).toHaveBeenLastCalledWith("w1");
  press("BracketLeft");
  expect(select).toHaveBeenLastCalledWith("w3");
  press("PageUp");
  expect(select).toHaveBeenLastCalledWith("w2");
  // Without Shift it is not the workspace shortcut.
  select.mockClear();
  press("BracketRight", false);
  expect(select).not.toHaveBeenCalled();
});

test("from the connections screen, next goes to the first workspace and previous to the last", () => {
  renderColumn(true);
  press("BracketRight");
  expect(select).toHaveBeenLastCalledWith("w1");
  press("BracketLeft");
  // The store says w1 is active now, but the column still shows the connections screen.
  expect(select).toHaveBeenLastCalledWith("w3");
});

test("closing a workspace whose backend close fails leaves no unhandled rejection", async () => {
  vi.mocked(ipc.workspaceClose).mockRejectedValue({ kind: "connectionLost", message: "gone" });
  renderColumn();
  await userEvent.click(screen.getByRole("button", { name: C.close("Local PG") }));
  expect(ipc.workspaceClose).toHaveBeenCalledWith("w1");
  await new Promise((r) => setTimeout(r, 10));
  expect(unhandled).toEqual([]);
  expect(useWorkspaces.getState().workspaces.map((w) => w.id)).toEqual(["w2", "w3"]);
});

test("a workspace with a running commit cannot be closed yet", async () => {
  const w = ws("w1", "Local PG", {
    tabs: [{ id: "t1", kind: "table", object: { schema: null, name: "x" }, title: "x", preview: false }],
  });
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: "w1" });
  usePendingChanges.setState({ committing: { t1: true } });
  renderColumn();
  const close = screen.getByRole("button", { name: C.close("Local PG") });
  // Focusable, says why (review #109), does nothing.
  expect(close).not.toBeDisabled();
  expect(close).toHaveAttribute("aria-disabled", "true");
  expect(close).toHaveAttribute("data-tooltip", strings.grid.closeWhileCommitting);
  expect(close).toHaveAccessibleDescription(strings.grid.closeWhileCommitting);
  await userEvent.click(close);
  act(() => close.focus());
  await userEvent.keyboard("{Enter}");
  await userEvent.keyboard(" ");
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  expect(useWorkspaces.getState().workspaces.map((x) => x.id)).toEqual(["w1"]);
});

test("tls_indicator_on_tile: the tile of an unencrypted remote connection carries the indicator (#602)", () => {
  const remote = (id: string, mode: ConnectionConfig["ssl"]["mode"], host = "db.example.com") => ({
    ...saved(id, "swatch-1"),
    host,
    ssl: { mode, caFile: null, certFile: null, keyFile: null },
  });
  useConnections.setState({
    items: [remote("c-w1", "disable"), remote("c-w2", "prefer"), remote("c-w3", "disable", "127.0.0.1")],
  });
  renderColumn();
  const tile = (name: string) => screen.getByRole("button", { name });
  const clear = within(tile("Local PG")).getByRole("img", { name: strings.tlsIndicator.cleartext });
  expect(clear).toHaveAttribute(
    "data-tooltip",
    strings.tlsIndicator.tip(strings.tlsIndicator.cleartext, strings.tls.cleartextConsequence),
  );
  // The tile keeps the workspace's name; the state is its description.
  expect(tile("Local PG")).toHaveAccessibleDescription(strings.tlsIndicator.cleartext);
  const maybe = within(tile("Staging MySQL")).getByRole("img", { name: strings.tlsIndicator.maybeCleartext });
  expect(maybe).toHaveAttribute(
    "data-tooltip",
    strings.tlsIndicator.tip(strings.tlsIndicator.maybeCleartext, strings.tls.cleartextConsequence),
  );
  expect(tile("Staging MySQL")).toHaveAccessibleDescription(strings.tlsIndicator.maybeCleartext);
  // A local host: nothing.
  expect(within(tile("Prod")).queryByRole("img")).toBeNull();
  expect(tile("Prod")).not.toHaveAttribute("aria-describedby");
  // Out of the flow: the badge does not resize the tile.
  expect(clear.closest("[data-tile-tls]")?.className).toContain("absolute");
});

test("tls_indicator_on_tile: require says the certificate is not verified, a verified remote connection says nothing (#602)", () => {
  const remote = (id: string, mode: ConnectionConfig["ssl"]["mode"]) => ({
    ...saved(id, "swatch-1"),
    host: "db.example.com",
    ssl: { mode, caFile: null, certFile: null, keyFile: null },
  });
  useConnections.setState({ items: [remote("c-w1", "require"), remote("c-w2", "verifyFull")] });
  renderColumn();
  const unverified = within(screen.getByRole("button", { name: "Local PG" })).getByRole("img", {
    name: strings.tlsIndicator.unverified,
  });
  expect(unverified).toHaveAttribute(
    "data-tooltip",
    strings.tlsIndicator.tip(strings.tlsIndicator.unverified, strings.tls.unverifiedConsequence),
  );
  expect(within(screen.getByRole("button", { name: "Staging MySQL" })).queryByRole("img")).toBeNull();
});

test("session_tls_on_tile: an open session's negotiated state overrides the configured wording (#612)", () => {
  const T = strings.tlsIndicator;
  const remote = (id: string) => ({
    ...saved(id, "swatch-1"),
    host: "db.example.com",
    ssl: { mode: "prefer" as const, caFile: null, certFile: null, keyFile: null },
  });
  useConnections.setState({ items: [remote("c-w1"), remote("c-w2"), remote("c-w3")] });
  useWorkspaces.setState({
    workspaces: [
      ws("w1", "Local PG", { security: { tls: "off", sshTunnel: false } }),
      ws("w2", "Staging MySQL", { security: { tls: "unverified", sshTunnel: false } }),
      // Disconnected: what its last session negotiated no longer speaks.
      ws("w3", "Prod", { status: "disconnected", security: { tls: "off", sshTunnel: false } }),
    ],
  });
  renderColumn();
  const tile = (name: string) => screen.getByRole("button", { name });
  expect(within(tile("Local PG")).getByRole("img", { name: T.cleartext })).toBeInTheDocument();
  expect(tile("Local PG")).toHaveAccessibleDescription(T.cleartext);
  // Prefer that got TLS: not guaranteed still (#612).
  expect(within(tile("Staging MySQL")).getByRole("img", { name: T.maybeCleartext })).toBeInTheDocument();
  expect(within(tile("Prod")).getByRole("img", { name: T.maybeCleartext })).toBeInTheDocument();
});
