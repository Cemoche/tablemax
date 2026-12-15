import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { useChrome } from "../../stores/chrome";
import { useFlags } from "../../stores/flags";
import { type Workspace, documentCapabilities, keyValueCapabilities, useWorkspaces } from "../../stores/workspaces";
import { clearStatsTips } from "../documents/statsTip";
import { SidebarFooter } from "./SidebarFooter";

vi.mock("../../lib/ipc");

const S = strings.sidebar;

const ws: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "dev",
  dialect: "postgres",
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [],
  activeTabId: null,
  mru: [],
};

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1" });
  useChrome.setState({ reloads: {} });
});

test("the ⌄ menu: New SQL query and Refresh; Escape closes it and gives the focus back", async () => {
  render(<SidebarFooter workspace={ws} />);
  const more = screen.getByRole("button", { name: S.more });
  await userEvent.click(more);
  expect(more).toHaveAttribute("aria-expanded", "true");
  expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual([S.newQuery, S.refresh]);
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(more).toHaveFocus();
  await userEvent.click(more);
  await userEvent.click(screen.getByRole("menuitem", { name: S.refresh }));
  expect(useChrome.getState().reloads.w1).toBe(1);
  expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "public", true);
  await userEvent.click(more);
  await userEvent.click(screen.getByRole("menuitem", { name: S.newQuery }));
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(1);
});

test("New SQL query on a disconnected workspace opens no tab and offers to connect (#371)", async () => {
  const off = { ...ws, status: "disconnected" as const };
  useWorkspaces.setState({ workspaces: [off], queryTabAsk: null, connectRequest: null });
  render(<SidebarFooter workspace={off} />);
  await userEvent.click(screen.getByRole("button", { name: S.more }));
  await userEvent.click(screen.getByRole("menuitem", { name: S.newQuery }));
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(0);
  expect(useWorkspaces.getState().queryTabAsk).toEqual({ wsId: "w1", request: {} });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  useWorkspaces.setState({ queryTabAsk: null });
});

test("a second click on ⌄ closes its menu (Task 11)", async () => {
  render(<SidebarFooter workspace={ws} />);
  const more = screen.getByRole("button", { name: S.more });
  await userEvent.click(more);
  expect(screen.getByRole("menu")).toBeInTheDocument();
  await userEvent.click(more);
  expect(screen.queryByRole("menu")).toBeNull();
  expect(more).toHaveAttribute("aria-expanded", "false");
  await userEvent.click(more);
  expect(screen.getByRole("menu")).toBeInTheDocument();
});

test("the schema picker is off when the connection lists no schema", () => {
  render(<SidebarFooter workspace={{ ...ws, schemas: [], currentSchema: null }} />);
  expect(screen.getByRole("combobox", { name: S.schema })).toBeDisabled();
});

test("a press outside the ⌄ menu gives the focus back only when nothing else took it", async () => {
  render(
    <>
      <SidebarFooter workspace={ws} />
      <input
        aria-label="editor stand-in"
        onMouseDown={(e) => {
          e.preventDefault();
          e.currentTarget.focus();
        }}
      />
    </>,
  );
  const more = screen.getByRole("button", { name: S.more });
  await userEvent.click(more);
  fireEvent.mouseDown(document.body);
  expect(screen.queryByRole("menu")).toBeNull();
  await waitFor(() => expect(more).toHaveFocus());
  await userEvent.click(more);
  const editor = screen.getByRole("textbox", { name: "editor stand-in" });
  fireEvent.mouseDown(editor);
  expect(screen.queryByRole("menu")).toBeNull();
  await act(() => new Promise((r) => setTimeout(r, 20)));
  expect(editor).toHaveFocus();
});

test("outside_press_focus_follows_the_pressed_control: a press on + while the ⌄ menu is open leaves the focus on + (#158)", async () => {
  render(<SidebarFooter workspace={ws} />);
  const more = screen.getByRole("button", { name: S.more });
  const add = screen.getByRole("button", { name: S.newQuery });
  await userEvent.click(more);
  expect(screen.getByRole("menu")).toBeInTheDocument();
  const focused: string[] = [];
  more.addEventListener("focus", () => focused.push("more"));
  add.addEventListener("focus", () => focused.push("add"));
  // WebKit on macOS: a pressed button gets the events and no focus.
  fireEvent.mouseDown(add);
  fireEvent.mouseUp(add);
  fireEvent.click(add);
  expect(screen.queryByRole("menu")).toBeNull();
  await act(() => new Promise((r) => setTimeout(r, 20)));
  // The button did its work, and the focus is on it without a stop on ⌄.
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(1);
  expect(add).toHaveFocus();
  expect(focused).toEqual(["add"]);
});

