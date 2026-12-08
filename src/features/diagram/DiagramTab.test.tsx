import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_KEY_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { Capabilities, SchemaGraph } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useDiagramGraphs } from "../../stores/diagramGraphs";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import {
  type Workspace,
  documentCapabilities,
  keyValueCapabilities,
  sqlCapabilities,
} from "../../stores/workspaces";
import { PaneContext } from "../workspace/paneContext";
import { DiagramTab, type DiagramTabData } from "./DiagramTab";
import { MAX_MESSAGE_CHARS } from "./useSchemaGraph";

vi.mock("../../lib/ipc");

const S = strings.diagram.tab;
const DIAGRAMS: Capabilities = { ...sqlCapabilities("postgres"), diagrams: true };
const TAB: DiagramTabData = { id: "d1", kind: "diagram", title: S.title("public"), schema: "public" };

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  kind: "postgres",
  capabilities: DIAGRAMS,
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [TAB],
  activeTabId: "d1",
  mru: ["d1"],
  ...over,
});

const graph = (tables: number, links: number): SchemaGraph => ({
  schema: "public",
  tables: Array.from({ length: tables }, (_, i) => ({ name: `t${i}`, columns: [], primaryKey: [], uniqueKeys: [] })),
  links: Array.from({ length: links }, (_, i) => ({
    name: `fk${i}`,
    table: "t0",
    columns: ["a"],
    refSchema: null,
    refTable: "t1",
    refColumns: ["id"],
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
  })),
  notes: [],
});

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Every call that would reach the backend from the tab. */
const backendCalls = () =>
  [ipc.sqlSessionOpen, ipc.schemaGraph, ipc.sqlCancel, ipc.sqlSessionClose].reduce(
    (n, fn) => n + vi.mocked(fn).mock.calls.length,
    0,
  );

const status = () => screen.getByRole("status");
const button = (name: string) => screen.getByRole("button", { name });

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useDiagramGraphs.setState({ tabs: {} });
  let n = 0;
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(async () => `s${++n}`);
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(12, 5));
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
});

test("loading_shows_cancel", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  // Progress in a status region from the first paint, with its Cancel.
  expect(status()).toHaveTextContent(S.reading);
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "public"));
  await user.click(button(S.cancel));
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  expect(status()).toHaveTextContent(S.cancelled);
  expect(screen.queryByRole("alert")).toBeNull();
  // The same button is now Retry, and kept the focus.
  expect(button(S.retry)).toHaveFocus();
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
  // The cancelled read's late answer changes nothing.
  await act(async () => read.resolve(graph(3, 1)));
  expect(status()).toHaveTextContent(S.cancelled);
  // Retry reads again, on a new session.
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(12, 5));
  await user.click(button(S.retry));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 5)));
  expect(ipc.schemaGraph).toHaveBeenLastCalledWith("s2", "public");
});

test("counts_after_load", async () => {
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent("12 tables · 5 relationships"));
  expect(S.counts(1, 1)).toBe("1 table · 1 relationship");
  expect(S.counts(2000, 0)).toBe("2,000 tables · 0 relationships");
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
  // The session it read on is closed; nothing else was asked.
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(backendCalls()).toBe(3);
  // Reload reads again, the counts follow.
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(13, 5));
  await userEvent.setup().click(button(S.reload));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(13, 5)));
  expect(button(S.reload)).toHaveFocus();
});

test("error_and_retry", async () => {
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "notFound", message: "schema public not found" });
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  // The backend's message as it is.
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("schema public not found");
  expect(status()).toHaveTextContent("");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  // No loop: the error stays until the user retries.
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(2, 1));
  await userEvent.setup().click(button(S.retry));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(2, 1)));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
});

test("too_many_tables_message", async () => {
  // The cap is the backend's, checked before it reads the columns: its message is shown as it is.
  const message = "schema big has 2001 tables; diagrams show up to 2000";
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "invalid", message });
  render(<DiagramTab workspace={ws()} tab={{ ...TAB, schema: "big" }} />);
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(button(S.retry)).toBeInTheDocument();
  expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "big");
});

