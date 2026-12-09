import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { Dialect, TableInfo } from "../../lib/types";
import { usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { col, tableInfo } from "../../test/tableInfo";
import { ColumnsEditor } from "./ColumnsEditor";
import { addColumn, patchColumn, renameTable, toggleDropColumn } from "./draft";
import * as shownText from "./shownText";

vi.mock("../../lib/ipc");
// Counted work: how many names a change draws again (each line draws its own).
vi.mock("./shownText", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./shownText")>();
  return { ...actual, shownName: vi.fn(actual.shownName) };
});
const actualShownText = await vi.importActual<typeof import("./shownText")>("./shownText");

const c = strings.structureEdit.columns;
const s = strings.structure;
const obj = { schema: "public", name: "order_lines" };
/** order_id, line (the key), id (identity), note (nullable text), total (generated), data (bytea). */
const info = tableInfo();
const byName = (name: string, i: TableInfo = info) => i.columns.find((x) => x.name === name)!;
const pending = () => usePendingChanges.getState();
const ops = () => pending().structureList("t1").map((e) => e.op);
const edit = (fn: Parameters<ReturnType<typeof pending>["editStructure"]>[3]) =>
  act(() => {
    pending().editStructure("t1", obj, [], fn);
  });
/** A character by its code point (never typed in this file: some are invisible). */
const ch = (code: number) => String.fromCodePoint(code);

function Editor({ i = info, dialect = "postgres" as Dialect, editable = true }: { i?: TableInfo; dialect?: Dialect; editable?: boolean }) {
  return <ColumnsEditor workspaceId="w1" tabId="t1" object={obj} info={i} dialect={dialect} editable={editable} />;
}
const grids = () => screen.getAllByRole("grid", { name: s.tabs.columns });
const grid = () => grids()[0];
const header = () => within(grid()).getAllByRole("columnheader").map((h) => h.textContent);
const lines = (g = grid()) => within(g).getAllByRole("row").slice(1);
/** The line of column `name` (its first cell starts with the name as shown). */
const row = (name: string, g = grid()) => {
  const found = lines(g).find((r) => within(r).getAllByRole("gridcell")[0].textContent?.startsWith(name));
  if (!found) throw new Error(`no line ${name}`);
  return found;
};
const PG_COLS = ["name", "type", "nullable", "default", "extra", "comment", "change"] as const;
type ColName = (typeof PG_COLS)[number];
const cellOf = (name: string, column: ColName, g = grid()) => within(row(name, g)).getAllByRole("gridcell")[PG_COLS.indexOf(column)];
const nullBox = (name: string) => within(row(name)).getByRole("checkbox");
const tabStops = () => grid().querySelectorAll('[tabindex="0"]');

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(shownText.shownName).mockImplementation(actualShownText.shownName);
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
    revisions: {},
    structureCommits: {},
    structureReviews: {},
  });
  useSettings.setState({ settings: DEFAULT_SETTINGS });
});

test("edits_a_type_and_shows_it_pending", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  await user.dblClick(cellOf("note", "type"));
  const input = screen.getByRole("textbox", { name: c.editLabel.type("note") });
  expect(input).toHaveValue("text");
  await user.clear(input);
  await user.type(input, "varchar(20){Enter}");
  // Only the draft changed: nothing was asked of the backend.
  expect(ops()).toEqual([{ kind: "alterColumn", name: "note", patch: { typeName: "varchar(20)" } }]);
  expect(ipc.structurePreview).not.toHaveBeenCalled();
  expect(ipc.structureApply).not.toHaveBeenCalled();
  const cell = cellOf("note", "type");
  expect(cell).toHaveTextContent("varchar(20)");
  // Pending: the edited fill, and words, not the colour alone.
  expect(cell).toHaveClass("bg-pending-edit");
  expect(cell).toHaveTextContent(c.cellChanged);
  expect(within(row("note")).getByText(c.state.changed)).toBeInTheDocument();
  // The cell keeps the focus once the editor closes.
  expect(cell).toHaveFocus();
});

