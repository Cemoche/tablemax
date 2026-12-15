import { act, fireEvent, render, screen } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { SchemaGraph } from "../../lib/types";
import { DiagramCanvas, type DiagramCanvasHandle, type DiagramCanvasProps } from "./DiagramCanvas";
import { buildDiagramTheme, type DiagramTheme } from "./diagramTheme";
import { type CanvasTestEnv, installCanvasEnv } from "./canvasTestEnv";
import { drawScene, IDLE_STATE } from "./draw";
import { MAX_ZOOM } from "./metrics";
import { buildModel } from "./model";
import { buildScene, moveNode, type Scene, visibleNodes } from "./scene";
import type { DiagramModel, Point, Viewport } from "./types";
import { sizesOf } from "./useDiagramLayout";
import { fit, toScreen, toWorld } from "./viewport";

// Spies around the real functions: how often the canvas draws, rebuilds or culls.
vi.mock("./draw", async (importOriginal) => {
  const m = await importOriginal<typeof import("./draw")>();
  return { ...m, drawScene: vi.fn(m.drawScene) };
});
vi.mock("./scene", async (importOriginal) => {
  const m = await importOriginal<typeof import("./scene")>();
  return { ...m, buildScene: vi.fn(m.buildScene), moveNode: vi.fn(m.moveNode), visibleNodes: vi.fn(m.visibleNodes) };
});

const C = strings.diagram.canvas;
const FONTS = { name: "600 13px ui", row: "12px ui" };

/** A theme whose colours are names, to tell them apart in the recording. */
const themeWith = (bg: string): DiagramTheme =>
  buildDiagramTheme(
    (name) =>
      (
        ({
          "--content": bg,
          "--grid-head": "head",
          "--row-a": "row",
          "--text": "text",
          "--text-2": "text-2",
          "--diagram-line": "line",
          "--accent-control": "active",
          "--diagram-match": "match",
          "--accent": "focus",
          "--focus-ring-inner": "focus-inner",
        }) as Record<string, string>
      )[name] ?? "",
  );
const THEME = themeWith("bg-a");

function graphOf(names: string[], links: [string, string][]): SchemaGraph {
  return {
    schema: "public",
    tables: names.map((name) => ({
      name,
      columns: [
        { name: "id", typeName: "integer", nullable: false },
        { name: "ref", typeName: "integer", nullable: true },
      ],
      primaryKey: ["id"],
      uniqueKeys: [],
    })),
    links: links.map(([from, to], i) => ({
      name: `fk${i}`,
      table: from,
      columns: ["ref"],
      refSchema: null,
      refTable: to,
      refColumns: ["id"],
      onUpdate: "NO ACTION",
      onDelete: "NO ACTION",
    })),
    notes: [],
  };
}

/** orders (0,0) → users (400,0); lines (0,300) → orders. Boxes are 160 × 68. */
function smallScene(): Scene {
  const model = buildModel(
    graphOf(["lines", "orders", "users"], [
      ["orders", "users"],
      ["lines", "orders"],
    ]),
    { keysOnly: false },
  );
  const positions: Record<string, Point> = Object.create(null);
  positions.orders = { x: 0, y: 0 };
  positions.users = { x: 400, y: 0 };
  positions.lines = { x: 0, y: 300 };
  return buildScene(model, sizesOf(model, FONTS, () => 10), positions);
}

const AT_ORIGIN: Viewport = { x: 0, y: 0, zoom: 1 };
let env: CanvasTestEnv;

function setup(over: Partial<DiagramCanvasProps> = {}) {
  const props: DiagramCanvasProps = {
    scene: smallScene(),
    theme: THEME,
    state: IDLE_STATE,
    label: strings.diagram.scene.canvasLabel(3, 2),
    initialViewport: AT_ORIGIN,
    onSelect: vi.fn(),
    onOpen: vi.fn(),
    onMove: vi.fn(),
    onMoveEnd: vi.fn(),
    onViewport: vi.fn(),
    ...over,
  };
  const ref = createRef<DiagramCanvasHandle>();
  const view = render(<DiagramCanvas ref={ref} {...props} />);
  const host = screen.getByRole("group", { name: C.area });
  const canvas = host.querySelector("canvas") as HTMLCanvasElement;
  const ctx = env.context(canvas);
  const rerender = (next: Partial<DiagramCanvasProps>) => view.rerender(<DiagramCanvas ref={ref} {...props} {...next} />);
  return { props, ref, view, host, canvas, ctx, rerender };
}

