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

// #725: commands.rs changes_* / structure_* take `database: Option<String>`, the database the
// table tab was opened on. The key is always sent: a string, or null when none is known.
test("the commit and preview commands always send the tab's database", async () => {
  for (const database of ["app", null]) {
    invoke.mockClear();
    await changesPreview("w1", database, object, changes);
    await changesApply("w1", database, object, changes, true);
    await structurePreview("w1", database, object, ops);
    await structureApply("w1", database, object, ops, false, approved);
    expect(invoke.mock.calls).toEqual([
      ["changes_preview", { workspaceId: "w1", database, object, changes }],
      ["changes_apply", { workspaceId: "w1", database, object, changes, confirmed: true }],
      ["structure_preview", { workspaceId: "w1", database, object, ops }],
      ["structure_apply", { workspaceId: "w1", database, object, ops, confirmed: false, approved }],
    ]);
    for (const [, args] of invoke.mock.calls) expect(Object.keys(args)).toContain("database");
  }
});

// #725: the destructive table actions carry the database too, on the preview and on the apply.
test("the truncate / drop commands always send the database the dialog opened on", async () => {
  const action: TableAction = { kind: "drop", cascade: false };
  for (const database of ["app", null]) {
    invoke.mockClear();
    await tableActionPreview("w1", database, object, action);
    await tableActionApply("w1", database, object, action, true, approved);
    expect(invoke.mock.calls).toEqual([
      ["table_action_preview", { workspaceId: "w1", database, object, action }],
      ["table_action_apply", { workspaceId: "w1", database, object, action, confirmed: true, approved }],
    ]);
  }
});
