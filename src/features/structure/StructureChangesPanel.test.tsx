import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AlterOp, DdlNote, StructureOutcome, StructurePreview } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useWorkspaces } from "../../stores/workspaces";
import { tableInfo } from "../../test/tableInfo";
import { PaneContext } from "../workspace/paneContext";
import { addColumn, addIndex, patchColumn, renameTable, toggleDropColumn, toggleDropIndex, updateAddedIndex } from "./draft";
import { MAX_NOTE_NAMES } from "./notes";
import { shownName } from "./shownText";
import { StructureChangesPanel } from "./StructureChangesPanel";
import { LABEL_MAX, fingerprint } from "../keys/keyLabel";

vi.mock("../../lib/ipc");

const c = strings.structureEdit.changes;
/** `STRUCTURE_CHANGED` of src-tauri/src/manager.rs (`isStructureChanged`). */
const STRUCTURE_CHANGED = "the table changed since this commit was reviewed: review the changes again";
const obj = { schema: "public", name: "order_lines" };
const info = tableInfo();
const note = info.columns.find((x) => x.name === "note")!;
const pending = () => usePendingChanges.getState();
const edit = (fn: Parameters<ReturnType<typeof pending>["editStructure"]>[3], object = obj) =>
  act(() => {
    pending().editStructure("t1", object, [], fn);
  });
/** Drop `data`, then change the type of `note` (entries in that order). */
const twoChanges = () => {
  edit((d) => patchColumn(d, note, { typeName: "varchar(20)" }));
  edit((d) => toggleDropColumn(d, "data"));
};
const SQL = ['ALTER TABLE "public"."order_lines" DROP COLUMN "data"', 'ALTER TABLE "public"."order_lines"\n  ALTER COLUMN "note" TYPE varchar(20)'];
const plan = (statements: string[] = SQL, notes: DdlNote[] = [], transactional = true): StructurePreview => ({
  statements,
  transactional,
  notes,
});
const applied: StructureOutcome = { applied: true, failedIndex: null, error: null, committed: 0 };
const ops = () => pending().structureList("t1").map((e) => e.op);
const changes = () => within(screen.getByRole("list", { name: c.listLabel })).getAllByRole("listitem");
const statements = () =>
  within(screen.getByRole("list", { name: c.sqlLabel }))
    .getAllByRole("listitem")
    .map((li) => li.querySelector("pre")!.textContent);
const Panel = ({ object = obj }: { object?: typeof obj }) => (
  <StructureChangesPanel workspaceId="w1" tabId="t1" object={object} />
);
const deferred = <T,>() => {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};
/** A character by its code point (never typed in this file: some are invisible). */
const ch = (code: number) => String.fromCharCode(code);

beforeEach(() => {
  vi.resetAllMocks();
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
  useChrome.setState({ reloads: {}, previews: {} });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan());
});

test("nothing is shown, and nothing is asked, without structure changes", async () => {
  const { container } = render(<Panel />);
  expect(container).toBeEmptyDOMElement();
  // Row changes are not its business.
  act(() => {
    pending().toggleDelete("t1", obj, [["id", { t: "int", v: 1 }]]);
  });
  await new Promise((r) => setTimeout(r, 300));
  expect(container).toBeEmptyDOMElement();
  expect(ipc.structurePreview).not.toHaveBeenCalled();
});

test("lists_changes_with_the_sql_of_the_commit", async () => {
  twoChanges();
  edit((d) => addColumn(d, "postgres", ["note"]).draft);
  edit((d) => updateAddedIndex(addIndex(d).draft, addIndex(d).tempId, {}, "order_lines"));
  edit((d) => toggleDropIndex(d, "order_lines_note_idx"));
  edit((d) => renameTable(d, info, "lines"));
  render(<Panel />);
  expect(screen.getByRole("region", { name: c.title(6) })).toBeInTheDocument();
  const [dropIndex, dropColumn, alter, add, , rename] = changes();
  expect(dropIndex).toHaveTextContent(c.badge.dropIndex);
  expect(dropIndex).toHaveTextContent("order_lines_note_idx");
  expect(dropColumn).toHaveTextContent(c.badge.dropColumn);
  expect(dropColumn).toHaveTextContent("data");
  expect(alter).toHaveTextContent(c.badge.alterColumn);
  expect(alter).toHaveTextContent("note");
  expect(alter).toHaveTextContent(c.typeTo("varchar(20)"));
  expect(add).toHaveTextContent(c.badge.addColumn);
  expect(add).toHaveTextContent("column_1");
  expect(add).toHaveTextContent(c.nullable);
  expect(rename).toHaveTextContent(c.badge.renameTable);
  expect(rename).toHaveTextContent(c.tableTo("order_lines", "lines"));
  // The SQL is asked a moment after the last change, for the changes as they are.
  expect(ipc.structurePreview).not.toHaveBeenCalled();
  expect(screen.getByText(c.sqlPending)).toBeInTheDocument();
  await waitFor(() => expect(statements()).toEqual(SQL));
  expect(ipc.structurePreview).toHaveBeenCalledTimes(1);
  expect(ipc.structurePreview).toHaveBeenCalledWith("w1", null, null, obj, ops());
  expect(screen.getByText(c.allOrNothing)).toBeInTheDocument();
  expect(screen.getByText(c.sqlReady(2))).toHaveAttribute("role", "status");
  expect(screen.queryByText(c.sqlPending)).toBeNull();
});