test("back_to_the_original_value_drops_the_change", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  await user.dblClick(cellOf("note", "type"));
  await user.keyboard("{Control>}a{/Control}bigint{Enter}");
  expect(ops()).toHaveLength(1);
  await user.keyboard("{Enter}");
  await user.keyboard("{Control>}a{/Control}text{Enter}");
  expect(ops()).toEqual([]);
  expect(cellOf("note", "type")).not.toHaveClass("bg-pending-edit");
  expect(within(row("note")).queryByText(c.state.changed)).toBeNull();
  // Escape keeps nothing of what was typed.
  await user.keyboard("{F2}");
  await user.keyboard("{Control>}a{/Control}uuid{Escape}");
  expect(ops()).toEqual([]);
  expect(cellOf("note", "type")).toHaveFocus();
});

test("the type is sent as typed: spaces are not trimmed but flagged in place", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  await user.dblClick(cellOf("note", "type"));
  const input = screen.getByRole("textbox", { name: c.editLabel.type("note") });
  await user.keyboard("{Control>}a{/Control}int ");
  // Told while typing, tied to the field.
  expect(input).toHaveAttribute("aria-invalid", "true");
  expect(input).toHaveAccessibleDescription(c.problems.fragment.type.edges);
  await user.keyboard("{Enter}");
  expect(ops()).toEqual([{ kind: "alterColumn", name: "note", patch: { typeName: "int " } }]);
  expect(cellOf("note", "type")).toHaveAccessibleDescription(c.problems.fragment.type.edges);
});

test("default_menu_sets_null_empty_and_current_timestamp", async () => {
  const user = userEvent.setup();
  const withDefault = tableInfo({
    columns: info.columns.map((x) => (x.name === "note" ? { ...x, default: "'n/a'::text" } : x)),
  });
  render(<Editor i={withDefault} />);
  const pick = async (label: string) => {
    await user.click(cellOf("note", "default"));
    await user.keyboard("{Alt>}{Enter}{/Alt}");
    const menu = screen.getByRole("menu", { name: c.cellMenuLabel("note") });
    await user.click(within(menu).getByRole("menuitemradio", { name: label }));
  };
  const alter = (d: unknown) => [{ kind: "alterColumn", name: "note", patch: { default: d } }];
  await pick(c.menu.null);
  expect(ops()).toEqual(alter({ t: "null" }));
  expect(cellOf("note", "default")).toHaveTextContent(c.defaultNull);
  await pick(c.menu.emptyString);
  expect(ops()).toEqual(alter({ t: "expression", v: "''" }));
  await pick(c.menu.currentTimestamp);
  expect(ops()).toEqual(alter({ t: "expression", v: "CURRENT_TIMESTAMP" }));
  // The current one is checked.
  await user.click(cellOf("note", "default"));
  await user.keyboard("{Alt>}{Enter}{/Alt}");
  expect(screen.getByRole("menuitemradio", { name: c.menu.currentTimestamp })).toHaveAttribute("aria-checked", "true");
  await user.click(screen.getByRole("menuitemradio", { name: c.menu.noDefault }));
  expect(ops()).toEqual(alter({ t: "none" }));
  // The menu gave the focus back to the cell.
  expect(cellOf("note", "default")).toHaveFocus();
  // The loaded default typed back: no change left.
  await user.keyboard("{F2}{Control>}a{/Control}'n/a'::text{Enter}");
  expect(ops()).toEqual([]);
  // A column without a default: NULL and No default are what it has (the loaded default
  // cannot tell them apart), so neither is a change (Task 12's draft rule).
  await user.click(cellOf("data", "default"));
  await user.keyboard("{Alt>}{Enter}{/Alt}");
  expect(screen.getByRole("menuitemradio", { name: c.menu.noDefault })).toHaveAttribute("aria-checked", "true");
  await user.click(screen.getByRole("menuitemradio", { name: c.menu.null }));
  expect(ops()).toEqual([]);
});

test("the type menu lists the dialect's suggestions; the field still takes any text", async () => {
  const user = userEvent.setup();
  render(<Editor dialect="mySql" />);
  await user.click(cellOf("note", "type"));
  await user.keyboard("{Alt>}{Enter}{/Alt}");
  const menu = screen.getByRole("menu", { name: c.cellMenuLabel("note") });
  expect(within(menu).getByRole("menuitemradio", { name: "int unsigned" })).toBeInTheDocument();
  await user.click(within(menu).getByRole("menuitemradio", { name: "longtext" }));
  expect(ops()).toEqual([{ kind: "alterColumn", name: "note", patch: { typeName: "longtext" } }]);
  // Free text: a type no list has.
  await user.dblClick(cellOf("note", "type"));
  await user.keyboard("{Control>}a{/Control}enum('a','b'){Enter}");
  expect(ops()).toEqual([{ kind: "alterColumn", name: "note", patch: { typeName: "enum('a','b')" } }]);
});