const pointer = (x: number, y: number, more: Record<string, number> = {}) => ({
  clientX: x,
  clientY: y,
  pointerId: 1,
  button: 0,
  buttons: 1,
  ...more,
});

/** The last scene drawn. */
const drawnScene = () => vi.mocked(drawScene).mock.lastCall?.[1] as Scene;
const drawnViewport = () => vi.mocked(drawScene).mock.lastCall?.[2] as Viewport;
const frame = () => act(() => void env.flush());

beforeEach(() => {
  vi.clearAllMocks();
  env = installCanvasEnv();
  onTestFinished(() => env.restore());
});

afterEach(() => {
  vi.useRealTimers();
});

test("fits_the_diagram_on_first_show", () => {
  const { props, ctx, view } = setup({ initialViewport: null });
  // One frame asked for at mount; nothing drawn before it.
  expect(drawScene).not.toHaveBeenCalled();
  frame();
  const expected = fit(props.scene.bounds, { w: 800, h: 600 });
  expect(drawnViewport()).toEqual(expected);
  expect(props.onViewport).toHaveBeenCalledWith(expected);
  // Drawn with the culling of the screen, at the device pixel ratio.
  expect(vi.mocked(drawScene).mock.lastCall?.[6]).toEqual({ cull: true, pixelRatio: 1 });
  expect(ctx.recording.texts()).toEqual(expect.arrayContaining(["orders", "users", "lines"]));
  // A view kept from before (a tab switch) is shown as it was: no fit, nothing reported.
  view.unmount();
  vi.clearAllMocks();
  const kept: Viewport = { x: 30, y: 40, zoom: 0.5 };
  const again = setup({ initialViewport: kept });
  frame();
  expect(drawnViewport()).toEqual(kept);
  expect(again.props.onViewport).not.toHaveBeenCalled();
});

test("the_canvas_is_described_with_its_label_as_text", () => {
  const { canvas, rerender } = setup();
  expect(canvas).toHaveAttribute("role", "img");
  expect(canvas).toHaveAttribute("aria-label", "Diagram: 3 tables, 2 relationships");
  expect(canvas.textContent).toBe("Diagram: 3 tables, 2 relationships");
  rerender({ label: strings.diagram.scene.canvasLabel(1, 0) });
  expect(canvas).toHaveAccessibleName("Diagram: 1 table, 0 relationships");
  expect(canvas.children).toHaveLength(0);
});

test("wheel_scrolls_and_ctrl_wheel_zooms_around_the_pointer", () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const { props, host } = setup();
  frame();
  // A plain wheel scrolls; the page does not (the event is taken).
  expect(fireEvent.wheel(host, { deltaY: 120, clientX: 10, clientY: 10 })).toBe(false);
  frame();
  expect(drawnViewport()).toEqual({ x: 0, y: 120, zoom: 1 });
  // Shift: horizontally. Lines (deltaMode 1) count 16 px each.
  fireEvent.wheel(host, { deltaY: 3, deltaMode: 1, shiftKey: true });
  frame();
  expect(drawnViewport()).toEqual({ x: 48, y: 120, zoom: 1 });
  // Reported once the wheel pauses, not per event.
  expect(props.onViewport).not.toHaveBeenCalled();
  act(() => vi.advanceTimersByTime(150));
  expect(props.onViewport).toHaveBeenCalledTimes(1);
  expect(props.onViewport).toHaveBeenLastCalledWith({ x: 48, y: 120, zoom: 1 });

  // Ctrl + wheel (and a pinch, which the browser sends as one) zooms around the pointer.
  const at = { x: 300, y: 200 };
  const before = toWorld(drawnViewport(), at);
  expect(fireEvent.wheel(host, { deltaY: -100, ctrlKey: true, clientX: at.x, clientY: at.y })).toBe(false);
  frame();
  const zoomed = drawnViewport();
  expect(zoomed.zoom).toBeGreaterThan(1);
  const after = toWorld(zoomed, at);
  expect(after.x).toBeCloseTo(before.x, 6);
  expect(after.y).toBeCloseTo(before.y, 6);
  // ⌘ + wheel too (macOS), and the zoom stays inside its bounds.
  for (let i = 0; i < 20; i++) fireEvent.wheel(host, { deltaY: -500, metaKey: true, clientX: at.x, clientY: at.y });
  frame();
  expect(drawnViewport().zoom).toBe(MAX_ZOOM);
  act(() => vi.advanceTimersByTime(150));
  expect(props.onViewport).toHaveBeenCalledTimes(2);
});