test("the SQL shown is the backend's text, as text: nothing is built or rendered from it", async () => {
  const hostile = [
    `ALTER TABLE "t" ADD COLUMN "<img src=x onerror=alert(1)>" text DEFAULT '</pre><script>x</script>'`,
    "  leading spaces,\ttabs\n\n  and blank lines stay ",
  ];
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan(hostile));
  twoChanges();
  const { container } = render(<Panel />);
  await waitFor(() => expect(statements()).toEqual(hostile));
  expect(container.querySelector("img, script")).toBeNull();
  // One text node per statement (nothing in these is hidden: no mark either).
  for (const pre of container.querySelectorAll("pre")) {
    expect(pre.childNodes).toHaveLength(1);
    expect(pre.firstChild?.nodeType).toBe(Node.TEXT_NODE);
  }
  expect(container.querySelector("[data-hidden-chars-note]")).toBeNull();
});

test("a draft edited after the preview shows no stale SQL and lets no commit out", async () => {
  vi.mocked(ipc.structureApply).mockResolvedValue(applied);
  twoChanges();
  render(<Panel />);
  await waitFor(() => expect(statements()).toEqual(SQL));
  // The next plan is slow.
  const next = deferred<StructurePreview>();
  vi.mocked(ipc.structurePreview).mockReturnValue(next.promise);
  edit((d) => patchColumn(d, note, { nullable: false }));
  // At once: the SQL of the older draft is gone, and Commit refuses.
  expect(screen.queryByRole("list", { name: c.sqlLabel })).toBeNull();
  expect(screen.getByText(c.sqlPending)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: c.copy })).toHaveAttribute("aria-disabled", "true");
  await act(() => pending().commit("t1", "w1", obj));
  expect(ipc.structureApply).not.toHaveBeenCalled();
  expect(screen.getByText(c.previewFirst)).toHaveAttribute("role", "status");
  await waitFor(() => expect(ipc.structurePreview).toHaveBeenCalledTimes(2));
  await act(() => pending().commit("t1", "w1", obj));
  expect(ipc.structureApply).not.toHaveBeenCalled();
  // The fresh plan arrives: it is shown, the refusal goes, and the commit sends it back.
  const fresh = ["ALTER TABLE fresh"];
  await act(async () => next.resolve(plan(fresh)));
  expect(statements()).toEqual(fresh);
  expect(screen.queryByText(c.previewFirst)).toBeNull();
  const sent = ops();
  await act(() => pending().commit("t1", "w1", obj));
  expect(ipc.structureApply).toHaveBeenCalledTimes(1);
  expect(ipc.structureApply).toHaveBeenCalledWith("w1", null, null, obj, sent, false, plan(fresh));
});

test("an answer for an older draft is ignored", async () => {
  const slow = deferred<StructurePreview>();
  vi.mocked(ipc.structurePreview).mockReturnValueOnce(slow.promise);
  twoChanges();
  render(<Panel />);
  await waitFor(() => expect(ipc.structurePreview).toHaveBeenCalledTimes(1));
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan(["NEW"]));
  edit((d) => patchColumn(d, note, { nullable: false }));
  await waitFor(() => expect(statements()).toEqual(["NEW"]));
  await act(async () => slow.resolve(plan(["OLD"])));
  expect(statements()).toEqual(["NEW"]);
  expect(pending().structureReview("t1", "w1")?.preview.statements).toEqual(["NEW"]);
});

