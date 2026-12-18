import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ConnectionConfig, TlsState } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { StatusPill, shortVersion } from "./StatusPill";

vi.mock("../../lib/ipc");

const s = strings.statusPill;
const p = strings.connectionPopover;

const cfg = (over: Partial<ConnectionConfig> = {}): ConnectionConfig => ({
  id: "c1",
  name: "Demo",
  color: "swatch-2",
  envTag: "local",
  kind: "postgres",
  host: "127.0.0.1",
  port: 54321,
  user: "postgres",
  database: "tablemax_demo",
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
  ...over,
});

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Demo",
  color: "swatch-2",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  serverVersion: "16.4 (Debian 16.4-1.pgdg120+2)",
  database: "tablemax_demo",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "t1", kind: "table", object: { schema: "public", name: "orders" }, title: "orders", preview: false },
    { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
  ],
  activeTabId: "t1",
  mru: ["t1", "q1"],
  ...over,
});

const pill = () => screen.getByRole("button", { expanded: false });

beforeEach(() => {
  vi.resetAllMocks();
  useConnections.setState({ items: [cfg()] });
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1", connectRequest: null });
});

/** The pill's text (without its tag badge). */
const pillText = () => pill().querySelector("[data-pill-text]") as HTMLElement;
const pillTag = () => pill().querySelector("[data-pill-tag]") as HTMLElement | null;

test("status_pill_text_and_color: tag | engine version : name : database : schema.table, on the tint (#104)", () => {
  const { rerender } = render(<StatusPill workspace={ws()} />);
  expect(pillTag()).toHaveTextContent(/^LOCAL$/);
  expect(pillText()).toHaveTextContent(/^PostgreSQL 16\.4 : Demo : tablemax_demo : public\.orders$/);
  // The tag comes first, outside the text, outlined so it shows on any tint (#104 review).
  expect(pill().firstElementChild).toBe(pillTag());
  expect(pillTag()).toHaveClass("border", "border-current");
  // Read out as "LOCAL | PostgreSQL …": the pill carries an explicit aria-label built from the same values.
  expect(pill()).toHaveAccessibleName("LOCAL | PostgreSQL 16.4 : Demo : tablemax_demo : public.orders");
  // The tint of the connection color and its own text color (≥ 4.5:1, tokens.test.ts).
  expect(pill().className).toContain("bg-swatch-2-tint");
  expect(pill().className).toContain("text-swatch-2-tint-text");
  expect(pill().className).toContain("font-mono");

  // A SQL tab: the schema only.
  rerender(<StatusPill workspace={ws({ activeTabId: "q1" })} />);
  expect(pillText()).toHaveTextContent(/^PostgreSQL 16\.4 : Demo : tablemax_demo : public$/);

  // The live color, tag and name of the saved connection.
  useConnections.setState({ items: [cfg({ color: "swatch-5", envTag: "dev", name: "Shop dev" })] });
  rerender(<StatusPill workspace={ws()} />);
  expect(pill().className).toContain("bg-swatch-5-tint");
  expect(pillTag()).toHaveTextContent(/^DEV$/);
  expect(pillText()).toHaveTextContent(/^PostgreSQL 16\.4 : Shop dev : tablemax_demo : public\.orders$/);

  // MariaDB names itself; SQLite shows its file.
  useConnections.setState({ items: [cfg({ kind: "mariaDb" })] });
  rerender(<StatusPill workspace={ws({ dialect: "mySql", serverVersion: "10.11.6-MariaDB-1:10.11.6+maria~ubu2204", database: null, currentSchema: "shop", activeTabId: "q1" })} />);
  expect(pillText()).toHaveTextContent(/^MariaDB 10\.11\.6 : Demo : shop$/);
  useConnections.setState({
    items: [cfg({ kind: "sqlite", database: null, sqlitePath: "/home/u/data/demo.db" })],
  });
  rerender(<StatusPill workspace={ws({ dialect: "sqlite", serverVersion: "3.46.0", database: null, currentSchema: "main", activeTabId: "q1" })} />);
  expect(pillText()).toHaveTextContent(/^SQLite 3\.46\.0 : Demo : demo\.db : main$/);
});