test("a_webkit_pinch_zooms_and_the_page_never_does", () => {
  const { host } = setup();
  frame();
  const gesture = (type: string, init: Record<string, number>) => {
    const e = new Event(type, { bubbles: true, cancelable: true });
    Object.assign(e, init);
    return host.dispatchEvent(e);
  };
  expect(gesture("gesturestart", { scale: 1, clientX: 100, clientY: 100 })).toBe(false);
  expect(gesture("gesturechange", { scale: 1.5, clientX: 100, clientY: 100 })).toBe(false);
  frame();
  expect(drawnViewport().zoom).toBeCloseTo(1.5, 9);
  // A scale that is not a number changes nothing.
  gesture("gesturechange", { scale: Number.NaN, clientX: 100, clientY: 100 });
  frame();
  expect(drawnViewport().zoom).toBeCloseTo(1.5, 9);
  expect(gesture("gestureend", { scale: 1.5 })).toBe(false);
});

test("the_wheel_listener_is_non_passive_on_the_canvas_only", () => {
  const added: { target: EventTarget; type: string; options: unknown }[] = [];
  const original = EventTarget.prototype.addEventListener;
  const spy = vi.spyOn(EventTarget.prototype, "addEventListener").mockImplementation(function (
    this: EventTarget,
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ) {
    added.push({ target: this, type, options });
    return original.call(this, type, listener, options);
  });
  onTestFinished(() => spy.mockRestore());
  const { host } = setup();
  const nonPassive = added.filter((a) => typeof a.options === "object" && (a.options as AddEventListenerOptions).passive === false);
  expect(nonPassive.map((a) => a.type).sort()).toEqual(["gesturechange", "gestureend", "gesturestart", "wheel"]);
  for (const a of nonPassive) expect(a.target).toBe(host);
  // Nothing of this kind on the document or the window.
  const pageLevel = added.filter((a) => a.target === document || a.target === window || a.target === document.body);
  expect(pageLevel.filter((a) => a.type === "wheel" || a.type.startsWith("gesture"))).toEqual([]);
});

test("dragging_the_background_pans", () => {
  const { props, host } = setup();
  frame();
  // On the background (no table at 600, 500).
  fireEvent.pointerDown(host, pointer(600, 500));
  fireEvent.pointerMove(host, pointer(580, 470));
  fireEvent.pointerMove(host, pointer(550, 450));
  frame();
  // The world follows the pointer.
  expect(drawnViewport()).toEqual({ x: 50, y: 50, zoom: 1 });
  expect(host.style.cursor).toBe("grabbing");
  expect(props.onViewport).not.toHaveBeenCalled();
  fireEvent.pointerUp(host, pointer(550, 450, { buttons: 0 }));
  // Reported at the end, and a pan is not a click: the selection stays.
  expect(props.onViewport).toHaveBeenCalledWith({ x: 50, y: 50, zoom: 1 });
  expect(props.onSelect).not.toHaveBeenCalled();
  expect(host.style.cursor).toBe("");
  // A click on the background clears the selection.
  fireEvent.pointerDown(host, pointer(600, 500));
  fireEvent.pointerUp(host, pointer(601, 500, { buttons: 0 }));
  expect(props.onSelect).toHaveBeenCalledWith(null);
});