test("a commit refused because the table changed says so, commits nothing and plans again", async () => {
  twoChanges();
  render(<Panel />);
  await waitFor(() => expect(statements()).toEqual(SQL));
  vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "invalid", message: STRUCTURE_CHANGED });
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan(["ALTER TABLE as it is now"]));
  await act(() => pending().commit("t1", "w1", obj));
  expect(screen.getByText(c.tableChanged)).toHaveAttribute("role", "status");
  expect(screen.queryByRole("alert")).toBeNull();
  // The old SQL is not left on screen as if it were still the plan.
  expect(screen.queryByText(SQL[0])).toBeNull();
  await waitFor(() => expect(statements()).toEqual(["ALTER TABLE as it is now"]));
  expect(ipc.structurePreview).toHaveBeenCalledTimes(2);
  expect(ipc.structureApply).toHaveBeenCalledTimes(1);
  expect(changes()).toHaveLength(2);
  expect(pending().applied.t1).toBeUndefined();
});

test("refused_change_is_marked_on_its_line", async () => {
  vi.mocked(ipc.structurePreview).mockRejectedValue({ kind: "invalid", message: 'change 1: column "note" is used by a view' });
  twoChanges();
  render(<Panel />);
  const reason = await screen.findByText(c.refused('column "note" is used by a view'));
  const [dropColumn, alter] = changes();
  expect(alter).toContainElement(reason);
  expect(reason.closest("[data-refused]")?.querySelector("svg")).not.toBeNull();
  expect(dropColumn.querySelector("[data-refused]")).toBeNull();
  // No SQL, and no commit, for a list the backend refuses.
  expect(screen.queryByRole("list", { name: c.sqlLabel })).toBeNull();
  await act(() => pending().commit("t1", "w1", obj));
  expect(ipc.structureApply).not.toHaveBeenCalled();
  // A commit's refusal of a change shows on its line too, once.
  act(() => {
    usePendingChanges.setState((st) => ({
      tabs: { ...st.tabs, t1: { ...st.tabs.t1, errors: { "alterColumn:note": 'column "note" is used by a view' } } },
    }));
  });
  expect(screen.getAllByText(c.refused('column "note" is used by a view'))).toHaveLength(1);
});

test("a refusal naming no change of the list marks no line (a table named like one)", async () => {
  // The table is called `change 0: x`: its name in a message is not an index.
  const odd = { schema: "public", name: "change 0: x" };
  const lines = () => document.querySelectorAll("[data-refused]");
  const shows = async (error: { kind: string; message: string }) => {
    vi.mocked(ipc.structurePreview).mockRejectedValue(error);
    await userEvent.click(await screen.findByRole("button", { name: c.retry }));
    expect(await screen.findByText(c.previewFailed(error.message))).toBeInTheDocument();
    expect(lines()).toHaveLength(0);
  };
  vi.mocked(ipc.structurePreview).mockRejectedValue({ kind: "invalid", message: '"change 0: x" is a view' });
  edit((d) => toggleDropColumn(d, "data"), odd);
  edit((d) => patchColumn(d, note, { nullable: false }), odd);
  render(<Panel object={odd} />);
  expect(await screen.findByText(c.previewFailed('"change 0: x" is a view'))).toBeInTheDocument();
  expect(lines()).toHaveLength(0);
  // Not an `invalid` refusal; an index past the list; not an integer; too large to be one.
  await shows({ kind: "notFound", message: "change 0: x does not exist" });
  await shows({ kind: "invalid", message: "change 2: out of the list" });
  await shows({ kind: "invalid", message: "change 1.5: half a change" });
  await shows({ kind: "invalid", message: "change -1: before the list" });
  await shows({ kind: "invalid", message: "change 99999999999999999999: far away" });
  await shows({ kind: "invalid", message: "change __proto__: polluted" });
  // An index of the list still marks its line.
  vi.mocked(ipc.structurePreview).mockRejectedValue({ kind: "invalid", message: "change 0: really refused" });
  await userEvent.click(screen.getByRole("button", { name: c.retry }));
  await waitFor(() => expect(lines()).toHaveLength(1));
  expect(changes()[0]).toHaveTextContent(c.refused("really refused"));
});

test("undo_removes_one_change", async () => {
  const user = userEvent.setup();
  twoChanges();
  render(<Panel />);
  await waitFor(() => expect(statements()).toEqual(SQL));
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan(["ALTER TABLE one"]));
  await user.click(screen.getByRole("button", { name: c.undoLabel(c.badge.dropColumn, "data") }));
  expect(pending().structureList("t1").map((e) => e.id)).toEqual(["alterColumn:note"]);
  expect(changes()).toHaveLength(1);
  // The SQL follows the changes left.
  await waitFor(() => expect(statements()).toEqual(["ALTER TABLE one"]));
  expect(ipc.structurePreview).toHaveBeenLastCalledWith("w1", null, null, obj, ops());
  // Nothing can be undone while a commit runs or waits for its confirmation.
  act(() => usePendingChanges.setState({ committing: { t1: true } }));
  const off = screen.getByRole("button", { name: c.undoLabel(c.badge.alterColumn, "note") });
  // Off the project's way (#110): still focusable, said unavailable, and its press does nothing.
  expect(off).toHaveAttribute("aria-disabled", "true");
  expect(off).not.toBeDisabled();
  await user.click(off);
  expect(pending().structureList("t1").map((e) => e.id)).toEqual(["alterColumn:note"]);
});