test("SSH is named when the connection goes through a tunnel (#104)", () => {
  useConnections.setState({
    items: [
      cfg({
        ssh: { host: "bastion", port: null, user: null, auth: "agent", keyFile: null, secretMode: "none" },
      }),
    ],
  });
  render(<StatusPill workspace={ws()} />);
  expect(pillText()).toHaveTextContent(/^PostgreSQL 16\.4 : SSH : Demo : tablemax_demo : public\.orders$/);
});

test("every tag has its label: LOCAL, DEV, STAGING, PROD (#104)", () => {
  const { rerender } = render(<StatusPill workspace={ws()} />);
  for (const [tag, label] of [
    ["local", "LOCAL"],
    ["dev", "DEV"],
    ["staging", "STAGING"],
    ["prod", "PROD"],
  ] as const) {
    useConnections.setState({ items: [cfg({ envTag: tag })] });
    rerender(<StatusPill workspace={ws()} />);
    expect(pillTag()).toHaveTextContent(label);
    expect(pillTag()?.className).toContain(`bg-tag-${tag}-bg`);
    expect(pillTag()?.className).toContain(`text-tag-${tag}-text`);
  }
});

test("the pill takes the free width (#104)", () => {
  render(<StatusPill workspace={ws()} />);
  // No cap any more: the pill fills its wrapper, whose padding stays a drag area.
  expect(pill().className).not.toMatch(/max-w-/);
  expect(pill().className).toContain("w-full");
});

const slot = () => pill().querySelector("[data-throughput-slot]") as HTMLElement | null;

test("the throughput slot shows the live rate of the workspace, in its accessible name too (#112)", async () => {
  vi.mocked(ipc.workspaceThroughput).mockResolvedValue({ readPerSec: 1000, writtenPerSec: 234 });
  render(<StatusPill workspace={ws()} />);
  expect(await within(pill()).findByText("1.2 KB/s")).toBe(slot());
  expect(ipc.workspaceThroughput).toHaveBeenCalledWith("w1");
  // Part of the name (not a live region: a number changing every second must not chatter).
  expect(pill()).toHaveAccessibleName(
    "LOCAL | PostgreSQL 16.4 : Demo : tablemax_demo : public.orders | network 1.2 KB/s",
  );
  expect(slot()).toHaveAttribute("aria-hidden");
  expect(pill().querySelector("[aria-live]")).toBeNull();
  // Gone from the collapsed pill (#636), which keeps its room for the tag.
  expect(slot()).toHaveClass("@max-[12rem]/pill:hidden");
});

test("the accessible name holds still while the pill has focus (#112 review)", async () => {
  vi.mocked(ipc.workspaceThroughput).mockResolvedValue({ readPerSec: 1000, writtenPerSec: 234 });
  render(<StatusPill workspace={ws()} />);
  await within(pill()).findByText("1.2 KB/s");
  const base = "LOCAL | PostgreSQL 16.4 : Demo : tablemax_demo : public.orders";
  act(() => pill().focus());
  expect(pill()).toHaveAccessibleName(`${base} | network 1.2 KB/s`);

  // The number moves on screen; the name a screen reader would re-announce does not.
  vi.mocked(ipc.workspaceThroughput).mockResolvedValue({ readPerSec: 3_400_000, writtenPerSec: 0 });
  expect(await within(pill()).findByText("3.4 MB/s", {}, { timeout: 3000 })).toBe(slot());
  expect(pill()).toHaveAccessibleName(`${base} | network 1.2 KB/s`);

  // Blur: the name catches up; focus again: the current value is read.
  act(() => pill().blur());
  expect(pill()).toHaveAccessibleName(`${base} | network 3.4 MB/s`);
  act(() => pill().focus());
  expect(pill()).toHaveAccessibleName(`${base} | network 3.4 MB/s`);
});

test("a focused pill never names the rate of another workspace (#112 review)", async () => {
  vi.mocked(ipc.workspaceThroughput).mockImplementation(async (id) =>
    id === "w1" ? { readPerSec: 1200, writtenPerSec: 0 } : null,
  );
  const { rerender } = render(<StatusPill workspace={ws()} />);
  await within(pill()).findByText("1.2 KB/s");
  act(() => pill().focus());
  expect(pill()).toHaveAccessibleName(/\| network 1\.2 KB\/s$/);

  // Same pill element, another workspace (AppToolbar does not remount it).
  rerender(<StatusPill workspace={ws({ id: "w2" })} />);
  await vi.waitFor(() => expect(ipc.workspaceThroughput).toHaveBeenCalledWith("w2"));
  expect(pill()).toHaveFocus();
  expect(pill()).toHaveAccessibleName("LOCAL | PostgreSQL 16.4 : Demo : tablemax_demo : public.orders");
});

