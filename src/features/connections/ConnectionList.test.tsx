import { beforeEach, expect, test, vi } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import type { ConnectionConfig } from "../../lib/types";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { ConnectionList } from "./ConnectionList";
import { blankMongo } from "./connectionDraft";

const make = (
  name: string,
  group: string | null,
  over: Partial<ConnectionConfig> = {},
): ConnectionConfig => ({
  id: name,
  name,
  color: "swatch-1",
  envTag: "local",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
  ...over,
});

const items = [
  make("shop-prod", "Work", { envTag: "prod", host: "db.shop.example", database: "shop", color: "swatch-5" }),
  make("blog", "Personal", { host: "blog.example.com", kind: "mySql", port: 3306 }),
  make("scratch", null, { kind: "sqlite", host: "", port: 0, sqlitePath: "/data/scratch.db" }),
  make("shop-dev", "Work", { envTag: "dev", database: "shop_dev" }),
];

const handlers = () => ({
  onSelect: vi.fn(),
  onOpen: vi.fn(),
  onEdit: vi.fn(),
  onNew: vi.fn(),
});

const renderList = (list = items, selectedId: string | null = null, h = handlers()) => {
  const utils = render(<ConnectionList items={list} selectedId={selectedId} {...h} />);
  return { ...utils, h };
};

const row = (name: string) => screen.getByRole("option", { name: new RegExp(`^${name}\\b`) });
const groupButton = (name: string) => screen.getByRole("button", { name: strings.connections.groupToggle(name) });

beforeEach(() => {
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useWorkspaces.setState({ workspaces: [] });
  try {
    localStorage.clear();
  } catch {
    /* ignore */
  }
});

test("groups_collapse_and_persist: disclosure buttons, alphabetical then Ungrouped, remembered", async () => {
  const user = userEvent.setup();
  const { unmount } = renderList();
  const headers = screen
    .getAllByRole("button", { name: /^Toggle group/ })
    .map((b) => b.getAttribute("aria-label"));
  expect(headers).toEqual(["Toggle group Personal", "Toggle group Work", "Toggle group Ungrouped"]);
  // Each group is a listbox named after it, controlled by its disclosure button.
  const work = groupButton("Work");
  expect(work).toHaveAttribute("aria-expanded", "true");
  const box = document.getElementById(work.getAttribute("aria-controls") ?? "");
  expect(box).toHaveAttribute("role", "listbox");
  expect(within(box as HTMLElement).getAllByRole("option")).toHaveLength(2);

  await user.click(work);
  expect(work).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("option", { name: /^shop-prod/ })).toBeNull();
  expect(row("blog")).toBeInTheDocument();
  unmount();

  renderList();
  expect(groupButton("Work")).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("option", { name: /^shop-prod/ })).toBeNull();
  await user.click(groupButton("Work"));
  expect(row("shop-prod")).toBeInTheDocument();
});

test("without any group the list is one flat listbox", () => {
  renderList([make("a", null), make("b", null)]);
  expect(screen.queryByRole("button", { name: /^Toggle group/ })).toBeNull();
  const box = screen.getByRole("listbox", { name: strings.connections.title });
  expect(within(box).getAllByRole("option")).toHaveLength(2);
});

test("row_shows_tile_tag_and_subtitle", () => {
  renderList();
  const prod = row("shop-prod");
  // 52 px rows with the engine tile, the colour dot, the name and the tag badge.
  expect(prod.className).toContain("h-13");
  expect(within(prod).getByText("Pg")).toHaveAttribute("aria-hidden", "true");
  expect(prod.querySelector("[data-color-dot]")?.className).toContain("bg-swatch-5-icon");
  expect(within(prod).getByText(strings.statusPill.tags.prod).className).toContain("bg-tag-prod-bg");
  // Subtitle: tag : host:port : database, in monospace.
  const subtitle = within(prod).getByText("prod : db.shop.example:5432 : shop");
  expect(subtitle.className).toContain("font-mono");
  // No database: the part is left out; MySQL tile.
  expect(within(row("blog")).getByText("local : blog.example.com:3306")).toBeInTheDocument();
  expect(within(row("blog")).getByText("My")).toBeInTheDocument();
  // SQLite: the file path.
  expect(within(row("scratch")).getByText("local : /data/scratch.db")).toBeInTheDocument();
  expect(within(row("scratch")).getByText("SL")).toBeInTheDocument();
});

test("mongodb srv connection omits port in subtitle while standard keeps it", () => {
  renderList([
    make("atlas-srv", null, {
      kind: "mongoDb",
      host: "cluster0.example.net",
      port: 27017,
      database: "shop",
      mongo: { ...blankMongo(), srv: true },
    }),
    make("mongo-std", null, {
      kind: "mongoDb",
      host: "mongo.example.net",
      port: 27017,
      database: "shop",
      mongo: { ...blankMongo(), srv: false },
    }),
  ]);
  expect(within(row("atlas-srv")).getByText("local : cluster0.example.net : shop")).toBeInTheDocument();
  expect(within(row("mongo-std")).getByText("local : mongo.example.net:27017 : shop")).toBeInTheDocument();
});

