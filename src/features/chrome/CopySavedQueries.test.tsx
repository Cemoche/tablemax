import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { CopySavedQueries } from "./CopySavedQueries";
import { RootErrorBoundary } from "./RootErrorBoundary";

vi.mock("../../lib/ipc");
vi.mock("../../lib/reloadWindow", () => ({
  reloadWindow: vi.fn(() => new Promise<void>(() => {})),
  reloadWindowWithoutSession: vi.fn(() => new Promise<void>(() => {})),
}));

const S = strings.sessionQueriesCopy;
const SAVED = JSON.stringify({
  version: 1,
  activeWorkspaceIndex: 0,
  workspaces: [{ connectionId: "c1", tabs: [{ kind: "query", title: "Q1", sql: "select 'draft'" }, { kind: "diagram", schema: "public" }] }],
});
let written: string[];

beforeEach(() => {
  written = [];
  Object.defineProperty(navigator, "clipboard", { value: { writeText: vi.fn(async (t: string) => void written.push(t)) }, configurable: true });
});
afterEach(cleanup);

const click = () => userEvent.click(screen.getByRole("button", { name: S.copy }));

test("copy_saved_queries_puts_the_query_text_on_the_clipboard_and_restores_nothing", async () => {
  vi.mocked(ipc.sessionLoad).mockResolvedValue(SAVED);
  render(<CopySavedQueries />);
  await click();
  expect(written).toEqual(["-- Q1\nselect 'draft'"]);
  expect(await screen.findByRole("status")).toHaveTextContent(S.copied(1, false));
  expect(ipc.sessionLoad).toHaveBeenCalledTimes(1);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
});

test("copy_saved_queries_unparsable_session_is_a_message_not_a_crash", async () => {
  vi.mocked(ipc.sessionLoad).mockResolvedValue('{"workspaces":[{"tabs":[{"kind":"query","title":"A","sql":"select 1"},{"kind":"que');
  render(<CopySavedQueries />);
  await click();
  expect(written).toEqual(["-- A\nselect 1"]);
  expect(await screen.findByRole("status")).toHaveTextContent(S.copied(1, true));

  vi.mocked(ipc.sessionLoad).mockResolvedValue("garbage");
  await click();
  expect(await screen.findByText(S.none)).toBeInTheDocument();

  vi.mocked(ipc.sessionLoad).mockRejectedValue(new Error("io"));
  await click();
  expect(await screen.findByText(S.failed)).toBeInTheDocument();
  expect(ipc.sessionSave).not.toHaveBeenCalled();
});

test("the_recovery_screen_offers_the_action", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  vi.mocked(ipc.sessionLoad).mockResolvedValue(SAVED);
  function Boom(): never {
    throw new Error("x");
  }
  render(
    <RootErrorBoundary>
      <Boom />
    </RootErrorBoundary>,
  );
  await click();
  expect(written).toEqual(["-- Q1\nselect 'draft'"]);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
});
