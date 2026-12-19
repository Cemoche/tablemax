import { beforeEach, expect, test, vi } from "vitest";
import {
  changesApply,
  changesPreview,
  structureApply,
  structurePreview,
  tableActionApply,
  tableActionPreview,
} from "./ipc";
import type { AlterOp, RowChange, StructurePreview, TableAction } from "./types";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke, Channel: class {} }));

beforeEach(() => {
  invoke.mockReset();
  invoke.mockResolvedValue(null);
});

const object = { schema: "public", name: "orders" };
const changes: RowChange[] = [{ kind: "insert", values: [] }];
const ops: AlterOp[] = [{ kind: "dropColumn", name: "note" }];
const approved: StructurePreview = { statements: ["ALTER"], transactional: true, notes: [] };

// #725 / #768: commands.rs changes_* / structure_* take `tab: TabPlace { database, target }`,
// the database and the target (WorkspaceInfo.target) the table tab was opened on. Both keys
// are always sent: a string, or null when none is known.
test("the commit and preview commands always send the tab's database and target", async () => {
  for (const [database, target] of [["app", "server-1"], [null, null]] as const) {
    invoke.mockClear();
    await changesPreview("w1", database, target, object, changes);
    await changesApply("w1", database, target, object, changes, database === null ? null : "oid-1", true);
    await structurePreview("w1", database, target, object, ops);
    await structureApply("w1", database, target, object, ops, false, approved);
    expect(invoke.mock.calls).toEqual([
      ["changes_preview", { workspaceId: "w1", tab: { database, target }, object, changes }],
      [
        "changes_apply",
        // #791: the table's identity as the tab read it, always sent (null: none known).
        { workspaceId: "w1", tab: { database, target }, object, changes, confirmed: true, identity: database === null ? null : "oid-1" },
      ],
      ["structure_preview", { workspaceId: "w1", tab: { database, target }, object, ops }],
      ["structure_apply", { workspaceId: "w1", tab: { database, target }, object, ops, confirmed: false, approved }],
    ]);
    for (const [, args] of invoke.mock.calls) expect(Object.keys(args.tab).sort()).toEqual(["database", "target"]);
  }
});

// #725: the destructive table actions carry the database too, on the preview and on the apply.
test("the truncate / drop commands always send the database the dialog opened on", async () => {
  const action: TableAction = { kind: "drop", cascade: false };
  for (const database of ["app", null]) {
    invoke.mockClear();
    await tableActionPreview("w1", database, "t1", object, action);
    await tableActionApply("w1", database, "t1", object, action, true, "srv/1", approved);
    const tab = { database, target: "t1" };
    expect(invoke.mock.calls).toEqual([
      ["table_action_preview", { workspaceId: "w1", tab, object, action }],
      ["table_action_apply", { workspaceId: "w1", tab, object, action, confirmed: true, identity: "srv/1", approved }],
    ]);
  }
});
