import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { GraphNote, SchemaGraph } from "../../lib/types";
import { DIAGRAM_PANEL_KEY, useDiagramViews } from "../../stores/diagramViews";
import { DiagramPanel, type DiagramPanelProps, PanelToggle, ROW_PX } from "./DiagramPanel";
import { FindField } from "./FindField";
import { matchesOf } from "./find";
import { buildModel } from "./model";
import { buildScene } from "./scene";
import type { Point } from "./types";
import { sizesOf } from "./useDiagramLayout";

const P = strings.diagram.panel;
const FONTS = { name: "n", row: "r" };

function graphOf(names: string[], links: [string, string, string][] = [], notes: GraphNote[] = []): SchemaGraph {
  return {
    schema: "public",
    tables: names.map((name) => ({
      name,
      columns: [
        { name: "id", typeName: "integer", nullable: false },
        { name: "user_id", typeName: "integer", nullable: true },
      ],
      primaryKey: ["id"],
      uniqueKeys: [],
    })),
    links: links.map(([name, table, refTable]) => ({
      name,
      table,
      columns: ["user_id"],
      refSchema: null,
      refTable,
      refColumns: ["id"],
      onUpdate: "NO ACTION",
      onDelete: "NO ACTION",
    })),
    notes,
  };
}

function sceneOf(g: SchemaGraph) {
  const model = buildModel(g, { keysOnly: false });
  const positions: Record<string, Point> = Object.create(null);
  model.nodes.forEach((n, i) => {
    positions[n.id] = { x: i * 200, y: 0 };
  });
  return buildScene(model, sizesOf(model, FONTS, () => 10), positions);
}

function setup(g: SchemaGraph, over: Partial<DiagramPanelProps> = {}) {
  const scene = sceneOf(g);
  const props: DiagramPanelProps = {
    model: scene.model,
    graph: g,
    ids: matchesOf(scene.model, "").ids,
    selected: null,
    notes: g.notes,
    onPick: vi.fn(),
    onOpenData: vi.fn(),
    onOpenStructure: vi.fn(),
    onNeighbours: vi.fn(),
    ...over,
  };
  const view = render(<DiagramPanel {...props} />);
  return { props, view, scene, rerender: (next: Partial<DiagramPanelProps>) => view.rerender(<DiagramPanel {...props} {...next} />) };
}

const list = () => screen.getByRole("listbox", { name: P.list });

beforeEach(() => {
  localStorage.clear();
  useDiagramViews.setState({ views: new Map(), panel: { shown: true, width: 280 } });
  // A 600 px high panel.
  const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    width: 280,
    height: 600,
    right: 280,
    bottom: 600,
  } as DOMRect);
  onTestFinished(() => rect.mockRestore());
});

test("lists_every_table_virtualized_with_setsize", () => {
  const names = Array.from({ length: 1000 }, (_, i) => `t${String(i).padStart(4, "0")}`);
  setup(graphOf(names));
  const options = within(list()).getAllByRole("option");
  // A window of rows, not a thousand.
  expect(options.length).toBeGreaterThan(10);
  expect(options.length).toBeLessThan(80);
  expect(options[0]).toHaveAttribute("aria-setsize", "1000");
  expect(options[0]).toHaveAttribute("aria-posinset", "1");
  expect(options[0]).toHaveTextContent("t0000");
  // Scrolled to the end: the last rows are there, with their place in the set.
  fireEvent.scroll(list(), { target: { scrollTop: 1000 * ROW_PX - 600 } });
  // The last of the set (the active first row stays mounted too, out of view).
  const last = within(list())
    .getAllByRole("option")
    .reduce((a, b) => (Number(b.getAttribute("aria-posinset")) > Number(a.getAttribute("aria-posinset")) ? b : a));
  expect(last).toHaveTextContent("t0999");
  expect(last).toHaveAttribute("aria-posinset", "1000");
});