test("middle_button_and_space_drag_pan_even_over_a_table", () => {
  const { props, host } = setup();
  frame();
  // The middle button on a table pans (and takes the press: no autoscroll).
  expect(fireEvent.pointerDown(host, pointer(50, 30, { button: 1, buttons: 4 }))).toBe(false);
  fireEvent.pointerMove(host, pointer(40, 30, { buttons: 4 }));
  fireEvent.pointerUp(host, pointer(40, 30, { button: 1, buttons: 0 }));
  frame();
  expect(drawnViewport()).toEqual({ x: 10, y: 0, zoom: 1 });
  expect(props.onMove).not.toHaveBeenCalled();
  // Space held: a press on a table pans too; Space keeps the page from scrolling.
  host.focus();
  expect(fireEvent.keyDown(host, { key: " " })).toBe(false);
  expect(host.style.cursor).toBe("grab");
  fireEvent.pointerDown(host, pointer(50, 30));
  fireEvent.pointerMove(host, pointer(50, 10));
  fireEvent.pointerUp(host, pointer(50, 10, { buttons: 0 }));
  frame();
  expect(drawnViewport()).toEqual({ x: 10, y: 20, zoom: 1 });
  expect(props.onMove).not.toHaveBeenCalled();
  expect(props.onSelect).not.toHaveBeenCalled();
  fireEvent.keyUp(host, { key: " " });
  expect(host.style.cursor).toBe("");
});

test("a_middle_button_pan_focuses_the_area_so_escape_undoes_it", () => {
  const { host } = setup();
  frame();
  (document.activeElement as HTMLElement | null)?.blur();
  expect(host).not.toHaveFocus();
  fireEvent.pointerDown(host, pointer(790, 590, { button: 1, buttons: 4 }));
  expect(host).toHaveFocus();
  fireEvent.pointerMove(host, pointer(700, 500, { buttons: 4 }));
  frame();
  expect(drawnViewport()).toEqual({ x: 90, y: 90, zoom: 1 });
  fireEvent.keyDown(document.activeElement as HTMLElement, { key: "Escape" });
  frame();
  expect(drawnViewport()).toEqual(AT_ORIGIN);
});

test("dragging_a_table_moves_it_and_its_links", () => {
  const { props, host } = setup({ initialViewport: { x: 0, y: 0, zoom: 0.5 } });
  frame();
  // orders is at screen (0..80, 0..34) at 50 %.
  fireEvent.pointerDown(host, pointer(20, 10));
  // Under the slop: still a click.
  fireEvent.pointerMove(host, pointer(21, 11));
  expect(props.onMove).not.toHaveBeenCalled();
  fireEvent.pointerMove(host, pointer(70, 30));
  // 50 × 20 screen pixels at 50 % are 100 × 40 world units.
  expect(props.onMove).toHaveBeenLastCalledWith("orders", { x: 100, y: 40 });
  frame();
  const moved = drawnScene().byId.get("orders")!;
  expect(moved.rect).toMatchObject({ x: 100, y: 40 });
  // Its links follow: the link to users now leaves from the moved box.
  expect(drawnScene().byId.get("users")!.rect).toMatchObject({ x: 400, y: 0 });
  fireEvent.pointerUp(host, pointer(70, 30, { buttons: 0 }));
  expect(props.onMoveEnd).toHaveBeenCalledWith("orders");
  expect(props.onMoveEnd).toHaveBeenCalledTimes(1);
  // A drag is not a click.
  expect(props.onSelect).not.toHaveBeenCalled();
  // Until the scene with the table moved arrives, it is drawn where it was dropped.
  frame();
  expect(drawnScene().byId.get("orders")!.rect).toMatchObject({ x: 100, y: 40 });
});