test("destructive changes say so in words, with an icon", async () => {
  twoChanges();
  edit((d) => toggleDropIndex(d, "an_index"));
  // A strict server: a type change fails instead of cutting values.
  render(<Panel />);
  await waitFor(() => expect(statements()).toEqual(SQL));
  const [dropIndex, dropColumn, alter] = changes();
  const mark = within(dropColumn).getByText(c.dropsData);
  expect(mark.closest("[data-destructive]")?.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
  expect(alter.querySelector("[data-destructive]")).toBeNull();
  expect(dropIndex.querySelector("[data-destructive]")).toBeNull();
  // The backend says the server is not strict: the type change can lose data.
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan(SQL, [{ kind: "notStrictSqlMode" }], false));
  edit((d) => toggleDropIndex(d, "an_index"));
  await waitFor(() => expect(within(changes()[1]).getByText(c.mayLoseData)).toBeInTheDocument());
  expect(within(changes()[1]).getByText(c.mayLoseData).closest("[data-destructive]")?.querySelector("svg")).not.toBeNull();
  // Only a change of type: not a column whose nullability changes.
  edit((d) => patchColumn(d, note, { typeName: note.typeName, nullable: false }));
  await waitFor(() => expect(ipc.structurePreview).toHaveBeenCalledTimes(3));
  await waitFor(() => expect(screen.getByRole("list", { name: c.sqlLabel })).toBeInTheDocument());
  expect(changes()[1].querySelector("[data-destructive]")).toBeNull();
});

test("an added index over many columns lists the first and counts the rest", () => {
  const columns = Array.from({ length: MAX_NOTE_NAMES + 3 }, (_, i) => `c${i}`);
  edit((d) => {
    const added = addIndex(d);
    return updateAddedIndex(added.draft, added.tempId, { columns, name: "wide_idx", unique: true }, "order_lines");
  });
  render(<Panel />);
  const [line] = changes();
  expect(line).toHaveTextContent(c.badge.addIndex);
  expect(line).toHaveTextContent("wide_idx");
  expect(line).toHaveTextContent(`c${MAX_NOTE_NAMES - 1}${c.detailSeparator}${c.moreColumns(3)}`);
  expect(line).not.toHaveTextContent(`c${MAX_NOTE_NAMES}${c.detailSeparator}`);
  expect(line).toHaveTextContent(c.unique);
});

test("notes_are_explained", async () => {
  const many = Array.from({ length: MAX_NOTE_NAMES + 5 }, (_, i) => `idx_${i}`);
  vi.mocked(ipc.structurePreview).mockResolvedValue(
    plan(
      SQL,
      [
        { kind: "tableRebuild" },
        { kind: "nonTransactional" },
        { kind: "notStrictSqlMode" },
        { kind: "indexesAffected", names: ["order_lines_data_idx", "x".repeat(1 << 20)] },
        { kind: "indexesAffected", names: many },
        { kind: "valuesConverted", columns: ["note", "price"] },
        // A kind from a newer backend: said as such, never hidden (it is part of the plan).
        { kind: "somethingNew" } as unknown as DdlNote,
      ],
      false,
    ),
  );
  twoChanges();
  render(<Panel />);
  const notes = within(await screen.findByRole("list", { name: c.notesLabel })).getAllByRole("listitem");
  expect(notes).toHaveLength(7);
  expect(notes[6]).toHaveTextContent(c.notes.unknown("somethingNew"));
  expect(notes[5]).toHaveTextContent(c.notes.valuesConverted(`${shownName("note")}, ${shownName("price")}`));
  expect(notes[0]).toHaveTextContent(c.notes.tableRebuild);
  expect(notes[1]).toHaveTextContent(c.notes.nonTransactional);
  expect(notes[2]).toHaveTextContent(c.notes.notStrictSqlMode);
  expect(notes[3]).toHaveTextContent("order_lines_data_idx");
  // A huge name is cut.
  expect(notes[3].textContent!.length).toBeLessThan(LABEL_MAX + 400);
  expect(notes[4]).toHaveTextContent(`idx_${MAX_NOTE_NAMES - 1}`);
  expect(notes[4]).not.toHaveTextContent(`idx_${MAX_NOTE_NAMES},`);
  expect(notes[4]).toHaveTextContent(c.notes.moreNames(5));
  // Not one transaction: the panel does not claim all or nothing.
  expect(screen.queryByText(c.allOrNothing)).toBeNull();
});