test("a focused pill drops the rate from its name when the workspace disconnects (#112 review)", async () => {
  vi.mocked(ipc.workspaceThroughput).mockResolvedValue({ readPerSec: 1200, writtenPerSec: 0 });
  const { rerender } = render(<StatusPill workspace={ws()} />);
  await within(pill()).findByText("1.2 KB/s");
  act(() => pill().focus());
  rerender(<StatusPill workspace={ws({ status: "disconnected" })} />);
  expect(pill()).toHaveFocus();
  expect(pill()).toHaveAccessibleName(`LOCAL | ${s.disconnected("Demo")}`);
});

test("an idle connection reads 0 B/s (#112)", async () => {
  vi.mocked(ipc.workspaceThroughput).mockResolvedValue({ readPerSec: 0, writtenPerSec: 0 });
  render(<StatusPill workspace={ws()} />);
  expect(await within(pill()).findByText("0 B/s")).toBe(slot());
});

test("the slot has a fixed width reserved from the start: the pill never shifts (#112)", async () => {
  // No rate yet (the backend's first answer only takes a reference): nothing shown.
  vi.mocked(ipc.workspaceThroughput).mockResolvedValue(null);
  render(<StatusPill workspace={ws()} />);
  await vi.waitFor(() => expect(ipc.workspaceThroughput).toHaveBeenCalled());
  const empty = slot();
  expect(empty).not.toBeNull();
  expect(empty?.textContent).toBe("");
  expect(pill()).toHaveAccessibleName("LOCAL | PostgreSQL 16.4 : Demo : tablemax_demo : public.orders");
  // Fixed width, right-aligned, tabular figures; the text keeps clear of it.
  expect(empty?.className).toContain("absolute");
  expect(empty?.className).toContain("w-[8ch]");
  expect(empty?.className).toContain("text-right");
  expect(empty?.className).toContain("tabular-nums");
  expect(pill().className).toContain("pr-22");
});

test("SQLite has no network: no slot and no polling (#112)", async () => {
  useConnections.setState({
    items: [cfg({ kind: "sqlite", database: null, sqlitePath: "/home/u/data/demo.db" })],
  });
  const sqlite = ws({
    dialect: "sqlite",
    serverVersion: "3.46.0",
    database: null,
    currentSchema: "main",
    activeTabId: "q1",
    capabilities: sqlCapabilities("sqlite"),
  });
  render(<StatusPill workspace={sqlite} />);
  await new Promise((r) => setTimeout(r, 20));
  expect(slot()).toBeNull();
  expect(pill().className).not.toContain("pr-22");
  expect(ipc.workspaceThroughput).not.toHaveBeenCalled();
});

test("no rate while connecting or disconnected (#112)", async () => {
  vi.mocked(ipc.workspaceThroughput).mockResolvedValue({ readPerSec: 10, writtenPerSec: 0 });
  const { rerender } = render(<StatusPill workspace={ws({ status: "connecting" })} />);
  rerender(<StatusPill workspace={ws({ status: "disconnected" })} connectError="boom" />);
  await new Promise((r) => setTimeout(r, 20));
  expect(slot()).toBeNull();
  expect(ipc.workspaceThroughput).not.toHaveBeenCalled();
});

test("shortVersion keeps the version number", () => {
  expect(shortVersion("16.4 (Debian 16.4-1.pgdg120+2)")).toBe("16.4");
  expect(shortVersion("8.0.36")).toBe("8.0.36");
  expect(shortVersion("11.4.2-MariaDB-ubu2404")).toBe("11.4.2");
  expect(shortVersion("")).toBe("");
  expect(shortVersion(null)).toBe("");
});