test("nullable_toggles_with_space", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  const box = nullBox("note");
  expect(box).toHaveAttribute("aria-checked", "true");
  expect(box).toHaveAccessibleName(c.nullableLabel("note"));
  act(() => box.focus());
  await user.keyboard(" ");
  expect(ops()).toEqual([{ kind: "alterColumn", name: "note", patch: { nullable: false } }]);
  expect(nullBox("note")).toHaveAttribute("aria-checked", "false");
  expect(nullBox("note")).toHaveFocus();
  await user.keyboard(" ");
  expect(ops()).toEqual([]);
  // A key column stays NOT NULL, with the reason.
  await user.click(nullBox("order_id"));
  expect(nullBox("order_id")).toHaveAttribute("aria-disabled", "true");
  expect(nullBox("order_id")).toHaveAttribute(TIP_ATTR, c.reasons.primaryKeyNull);
  expect(ops()).toEqual([]);
});

test("delete_key_toggles_the_drop", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  await user.click(cellOf("note", "name"));
  const focused = document.activeElement;
  await user.keyboard("{Delete}");
  expect(ops()).toEqual([{ kind: "dropColumn", name: "note" }]);
  expect(cellOf("note", "name")).toHaveClass("bg-pending-delete");
  expect(within(row("note")).getByText(c.state.dropped)).toBeInTheDocument();
  expect(within(row("note")).getByRole("button", { name: c.restoreLabel("note") })).toBeInTheDocument();
  // No focus lost: the same cell element keeps it.
  expect(document.activeElement).toBe(focused);
  // A dropped column cannot be edited.
  await user.keyboard("{Enter}");
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(screen.getByRole("status")).toHaveTextContent(c.reasons.dropped);
  // The same key brings it back; so does grid.deleteRows (its live shortcut).
  await user.keyboard("{Delete}");
  expect(ops()).toEqual([]);
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.deleteRows": "Mod+Shift+K" } } });
  await user.keyboard("{Control>}{Shift>}k{/Shift}{/Control}");
  expect(ops()).toEqual([{ kind: "dropColumn", name: "note" }]);
  // The default is gone once reassigned.
  await user.keyboard("{Control>}{Backspace}{/Control}");
  expect(ops()).toEqual([{ kind: "dropColumn", name: "note" }]);
});

test("undo per line: a changed line, a dropped one, an added one", async () => {
  const user = userEvent.setup();
  edit((d) => patchColumn(d, byName("note"), { typeName: "bigint", nullable: false }));
  edit((d) => toggleDropColumn(d, "data"));
  edit((d) => addColumn(d, "postgres", info.columns.map((x) => x.name)).draft);
  render(<Editor />);
  const added = row("column_1");
  expect(within(added).getAllByRole("gridcell")[0]).toHaveClass("bg-pending-insert");
  expect(within(added).getByText(c.state.added)).toBeInTheDocument();
  await user.click(within(row("note")).getByRole("button", { name: c.undoLabel("note") }));
  await user.click(within(row("data")).getByRole("button", { name: c.restoreLabel("data") }));
  expect(ops()).toEqual([{ kind: "addColumn", column: expect.objectContaining({ name: "column_1" }) }]);
  await user.click(within(row("column_1")).getByRole("button", { name: c.removeLabel("column_1") }));
  expect(ops()).toEqual([]);
  // The line went with the focused button: the focus stays in the grid, on the same column.
  expect(grid()).toContainElement(document.activeElement as HTMLElement);
  expect(document.activeElement).toBe(cellOf("data", "change"));
});

test("primary_key_column_cannot_be_dropped", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  await user.click(cellOf("order_id", "name"));
  await user.keyboard("{Delete}");
  expect(ops()).toEqual([]);
  expect(screen.getByRole("status")).toHaveTextContent(c.menu.off(c.menu.dropColumn, c.reasons.primaryKeyDrop));
  // The context menu says why, and its entry is off.
  await user.keyboard("{Shift>}{F10}{/Shift}");
  const entry = screen.getByRole("menuitem", { name: c.menu.off(c.menu.dropColumn, c.reasons.primaryKeyDrop) });
  expect(entry).toHaveAttribute("aria-disabled", "true");
  await user.click(entry);
  expect(ops()).toEqual([]);
});