test("a_drag_ends_on_cancel_blur_lost_buttons_and_escape_restores", () => {
  const { props, host, rerender } = setup();
  frame();
  const drag = (to: number) => {
    // The parent's scene, with the table where the last drag left it (here: back at 0, 0).
    rerender({ scene: smallScene() });
    fireEvent.pointerDown(host, pointer(20, 10));
    fireEvent.pointerMove(host, pointer(to, 10));
  };
  // pointercancel: the drag ends where it is.
  drag(60);
  fireEvent.pointerCancel(host, pointer(60, 10, { buttons: 0 }));
  expect(props.onMoveEnd).toHaveBeenCalledTimes(1);
  // The window losing the focus (Alt+Tab mid-drag).
  drag(70);
  fireEvent.blur(window);
  expect(props.onMoveEnd).toHaveBeenCalledTimes(2);
  // The release happened outside, unheard: the next move with no button ends it.
  drag(80);
  fireEvent.pointerMove(host, pointer(90, 10, { buttons: 0 }));
  expect(props.onMoveEnd).toHaveBeenCalledTimes(3);
  fireEvent.pointerMove(host, pointer(200, 10, { buttons: 0 }));
  expect(props.onMove).toHaveBeenLastCalledWith("orders", { x: 60, y: 0 });
  // A lost capture.
  drag(90);
  fireEvent(host, new PointerEvent("lostpointercapture", { bubbles: true, pointerId: 1 }));
  expect(props.onMoveEnd).toHaveBeenCalledTimes(4);
  // Escape puts the table back and ends nothing.
  drag(120);
  expect(props.onMove).toHaveBeenLastCalledWith("orders", { x: 100, y: 0 });
  expect(fireEvent.keyDown(host, { key: "Escape" })).toBe(false);
  expect(props.onMove).toHaveBeenLastCalledWith("orders", { x: 0, y: 0 });
  expect(props.onMoveEnd).toHaveBeenCalledTimes(4);
  frame();
  expect(drawnScene().byId.get("orders")!.rect).toMatchObject({ x: 0, y: 0 });
  // The release after it is nothing (no click, no end).
  fireEvent.pointerUp(host, pointer(120, 10, { buttons: 0 }));
  expect(props.onSelect).not.toHaveBeenCalled();
  expect(props.onMoveEnd).toHaveBeenCalledTimes(4);
  // Escape on a pan puts the view back.
  fireEvent.pointerDown(host, pointer(600, 500));
  fireEvent.pointerMove(host, pointer(500, 500));
  fireEvent.keyDown(host, { key: "Escape" });
  frame();
  expect(drawnViewport()).toEqual(AT_ORIGIN);
});

test("click_selects_and_highlights_links", () => {
  const { props, host, ctx, rerender } = setup();
  frame();
  fireEvent.pointerDown(host, pointer(420, 30));
  fireEvent.pointerUp(host, pointer(420, 30, { buttons: 0 }));
  expect(props.onSelect).toHaveBeenCalledWith("users");
  // The press took the focus for the canvas area.
  expect(host).toHaveFocus();
  ctx.recording.clear();
  rerender({ state: { ...IDLE_STATE, selected: "users" } });
  expect(env.pending()).toBe(1);
  frame();
  const strokes = ctx.recording.ops("stroke");
  expect(strokes.some((c) => c.strokeStyle === "active")).toBe(true);

  // Hover alone underlines a table's links, without a React render.
  rerender({ state: IDLE_STATE });
  frame();
  ctx.recording.clear();
  fireEvent.pointerMove(host, pointer(30, 330, { buttons: 0 }));
  frame();
  expect(vi.mocked(drawScene).mock.lastCall?.[5]).toMatchObject({ hovered: "lines" });
  expect(ctx.recording.ops("stroke").some((c) => c.strokeStyle === "active")).toBe(true);
  fireEvent.pointerLeave(host);
  frame();
  expect(vi.mocked(drawScene).mock.lastCall?.[5]).toMatchObject({ hovered: null });
});