test("connecting, reconnecting and error use the state tokens", () => {
  const { rerender } = render(<StatusPill workspace={ws({ status: "connecting", serverVersion: undefined })} />);
  expect(pill()).toHaveTextContent(s.connecting("Demo"));
  expect(pill().className).not.toContain("bg-swatch");
  expect(pill().querySelector("[data-pill-tag]")).toHaveTextContent("LOCAL");
  expect(pill().className).toContain("text-status-connecting");

  // Connected before in this session: reconnecting.
  rerender(<StatusPill workspace={ws({ status: "connecting" })} />);
  expect(pill()).toHaveTextContent(s.reconnecting("Demo"));

  rerender(<StatusPill workspace={ws({ status: "disconnected" })} connectError="password authentication failed" />);
  expect(pill()).toHaveTextContent(s.error("Demo"));
  expect(pill().className).toContain("text-status-error");
  expect(pill()).toHaveAttribute("data-tooltip", expect.stringContaining("password authentication failed"));
  // The reason is more than the text: always shown.
  expect(pill()).not.toHaveAttribute("data-tooltip-overflow");

  rerender(<StatusPill workspace={ws({ status: "disconnected" })} />);
  expect(pill()).toHaveTextContent(s.disconnected("Demo"));
});

test("status_pill_keeps_prod_badge_when_truncated", () => {
  const long = `analytics_${"x".repeat(300)}`;
  useConnections.setState({ items: [cfg({ envTag: "prod", database: long })] });
  const { rerender } = render(<StatusPill workspace={ws({ envTag: "prod", database: long })} />);
  const button = pill();
  const badge = within(button).getByText(s.tags.prod);
  const text = within(button).getByText(new RegExp(`^PostgreSQL 16\\.4 : Demo : ${long}`));
  // One line: the text shrinks with an ellipsis, the badge never does and is not inside it.
  expect(button.className).toContain("whitespace-nowrap");
  expect(button.className).toContain("overflow-hidden");
  expect(text.className).toContain("truncate");
  expect(text.className).toContain("min-w-0");
  expect(badge.className).toContain("shrink-0");
  expect(text.contains(badge)).toBe(false);
  // The full text stays readable as a tooltip.
  expect(button).toHaveAttribute("data-tooltip", expect.stringContaining(long));
  // Only while it is cut (review #109).
  expect(button).toHaveAttribute("data-tooltip-overflow");

  // Also while connecting or failed.
  rerender(<StatusPill workspace={ws({ envTag: "prod", status: "connecting" })} />);
  expect(within(pill()).getByText(s.tags.prod)).toBeInTheDocument();
  rerender(<StatusPill workspace={ws({ envTag: "prod", status: "disconnected" })} connectError="boom" />);
  expect(within(pill()).getByText(s.tags.prod)).toBeInTheDocument();
});

test("the PROD badge follows the live tag of the saved connection", () => {
  const { rerender } = render(<StatusPill workspace={ws()} />);
  expect(within(pill()).queryByText(s.tags.prod)).toBeNull();
  // Retagged prod while open: at once.
  useConnections.setState({ items: [cfg({ envTag: "prod" })] });
  rerender(<StatusPill workspace={ws()} />);
  expect(within(pill()).getByText(s.tags.prod)).toBeInTheDocument();
  // A deleted connection keeps the tag it was opened with.
  useConnections.setState({ items: [] });
  rerender(<StatusPill workspace={ws({ envTag: "prod" })} />);
  expect(within(pill()).getByText(s.tags.prod)).toBeInTheDocument();
});

test("a click opens the connection popover: details, Edit, Reconnect, Disconnect", async () => {
  const user = userEvent.setup();
  const onEdit = vi.fn();
  const closeWorkspace = vi.fn();
  useWorkspaces.setState({ closeWorkspace });
  render(<StatusPill workspace={ws()} onEditConnection={onEdit} />);
  await user.click(pill());
  const dialog = screen.getByRole("dialog", { name: p.label });
  expect(dialog).not.toHaveAttribute("aria-modal", "true");
  const value = (label: string) => within(dialog).getByText(label).nextElementSibling?.textContent;
  expect(value(p.engine)).toBe("PostgreSQL");
  expect(value(p.server)).toBe("16.4 (Debian 16.4-1.pgdg120+2)");
  expect(value(p.host)).toBe("127.0.0.1:54321");
  expect(value(p.user)).toBe("postgres");
  expect(value(p.database)).toBe("tablemax_demo");
  expect(value(p.tls)).toBe(strings.ssl.modes.prefer);
  // Connected: Reconnect reconnects it in place (#123).
  expect(within(dialog).getByRole("button", { name: p.reconnect })).toBeEnabled();

  await user.click(within(dialog).getByRole("button", { name: p.edit }));
  expect(onEdit).toHaveBeenCalledWith(cfg());
  expect(screen.queryByRole("dialog")).toBeNull();

  await user.click(pill());
  await user.click(screen.getByRole("button", { name: p.disconnect }));
  expect(closeWorkspace).toHaveBeenCalledWith("w1");
});

