import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef, useState } from "react";
import { useDismissOnModalOpen } from "../../lib/transientOverlay";
import { beforeEach, expect, onTestFinished, test } from "vitest";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { TabSwitcher } from "./TabSwitcher";

const q = (id: string, title: string) =>
  ({ id, kind: "query", title, sql: "", sqlSessionId: null }) as const;

const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [q("a", "Alpha"), q("b", "Beta"), q("c", "Gamma")],
  activeTabId: "c",
  mru: ["c", "a", "b"],
};

const press = (init: KeyboardEventInit, type: "keydown" | "keyup" = "keydown") =>
  act(() => {
    window.dispatchEvent(new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init }));
  });
const ctrlTab = (extra: KeyboardEventInit = {}) =>
  press({ code: "Tab", key: "Tab", ctrlKey: true, ...extra });
const releaseCtrl = () => press({ code: "ControlLeft", key: "Control" }, "keyup");
const active = () => useWorkspaces.getState().workspaces[0].activeTabId;
const selected = () =>
  screen.getAllByRole("option").find((o) => o.getAttribute("aria-selected") === "true");

beforeEach(() => {
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
  useSettings.setState({ settings: DEFAULT_SETTINGS });
});

test("Ctrl+Tab lists tabs in mru order with the 2nd selected; releasing Ctrl activates it", () => {
  render(<TabSwitcher workspace={workspace} />);
  expect(screen.queryByRole("listbox")).toBeNull();
  ctrlTab();
  expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([
    expect.stringContaining("Gamma"),
    expect.stringContaining("Alpha"),
    expect.stringContaining("Beta"),
  ]);
  expect(selected()).toHaveTextContent("Alpha");
  releaseCtrl();
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(active()).toBe("a");
});

test("each extra Tab advances (wrapping), Shift+Tab goes back, repeats are ignored", () => {
  render(<TabSwitcher workspace={workspace} />);
  ctrlTab();
  ctrlTab();
  expect(selected()).toHaveTextContent("Beta");
  ctrlTab({ repeat: true });
  expect(selected()).toHaveTextContent("Beta");
  ctrlTab();
  expect(selected()).toHaveTextContent("Gamma");
  ctrlTab({ shiftKey: true });
  expect(selected()).toHaveTextContent("Beta");
  releaseCtrl();
  expect(active()).toBe("b");
});

test("Escape cancels without activating", () => {
  render(<TabSwitcher workspace={workspace} />);
  ctrlTab();
  press({ code: "Escape", key: "Escape" });
  expect(screen.queryByRole("listbox")).toBeNull();
  releaseCtrl();
  expect(active()).toBe("c");
});

test("does nothing with a single tab or while a modal is open", () => {
  const one = { ...workspace, tabs: [q("a", "Alpha")], activeTabId: "a", mru: ["a"] };
  useWorkspaces.setState({ workspaces: [one] });
  const { rerender } = render(<TabSwitcher workspace={one} />);
  ctrlTab();
  expect(screen.queryByRole("listbox")).toBeNull();

  useWorkspaces.setState({ workspaces: [workspace] });
  rerender(<TabSwitcher workspace={workspace} />);
  const modal = document.createElement("div");
  modal.setAttribute("aria-modal", "true");
  document.body.appendChild(modal);
  ctrlTab();
  expect(screen.queryByRole("listbox")).toBeNull();
  modal.remove();
});

test("custom next/previous combinations cycle while their modifier is held; Ctrl+Tab no longer does", () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "tab.next": "Alt+Q", "tab.previous": "Alt+Shift+Q" } },
  });
  render(<TabSwitcher workspace={workspace} />);
  ctrlTab();
  expect(screen.queryByRole("listbox")).toBeNull();
  releaseCtrl();
  expect(active()).toBe("c");

  const altQ = (extra: KeyboardEventInit = {}) => press({ code: "KeyQ", key: "q", altKey: true, ...extra });
  altQ();
  expect(selected()).toHaveTextContent("Alpha");
  altQ();
  expect(selected()).toHaveTextContent("Beta");
  altQ({ shiftKey: true });
  expect(selected()).toHaveTextContent("Alpha");
  // Releasing another modifier does not commit; releasing Alt does.
  releaseCtrl();
  expect(screen.getByRole("listbox")).toBeInTheDocument();
  press({ code: "AltLeft", key: "Alt" }, "keyup");
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(active()).toBe("a");
});