test("the context menu adds a column, drops one and copies a name", async () => {
  const user = userEvent.setup();
  const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
  render(<Editor />);
  await user.pointer({ keys: "[MouseRight]", target: cellOf("note", "type") });
  await user.click(screen.getByRole("menuitem", { name: c.menu.copyName }));
  expect(writeText).toHaveBeenCalledWith("note");
  expect(await screen.findByText(c.copied("note"))).toBeInTheDocument();
  await user.pointer({ keys: "[MouseRight]", target: cellOf("note", "type") });
  await user.click(screen.getByRole("menuitem", { name: c.menu.dropColumn }));
  expect(ops()).toEqual([{ kind: "dropColumn", name: "note" }]);
  await user.pointer({ keys: "[MouseRight]", target: cellOf("note", "type") });
  await user.click(screen.getByRole("menuitem", { name: c.menu.newColumn }));
  expect(ops()).toEqual([
    { kind: "dropColumn", name: "note" },
    { kind: "addColumn", column: { name: "column_1", typeName: "text", nullable: true, default: { t: "none" } } },
  ]);
});

test("generated_column_type_is_read_only", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  await user.dblClick(cellOf("total", "type"));
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(cellOf("total", "type")).toHaveAttribute("aria-readonly", "true");
  expect(cellOf("total", "type")).toHaveAttribute(TIP_ATTR, c.reasons.generated);
  expect(cellOf("total", "default")).toHaveAttribute(TIP_ATTR, c.reasons.generated);
  expect(screen.getByRole("status")).toHaveTextContent(c.reasons.generated);
  // Its name still changes.
  await user.dblClick(cellOf("total", "name"));
  await user.keyboard("{Control>}a{/Control}sum{Enter}");
  expect(ops()).toEqual([{ kind: "alterColumn", name: "total", patch: { name: "sum" } }]);
});

test("MySQL and MariaDB: a generated column can only be renamed or dropped", async () => {
  const user = userEvent.setup();
  render(<Editor dialect="mySql" />);
  expect(nullBox("total")).toHaveAttribute("aria-disabled", "true");
  expect(nullBox("total")).toHaveAttribute(TIP_ATTR, c.reasons.generatedMySql);
  expect(cellOf("total", "comment")).toHaveAttribute(TIP_ATTR, c.reasons.generatedMySql);
  await user.click(nullBox("total"));
  expect(ops()).toEqual([]);
  await user.dblClick(cellOf("total", "name"));
  expect(screen.getByRole("textbox", { name: c.editLabel.name("total") })).toBeInTheDocument();
});

test("comment_column_hidden_on_sqlite", () => {
  const { unmount } = render(<Editor />);
  expect(header()).toEqual([
    s.columnHeaders.name,
    s.columnHeaders.type,
    s.columnHeaders.nullable,
    s.columnHeaders.default,
    s.columnHeaders.extra,
    s.columnHeaders.comment,
    c.changeHeader,
  ]);
  unmount();
  render(<Editor dialect="sqlite" />);
  // Absent, not off: SQLite columns have no comment.
  expect(header()).not.toContain(s.columnHeaders.comment);
  expect(within(row("note")).getAllByRole("gridcell")).toHaveLength(6);
});

test("arrow_keys_move_between_cells", async () => {
  const user = userEvent.setup();
  render(<Editor />);
  // One tab stop for the whole grid.
  expect(tabStops()).toHaveLength(1);
  await user.tab();
  expect(cellOf("order_id", "name")).toHaveFocus();
  await user.keyboard("{ArrowRight}");
  expect(cellOf("order_id", "type")).toHaveFocus();
  await user.keyboard("{ArrowDown}");
  expect(cellOf("line", "type")).toHaveFocus();
  await user.keyboard("{ArrowRight}");
  expect(nullBox("line")).toHaveFocus();
  await user.keyboard("{End}");
  expect(cellOf("line", "change")).toHaveFocus();
  await user.keyboard("{Home}");
  expect(cellOf("line", "name")).toHaveFocus();
  await user.keyboard("{Control>}{End}{/Control}");
  expect(cellOf("data", "change")).toHaveFocus();
  await user.keyboard("{ArrowDown}{ArrowRight}");
  expect(cellOf("data", "change")).toHaveFocus();
  expect(tabStops()).toHaveLength(1);
  // Tab leaves the grid at once.
  await user.tab();
  expect(grid()).not.toContainElement(document.activeElement as HTMLElement);
});