test("popover_host_row_by_shape: +srv has no port, hosts bounded, no user info, no stray port (#577)", async () => {
  const user = userEvent.setup();
  const mongo = { srv: false, extraHosts: [], authSource: null, authMechanism: "default" as const, replicaSet: null, options: [] };
  const shapes: [string, Partial<ConnectionConfig>, string][] = [
    ["host and port", { host: "db.example.com", port: 27017, mongo }, "db.example.com:27017"],
    ["srv", { host: "cluster0.example.net", port: 27017, mongo: { ...mongo, srv: true } }, "cluster0.example.net"],
    ["replica set", { host: "a", port: 1, mongo: { ...mongo, extraHosts: ["b:2", "c:3", "d:4"] } }, "a:1, b:2 +2"],
    ["ipv6", { host: "::1", port: 27017, mongo }, "[::1]:27017"],
    ["a URI saved as host", { host: "mongodb://user:fakepw@db.example.com/shop", port: 27017, mongo }, "db.example.com:27017"],
    ["a malformed URI", { host: "mongodb://user:fakepw", port: 0, mongo }, p.none],
    ["empty", { host: "", port: 0, mongo }, p.none],
  ];
  for (const [name, over, expected] of shapes) {
    useConnections.setState({ items: [cfg({ kind: "mongoDb", ...over })] });
    const { unmount } = render(<StatusPill workspace={ws()} />);
    await user.click(pill());
    const dialog = screen.getByRole("dialog", { name: p.label });
    expect(within(dialog).getByText(p.host).nextElementSibling?.textContent, name).toBe(expected);
    expect(dialog.textContent, name).not.toMatch(/fake|undefined|NaN/);
    unmount();
  }
  useConnections.setState({
    items: [
      cfg({
        kind: "mongoDb",
        host: "cluster0.example.net",
        mongo: { ...mongo, srv: true },
        ssh: { host: "bastion", port: null, user: null, auth: "key", keyFile: null, secretMode: "keyring" },
      }),
    ],
  });
  render(<StatusPill workspace={ws()} />);
  await user.click(pill());
  expect(within(screen.getByRole("dialog", { name: p.label })).getByText(p.host).nextElementSibling?.textContent).toBe(
    `cluster0.example.net ${p.overSsh("bastion")}`,
  );
});

test("Escape closes the popover and gives the focus back to the pill", async () => {
  const user = userEvent.setup();
  render(<StatusPill workspace={ws()} />);
  await user.click(pill());
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(pill()).toHaveFocus();
});

test("a connected workspace is reconnected in place from the popover (#123); not while connecting", async () => {
  const user = userEvent.setup();
  const w = ws();
  useWorkspaces.setState({ workspaces: [w], connectRequest: null });
  const { rerender } = render(<StatusPill workspace={w} />);
  await user.click(pill());
  await user.click(screen.getByRole("button", { name: p.reconnect }));
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "w1", live: true });
  expect(screen.queryByRole("dialog")).toBeNull();
  rerender(<StatusPill workspace={ws({ status: "connecting" })} />);
  await user.click(pill());
  expect(screen.getByRole("button", { name: p.reconnect })).toBeDisabled();
  useWorkspaces.setState({ connectRequest: null });
});

test("a disconnected workspace can be reconnected from the popover", async () => {
  const user = userEvent.setup();
  const w = ws({ status: "disconnected" });
  useWorkspaces.setState({ workspaces: [w] });
  render(<StatusPill workspace={w} />);
  await user.click(pill());
  await user.click(screen.getByRole("button", { name: p.reconnect }));
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "w1" });
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
});

