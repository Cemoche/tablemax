import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { ConnectionConfig } from "../lib/types";
import { useConnections } from "./connections";
import { diagramLayoutKey, flushDiagramLayouts, useDiagramLayouts } from "./diagramLayouts";
import { flushLayouts, useGridViews } from "./gridViews";

vi.mock("../lib/ipc");

const cfg = (id: string, name: string): ConnectionConfig => ({
  id,
  name,
  color: "swatch-1",
  envTag: "local",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
});

beforeEach(() => {
  useConnections.setState({ items: [] });
  vi.resetAllMocks();
});

test("store load sorts by name and remove drops item", async () => {
  vi.mocked(ipc.connectionsList).mockResolvedValue([cfg("2", "beta"), cfg("1", "Alpha")]);
  vi.mocked(ipc.connectionDelete).mockResolvedValue(undefined);
  await useConnections.getState().load();
  expect(useConnections.getState().items.map((c) => c.name)).toEqual(["Alpha", "beta"]);
  await useConnections.getState().remove("1");
  expect(ipc.connectionDelete).toHaveBeenCalledWith("1");
  expect(useConnections.getState().items.map((c) => c.id)).toEqual(["2"]);
});

test("save upserts the returned config and forwards the password", async () => {
  vi.mocked(ipc.connectionSave).mockResolvedValue(cfg("9", "Zed"));
  const saved = await useConnections.getState().save(cfg("", "Zed"), "pw", "ssh-pw");
  expect(ipc.connectionSave).toHaveBeenCalledWith(expect.objectContaining({ name: "Zed" }), "pw", "ssh-pw");
  expect(saved.id).toBe("9");
  expect(useConnections.getState().items).toHaveLength(1);
});

test("removing a connection forgets its saved ER diagram layouts", async () => {
  vi.mocked(ipc.connectionDelete).mockResolvedValue(undefined);
  const gone = diagramLayoutKey("1", "app", "public");
  const kept = diagramLayoutKey("2", "app", "public");
  useDiagramLayouts.setState({ layouts: new Map() });
  useDiagramLayouts.getState().setPositions(gone, { a: { x: 1, y: 1 } });
  useDiagramLayouts.getState().setPositions(kept, { a: { x: 1, y: 1 } });
  await useConnections.getState().remove("1");
  expect([...useDiagramLayouts.getState().layouts.keys()]).toEqual([kept]);
  flushDiagramLayouts();
});

test("removing a connection forgets its tables' column layouts (#575)", async () => {
  vi.mocked(ipc.connectionDelete).mockResolvedValue(undefined);
  const gone = JSON.stringify(["1", "app", "public", "users"]);
  const kept = JSON.stringify(["2", "app", "public", "users"]);
  useGridViews.setState({ layouts: {} });
  useGridViews.getState().setLayout(gone, { widths: { id: 80 } });
  useGridViews.getState().setLayout(kept, { widths: { id: 80 } });
  await useConnections.getState().remove("1");
  expect(Object.keys(useGridViews.getState().layouts)).toEqual([kept]);
  flushLayouts();
  localStorage.clear();
});

test("a connection listed or saved again under a deleted id is no longer a deleted one", async () => {
  const { deletedConnections } = await import("./layoutSync");
  vi.mocked(ipc.connectionDelete).mockResolvedValue(undefined);
  await useConnections.getState().remove("7");
  expect(deletedConnections().has("7")).toBe(true);
  vi.mocked(ipc.connectionsList).mockResolvedValue([cfg("7", "Back")]);
  await useConnections.getState().load();
  expect(deletedConnections().has("7")).toBe(false);
  await useConnections.getState().remove("7");
  vi.mocked(ipc.connectionSave).mockResolvedValue(cfg("7", "Back"));
  await useConnections.getState().save(cfg("7", "Back"), null);
  expect(deletedConnections().has("7")).toBe(false);
  flushLayouts();
});