test("refused_while_row_changes_are_pending", async () => {
  const user = userEvent.setup();
  act(() => {
    pending().toggleDelete("t1", obj, [["id", { t: "int", v: 1 }]]);
  });
  render(<Editor />);
  expect(screen.getByRole("status")).toHaveTextContent(strings.structureEdit.store.rowChangesFirst);
  expect(grid()).toHaveAttribute("aria-readonly", "true");
  await user.dblClick(cellOf("note", "type"));
  expect(screen.queryByRole("textbox")).toBeNull();
  await user.keyboard("{Delete}");
  await user.click(nullBox("note"));
  expect(nullBox("note")).toHaveAttribute("aria-disabled", "true");
  expect(pending().structureList("t1")).toEqual([]);
  expect(pending().rowCount("t1")).toBe(1);
});

test("while a commit runs or waits, every control is off with the reason; an open editor goes", async () => {
  const user = userEvent.setup();
  edit((d) => patchColumn(d, byName("note"), { typeName: "bigint" }));
  render(<Editor />);
  await user.dblClick(cellOf("line", "type"));
  expect(screen.getByRole("textbox")).toBeInTheDocument();
  act(() => usePendingChanges.setState({ committing: { t1: true } }));
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(screen.getByRole("status")).toHaveTextContent(c.reasons.committing);
  const undo = within(row("note")).getByRole("button", { name: c.undoLabel("note") });
  expect(undo).toHaveAttribute("aria-disabled", "true");
  expect(undo).toHaveAttribute(TIP_ATTR, c.reasons.committing);
  await user.click(undo);
  expect(ops()).toHaveLength(1);
  act(() => usePendingChanges.setState({ committing: {}, confirming: {} }));
  act(() => usePendingChanges.setState({ awaitingReload: { t1: true } }));
  expect(screen.getByRole("status")).toHaveTextContent(c.reasons.reloading);
  act(() => usePendingChanges.setState({ awaitingReload: {} }));
  expect(screen.queryByRole("status")).toBeNull();
  // The view reads the table again: off too.
  const { unmount } = render(<Editor editable={false} />);
  expect(screen.getAllByRole("status").some((x) => x.textContent === c.reasons.loading)).toBe(true);
  unmount();
});

test("the draft is the only state: two views of the tab agree, a remount shows the same draft", async () => {
  const user = userEvent.setup();
  const { unmount } = render(
    <>
      <Editor />
      <Editor />
    </>,
  );
  const [first, second] = grids();
  await user.dblClick(cellOf("note", "type", first));
  await user.keyboard("{Control>}a{/Control}uuid{Enter}");
  expect(cellOf("note", "type", second)).toHaveTextContent("uuid");
  expect(cellOf("note", "type", second)).toHaveClass("bg-pending-edit");
  await user.click(cellOf("data", "name", second));
  await user.keyboard("{Delete}");
  expect(cellOf("data", "name", first)).toHaveClass("bg-pending-delete");
  unmount();
  // A tab switch unmounts the view: back, the store's draft is what shows.
  render(<Editor />);
  expect(cellOf("note", "type")).toHaveTextContent("uuid");
  expect(within(row("data")).getByText(c.state.dropped)).toBeInTheDocument();
});

test("names, types and defaults from the server are inert text", () => {
  const odd = `a${ch(0x202e)}b\\x20`;
  const i = tableInfo({
    columns: [
      col("order_id", { typeName: "integer", nullable: false }),
      col("line", { typeName: "integer", nullable: false }),
      col(odd, { typeName: `text${ch(0x200b)}`, default: "'<b>x</b>'", comment: "<img src=x onerror=alert(1)>" }),
    ],
  });
  const { container } = render(<Editor i={i} />);
  const shown = actualShownText.shownName(odd);
  // Backslashes doubled, the override written out: never the raw characters.
  expect(shown).toBe("a\\xe2\\x80\\xaeb\\\\x20");
  expect(cellOf(shown, "name")).toHaveTextContent(shown);
  expect(container.innerHTML).not.toContain(ch(0x202e));
  expect(container.innerHTML).not.toContain(ch(0x200b));
  expect(cellOf(shown, "type")).toHaveTextContent("text\\xe2\\x80\\x8b");
  expect(cellOf(shown, "default")).toHaveTextContent("'<b>x</b>'");
  expect(container.querySelector("b, img")).toBeNull();
  // No native title: tooltips through the tooltip layer only.
  expect(container.querySelector("[title]")).toBeNull();
  expect(nullBox(shown)).toHaveAccessibleName(c.nullableLabel(shown));
});