test("SQLite shows its file and no TLS", async () => {
  const user = userEvent.setup();
  useConnections.setState({ items: [cfg({ kind: "sqlite", sqlitePath: "/data/demo.db", database: null })] });
  render(<StatusPill workspace={ws({ dialect: "sqlite", database: null, serverVersion: "3.46.0" })} />);
  await user.click(pill());
  const dialog = screen.getByRole("dialog");
  const value = (label: string) => within(dialog).getByText(label).nextElementSibling?.textContent;
  expect(value(p.file)).toBe("/data/demo.db");
  expect(within(dialog).queryByText(p.host)).toBeNull();
  expect(within(dialog).queryByText(p.tls)).toBeNull();
});

test("a press beside the pill closes the popover", async () => {
  const user = userEvent.setup();
  render(<StatusPill workspace={ws()} />);
  const trigger = pill();
  await user.click(trigger);
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  await user.click(trigger.parentElement as HTMLElement);
  expect(screen.queryByRole("dialog")).toBeNull();
});

const remoteCfg = (mode: ConnectionConfig["ssl"]["mode"], over: Partial<ConnectionConfig> = {}) =>
  cfg({ host: "db.example.com", ssl: { mode, caFile: null, certFile: null, keyFile: null }, ...over });

test("tls_indicator_in_pill: named in the pill, shown as an icon, explained in its tooltip (#602)", () => {
  const T = strings.tlsIndicator;
  useConnections.setState({ items: [remoteCfg("disable")] });
  const { rerender } = render(<StatusPill workspace={ws()} />);
  const icon = within(pill()).getByRole("img", { name: T.cleartext });
  expect(icon).toHaveAttribute("data-tooltip", T.tip(T.cleartext, strings.tls.cleartextConsequence));
  expect(pill()).toHaveAccessibleName(`LOCAL | PostgreSQL 16.4 : Demo : tablemax_demo : public.orders | ${T.cleartext}`);
  // Right after the tag; no colour of its own on the connection's tint.
  expect(pillTag()?.nextElementSibling).toBe(icon);
  expect(icon.querySelector("svg")?.getAttribute("class")).not.toMatch(/text-/);
  // The pill keeps its width rule.
  expect(pill().className).toContain("w-full");

  useConnections.setState({ items: [remoteCfg("require")] });
  rerender(<StatusPill workspace={ws()} />);
  const unverified = within(pill()).getByRole("img", { name: T.unverified });
  expect(unverified).toHaveAttribute("data-tooltip", T.tip(T.unverified, strings.tls.unverifiedConsequence));
  expect(pill()).toHaveAccessibleName(expect.stringContaining(T.unverified));
  useConnections.setState({ items: [remoteCfg("prefer")] });
  rerender(<StatusPill workspace={ws()} />);
  const maybe = within(pill()).getByRole("img", { name: T.maybeCleartext });
  expect(maybe).toHaveAttribute("data-tooltip", T.tip(T.maybeCleartext, strings.tls.cleartextConsequence));
  expect(pill()).toHaveAccessibleName(expect.stringContaining(T.maybeCleartext));
  useConnections.setState({ items: [remoteCfg("require")] });
  rerender(<StatusPill workspace={ws()} />);
  // Permanent: a disconnected workspace still says it.
  rerender(<StatusPill workspace={ws({ status: "disconnected" })} />);
  expect(within(pill()).getByRole("img", { name: T.unverified })).toBeInTheDocument();

  // Through a tunnel to a database on another host: clear text past the SSH server (#612).
  const bastion = { host: "bastion", port: null, user: null, auth: "agent" as const, keyFile: null, secretMode: "none" as const };
  useConnections.setState({ items: [remoteCfg("disable", { ssh: bastion })] });
  rerender(<StatusPill workspace={ws()} />);
  expect(within(pill()).getByRole("img", { name: T.session.offPastSsh })).toBeInTheDocument();
  expect(pill()).toHaveAccessibleName(expect.stringContaining(T.session.offPastSsh));

  // Nothing for a database on the SSH server itself, a verified mode or a local host.
  for (const items of [
    [cfg({ ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null }, ssh: bastion })],
    [remoteCfg("verifyFull")],
    [cfg({ ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null } })],
  ]) {
    useConnections.setState({ items });
    rerender(<StatusPill workspace={ws()} />);
    expect(within(pill()).queryByRole("img")).toBeNull();
  }
});

