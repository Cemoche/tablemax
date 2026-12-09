import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_KEY_ATTR } from "../../lib/tooltip";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { PaneContext } from "../workspace/paneContext";
import { DiagramToolbar, type DiagramToolbarProps } from "./DiagramToolbar";
import { MAX_ZOOM, MIN_ZOOM } from "./metrics";

const C = strings.diagram.canvas;
const L = strings.diagram.layout;

function setup(over: Partial<DiagramToolbarProps> = {}, focused = true) {
  const props: DiagramToolbarProps = {
    zoom: 0.75,
    keysOnly: false,
    openName: null,
    onZoomOut: vi.fn(),
    onZoomIn: vi.fn(),
    onZoomReset: vi.fn(),
    onFit: vi.fn(),
    onKeysOnly: vi.fn(),
    onRefresh: vi.fn(),
    onResetLayout: vi.fn(),
    onOpen: vi.fn(),
    ...over,
  };
  const view = render(
    <PaneContext.Provider value={{ focused }}>
      <DiagramToolbar {...props} />
    </PaneContext.Provider>,
  );
  return { props, view };
}

const button = (name: string | RegExp) => screen.getByRole("button", { name });

beforeEach(() => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
});

test("zoom_buttons_and_percentage", async () => {
  const user = userEvent.setup();
  const { props, view } = setup();
  expect(screen.getByRole("toolbar", { name: C.toolbar })).toBeInTheDocument();
  // The level is the button's text; its name says what pressing it does.
  const level = button(C.zoomReset("75%"));
  expect(level).toHaveTextContent("75%");
  expect(level.getAttribute(TIP_ATTR)).toBe(C.zoomResetHint);
  await user.click(button(C.zoomOut));
  await user.click(button(C.zoomIn));
  await user.click(level);
  expect(props.onZoomOut).toHaveBeenCalledTimes(1);
  expect(props.onZoomIn).toHaveBeenCalledTimes(1);
  expect(props.onZoomReset).toHaveBeenCalledTimes(1);
  expect(button(C.zoomOut).getAttribute(TIP_ATTR)).toBe(C.zoomOut);
  expect(C.zoomPercent(0.1)).toBe("10%");
  expect(C.zoomPercent(1.999)).toBe("200%");

  // At a bound, its button is off but keeps its focus and tooltip (softDisabled).
  view.rerender(<DiagramToolbar {...props} zoom={MIN_ZOOM} />);
  expect(button(C.zoomOut)).toHaveAttribute("aria-disabled", "true");
  expect(button(C.zoomIn)).not.toHaveAttribute("aria-disabled");
  await user.click(button(C.zoomOut));
  expect(props.onZoomOut).toHaveBeenCalledTimes(1);
  view.rerender(<DiagramToolbar {...props} zoom={MAX_ZOOM} />);
  expect(button(C.zoomIn)).toHaveAttribute("aria-disabled", "true");
  await user.click(button(C.zoomIn));
  expect(props.onZoomIn).toHaveBeenCalledTimes(1);
});

test("fit_button", async () => {
  const { props } = setup();
  const fit = button(C.fit);
  expect(fit.getAttribute(TIP_ATTR)).toBe(C.fitHint);
  await userEvent.setup().click(fit);
  expect(props.onFit).toHaveBeenCalledTimes(1);
});

test("keys_only_is_a_toggle_button", async () => {
  const { props, view } = setup();
  const toggle = button(C.keysOnly);
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  await userEvent.setup().click(toggle);
  expect(props.onKeysOnly).toHaveBeenCalledTimes(1);
  view.rerender(<DiagramToolbar {...props} keysOnly />);
  expect(button(C.keysOnly)).toHaveAttribute("aria-pressed", "true");
});

test("refresh_shows_its_key_only_in_the_focused_pane", async () => {
  const { props, view } = setup();
  expect(button(C.refresh).getAttribute(TIP_KEY_ATTR)).toBe("Ctrl+R");
  expect(button(C.refresh).getAttribute(TIP_ATTR)).toBe(C.refreshHint);
  await userEvent.setup().click(button(C.refresh));
  expect(props.onRefresh).toHaveBeenCalledTimes(1);
  view.rerender(
    <PaneContext.Provider value={{ focused: false }}>
      <DiagramToolbar {...props} />
    </PaneContext.Provider>,
  );
  expect(button(C.refresh).hasAttribute(TIP_KEY_ATTR)).toBe(false);
});

test("open_data_names_its_table_as_text_and_is_off_without_one", async () => {
  const user = userEvent.setup();
  const { props, view } = setup();
  expect(button(C.openData)).toHaveAttribute("aria-disabled", "true");
  await user.click(button(C.openData));
  expect(props.onOpen).not.toHaveBeenCalled();
  const name = "<img src=x onerror=alert(1)>";
  view.rerender(<DiagramToolbar {...props} openName={name} />);
  const open = button(`${C.openData}${C.openDataOf(name)}`);
  expect(open).not.toHaveAttribute("aria-disabled");
  expect(document.querySelector("img")).toBeNull();
  expect(open.getAttribute(TIP_ATTR)).toBe(C.openDataHint);
  await user.click(open);
  expect(props.onOpen).toHaveBeenCalledTimes(1);
});

test("arrows_move_along_the_toolbar", async () => {
  const user = userEvent.setup();
  setup({ zoom: MIN_ZOOM });
  const names = [C.zoomOut, C.zoomReset("10%"), C.zoomIn, C.fit, C.keysOnly, C.refresh, L.reset, C.openData];
  // One shared handler with the SQL tab's toolbar: off buttons stay in the way (focusable).
  button(C.zoomOut).focus();
  for (const name of names.slice(1)) {
    await user.keyboard("{ArrowRight}");
    expect(button(name)).toHaveFocus();
  }
  await user.keyboard("{ArrowRight}");
  expect(button(C.zoomOut)).toHaveFocus();
  await user.keyboard("{ArrowLeft}");
  expect(button(C.openData)).toHaveFocus();
  await user.keyboard("{Home}");
  expect(button(C.zoomOut)).toHaveFocus();
  await user.keyboard("{End}");
  expect(button(C.openData)).toHaveFocus();
  // Keys with a modifier are left to the app's shortcuts.
  await user.keyboard("{Control>}{ArrowLeft}{/Control}");
  expect(button(C.openData)).toHaveFocus();
});

test("reset_layout_is_a_button_of_the_view_group_reachable_by_arrow_keys", async () => {
  const user = userEvent.setup();
  const { props } = setup();
  const group = screen.getByRole("group", { name: C.viewGroup });
  const reset = button(L.reset);
  expect(group).toContainElement(reset);
  expect(reset.getAttribute(TIP_ATTR)).toBe(L.resetHint);
  // The arrow keys of the toolbar walk to it from the Refresh button.
  button(C.refresh).focus();
  await user.keyboard("{ArrowRight}");
  expect(reset).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(props.onResetLayout).toHaveBeenCalledTimes(1);
});

test("reset_layout_is_off_with_a_reason_while_a_layout_runs", async () => {
  const user = userEvent.setup();
  const { props } = setup({ laying: true });
  const reset = button(L.reset);
  expect(reset).toHaveAttribute("aria-disabled", "true");
  // Still focusable, and its tooltip says why.
  reset.focus();
  expect(reset).toHaveFocus();
  expect(reset.getAttribute(TIP_ATTR)).toBe(L.resetBusy);
  await user.click(reset);
  expect(props.onResetLayout).not.toHaveBeenCalled();
});
