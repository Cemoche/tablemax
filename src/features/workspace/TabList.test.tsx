import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { TabList } from "./TabList";

const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: ["public", "audit"],
  currentSchema: "public",
  tabs: [
    { id: "a", kind: "table", object: { schema: "public", name: "users" }, title: "users", preview: false },
    { id: "b", kind: "table", object: { schema: "audit", name: "events" }, title: "events", preview: true },
    { id: "c", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
  ],
  activeTabId: "a",
  mru: ["a", "b", "c"],
};

beforeEach(() => {
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
});

const openList = async () => {
  render(<TabList workspace={workspace} />);
  await userEvent.click(screen.getByRole("button", { name: strings.workspace.tabList }));
};

test("the button opens a list of all tabs with title, type and schema", async () => {
  await openList();
  const options = screen.getAllByRole("option");
  expect(options).toHaveLength(3);
  expect(options[1]).toHaveTextContent("events");
  expect(options[1]).toHaveTextContent(strings.workspace.tabKind.table);
  expect(options[1]).toHaveTextContent("audit");
  expect(options[2]).toHaveTextContent(strings.workspace.tabKind.query);
});

test("typing filters the list and Enter activates the highlighted entry", async () => {
  await openList();
  await userEvent.type(screen.getByRole("combobox", { name: strings.workspace.tabListFilter }), "aud");
  expect(screen.getAllByRole("option")).toHaveLength(1);
  await userEvent.keyboard("{Enter}");
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("b");
  expect(screen.queryByRole("listbox")).toBeNull();
});

test("arrow keys move the highlight and clicking an entry activates it", async () => {
  await openList();
  await userEvent.keyboard("{ArrowDown}{ArrowDown}{Enter}");
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("c");
  await userEvent.click(screen.getByRole("button", { name: strings.workspace.tabList }));
  await userEvent.click(screen.getByRole("option", { name: /events/ }));
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("b");
});

test("Escape closes the list without activating; no match shows a message", async () => {
  await openList();
  await userEvent.type(screen.getByRole("combobox"), "zzz");
  expect(screen.queryByRole("option")).toBeNull();
  expect(screen.getByText(strings.workspace.tabListEmpty)).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("a");
});

test("the filter is a combobox naming its list and the highlighted option, also when nothing matches (#42)", async () => {
  await openList();
  const input = screen.getByRole("combobox", { name: strings.workspace.tabListFilter });
  const list = screen.getByRole("listbox", { name: strings.workspace.tabListLabel });
  expect(input).toHaveFocus();
  expect(input).toHaveAttribute("aria-expanded", "true");
  expect(input).toHaveAttribute("aria-autocomplete", "list");
  expect(input).toHaveAttribute("aria-controls", list.id);
  expect(input).toHaveAttribute("aria-activedescendant", screen.getAllByRole("option")[0].id);
  await userEvent.keyboard("{ArrowDown}");
  expect(input).toHaveAttribute("aria-activedescendant", screen.getAllByRole("option")[1].id);
  await userEvent.type(input, "zzz");
  expect(input).toHaveAttribute("aria-controls", list.id);
  expect(document.getElementById(list.id)).toBe(list);
  expect(input).not.toHaveAttribute("aria-activedescendant");
});

test("Escape, Tab, Shift+Tab and a choice give the focus back to the list button (#42)", async () => {
  await openList();
  const button = screen.getByRole("button", { name: strings.workspace.tabList });
  for (const key of ["{Escape}", "{Tab}", "{Shift>}{Tab}{/Shift}", "{ArrowDown}{Enter}"]) {
    if (!screen.queryByRole("listbox")) await userEvent.click(button);
    expect(screen.getByRole("combobox")).toHaveFocus();
    await userEvent.keyboard(key);
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(button).toHaveFocus();
  }
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("b");
  await userEvent.click(button);
  await userEvent.click(screen.getByRole("option", { name: /Query 1/ }));
  expect(button).toHaveFocus();
});

test("a press outside closes the list and clears its filter; the focus does not stay on the body (#42)", async () => {
  render(
    <>
      <p>outside</p>
      <TabList workspace={workspace} />
    </>,
  );
  const button = screen.getByRole("button", { name: strings.workspace.tabList });
  await userEvent.click(button);
  await userEvent.type(screen.getByRole("combobox"), "aud");
  await userEvent.click(screen.getByText("outside"));
  expect(screen.queryByRole("listbox")).toBeNull();
  await waitFor(() => expect(button).toHaveFocus());
  await userEvent.click(button);
  expect(screen.getByRole("combobox")).toHaveValue("");
  expect(screen.getAllByRole("option")).toHaveLength(3);
});