test("a name of any length in an error is text, cut with the whole of it in the tooltip", async () => {
  const name = `<img src=x onerror=alert(1)>${"n".repeat(MAX_MESSAGE_CHARS * 2)}`;
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "notFound", message: `schema ${name} not found` });
  render(<DiagramTab workspace={ws()} tab={{ ...TAB, schema: name }} />);
  const alert = await screen.findByRole("alert");
  // A text node: no element comes out of a name.
  expect(alert.children).toHaveLength(0);
  expect(document.querySelector("img")).toBeNull();
  expect(alert.textContent).toContain("<img src=x onerror=alert(1)>");
  // Bounded in the page, clamped on screen, read whole (what is kept of it) in its tooltip.
  expect(Array.from(alert.textContent ?? "")).toHaveLength(MAX_MESSAGE_CHARS + 1);
  expect(alert.className).toContain("line-clamp-3");
  expect(alert.getAttribute(TIP_ATTR)).toBe(alert.textContent);
  expect(alert.hasAttribute(TIP_OVERFLOW_ATTR)).toBe(true);
});

test("a restored tab on a connection without diagrams says so and asks the backend nothing", async () => {
  // The flag removed (the capability is off), another driver, a workspace that never connected.
  const without: Partial<Workspace>[] = [
    { capabilities: { ...DIAGRAMS, diagrams: false } },
    { dialect: null, kind: "mongoDb", capabilities: documentCapabilities },
    { dialect: null, kind: "redis", capabilities: keyValueCapabilities },
    { capabilities: undefined },
  ];
  for (const over of without) {
    const view = render(<DiagramTab workspace={ws(over)} tab={TAB} />);
    expect(screen.getByText(S.unavailable)).toBeInTheDocument();
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
    // A reload request reads nothing either.
    act(() => useChrome.getState().requestReload("d1"));
    await act(async () => {});
    view.unmount();
  }
  expect(backendCalls()).toBe(0);
});

test("a workspace that is not connected shows nothing of its own and asks the backend nothing", async () => {
  for (const s of ["disconnected", "connecting"] as const) {
    const view = render(<DiagramTab workspace={ws({ id: "restored:1", status: s })} tab={TAB} />);
    expect(view.container).toBeEmptyDOMElement();
    act(() => useChrome.getState().requestReload("d1"));
    await act(async () => {});
    view.unmount();
  }
  expect(backendCalls()).toBe(0);
});

test("the capability going away gives the read up; coming back reads again", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValueOnce(read.promise);
  const view = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  view.rerender(<DiagramTab workspace={ws({ capabilities: { ...DIAGRAMS, diagrams: false } })} tab={TAB} />);
  expect(screen.getByText(S.unavailable)).toBeInTheDocument();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  view.rerender(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 5)));
});

test("the toolbar's reload request reads the tab again; the Reload button shows its key in the focused pane only", async () => {
  const view = render(
    <PaneContext.Provider value={{ focused: true }}>
      <DiagramTab workspace={ws()} tab={TAB} />
    </PaneContext.Provider>,
  );
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 5)));
  expect(button(S.reload).getAttribute(TIP_KEY_ATTR)).toBe("Ctrl+R");
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(1, 0));
  act(() => useChrome.getState().requestReload("d1"));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(1, 0)));
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  // Another tab's request is not this one's.
  act(() => useChrome.getState().requestReload("other"));
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  view.rerender(
    <PaneContext.Provider value={{ focused: false }}>
      <DiagramTab workspace={ws()} tab={TAB} />
    </PaneContext.Provider>,
  );
  expect(button(S.reload).hasAttribute(TIP_KEY_ATTR)).toBe(false);
  expect(button(S.reload).hasAttribute(TIP_ATTR)).toBe(false);
  // Its own button still acts on its own tab.
  await userEvent.setup().click(button(S.reload));
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(3));
});