test("the_list_is_driven_by_the_keyboard", () => {
  const { props } = setup(graphOf(["a", "b", "c"]));
  const box = list();
  box.focus();
  // The first row is active; arrows move it, End goes to the last, Enter picks it.
  expect(box.getAttribute("aria-activedescendant")).toBe(within(box).getAllByRole("option")[0].id);
  fireEvent.keyDown(box, { key: "ArrowDown" });
  expect(box.getAttribute("aria-activedescendant")).toBe(within(box).getAllByRole("option")[1].id);
  fireEvent.keyDown(box, { key: "End" });
  fireEvent.keyDown(box, { key: "Enter" });
  expect(props.onPick).toHaveBeenLastCalledWith("c");
  fireEvent.keyDown(box, { key: "Home" });
  fireEvent.keyDown(box, { key: "ArrowUp" });
  fireEvent.keyDown(box, { key: "Enter" });
  expect(props.onPick).toHaveBeenLastCalledWith("a");
  // A click picks too.
  fireEvent.click(within(box).getByRole("option", { name: "b" }));
  expect(props.onPick).toHaveBeenLastCalledWith("b");
});

test("find_filters_the_list_and_enter_centers_the_first", async () => {
  const g = graphOf(["orders", "order_lines", "users"]);
  const scene = sceneOf(g);
  const onPick = vi.fn();
  function Harness() {
    const query = useDiagramViews((s) => s.views.get("d1")?.query ?? "");
    const ids = matchesOf(scene.model, query).ids;
    return (
      <>
        <FindField
          tabId="d1"
          query={query}
          onQuery={(q) => useDiagramViews.getState().patchView("d1", { query: q })}
          onEnter={() => ids[0] !== undefined && onPick(ids[0])}
        />
        <DiagramPanel
          model={scene.model}
          graph={g}
          ids={ids}
          selected={null}
          notes={[]}
          onPick={onPick}
          onOpenData={vi.fn()}
          onOpenStructure={vi.fn()}
          onNeighbours={vi.fn()}
        />
      </>
    );
  }
  useDiagramViews.getState().setView("d1", {});
  render(<Harness />);
  const user = userEvent.setup();
  const field = screen.getByRole("searchbox", { name: P.find });
  await user.type(field, "ORDER");
  expect(within(list()).getAllByRole("option").map((o) => o.textContent)).toEqual(["order_lines", "orders"]);
  await user.keyboard("{Enter}");
  expect(onPick).toHaveBeenLastCalledWith("order_lines");
  // Escape empties the field: every table again.
  await user.keyboard("{Escape}");
  expect(field).toHaveValue("");
  expect(within(list()).getAllByRole("option")).toHaveLength(3);
  // Nothing found: said in the list.
  await user.type(field, "zz");
  expect(within(list()).queryAllByRole("option")).toHaveLength(0);
  expect(screen.getByText(P.noMatch)).toBeInTheDocument();
  // A find request (Task 12: letters typed on the canvas) fills the field and focuses it.
  act(() => useDiagramViews.getState().requestFind("d1", "us"));
  expect(field).toHaveFocus();
  expect(field).toHaveValue("us");
});

test("details_show_columns_and_relations", () => {
  const g = graphOf(["orders", "users", "lines"], [
    ["fk_user", "orders", "users"],
    ["fk_order", "lines", "orders"],
  ]);
  setup(g, { selected: "orders" });
  const details = screen.getByRole("region", { name: P.details("orders") });
  // The columns as a table: name, type, key, nullable.
  const table = within(details).getByRole("table", { name: P.columns });
  const rows = within(table).getAllByRole("row").map((r) => within(r).queryAllByRole("cell").map((c) => c.textContent));
  expect(rows.slice(1)).toEqual([
    ["id", "integer", P.pk, P.no],
    ["user_id", "integer", P.fk, P.yes],
  ]);
  expect(within(table).getAllByRole("columnheader").map((c) => c.textContent)).toEqual([
    P.colName,
    P.colType,
    P.colKey,
    P.colNullable,
  ]);
  // Its relationships both ways, one button each.
  const refs = within(details).getByRole("list", { name: P.references });
  expect(within(refs).getByRole("button").textContent).toBe(P.relation("users", "fk_user", "user_id"));
  const by = within(details).getByRole("list", { name: P.referencedBy });
  expect(within(by).getByRole("button").textContent).toBe(P.relation("lines", "fk_order", "user_id"));
});

test("relation_button_selects_and_centers_the_other_table", async () => {
  const { props } = setup(graphOf(["orders", "users"], [["fk_user", "orders", "users"]]), { selected: "orders" });
  await userEvent.setup().click(screen.getByRole("button", { name: P.relation("users", "fk_user", "user_id") }));
  expect(props.onPick).toHaveBeenLastCalledWith("users");
});

