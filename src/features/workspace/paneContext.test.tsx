import { render } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { useAction } from "../../lib/keymap";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { PaneContext, usePaneFocused } from "./paneContext";

beforeEach(() => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
});

/** Binds `grid.addRow` (Mod+I, a table tab key) like a table tab of one pane does. */
function AddRow({ onAdd, enabled }: { onAdd: () => void; enabled?: boolean }) {
  useAction("grid.addRow", onAdd, enabled === undefined ? undefined : { enabled });
  return null;
}

function Panes({ firstFocused, first, second }: { firstFocused: boolean; first: () => void; second: () => void }) {
  return (
    <>
      <PaneContext.Provider value={{ focused: firstFocused }}>
        <AddRow onAdd={first} />
      </PaneContext.Provider>
      <PaneContext.Provider value={{ focused: !firstFocused }}>
        <AddRow onAdd={second} />
      </PaneContext.Provider>
    </>
  );
}

const pressModI = () => window.dispatchEvent(new KeyboardEvent("keydown", { key: "i", code: "KeyI", ctrlKey: true }));

test("tab_scoped_actions_only_in_focused_pane: Mod+I adds a row in the focused pane only", () => {
  const first = vi.fn();
  const second = vi.fn();
  const view = render(<Panes firstFocused first={first} second={second} />);
  pressModI();
  expect(first).toHaveBeenCalledTimes(1);
  expect(second).not.toHaveBeenCalled();
  // The focus moves to the other pane: the key follows it.
  view.rerender(<Panes firstFocused={false} first={first} second={second} />);
  pressModI();
  expect(first).toHaveBeenCalledTimes(1);
  expect(second).toHaveBeenCalledTimes(1);
});

test("outside_a_pane_actions_bind_as_before: without a provider the pane counts as focused", () => {
  const onAdd = vi.fn();
  render(<AddRow onAdd={onAdd} />);
  pressModI();
  expect(onAdd).toHaveBeenCalledTimes(1);
  let focused: boolean | undefined;
  function Probe() {
    focused = usePaneFocused();
    return null;
  }
  render(<Probe />);
  expect(focused).toBe(true);
});

test("caller_enabled_still_wins: enabled false under a focused pane binds nothing", () => {
  const off = vi.fn();
  const on = vi.fn();
  render(
    <PaneContext.Provider value={{ focused: true }}>
      <AddRow onAdd={off} enabled={false} />
      <AddRow onAdd={on} enabled />
    </PaneContext.Provider>,
  );
  pressModI();
  expect(off).not.toHaveBeenCalled();
  expect(on).toHaveBeenCalledTimes(1);
});