test("locks_and_rewrites_are_said", async () => {
  vi.mocked(ipc.structurePreview).mockResolvedValue(
    plan(SQL, [
      { kind: "tableLocked", waits: "readsAndWrites" },
      { kind: "tableLocked", waits: "writes" },
      { kind: "tableRewrite", reason: "typeChange", names: ["price", "qty"] },
      { kind: "tableRewrite", reason: "nullability", names: ["note"] },
      { kind: "tableRewrite", reason: "addedDefault", names: ["created"] },
      { kind: "tableRewrite", reason: "indexBuild", names: ["order_lines_qty_idx"] },
      { kind: "tableRewrite", reason: "dropColumn", names: ["old"] },
    ]),
  );
  twoChanges();
  render(<Panel />);
  const notes = within(await screen.findByRole("list", { name: c.notesLabel })).getAllByRole("listitem");
  expect(notes).toHaveLength(7);
  expect(notes[0]).toHaveTextContent(c.notes.tableLocked("readsAndWrites"));
  expect(notes[0]).toHaveTextContent("neither read nor change");
  expect(notes[1]).toHaveTextContent(c.notes.tableLocked("writes"));
  expect(notes[1]).toHaveTextContent("can read the table");
  expect(notes[2]).toHaveTextContent(
    c.notes.tableRewrite("typeChange", `${shownName("price")}${c.notes.nameSeparator}${shownName("qty")}`),
  );
  expect(notes[2]).toHaveTextContent("rewrite the whole table");
  expect(notes[3]).toHaveTextContent(c.notes.tableRewrite("nullability", shownName("note")));
  expect(notes[4]).toHaveTextContent(c.notes.tableRewrite("addedDefault", shownName("created")));
  expect(notes[5]).toHaveTextContent(c.notes.tableRewrite("indexBuild", shownName("order_lines_qty_idx")));
  expect(notes[6]).toHaveTextContent(c.notes.tableRewrite("dropColumn", shownName("old")));
  for (const note of notes) expect(note.textContent).not.toContain(c.notes.unknown("tableRewrite"));
  // A reason or a lock this version does not know is still said, never hidden.
  expect(c.notes.tableRewrite("later", "x")).toContain("x");
  expect(c.notes.tableLocked("later")).toContain("wait");
});

test("dropped_constraints_are_named", async () => {
  const many = Array.from({ length: MAX_NOTE_NAMES + 2 }, (_, i) => `chk_${i}`);
  vi.mocked(ipc.structurePreview).mockResolvedValue(
    plan(SQL, [
      { kind: "constraintsAffected", names: ["order_lines_order_fkey", "order_lines_qty_check"] },
      { kind: "constraintsAffected", names: many },
    ]),
  );
  twoChanges();
  render(<Panel />);
  const notes = within(await screen.findByRole("list", { name: c.notesLabel })).getAllByRole("listitem");
  expect(notes).toHaveLength(2);
  expect(notes[0]).toHaveTextContent(
    c.notes.constraintsAffected(`order_lines_order_fkey${c.notes.nameSeparator}order_lines_qty_check`),
  );
  expect(notes[1]).toHaveTextContent(`chk_${MAX_NOTE_NAMES - 1}`);
  expect(notes[1]).not.toHaveTextContent(`chk_${MAX_NOTE_NAMES},`);
  expect(notes[1]).toHaveTextContent(c.notes.moreNames(2));
  expect(screen.queryByText(c.notes.unknown("constraintsAffected"))).toBeNull();
});

test("kept_sequence_type_is_said", async () => {
  vi.mocked(ipc.structurePreview).mockResolvedValue(
    plan(SQL, [{ kind: "sequenceTypeKept", column: "id", sequence: "order_lines_id_seq", typeName: "integer" }]),
  );
  twoChanges();
  render(<Panel />);
  const notes = within(await screen.findByRole("list", { name: c.notesLabel })).getAllByRole("listitem");
  expect(notes).toHaveLength(1);
  expect(notes[0]).toHaveTextContent(c.notes.sequenceTypeKept("id", "order_lines_id_seq", "integer"));
});

test("a dropped constraint is said", async () => {
  vi.mocked(ipc.structurePreview).mockResolvedValue(
    plan(SQL, [{ kind: "constraintDropped", index: "orders_status_key", constraint: "orders_status_key", exclusion: false, partitions: 0 }]),
  );
  twoChanges();
  render(<Panel />);
  const notes = within(await screen.findByRole("list", { name: c.notesLabel })).getAllByRole("listitem");
  expect(notes).toHaveLength(1);
  expect(notes[0]).toHaveTextContent(c.notes.constraintDropped("orders_status_key", "orders_status_key", false));
  expect(notes[0]).toHaveTextContent("UNIQUE constraint orders_status_key");
  expect(notes[0]).not.toHaveTextContent("partition");
});