test("search_filters_connections by name, group, host or database; collapsed groups open", async () => {
  const user = userEvent.setup();
  renderList();
  await user.click(groupButton("Work"));
  const search = screen.getByRole("searchbox", { name: strings.connections.searchLabel });
  await user.type(search, "work");
  expect(row("shop-prod")).toBeInTheDocument();
  expect(row("shop-dev")).toBeInTheDocument();
  expect(screen.queryByRole("option", { name: /^blog/ })).toBeNull();
  await user.clear(search);
  await user.type(search, "blog.example");
  expect(screen.getAllByRole("option").map((o) => o.getAttribute("aria-label"))).toEqual(["blog"]);
  await user.clear(search);
  await user.type(search, "shop_dev");
  expect(screen.getAllByRole("option").map((o) => o.getAttribute("aria-label"))).toEqual(["shop-dev"]);
  await user.clear(search);
  await user.type(search, "nothing like it");
  expect(screen.getByText(strings.connections.noMatch)).toBeInTheDocument();
});

test("Ctrl+F focuses the search; the + button asks for a new connection (Ctrl+N)", async () => {
  const user = userEvent.setup();
  const { h } = renderList();
  await user.keyboard("{Control>}f{/Control}");
  expect(screen.getByRole("searchbox")).toHaveFocus();
  const plus = screen.getByRole("button", { name: strings.connections.new });
  expect(plus).toHaveAttribute("data-tooltip-key", "Ctrl+N");
  await user.click(plus);
  expect(h.onNew).toHaveBeenCalled();
});

test("enter_connects: the focused row connects on Enter and on double-click", async () => {
  const user = userEvent.setup();
  const { h } = renderList(items, "blog");
  // One tab stop for the whole list: the selected row.
  expect(screen.getAllByRole("option").filter((o) => o.tabIndex === 0)).toEqual([row("blog")]);
  expect(row("blog")).toHaveAttribute("aria-selected", "true");
  row("blog").focus();
  await user.keyboard("{Enter}");
  expect(h.onOpen).toHaveBeenCalledWith(items[1]);
  await user.dblClick(row("scratch"));
  expect(h.onOpen).toHaveBeenLastCalledWith(items[2]);
  // A click only selects.
  await user.click(row("shop-dev"));
  expect(h.onSelect).toHaveBeenLastCalledWith(items[3]);
  expect(h.onOpen).toHaveBeenCalledTimes(2);
});

test("arrow keys move through the rows of every open group, Home and End too", async () => {
  const user = userEvent.setup();
  const { h, rerender } = renderList(items, "blog");
  row("blog").focus();
  // Order on screen: Personal (blog), Work (shop-dev, shop-prod), Ungrouped (scratch).
  await user.keyboard("{ArrowDown}");
  expect(h.onSelect).toHaveBeenLastCalledWith(items[3]);
  expect(row("shop-dev")).toHaveFocus();
  rerender(<ConnectionList items={items} selectedId="shop-dev" {...h} />);
  await user.keyboard("{End}");
  expect(row("scratch")).toHaveFocus();
  await user.keyboard("{Home}");
  expect(row("blog")).toHaveFocus();
  await user.keyboard("{ArrowUp}");
  expect(row("blog")).toHaveFocus();
});

test("the row menu connects or edits (right click, Shift+F10)", async () => {
  const user = userEvent.setup();
  const { h } = renderList();
  fireEvent.contextMenu(row("blog"));
  const menu = screen.getByRole("menu", { name: strings.connections.menuLabel });
  expect(within(menu).getAllByRole("menuitem").map((m) => m.textContent)).toEqual([
    strings.connections.connect,
    strings.connections.edit,
  ]);
  await user.click(within(menu).getByRole("menuitem", { name: strings.connections.edit }));
  expect(h.onEdit).toHaveBeenCalledWith(items[1]);
  row("shop-dev").focus();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  await user.click(screen.getByRole("menuitem", { name: strings.connections.connect }));
  expect(h.onOpen).toHaveBeenCalledWith(items[3]);
});

test("an empty list says so", () => {
  renderList([]);
  expect(screen.getByText(strings.connections.empty)).toBeInTheDocument();
});

test("a group name with spaces still names and controls its listbox", () => {
  renderList([make("a", "My Work"), make("b", null)]);
  const button = groupButton("My Work");
  const box = document.getElementById(button.getAttribute("aria-controls") ?? "");
  expect(box).toHaveAttribute("role", "listbox");
  expect(box).toHaveAccessibleName("My Work");
});

const T = strings.tlsIndicator;