test("double_click_opens", () => {
  const { props, host } = setup();
  frame();
  fireEvent.doubleClick(host, { clientX: 30, clientY: 330, button: 0 });
  expect(props.onOpen).toHaveBeenCalledWith("lines");
  // The focus came to the canvas first (its pane is then the focused one).
  expect(host).toHaveFocus();
  fireEvent.doubleClick(host, { clientX: 600, clientY: 500, button: 0 });
  expect(props.onOpen).toHaveBeenCalledTimes(1);
});

test("enter_opens_the_selected_table", () => {
  const { props, host, rerender } = setup();
  host.focus();
  fireEvent.keyDown(host, { key: "Enter" });
  expect(props.onOpen).not.toHaveBeenCalled();
  rerender({ state: { ...IDLE_STATE, selected: "orders" } });
  expect(fireEvent.keyDown(host, { key: "Enter" })).toBe(false);
  expect(props.onOpen).toHaveBeenCalledWith("orders");
  // With a modifier the key is the app's.
  fireEvent.keyDown(host, { key: "Enter", ctrlKey: true });
  expect(props.onOpen).toHaveBeenCalledTimes(1);
  // A selection that is not in the scene opens nothing.
  rerender({ state: { ...IDLE_STATE, selected: "gone" } });
  fireEvent.keyDown(host, { key: "Enter" });
  expect(props.onOpen).toHaveBeenCalledTimes(1);
});

test("redraws_only_when_dirty", () => {
  const { host, rerender, props } = setup();
  expect(env.flush()).toBe(1);
  // Nothing changed: no frame.
  expect(env.pending()).toBe(0);
  rerender({});
  expect(env.pending()).toBe(0);
  // Moving over the same table, or over the background: no frame.
  fireEvent.pointerMove(host, pointer(20, 20, { buttons: 0 }));
  expect(env.flush()).toBe(1);
  fireEvent.pointerMove(host, pointer(30, 25, { buttons: 0 }));
  fireEvent.pointerMove(host, pointer(40, 30, { buttons: 0 }));
  expect(env.pending()).toBe(0);
  // Many changes before a frame: one frame.
  fireEvent.wheel(host, { deltaY: 10 });
  fireEvent.wheel(host, { deltaY: 10 });
  rerender({ state: { ...IDLE_STATE, selected: "users" }, scene: props.scene });
  expect(env.pending()).toBe(1);
  expect(env.flush()).toBe(1);
  expect(drawScene).toHaveBeenCalledTimes(3);
});

test("theme_change_redraws", () => {
  const { ctx, rerender } = setup();
  frame();
  expect(ctx.recording.ops("fillRect")[0].fillStyle).toBe("bg-a");
  ctx.recording.clear();
  rerender({ theme: themeWith("bg-b") });
  expect(env.flush()).toBe(1);
  expect(ctx.recording.ops("fillRect")[0].fillStyle).toBe("bg-b");
});

test("a_new_pixel_ratio_recreates_the_backing_store", () => {
  const { canvas } = setup();
  frame();
  expect([canvas.width, canvas.height]).toEqual([800, 600]);
  // The window moves to a 200 % screen (or the interface size changes).
  act(() => env.setRatio(2));
  expect([canvas.width, canvas.height]).toEqual([1600, 1200]);
  expect(canvas.style.width).toBe("800px");
  expect(env.flush()).toBe(1);
  expect(vi.mocked(drawScene).mock.lastCall?.[6]).toEqual({ cull: true, pixelRatio: 2 });
});