test("a dropped constraint of a partitioned table says its copies go too", async () => {
  vi.mocked(ipc.structurePreview).mockResolvedValue(
    plan(SQL, [
      { kind: "constraintDropped", index: "orders_status_key", constraint: "orders_status_key", exclusion: false, partitions: 1200 },
    ]),
  );
  twoChanges();
  render(<Panel />);
  const notes = within(await screen.findByRole("list", { name: c.notesLabel })).getAllByRole("listitem");
  expect(notes).toHaveLength(1);
  expect(notes[0]).toHaveTextContent("dropped from all 1,200 partitions of the table too (sub-partitions included)");
  expect(c.notes.constraintDropped("i", "c", true, 1)).toContain("the 1 partition of the table too");
  expect(c.notes.constraintDropped("i", "c", true, 1)).not.toContain("1 partitions");
});

test("the children a column change reaches are named, the rest counted", async () => {
  const tables = Array.from({ length: MAX_NOTE_NAMES }, (_, i) => `public.orders_${i}`);
  vi.mocked(ipc.structurePreview).mockResolvedValue(
    plan(SQL, [
      { kind: "childrenAffected", tables: ["public.orders_2026"], count: 1 },
      { kind: "childrenAffected", tables, count: MAX_NOTE_NAMES + 5 },
    ]),
  );
  twoChanges();
  render(<Panel />);
  const notes = within(await screen.findByRole("list", { name: c.notesLabel })).getAllByRole("listitem");
  expect(notes).toHaveLength(2);
  expect(notes[0]).toHaveTextContent(c.notes.childrenAffected("public.orders_2026", 1));
  expect(notes[0]).toHaveTextContent("the 1 table that inherits from this one");
  expect(notes[1]).toHaveTextContent(`all ${MAX_NOTE_NAMES + 5} tables`);
  expect(notes[1]).toHaveTextContent(`public.orders_${MAX_NOTE_NAMES - 1}`);
  expect(notes[1]).toHaveTextContent(c.notes.moreNames(5));
  expect(screen.queryByText(c.notes.unknown("childrenAffected"))).toBeNull();
});

test("copy_sql", async () => {
  const user = userEvent.setup();
  const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
  const answer = deferred<StructurePreview>();
  vi.mocked(ipc.structurePreview).mockReturnValue(answer.promise);
  twoChanges();
  render(<Panel />);
  const copy = screen.getByRole("button", { name: c.copy });
  // Nothing to copy before the plan is there.
  await user.click(copy);
  expect(writeText).not.toHaveBeenCalled();
  await waitFor(() => expect(ipc.structurePreview).toHaveBeenCalledTimes(1));
  await act(async () => answer.resolve(plan()));
  expect(statements()).toEqual(SQL);
  await user.click(copy);
  // The statements themselves, each closed by a semicolon.
  expect(writeText).toHaveBeenCalledWith(`${SQL[0]};\n${SQL[1]};`);
  expect(await screen.findByText(c.copied)).toHaveAttribute("role", "status");
  writeText.mockRejectedValueOnce(new Error("denied"));
  await user.click(copy);
  expect(await screen.findByText(c.copyFailed)).toBeInTheDocument();
});