test("a duplicate name is told in place while typing, tied to the field and then to the cell", async () => {
  const user = userEvent.setup();
  render(<Editor dialect="mySql" />);
  await user.dblClick(cellOf("note", "name"));
  const input = screen.getByRole("textbox", { name: c.editLabel.name("note") });
  await user.keyboard("{Control>}a{/Control}LINE");
  expect(input).toHaveAttribute("aria-invalid", "true");
  expect(input).toHaveAccessibleDescription(c.problems.duplicate("line"));
  await user.keyboard("{Enter}");
  // Recorded as typed (the backend refuses it too, and the panel says so).
  expect(ops()).toEqual([{ kind: "alterColumn", name: "note", patch: { name: "LINE" } }]);
  const cell = within(lines()[3]).getAllByRole("gridcell")[0];
  expect(cell).toHaveAttribute("aria-invalid", "true");
  expect(cell).toHaveAccessibleDescription(c.problems.duplicate("line"));
});

test("a change of a column gone from the table stays, flagged, until undone", async () => {
  const user = userEvent.setup();
  edit((d) => patchColumn(d, byName("note"), { typeName: "bigint" }));
  // The table read again after a change made elsewhere: no `note` any more.
  const fresh = { ...info, columns: info.columns.filter((x) => x.name !== "note") };
  render(<Editor i={fresh} />);
  const gone = row("note");
  expect(gone).toHaveTextContent(c.state.changed);
  expect(gone).toHaveTextContent(c.problems.missing);
  await user.click(within(gone).getByRole("button", { name: c.undoLabel("note") }));
  expect(ops()).toEqual([]);
});

test("an open cell editor holds Mod+S (editorOpen); the view commits nothing itself", async () => {
  const user = userEvent.setup();
  edit((d) => patchColumn(d, byName("note"), { typeName: "bigint" }));
  render(<Editor />);
  await user.dblClick(cellOf("line", "type"));
  expect(pending().editorOpen.t1).toBe(true);
  await user.keyboard("{Control>}s{/Control}");
  await user.keyboard("{Escape}");
  expect(pending().editorOpen.t1).toBeUndefined();
  await user.keyboard("{Control>}s{/Control}");
  expect(ipc.structureApply).not.toHaveBeenCalled();
  expect(ipc.structurePreview).not.toHaveBeenCalled();
});

test("the table rename is the field's: the grid does not show it, nothing is renamed before the commit", () => {
  edit((d) => renameTable(d, info, "lines"));
  render(<Editor />);
  expect(lines()).toHaveLength(info.columns.length);
});

test("200 columns: one tab stop, no field until a cell is edited, and one change draws one line again", async () => {
  const many = tableInfo({
    columns: [
      col("order_id", { typeName: "integer", nullable: false }),
      col("line", { typeName: "integer", nullable: false }),
      ...Array.from({ length: 198 }, (_, n) => col(`c${n}`, { comment: `comment ${n}` })),
    ],
  });
  render(<Editor i={many} />);
  expect(lines()).toHaveLength(200);
  expect(tabStops()).toHaveLength(1);
  expect(grid().querySelectorAll("input, textarea, select")).toHaveLength(0);
  const drawn = vi.mocked(shownText.shownName);
  // The first render drew every line.
  expect(drawn.mock.calls.length).toBeGreaterThanOrEqual(200);
  drawn.mockClear();
  edit((d) => patchColumn(d, byName("c100", many), { typeName: "bigint" }));
  // One line drew its names again, not 200 (a line draws its name, type, default and comment).
  expect(drawn.mock.calls.length).toBeGreaterThan(0);
  expect(drawn.mock.calls.length).toBeLessThanOrEqual(8);
  expect(cellOf("c100", "type")).toHaveTextContent("bigint");
});