test("open_data_and_structure", async () => {
  const { props } = setup(graphOf(["orders", "users"], [["fk_user", "orders", "users"]]), { selected: "orders" });
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: `${P.openData}${P.of("orders")}` }));
  expect(props.onOpenData).toHaveBeenLastCalledWith("orders");
  await user.click(screen.getByRole("button", { name: `${P.openStructure}${P.of("orders")}` }));
  expect(props.onOpenStructure).toHaveBeenLastCalledWith("orders");
  await user.click(screen.getByRole("button", { name: P.showNeighbours }));
  expect(props.onNeighbours).toHaveBeenLastCalledWith("orders");
});

test("a_missing_table_opens_nothing", async () => {
  const { props } = setup(graphOf(["orders"], [["fk_gone", "orders", "gone"]]), { selected: `missing:${JSON.stringify("gone")}` });
  const user = userEvent.setup();
  const open = screen.getByRole("button", { name: new RegExp(`^${P.openData}`) });
  expect(open).toHaveAttribute("aria-disabled", "true");
  await user.click(open);
  expect(props.onOpenData).not.toHaveBeenCalled();
});

test("notes_are_listed", () => {
  setup(graphOf(["orders"], [], [{ kind: "columnsUnreadable", table: "secret_t", message: "permission denied" }]));
  const notes = screen.getByRole("list", { name: P.notes });
  expect(notes).toHaveTextContent("secret_t");
  expect(notes).toHaveTextContent("permission denied");
});

test("panel_visibility_remembered", async () => {
  const user = userEvent.setup();
  render(<PanelToggle />);
  const toggle = screen.getByRole("button", { name: P.toggle });
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  await user.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(useDiagramViews.getState().panel.shown).toBe(false);
  expect(localStorage.getItem(DIAGRAM_PANEL_KEY)).toBe("0");
});

test("the_panel_resizes_from_its_left_edge", () => {
  setup(graphOf(["a"]));
  const edge = screen.getByRole("separator", { name: P.resize });
  edge.focus();
  fireEvent.keyDown(edge, { key: "ArrowLeft" });
  fireEvent.keyUp(edge, { key: "ArrowLeft" });
  expect(useDiagramViews.getState().panel.width).toBe(290);
});

test("the_active_row_is_always_rendered_and_follows_its_table", () => {
  const names = Array.from({ length: 500 }, (_, i) => `t${String(i).padStart(3, "0")}`);
  const { scene, rerender } = setup(graphOf(names));
  const box = list();
  box.focus();
  // The first row is active; the list scrolled far away keeps it mounted.
  fireEvent.scroll(box, { target: { scrollTop: 400 * ROW_PX } });
  const active = () => document.getElementById(box.getAttribute("aria-activedescendant") ?? "");
  expect(active()).not.toBeNull();
  expect(active()).toHaveTextContent("t000");
  // Another filter: the active table is the same table where it now is, or the first row.
  fireEvent.keyDown(box, { key: "Home" });
  for (let i = 0; i < 5; i++) fireEvent.keyDown(box, { key: "ArrowDown" });
  expect(active()).toHaveTextContent("t005");
  rerender({ ids: ["t004", "t005", "t006"] });
  expect(active()).toHaveTextContent("t005");
  expect(active()).toHaveAttribute("aria-posinset", "2");
  rerender({ ids: ["t100", "t200"] });
  expect(active()).toHaveTextContent("t100");
  void scene;
});

test("details_take_every_column_from_the_graph", () => {
  const cols = Array.from({ length: 60 }, (_, i) => `c${i}`);
  const g: SchemaGraph = {
    schema: "public",
    tables: [
      {
        name: "wide",
        columns: cols.map((name) => ({ name, typeName: "text", nullable: true })),
        primaryKey: ["c0"],
        uniqueKeys: [],
      },
    ],
    links: [],
    notes: [],
  };
  setup(g, { selected: "wide", graph: g });
  const table = screen.getByRole("table", { name: P.columns });
  expect(within(table).getAllByRole("row")).toHaveLength(61);
  expect(screen.queryByText(P.moreColumns(20))).toBeNull();
});