test("tls_indicator_in_popover: the TLS row names the mode and its consequence (#602)", async () => {
  const user = userEvent.setup();
  const T = strings.tlsIndicator;
  useConnections.setState({ items: [remoteCfg("prefer")] });
  render(<StatusPill workspace={ws()} />);
  await user.click(pill());
  const dialog = screen.getByRole("dialog", { name: p.label });
  const mark = within(dialog).getByRole("img", { name: T.maybeCleartext });
  expect(mark).toHaveTextContent(T.maybeCleartext);
  expect(mark).toHaveAttribute("data-tooltip", T.tip(T.maybeCleartext, strings.tls.cleartextConsequence));
  expect(mark.closest("dd")).toHaveTextContent(`${strings.ssl.modes.prefer}${T.maybeCleartext}`);
});

test("tls_indicator_in_popover: nothing for a verified remote connection (#602)", async () => {
  const user = userEvent.setup();
  useConnections.setState({ items: [remoteCfg("verifyFull")] });
  render(<StatusPill workspace={ws()} />);
  await user.click(pill());
  expect(within(screen.getByRole("dialog", { name: p.label })).queryByRole("img")).toBeNull();
});

const security = (tls: TlsState, sshTunnel = false) => ({ tls, sshTunnel });

test("session_tls_in_pill: an open session overrides the configured wording, a closed one keeps it (#612)", () => {
  const T = strings.tlsIndicator;
  useConnections.setState({ items: [remoteCfg("prefer")] });
  // The prefer session fell back to clear text: it says so.
  const { rerender } = render(<StatusPill workspace={ws({ security: security("off") })} />);
  expect(within(pill()).getByRole("img", { name: T.cleartext })).toBeInTheDocument();
  expect(pill()).toHaveAccessibleName(expect.stringContaining(T.cleartext));
  expect(within(pill()).queryByRole("img", { name: T.maybeCleartext })).toBeNull();
  // It got TLS: still "not guaranteed" (the next connection runs its own prefer).
  rerender(<StatusPill workspace={ws({ security: security("unverified") })} />);
  expect(within(pill()).getByRole("img", { name: T.maybeCleartext })).toBeInTheDocument();
  // Require that got TLS: certificate not checked.
  useConnections.setState({ items: [remoteCfg("require")] });
  rerender(<StatusPill workspace={ws({ security: security("unverified") })} />);
  expect(within(pill()).getByRole("img", { name: T.unverified })).toBeInTheDocument();
  useConnections.setState({ items: [remoteCfg("prefer")] });
  // Unknown (a driver that does not report it): the configured wording.
  rerender(<StatusPill workspace={ws({ security: security("unknown") })} />);
  expect(within(pill()).getByRole("img", { name: T.maybeCleartext })).toBeInTheDocument();
  // Disconnected or reconnecting: the last session no longer speaks.
  for (const status of ["disconnected", "connecting"] as const) {
    rerender(<StatusPill workspace={ws({ status, security: security("off") })} />);
    expect(within(pill()).getByRole("img", { name: T.maybeCleartext }), status).toBeInTheDocument();
  }
  // Verified by the driver: nothing.
  useConnections.setState({ items: [remoteCfg("verifyFull")] });
  rerender(<StatusPill workspace={ws({ security: security("verified") })} />);
  expect(within(pill()).queryByRole("img")).toBeNull();
  // verify-ca: no pill indicator either (#610), its limit is said in the popover.
  useConnections.setState({ items: [remoteCfg("verifyCa")] });
  rerender(<StatusPill workspace={ws({ security: security("verifiedCa") })} />);
  expect(within(pill()).queryByRole("img")).toBeNull();
});