test("tls_indicator_in_row: a remote connection without TLS or without verification says so (#602)", () => {
  const ssl = (mode: ConnectionConfig["ssl"]["mode"]) => ({ mode, caFile: null, certFile: null, keyFile: null });
  renderList([
    make("clear", null, { host: "db.example.com", ssl: ssl("disable") }),
    make("unverified", null, { host: "db.example.com", ssl: ssl("require") }),
    make("prefer", null, { host: "db.example.com", ssl: ssl("prefer") }),
    make("verified", null, { host: "db.example.com", ssl: ssl("verifyFull") }),
    make("local", null, { host: "localhost", ssl: ssl("disable") }),
    make("tunnel", null, {
      host: "db.example.com",
      ssl: ssl("disable"),
      ssh: { host: "bastion", port: null, user: null, auth: "agent", keyFile: null, secretMode: "none" },
    }),
    make("file", null, { kind: "sqlite", host: "", port: 0, sqlitePath: "/data/x.db", ssl: ssl("disable") }),
  ]);
  const clear = within(row("clear")).getByRole("img", { name: T.cleartext });
  // Text and icon, not colour alone; the consequence as tooltip, from PR #596's sentences.
  expect(clear).toHaveTextContent(T.cleartext);
  expect(clear.querySelector("svg")).not.toBeNull();
  expect(clear).toHaveAttribute("data-tooltip", T.tip(T.cleartext, strings.tls.cleartextConsequence));
  // The row (an option, named after the connection) reads it in its description.
  expect(row("clear")).toHaveAccessibleDescription(`local : db.example.com:5432 ${T.cleartext}`);
  const unverified = within(row("unverified")).getByRole("img", { name: T.unverified });
  expect(unverified).toHaveAttribute("data-tooltip", T.tip(T.unverified, strings.tls.unverifiedConsequence));
  // prefer: the session may have fallen back to clear text; its own wording, same tooltip as clear text.
  const maybe = within(row("prefer")).getByRole("img", { name: T.maybeCleartext });
  expect(maybe).toHaveTextContent(T.maybeCleartext);
  expect(maybe).toHaveAttribute("data-tooltip", T.tip(T.maybeCleartext, strings.tls.cleartextConsequence));
  expect(row("prefer")).toHaveAccessibleDescription(`local : db.example.com:5432 ${T.maybeCleartext}`);
  // #612: a database behind the SSH server, without TLS, is clear text past it.
  expect(within(row("tunnel")).getByRole("img", { name: T.session.offPastSsh })).toHaveTextContent(T.session.offPastSsh);
  for (const name of ["verified", "local", "file"]) {
    expect(within(row(name)).queryByRole("img")).toBeNull();
    expect(row(name)).toHaveAccessibleDescription(expect.not.stringContaining(T.cleartext));
  }
  // It sits on the name line: the row keeps its 52 px, and the icon has a single colour.
  expect(row("clear").className).toContain("h-13");
  expect(clear.parentElement?.querySelector("[data-color-dot]")).not.toBeNull();
  expect(clear.querySelector("svg")?.getAttribute("class")).toContain("text-danger-text");
  expect(unverified.querySelector("svg")?.getAttribute("class")).toContain("text-warning");
});

test("session_tls_in_row: an open connection shows what its session negotiated, a closed one its configured mode (#612)", () => {
  const ssl = { mode: "prefer" as const, caFile: null, certFile: null, keyFile: null };
  const open = (connectionId: string, over: Partial<Workspace>): Workspace => ({
    id: `w-${connectionId}`,
    connectionId,
    name: connectionId,
    color: "swatch-1",
    envTag: "local",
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
  useWorkspaces.setState({
    workspaces: [
      open("clear", { security: { tls: "off", sshTunnel: false } }),
      open("tls", { security: { tls: "unverified", sshTunnel: false } }),
      open("gone", { status: "disconnected", security: { tls: "off", sshTunnel: false } }),
      open("unknown", { security: { tls: "unknown", sshTunnel: false } }),
    ],
  });
  renderList(
    ["clear", "tls", "gone", "unknown", "closed"].map((n) => make(n, null, { host: "db.example.com", ssl })),
  );
  expect(within(row("clear")).getByRole("img", { name: T.cleartext })).toHaveTextContent(T.cleartext);
  expect(row("clear")).toHaveAccessibleDescription(`local : db.example.com:5432 ${T.cleartext}`);
  // Prefer that got TLS only proves this connection, now: still "not guaranteed".
  for (const name of ["tls", "gone", "unknown", "closed"]) {
    expect(within(row(name)).getByRole("img", { name: T.maybeCleartext }), name).toBeInTheDocument();
  }
  expect(row("clear").className).toContain("h-13");
});

test("status_empty_list_message_is_a_status_region", () => {
  renderList([]);
  expect(screen.getByText(strings.connections.empty)).toHaveAttribute("role", "status");
});

test("status_no_match_message_fills_the_same_region_as_the_empty_one", async () => {
  renderList();
  const region = screen.getByRole("status");
  expect(region).toHaveTextContent("");
  await userEvent.type(screen.getByRole("searchbox"), "zzzz-nothing");
  expect(screen.getByRole("status")).toBe(region);
  expect(region).toHaveTextContent(strings.connections.noMatch);
});