test("names from the server are text, cut, with hidden and reordering characters written out", async () => {
  const huge = "n".repeat(1 << 20);
  const rlo = ch(0x202e);
  const tricky = `evil${rlo}txt.exe${ch(0)}${ch(0x200b)}<b>bold</b>`;
  const hugeColumn = { ...note, name: huge };
  // The table itself has such a name.
  const odd = { schema: "public", name: tricky };
  edit((d) => toggleDropColumn(d, tricky), odd);
  edit((d) => patchColumn(d, hugeColumn, { name: `${huge}2`, typeName: huge }), odd);
  edit((d) => renameTable(d, info, huge), odd);
  // In the SQL too, a character that would reorder what is read is written out; copy keeps it.
  const sql = `ALTER TABLE "t" DROP COLUMN "evil${rlo}txt"`;
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan([sql]));
  const { container } = render(<Panel object={odd} />);
  const [drop, alter, rename] = changes();
  // Shown inert: the characters by their code points, the markup as text.
  expect(drop).toHaveTextContent("evil\\xe2\\x80\\xaetxt.exe\\x00\\xe2\\x80\\x8b<b>bold</b>");
  expect(container.textContent).not.toContain(rlo);
  expect(container.textContent).not.toContain(ch(0x200b));
  expect(container.querySelector("b")).toBeNull();
  expect(rename).toHaveTextContent("evil\\xe2\\x80\\xae");
  // A megabyte of name costs a line of text, in the list and in the labels: its start, its
  // length and a fingerprint (two long names that start alike still differ).
  expect(alter.textContent!.length).toBeLessThan(4 * LABEL_MAX + 400);
  expect(rename.textContent!.length).toBeLessThan(4 * LABEL_MAX + 400);
  expect(alter).toHaveTextContent(strings.keySidebar.longName("n".repeat(LABEL_MAX), huge.length, fingerprint(huge)));
  expect(alter).toHaveTextContent(
    c.renamedTo(strings.keySidebar.longName("n".repeat(LABEL_MAX), huge.length + 1, fingerprint(`${huge}2`))),
  );
  for (const b of screen.getAllByRole("button")) {
    expect((b.getAttribute("aria-label") ?? "").length).toBeLessThan(4 * LABEL_MAX + 400);
  }
  expect(container.innerHTML.length).toBeLessThan(20_000);
  const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
  await waitFor(() => expect(statements()).toEqual(['ALTER TABLE "t" DROP COLUMN "evil\\xe2\\x80\\xaetxt"']));
  expect(container.textContent).not.toContain(rlo);
  // The escape is marked (its own boxed element, named for a screen reader), so it is not
  // taken for the same characters typed in the SQL, and a sentence says what the marks are.
  const mark = container.querySelector("pre [data-hidden-char]") as HTMLElement;
  expect(mark).toHaveTextContent("\\xe2\\x80\\xae");
  expect(mark).toHaveAccessibleName(strings.safety.hiddenChar("U+202E"));
  expect(container.querySelector("[data-hidden-chars-note]")).toHaveTextContent(
    `${strings.safety.hiddenCharsShown} ${c.copyKeepsHidden}`,
  );
  // Copy takes the statement itself, hidden character included.
  await userEvent.click(screen.getByRole("button", { name: c.copy }));
  expect(writeText).toHaveBeenCalledWith(`${sql};`);
});

test("an escape typed in the SQL is not marked, and no sentence about hidden characters is shown", async () => {
  // The backend wrote these characters: a column really named with a backslash sequence.
  const typed = 'ALTER TABLE "t" DROP COLUMN "a\\xe2\\x80\\x8b"';
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan([typed]));
  twoChanges();
  const { container } = render(<Panel />);
  await waitFor(() => expect(statements()).toEqual([typed]));
  expect(container.querySelector("[data-hidden-char]")).toBeNull();
  expect(container.querySelector("[data-hidden-chars-note]")).toBeNull();
  // The same column with a real zero-width space reads the same but for the mark.
  vi.mocked(ipc.structurePreview).mockResolvedValue(plan([`ALTER TABLE "t" DROP COLUMN "a${ch(0x200b)}"`]));
  edit((d) => patchColumn(d, note, { nullable: false }));
  await waitFor(() => expect(container.querySelector("pre [data-hidden-char]")).not.toBeNull());
  expect(statements()).toEqual([typed]);
  expect(container.querySelector("[data-hidden-chars-note]")).not.toBeNull();
});

test("two names that differ only by an escape typed as such get different lines and Undo labels", () => {
  edit((d) => toggleDropColumn(d, "a "));
  edit((d) => toggleDropColumn(d, "a\\x20"));
  render(<Panel />);
  const [space, typed] = changes();
  expect(space).toHaveTextContent("a\\x20");
  expect(typed).toHaveTextContent("a\\\\x20");
  const labels = screen.getAllByRole("button", { name: /^Undo/ }).map((b) => b.getAttribute("aria-label"));
  expect(new Set(labels).size).toBe(2);
});

test("preview_request_opens_and_focuses_the_panel", async () => {
  twoChanges();
  const { rerender } = render(
    <>
      <button type="button">grid</button>
      <Panel />
    </>,
  );
  const grid = screen.getByRole("button", { name: "grid" });
  grid.focus();
  act(() => useChrome.getState().requestPreview("t1"));
  const heading = screen.getByRole("heading", { name: c.title(2) });
  expect(heading).toHaveFocus();
  // Escape gives the focus back to where it came from.
  await userEvent.keyboard("{Escape}");
  expect(grid).toHaveFocus();
  // Another tab's request is not this panel's.
  act(() => useChrome.getState().requestPreview("t2"));
  expect(grid).toHaveFocus();
  // In the pane that is not the focused one the panel never takes the focus.
  rerender(
    <PaneContext.Provider value={{ focused: false }}>
      <button type="button">grid</button>
      <Panel />
    </PaneContext.Provider>,
  );
  screen.getByRole("button", { name: "grid" }).focus();
  act(() => useChrome.getState().requestPreview("t1"));
  expect(screen.getByRole("button", { name: "grid" })).toHaveFocus();
});