test("the_handle_fits_zooms_and_centres", () => {
  const { ref, props } = setup();
  frame();
  act(() => ref.current!.zoomBy(2));
  // Around the middle of the view, reported at once.
  const zoomed = vi.mocked(props.onViewport).mock.lastCall![0];
  expect(zoomed.zoom).toBe(2);
  expect(toWorld(zoomed, { x: 400, y: 300 })).toEqual(toWorld(AT_ORIGIN, { x: 400, y: 300 }));
  act(() => ref.current!.zoomTo(1));
  expect(vi.mocked(props.onViewport).mock.lastCall![0].zoom).toBe(1);
  act(() => ref.current!.fit());
  expect(vi.mocked(props.onViewport).mock.lastCall![0]).toEqual(fit(props.scene.bounds, { w: 800, h: 600 }));
  act(() => ref.current!.centerOn("lines"));
  const centred = vi.mocked(props.onViewport).mock.lastCall![0];
  const lines = props.scene.byId.get("lines")!.rect;
  const middle = toScreen(centred, { x: lines.x + lines.w / 2, y: lines.y + lines.h / 2 });
  expect(middle.x).toBeCloseTo(400, 6);
  expect(middle.y).toBeCloseTo(300, 6);
  const calls = vi.mocked(props.onViewport).mock.calls.length;
  act(() => ref.current!.centerOn("nope"));
  expect(props.onViewport).toHaveBeenCalledTimes(calls);
});

test("unmount_reports_the_settling_view_and_draws_nothing_more", () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const { host, view, props } = setup();
  frame();
  fireEvent.wheel(host, { deltaY: 40 });
  // A tab switch before the wheel settles: the view is kept anyway.
  view.unmount();
  expect(props.onViewport).toHaveBeenCalledWith({ x: 0, y: 40, zoom: 1 });
  const draws = vi.mocked(drawScene).mock.calls.length;
  env.flush();
  act(() => vi.advanceTimersByTime(500));
  expect(drawScene).toHaveBeenCalledTimes(draws);
  expect(props.onViewport).toHaveBeenCalledTimes(1);
});

test("a_large_schema_pans_and_drags_without_rebuilding_the_scene", () => {
  // The tab's caps: 2,000 tables and 50,000 relationships.
  // Built directly (buildModel is Task 5's, tested there): the canvas is what is measured here.
  const names = Array.from({ length: 2000 }, (_, i) => `t${String(i).padStart(4, "0")}`);
  const row = (name: string, pk: boolean) => ({ name, type: "integer", pk, fk: !pk, nullable: !pk });
  const model: DiagramModel = {
    schema: "public",
    nodes: names.map((n) => ({ id: n, kind: "table", schema: "public", name: n, rows: [row("id", true), row("ref", false)], moreRows: 0 })),
    edges: Array.from({ length: 50_000 }, (_, k) => ({
      id: `edge:${k}`,
      name: `fk${k}`,
      from: names[k % 2000],
      fromRow: "ref",
      to: names[(k * 7 + 1) % 2000],
      toRow: "id",
      columns: ["ref"],
      refColumns: ["id"],
      childOne: false,
      optional: true,
      self: false,
      onUpdate: "NO ACTION",
      onDelete: "NO ACTION",
    })),
  };
  const positions: Record<string, Point> = Object.create(null);
  names.forEach((n, i) => {
    positions[n] = { x: (i % 50) * 400, y: Math.floor(i / 50) * 200 };
  });
  const scene = buildScene(model, sizesOf(model, FONTS, () => 10), positions);
  vi.clearAllMocks();
  const { props, host } = setup({ scene, initialViewport: AT_ORIGIN });
  frame();
  vi.clearAllMocks();

  // A 100-event drag of a table, a frame every 10 events.
  fireEvent.pointerDown(host, pointer(20, 10));
  let frames = 0;
  for (let i = 1; i <= 100; i++) {
    fireEvent.pointerMove(host, pointer(20 + i * 3, 10 + i));
    if (i % 10 === 0) frames += env.flush();
  }
  fireEvent.pointerUp(host, pointer(320, 110, { buttons: 0 }));
  frames += env.flush();
  expect(frames).toBe(11);
  expect(props.onMove).toHaveBeenCalledTimes(100);
  // One drawing per frame; the scene is never rebuilt, the table is moved once per frame.
  expect(drawScene).toHaveBeenCalledTimes(frames);
  expect(buildScene).not.toHaveBeenCalled();
  expect(vi.mocked(moveNode).mock.calls.length).toBeLessThanOrEqual(frames);

  // A 100-event pan: same.
  vi.clearAllMocks();
  fireEvent.pointerDown(host, pointer(390, 190));
  frames = 0;
  for (let i = 1; i <= 100; i++) {
    fireEvent.pointerMove(host, pointer(390 - i * 5, 190 - i * 2));
    if (i % 10 === 0) frames += env.flush();
  }
  fireEvent.pointerUp(host, pointer(-110, -10, { buttons: 0 }));
  expect(drawScene).toHaveBeenCalledTimes(frames);
  expect(buildScene).not.toHaveBeenCalled();
  expect(moveNode).not.toHaveBeenCalled();
  expect(props.onViewport).toHaveBeenCalledTimes(1);

  // 100 hover moves with the view still: the tables in view are culled once, not per move.
  env.flush();
  vi.clearAllMocks();
  for (let i = 0; i < 100; i++) fireEvent.pointerMove(host, pointer(10 + i * 7, 15 + (i % 30) * 9, { buttons: 0 }));
  expect(vi.mocked(visibleNodes).mock.calls.length).toBeLessThanOrEqual(1);
  expect(buildScene).not.toHaveBeenCalled();
});