test("a key-value workspace: + and the menu open a console (canOpenQueryTab); a document one has neither", async () => {
  const redis: Workspace = { ...ws, dialect: null, kind: "redis", capabilities: keyValueCapabilities, schemas: ["db0"], currentSchema: "db0" };
  useWorkspaces.setState({ workspaces: [redis], activeWorkspaceId: "w1" });
  // Not without the experimental flag: no +, and the menu has Refresh only.
  onTestFinished(() => useFlags.setState({ redis: false }));
  const off = render(<SidebarFooter workspace={redis} />);
  expect(screen.queryByRole("button", { name: strings.console.newConsole })).toBeNull();
  expect(screen.queryByRole("button", { name: S.newQuery })).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: S.more }));
  expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual([S.refresh]);
  off.unmount();
  useFlags.setState({ redis: true });
  const r = render(<SidebarFooter workspace={redis} />);
  // Named for what it opens: never "New SQL query" on Redis.
  expect(screen.queryByRole("button", { name: S.newQuery })).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: strings.console.newConsole }));
  expect(useWorkspaces.getState().workspaces[0].tabs).toMatchObject([{ kind: "query" }]);
  await userEvent.click(screen.getByRole("button", { name: S.more }));
  expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual([strings.console.newConsole, S.refresh]);
  r.unmount();

  render(<SidebarFooter workspace={{ ...ws, dialect: null, capabilities: documentCapabilities }} />);
  expect(screen.queryByRole("button", { name: S.newQuery })).toBeNull();
  expect(screen.queryByRole("button", { name: strings.console.newConsole })).toBeNull();
});

test("a document database's picker shows its statistics, read on hover and cancelled on leave", async () => {
  const T = strings.collectionStructure.tip;
  useFlags.setState({ mongodb: true });
  onTestFinished(() => useFlags.setState({ mongodb: false }));
  clearStatsTips();
  vi.mocked(ipc.documentsCancel).mockResolvedValue(undefined);
  const mongo: Workspace = {
    ...ws,
    dialect: null,
    capabilities: documentCapabilities,
    schemas: ["shop", "admin"],
    currentSchema: "shop",
  };
  let answer: (v: { collections: number; dataSize: number; storageSize: number; indexes: number } | null) => void =
    () => {};
  vi.mocked(ipc.databaseStats).mockImplementation(() => new Promise((r) => (answer = r)));
  render(<SidebarFooter workspace={mongo} />);
  const picker = screen.getByRole("combobox", { name: S.schema });
  expect(picker).toHaveAttribute("data-tooltip", `${T.database("shop")}\n${T.loading}`);
  await userEvent.hover(picker);
  await waitFor(() => expect(ipc.databaseStats).toHaveBeenCalledExactlyOnceWith("w1", "shop"));
  act(() => answer({ collections: 12, dataSize: 2_500_000, storageSize: 4_000_000, indexes: 20 }));
  await waitFor(() =>
    expect(picker).toHaveAttribute(
      "data-tooltip",
      [T.database("shop"), T.collections("12", "20"), T.dataSize("2.5 MB", "4.0 MB")].join("\n"),
    ),
  );
  await userEvent.unhover(picker);
  expect(ipc.documentsCancel).not.toHaveBeenCalled();

  // Refused: said, not shown as zeros. Leaving before the answer cancels the read.
  clearStatsTips();
  await userEvent.hover(picker);
  await waitFor(() => expect(ipc.databaseStats).toHaveBeenCalledTimes(2));
  await userEvent.unhover(picker);
  expect(ipc.documentsCancel).toHaveBeenCalledExactlyOnceWith("w1", { schema: "shop", name: "" });
  vi.mocked(ipc.databaseStats).mockResolvedValue(null);
  await userEvent.hover(picker);
  await waitFor(() => expect(picker).toHaveAttribute("data-tooltip", `${T.database("shop")}\n${T.refused}`));
});

test("another database picked while the picker has the focus cancels the read and reads the new one", async () => {
  useFlags.setState({ mongodb: true });
  onTestFinished(() => useFlags.setState({ mongodb: false }));
  clearStatsTips();
  vi.mocked(ipc.documentsCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.databaseStats).mockReturnValue(new Promise(() => {}));
  const mongo: Workspace = {
    ...ws,
    dialect: null,
    capabilities: documentCapabilities,
    schemas: ["shop", "admin"],
    currentSchema: "shop",
  };
  const { rerender } = render(<SidebarFooter workspace={mongo} />);
  const picker = screen.getByRole("combobox", { name: S.schema });
  act(() => picker.focus());
  await waitFor(() => expect(ipc.databaseStats).toHaveBeenCalledExactlyOnceWith("w1", "shop"));
  rerender(<SidebarFooter workspace={{ ...mongo, currentSchema: "admin" }} />);
  expect(ipc.documentsCancel).toHaveBeenCalledExactlyOnceWith("w1", { schema: "shop", name: "" });
  await waitFor(() => expect(ipc.databaseStats).toHaveBeenLastCalledWith("w1", "admin"));
  expect(picker).toHaveAttribute("data-tooltip", `${strings.collectionStructure.tip.database("admin")}\n${strings.collectionStructure.tip.loading}`);
});

test("a SQL workspace's picker keeps its plain tooltip and reads nothing", async () => {
  useFlags.setState({ mongodb: true });
  onTestFinished(() => useFlags.setState({ mongodb: false }));
  render(<SidebarFooter workspace={ws} />);
  const picker = screen.getByRole("combobox", { name: S.schema });
  expect(picker).toHaveAttribute("data-tooltip", S.schema);
  await userEvent.hover(picker);
  await new Promise((r) => setTimeout(r, 400));
  expect(ipc.databaseStats).not.toHaveBeenCalled();
});