test("the focus stays in the panel when a change is undone, and goes back when it empties", async () => {
  const user = userEvent.setup();
  twoChanges();
  render(
    <>
      <button type="button">grid</button>
      <Panel />
    </>,
  );
  const grid = screen.getByRole("button", { name: "grid" });
  grid.focus();
  await user.tab();
  const first = screen.getByRole("button", { name: c.undoLabel(c.badge.dropColumn, "data") });
  expect(first).toHaveFocus();
  // Every control of the panel is a tab stop.
  await user.tab();
  expect(screen.getByRole("button", { name: c.undoLabel(c.badge.alterColumn, "note") })).toHaveFocus();
  await user.tab();
  expect(screen.getByRole("button", { name: c.copy })).toHaveFocus();
  await user.tab({ shift: true });
  await user.tab({ shift: true });
  await user.keyboard("{Enter}");
  // The line is gone: the next one's Undo has the focus, not the page.
  expect(changes()).toHaveLength(1);
  expect(screen.getByRole("button", { name: c.undoLabel(c.badge.alterColumn, "note") })).toHaveFocus();
  await user.keyboard("{Enter}");
  // The panel is gone: the focus is back where it was before the panel.
  expect(screen.queryByRole("region")).toBeNull();
  expect(grid).toHaveFocus();
});

test("an unknown outcome is shown as unknown: neither failed nor done", async () => {
  twoChanges();
  render(<Panel />);
  await waitFor(() => expect(statements()).toEqual(SQL));
  vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "connectionLost", message: "write failed: broken pipe" });
  await act(() => pending().commit("t1", "w1", obj));
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(c.outcomeUnknown);
  // The driver's own words are not repeated: they may claim more than is known.
  expect(alert).not.toHaveTextContent("write failed");
  expect(alert.textContent).not.toMatch(/failed|nothing was|committed\b|done/i);
  expect(screen.queryByText(c.nothingApplied)).toBeNull();
  // The changes stay, the structure is read again, and no commit goes out meanwhile.
  expect(changes()).toHaveLength(2);
  expect(pending().revisions[JSON.stringify(["w1", "public", "order_lines"])]).toBe(1);
  await waitFor(() => expect(ipc.structurePreview).toHaveBeenCalledTimes(2));
  await act(() => pending().commit("t1", "w1", obj));
  expect(ipc.structureApply).toHaveBeenCalledTimes(1);
});

test("a failed commit shows the tab's error at the top, and that nothing was applied", async () => {
  twoChanges();
  render(<Panel />);
  await waitFor(() => expect(statements()).toEqual(SQL));
  vi.mocked(ipc.structureApply).mockResolvedValueOnce({
    applied: false,
    failedIndex: 1,
    error: { kind: "query", message: "cannot cast type" },
    committed: 0,
  });
  await act(() => pending().commit("t1", "w1", obj));
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(strings.grid.commitFailed(strings.structureEdit.store.statementFailed(2, "cannot cast type")));
  expect(alert).toHaveTextContent(c.nothingApplied);
  expect(alert.compareDocumentPosition(screen.getByRole("list", { name: c.listLabel }))).toBe(
    Node.DOCUMENT_POSITION_FOLLOWING,
  );
});

test("the plan is not asked while a commit runs, and the SQL stays quiet for screen readers", async () => {
  twoChanges();
  act(() => usePendingChanges.setState({ committing: { t1: true } }));
  render(<Panel />);
  await new Promise((r) => setTimeout(r, 300));
  expect(ipc.structurePreview).not.toHaveBeenCalled();
  act(() => usePendingChanges.setState({ committing: { t1: false } }));
  await waitFor(() => expect(statements()).toEqual(SQL));
  // One polite sentence for the plan; no alert, nothing assertive.
  expect(screen.getAllByRole("status")).toHaveLength(1);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(document.querySelector('[aria-live="assertive"]')).toBeNull();
});

test("ops sent for the preview are the draft's, in commit order", async () => {
  twoChanges();
  render(<Panel />);
  await waitFor(() => expect(ipc.structurePreview).toHaveBeenCalledTimes(1));
  const sent = vi.mocked(ipc.structurePreview).mock.calls[0][4] as AlterOp[];
  expect(sent.map((o) => o.kind)).toEqual(["dropColumn", "alterColumn"]);
});