// ---- Task 11: the centring of a found table ----

/** `prefers-reduced-motion: reduce` as the window says it. */
function reducedMotion(reduce: boolean) {
  const saved = window.matchMedia;
  window.matchMedia = ((query: string) =>
    ({
      matches: reduce && query.includes("prefers-reduced-motion"),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
    }) as unknown as MediaQueryList) as typeof window.matchMedia;
  onTestFinished(() => {
    window.matchMedia = saved;
  });
}

test("center_animation_respects_reduced_motion", () => {
  let now = 1000;
  const clock = vi.spyOn(performance, "now").mockImplementation(() => now);
  onTestFinished(() => clock.mockRestore());
  const middleOf = (v: Viewport, id: string, scene: Scene) => {
    const r = scene.byId.get(id)!.rect;
    return toScreen(v, { x: r.x + r.w / 2, y: r.y + r.h / 2 });
  };

  // Motion allowed: about 200 ms of frames, the view reported once, at the end.
  reducedMotion(false);
  const { ref, props } = setup();
  frame();
  const before = vi.mocked(props.onViewport).mock.calls.length;
  act(() => ref.current!.centerOn("users", { animate: true }));
  expect(props.onViewport).toHaveBeenCalledTimes(before);
  frame();
  now += 100;
  frame();
  // Half way: drawn between the two, nothing reported yet.
  const half = middleOf(drawnViewport(), "users", props.scene);
  expect(half.x).not.toBeCloseTo(400, 0);
  expect(props.onViewport).toHaveBeenCalledTimes(before);
  now += 150;
  frame();
  frame();
  expect(props.onViewport).toHaveBeenCalledTimes(before + 1);
  const end = middleOf(vi.mocked(props.onViewport).mock.lastCall![0], "users", props.scene);
  expect(end.x).toBeCloseTo(400, 6);
  expect(end.y).toBeCloseTo(300, 6);
  // A press stops an animation where it is.
  act(() => ref.current!.centerOn("lines", { animate: true }));
  frame();
  fireEvent.pointerDown(screen.getByRole("group", { name: C.area }), pointer(5, 5, { button: 1 }));
  now += 500;
  const after = vi.mocked(props.onViewport).mock.calls.length;
  frame();
  frame();
  expect(props.onViewport).toHaveBeenCalledTimes(after);
});

test("center_jumps_under_reduced_motion", () => {
  reducedMotion(true);
  const { ref, props } = setup();
  frame();
  act(() => ref.current!.centerOn("users", { animate: true }));
  // At once, without a frame.
  const v = vi.mocked(props.onViewport).mock.lastCall![0];
  const r = props.scene.byId.get("users")!.rect;
  expect(toScreen(v, { x: r.x + r.w / 2, y: r.y + r.h / 2 }).x).toBeCloseTo(400, 6);
});
