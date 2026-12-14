import { renderHook } from "@testing-library/react";
import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { CellValue, ResultSet } from "../../lib/types";
import { col, tableInfo } from "../../test/tableInfo";
import { sqlCapabilities } from "../../stores/workspaces";
import { buildGridModel } from "./editModel";
import { useFkLinks } from "./useFkLinks";

const info = tableInfo({
  columns: [col("order_id", { typeName: "bytea", baseType: "bytea", binary: true }), col("ref"), col("note")],
  primaryKey: ["note"],
  rowKey: ["note"],
  foreignKeys: [
    { name: "bin_fk", columns: ["order_id"], refSchema: null, refTable: "blobs", refColumns: ["id"], onUpdate: "", onDelete: "" },
    { name: "ref_fk", columns: ["ref"], refSchema: null, refTable: "orders", refColumns: ["id"], onUpdate: "", onDelete: "" },
  ],
});
const page = (ref: string): ResultSet => ({
  columns: ["order_id", "ref", "note"].map((name) => ({ name, typeName: "x" })),
  rows: [[{ t: "bytes", v: { len: 2, hexPreview: "7a7a" } }, { t: "text", v: ref }, { t: "text", v: "n" }] as CellValue[]],
  truncated: false,
});
const args = (data: ResultSet) => ({
  workspaceId: "w1",
  tabId: "t1",
  object: { schema: "public", name: "lines" },
  dialect: "postgres" as const,
  info,
  data,
  model: buildGridModel(data, info, undefined, false, sqlCapabilities("postgres")),
});

test("linkAt is memoized per page: the grid asks at every draw (#44)", () => {
  const first = page("A1");
  const { result, rerender } = renderHook((p: ReturnType<typeof args>) => useFkLinks(p), { initialProps: args(first) });
  const links = result.current.linksAt(0, 1);
  expect(links).toHaveLength(1);
  expect(result.current.linksAt(0, 1)).toBe(links);
  // Another page (a reload): computed again.
  rerender(args(page("B2")));
  expect(result.current.linksAt(0, 1)).not.toBe(links);
  expect(result.current.linksAt(0, 1)[0].filters[0].values).toEqual(["B2"]);
  // A column in no key: no work, no link.
  expect(result.current.linksAt(0, 2)).toEqual([]);
});

test("a binary key's menu entry is disabled and says why (#44)", () => {
  const { result } = renderHook(() => useFkLinks(args(page("A1"))));
  expect(result.current.linksAt(0, 0)).toEqual([]);
  expect(result.current.menuItems(0, 0)).toEqual([
    {
      label: strings.grid.openReferencedBlocked(strings.grid.fkBlocked.binary),
      disabled: true,
      reachable: true,
      onSelect: expect.any(Function),
    },
  ]);
  expect(result.current.menuItems(0, 1)).toEqual([
    { label: strings.grid.menu.openReferenced, onSelect: expect.any(Function) },
  ]);
});
