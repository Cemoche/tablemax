import { beforeEach, expect, test } from "vitest";
import { tsqlWork } from "../features/editor/sqlLexer";
import { autoLimitOf, autoLimitTexts, limitMenuValues, useAutoLimit } from "./autoLimit";
import { DEFAULT_SETTINGS, useSettings } from "./settings";
import { type Workspace, useWorkspaces } from "./workspaces";

const ws = (tabIds: string[]): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "n",
  color: "swatch-1",
  envTag: "dev",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: [],
  currentSchema: null,
  tabs: tabIds.map((id) => ({ id, kind: "query", title: id, sql: "", sqlSessionId: null })),
  activeTabId: tabIds[0] ?? null,
  mru: [],
});

const setDefault = (autoLimitDefault: boolean, autoLimitValue = 1000) =>
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, autoLimitDefault, autoLimitValue } });

beforeEach(() => {
  useAutoLimit.setState({ override: {} });
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useWorkspaces.setState({ workspaces: [ws(["t1", "t2"])], activeWorkspaceId: "w1" });
});

test("a tab follows the default until a limit is picked by hand", () => {
  expect(autoLimitOf("t1")).toBeNull();
  setDefault(true);
  expect(autoLimitOf("t1")).toBe(1000);
  expect(autoLimitOf("t2")).toBe(1000);

  useAutoLimit.getState().setAutoLimit("t1", null);
  useAutoLimit.getState().setAutoLimit("t2", 500);
  setDefault(false);
  setDefault(true, 50);
  expect(autoLimitOf("t1")).toBeNull(); // explicit override survives default changes
  expect(autoLimitOf("t2")).toBe(500);
});

test("an override equal to the default still pins the tab", () => {
  useAutoLimit.getState().setAutoLimit("t1", null); // same as the default (off)
  setDefault(true);
  expect(autoLimitOf("t1")).toBeNull();
  useAutoLimit.getState().setAutoLimit("t2", 1000); // same as the default (on, 1000)
  setDefault(true, 50);
  expect(autoLimitOf("t2")).toBe(1000);
});

test("overrides are forgotten when the tab closes", () => {
  useAutoLimit.getState().setAutoLimit("t1", 100);
  useAutoLimit.getState().setAutoLimit("t2", null);
  expect(useAutoLimit.getState().override).toEqual({ t1: 100, t2: null });

  useWorkspaces.setState({ workspaces: [ws(["t2"])] });
  expect(useAutoLimit.getState().override).toEqual({ t2: null });
  useWorkspaces.setState({ workspaces: [ws([])] });
  expect(useAutoLimit.getState().override).toEqual({});
});

test("autoLimitTexts applies the tab's limit, the default's or the one picked, only when there is one", () => {
  const stmts = [{ text: "select * from t" }, { text: "update t set a = 1" }];
  expect(autoLimitTexts("t1", stmts, "postgres")).toEqual(["select * from t", "update t set a = 1"]);
  setDefault(true, 50);
  expect(autoLimitTexts("t1", stmts, "postgres")).toEqual(["select * from t LIMIT 50", "update t set a = 1"]);
  useAutoLimit.getState().setAutoLimit("t1", 500);
  expect(autoLimitTexts("t1", stmts, "postgres")).toEqual(["select * from t LIMIT 500", "update t set a = 1"]);
  useAutoLimit.getState().setAutoLimit("t1", null);
  expect(autoLimitTexts("t1", stmts, "postgres")).toEqual(["select * from t", "update t set a = 1"]);
});

test("limit presets: 100 / 500 / 1000 and the settings' value, in order, once each, plus the tab's own (#156)", () => {
  expect(limitMenuValues(1000, null)).toEqual([100, 500, 1000]);
  expect(limitMenuValues(50, null)).toEqual([50, 100, 500, 1000]);
  expect(limitMenuValues(2000, 500)).toEqual([100, 500, 1000, 2000]);
  // A value picked before the settings changed stays listed (and checked).
  expect(limitMenuValues(2000, 300)).toEqual([100, 300, 500, 1000, 2000]);
});

test("SQL Server: a batch repeated by GO n is read once, and every copy is sent with its TOP", () => {
  setDefault(true, 300);
  const batch = { text: "select a from t" };
  const other = { text: "select a from t" };
  const sent = autoLimitTexts("t1", [batch, batch, batch, other, { text: "delete from t" }, batch], "sqlServer");
  expect(sent).toEqual([
    "select TOP (300) a from t",
    "select TOP (300) a from t",
    "select TOP (300) a from t",
    "select TOP (300) a from t",
    "delete from t",
    "select TOP (300) a from t",
  ]);
  // The three copies in a row are one string, read once.
  tsqlWork.steps = 0;
  autoLimitTexts("t1", [batch], "sqlServer");
  const once = tsqlWork.steps;
  expect(once).toBeGreaterThan(0);
  tsqlWork.steps = 0;
  autoLimitTexts("t1", Array.from({ length: 1000 }, () => batch), "sqlServer");
  expect(tsqlWork.steps).toBe(once);
});