test("a combination with no modifier to hold switches once per press, without the list", () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "tab.next": "F6", "tab.previous": "Shift+F6" } } });
  render(<TabSwitcher workspace={workspace} />);
  press({ code: "F6", key: "F6" });
  expect(screen.queryByRole("listbox")).toBeNull();
  // The most recently used other tab, as Ctrl+Tab then release would pick.
  expect(active()).toBe("a");
  press({ code: "F6", key: "F6", shiftKey: true });
  // The least recently used tab (mru is now a, c, b).
  expect(active()).toBe("b");
});

test("held Ctrl+Tab repeats are prevented (the Tab never moves focus) without advancing", () => {
  render(<TabSwitcher workspace={workspace} />);
  const fire = (init: KeyboardEventInit) => {
    const e = new KeyboardEvent("keydown", { code: "Tab", key: "Tab", ctrlKey: true, cancelable: true, ...init });
    act(() => {
      window.dispatchEvent(e);
    });
    return e;
  };
  fire({});
  expect(fire({ repeat: true }).defaultPrevented).toBe(true);
  expect(fire({ repeat: true, shiftKey: true }).defaultPrevented).toBe(true);
  expect(selected()).toHaveTextContent("Alpha");
  releaseCtrl();
  expect(active()).toBe("a");
  // A repeat arriving with the list closed (e.g. after Escape) is prevented too, opening nothing.
  expect(fire({ repeat: true }).defaultPrevented).toBe(true);
  expect(screen.queryByRole("listbox")).toBeNull();
});

test("the window losing the focus cancels the switch: the Ctrl release never comes", () => {
  render(<TabSwitcher workspace={workspace} />);
  ctrlTab();
  expect(screen.getByRole("listbox")).toBeInTheDocument();
  act(() => {
    window.dispatchEvent(new Event("blur"));
  });
  expect(screen.queryByRole("listbox")).toBeNull();
  releaseCtrl();
  expect(active()).toBe("c");
});

test("a modal opening mid-hold cancels the switch: no tab changes behind it (#41)", () => {
  const modal = document.createElement("div");
  modal.setAttribute("aria-modal", "true");
  onTestFinished(() => modal.remove());
  render(<TabSwitcher workspace={workspace} />);
  ctrlTab();
  document.body.appendChild(modal);
  releaseCtrl();
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(active()).toBe("c");
  // Another Tab while the modal is up closes the list too, and is left to the modal.
  modal.remove();
  ctrlTab();
  expect(selected()).toHaveTextContent("Alpha");
  document.body.appendChild(modal);
  const e = new KeyboardEvent("keydown", { code: "Tab", key: "Tab", ctrlKey: true, cancelable: true });
  act(() => {
    window.dispatchEvent(e);
  });
  expect(e.defaultPrevented).toBe(false);
  expect(screen.queryByRole("listbox")).toBeNull();
  releaseCtrl();
  expect(active()).toBe("c");
});

/** A toolbar popover wired to the shared rule, as SafeModeMenu or TabList are. */
function PopoverHarness() {
  const [open, setOpen] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  useDismissOnModalOpen(menu, () => setOpen(false), { active: open, returnTo: () => button.current });
  return (
    <>
      <button ref={button} type="button" onClick={() => setOpen(true)}>
        Open popover
      </button>
      {open && (
        <div ref={menu} role="menu">
          <button type="button" role="menuitem" ref={(el) => el?.focus()}>
            Item
          </button>
        </div>
      )}
    </>
  );
}

test("Ctrl+Tab over an open popover closes it; Escape gives the focus back to its trigger, never the body (#802)", async () => {
  render(
    <>
      <PopoverHarness />
      <TabSwitcher workspace={workspace} />
    </>,
  );
  await userEvent.click(screen.getByRole("button", { name: "Open popover" }));
  expect(screen.getByRole("menuitem")).toHaveFocus();
  ctrlTab();
  expect(screen.queryByRole("menu")).toBeNull();
  press({ code: "Escape", key: "Escape" });
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(screen.getByRole("button", { name: "Open popover" })).toHaveFocus();
  expect(active()).toBe("c");
});