test("session_tls_in_popover: the TLS row says what the open session negotiated (#612)", async () => {
  const user = userEvent.setup();
  const T = strings.tlsIndicator;
  const row = async (workspace: Workspace) => {
    const view = render(<StatusPill workspace={workspace} />);
    await user.click(pill());
    const dialog = screen.getByRole("dialog", { name: p.label });
    const dd = within(dialog).getByText(p.tls).nextElementSibling as HTMLElement;
    const text = dd.textContent;
    const img = within(dd).queryByRole("img");
    view.unmount();
    return { text, img: img?.getAttribute("aria-label") ?? null };
  };
  useConnections.setState({ items: [remoteCfg("prefer")] });
  expect(await row(ws({ security: security("off") }))).toEqual({
    text: `${strings.ssl.modes.prefer}${T.cleartext}`,
    img: T.cleartext,
  });
  // Prefer that got TLS: never a plain "Encrypted": this connection, now.
  expect(await row(ws({ security: security("unverified") }))).toEqual({
    text: `${strings.ssl.modes.prefer}${T.maybeCleartext}${T.session.encryptedNowOnly}`,
    img: T.maybeCleartext,
  });
  useConnections.setState({ items: [remoteCfg("require")] });
  expect(await row(ws({ security: security("unverified") }))).toEqual({
    text: `${strings.ssl.modes.require}${T.unverified}`,
    img: T.unverified,
  });
  useConnections.setState({ items: [remoteCfg("verifyCa")] });
  expect(await row(ws({ security: security("verifiedCa") }))).toEqual({
    text: `${strings.ssl.modes.verifyCa}${T.session.verifiedCa}`,
    img: null,
  });
  useConnections.setState({ items: [remoteCfg("prefer")] });
  // A closed connection keeps the configured wording.
  expect(await row(ws({ status: "disconnected", security: null }))).toEqual({
    text: `${strings.ssl.modes.prefer}${T.maybeCleartext}`,
    img: T.maybeCleartext,
  });
  // No indicator due, the state in words: verified, and clear text past an SSH tunnel.
  useConnections.setState({ items: [remoteCfg("verifyFull")] });
  expect(await row(ws({ security: security("verified") }))).toEqual({
    text: `${strings.ssl.modes.verifyFull}${T.session.verified}`,
    img: null,
  });
  const ssh = { host: "bastion", port: null, user: null, auth: "agent" as const, keyFile: null, secretMode: "none" as const };
  // A database behind the SSH server: the indicator says it.
  useConnections.setState({ items: [remoteCfg("prefer", { ssh })] });
  expect(await row(ws({ security: security("off", true) }))).toEqual({
    text: `${strings.ssl.modes.prefer}${T.session.offPastSsh}`,
    img: T.session.offPastSsh,
  });
  // The database on the SSH server itself: in words, no indicator.
  useConnections.setState({ items: [cfg({ ssh })] });
  expect(await row(ws({ security: security("off", true) }))).toEqual({
    text: `${strings.ssl.modes.prefer}${T.session.offPastSsh}`,
    img: null,
  });
  // Prefer that got TLS on a local host: no indicator, still not a plain "Encrypted".
  useConnections.setState({ items: [cfg()] });
  expect(await row(ws({ security: security("unverified") }))).toEqual({
    text: `${strings.ssl.modes.prefer}${T.session.encryptedNowOnly}`,
    img: null,
  });
  // A local session in clear text: said, never "encrypted".
  useConnections.setState({ items: [cfg()] });
  expect(await row(ws({ security: security("off") }))).toEqual({
    text: `${strings.ssl.modes.prefer}${T.session.off}`,
    img: null,
  });
  // Unknown: the mode alone, as before.
  expect(await row(ws({ security: security("unknown") }))).toEqual({ text: strings.ssl.modes.prefer, img: null });
});

test("collapsed_pill: under 12rem the tag stays whole; the text and the rate go, the name keeps them (#636)", () => {
  render(<StatusPill workspace={ws()} />);
  const area = pill().parentElement as HTMLElement;
  // The pill's own room decides (the toolbar gives way around it), not the window's.
  expect(area).toHaveClass("@container/pill");
  // The tag never shrinks and is checked whole by the layout suite (data-whole).
  expect(pillTag()).toHaveClass("shrink-0");
  expect(pillTag()).toHaveAttribute("data-whole", "");
  // Collapsed: tight padding, the text visually hidden (still cut, so its tooltip shows), no rate.
  expect(pill()).toHaveClass("@max-[12rem]/pill:px-1", "@max-[12rem]/pill:gap-1");
  expect(pillText()).toHaveClass("@max-[12rem]/pill:sr-only");
  expect(pill()).toHaveAccessibleName("LOCAL | PostgreSQL 16.4 : Demo : tablemax_demo : public.orders");
});
