import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { EnvTag, KillAction, KillStatement, ProcessInfo, SafeMode } from "../../lib/types";
import { expectModalFocus } from "../../test/modalFocus";
import { KillConfirmDialog } from "./KillConfirmDialog";

const S = strings.processes.kill;

const proc = (id: number, over: Partial<ProcessInfo> = {}): ProcessInfo => ({
  id,
  started: 1_765_200_000_000_000 + id,
  user: "app",
  host: "10.0.0.5:51000",
  database: "shop",
  application: "psql",
  state: "active",
  wait: null,
  seconds: 1,
  transactionSeconds: null,
  query: "SELECT 1",
  idle: false,
  running: true,
  background: false,
  ...over,
});

/** What the dialog is given: the action, the frozen targets and the backend's statement for each. */
interface Asked {
  action: KillAction;
  targets: ProcessInfo[];
  statements: KillStatement[];
}

const request = (action: KillAction, ...ids: number[]): Asked => ({
  action,
  targets: ids.map((id) => proc(id)),
  statements: ids.map((id) => ({
    id,
    sql: action === "query" ? `SELECT pg_cancel_backend(${id})` : `SELECT pg_terminate_backend(${id})`,
    background: false,
  })),
});

function setup(req: Asked, env: { envTag?: EnvTag; mode?: SafeMode } = {}) {
  const onConfirm = vi.fn();
  const onCancel = vi.fn();
  render(
    <KillConfirmDialog
      {...req}
      connectionName="Shop DB"
      envTag={env.envTag ?? "local"}
      mode={env.mode ?? "off"}
      onConfirm={onConfirm}
      onCancel={onCancel}
    />,
  );
  return { onConfirm, onCancel };
}

test("shows_statements_and_consequence", () => {
  setup(request("query", 11, 15));
  const dialog = screen.getByRole("dialog", { name: S.title.query(2) });
  expect(dialog).toHaveAttribute("aria-modal", "true");
  expect(dialog).toHaveAccessibleDescription(S.consequence.query(2));
  expect(dialog).toHaveTextContent(S.on("Shop DB"));
  // The backend's statements, as given, one per target, each with who the target is.
  const items = within(dialog).getAllByRole("listitem");
  expect(items).toHaveLength(2);
  expect(within(items[0]).getByText("SELECT pg_cancel_backend(11)").tagName).toBe("PRE");
  expect(within(items[1]).getByText("SELECT pg_cancel_backend(15)").tagName).toBe("PRE");
  expect(items[0]).toHaveTextContent(S.target(11, "app", "10.0.0.5:51000", "shop"));
});

test("each statement goes with its own target, found by id, and a server process is flagged", () => {
  const req = request("connection", 11, 15);
  // The backend's order does not decide the pairing: its ids do.
  req.statements = [
    { id: 15, sql: "SELECT pg_terminate_backend(15)", background: true },
    { id: 11, sql: "SELECT pg_terminate_backend(11)", background: false },
  ];
  setup(req);
  const items = within(screen.getByRole("dialog")).getAllByRole("listitem");
  expect(items[0]).toHaveTextContent(S.target(11, "app", "10.0.0.5:51000", "shop"));
  expect(within(items[0]).getByText("SELECT pg_terminate_backend(11)")).toBeInTheDocument();
  expect(within(items[0]).queryByText(S.backgroundTarget)).toBeNull();
  expect(within(items[1]).getByText("SELECT pg_terminate_backend(15)")).toBeInTheDocument();
  expect(within(items[1]).getByText(S.backgroundTarget)).toBeInTheDocument();
});

test("the two actions read differently: title, consequence and the destructive button", () => {
  setup(request("connection", 11));
  const dialog = screen.getByRole("dialog", { name: S.title.connection(1) });
  expect(dialog).toHaveAccessibleDescription(S.consequence.connection(1));
  expect(S.title.connection(1)).not.toBe(S.title.query(1));
  expect(S.consequence.connection(1)).toMatch(/rolled back/);
  expect(S.consequence.query(1)).toMatch(/stays connected/);
  const kill = within(dialog).getByRole("button", { name: S.confirm.connection(1) });
  // A destructive fill, readable in both themes.
  expect(kill.className).toContain("bg-danger-strong");
  expect(kill.className).toContain("text-danger-contrast");
  expect(within(dialog).queryByRole("button", { name: S.confirm.query(1) })).toBeNull();
});

test("protected_mode_shows_the_banner", () => {
  const mode = strings.safety.bannerMode(strings.safety.bannerModeConfirmWrites);
  setup(request("connection", 11), { envTag: "prod", mode: "confirmWrites" });
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveTextContent(S.on("Shop DB"));
  expect(within(dialog).getByText(strings.statusPill.tags.prod)).toBeInTheDocument();
  expect(within(dialog).getByText(mode)).toBeInTheDocument();
  expect(within(dialog).getByText("SELECT pg_terminate_backend(11)")).toBeInTheDocument();
});

test("without safe mode the confirmation is still shown, with the connection and its tag, without the mode line", () => {
  setup(request("query", 11), { envTag: "staging", mode: "off" });
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveTextContent(S.on("Shop DB"));
  expect(within(dialog).getByText(strings.statusPill.tags.staging)).toBeInTheDocument();
  expect(dialog).not.toHaveTextContent(strings.safety.bannerMode(""));
});

test("escape_and_cancel_do_nothing_else", async () => {
  const { onConfirm, onCancel } = setup(request("connection", 11));
  await userEvent.keyboard("{Escape}");
  expect(onCancel).toHaveBeenCalledTimes(1);
  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  expect(onCancel).toHaveBeenCalledTimes(2);
  // Wherever the focus is; a held Escape acts once.
  act(() => (document.activeElement as HTMLElement).blur());
  fireEvent.keyDown(document.body, { key: "Escape" });
  fireEvent.keyDown(document.body, { key: "Escape", repeat: true });
  expect(onCancel).toHaveBeenCalledTimes(3);
  expect(onConfirm).not.toHaveBeenCalled();
});

test("Cancel is the default: Enter and Space right after opening kill nothing", async () => {
  const { onConfirm, onCancel } = setup(request("connection", 11));
  expect(screen.getByRole("button", { name: S.cancel })).toHaveFocus();
  await userEvent.keyboard("{Enter}");
  await userEvent.keyboard(" ");
  expect(onCancel).toHaveBeenCalledTimes(2);
  expect(onConfirm).not.toHaveBeenCalled();
});

test("a held Enter (the press that opened the dialog, repeating) presses neither button", () => {
  const { onConfirm, onCancel } = setup(request("connection", 11));
  const cancel = screen.getByRole("button", { name: S.cancel });
  const kill = screen.getByRole("button", { name: S.confirm.connection(1) });
  // A repeat is refused before the browser turns it into a click.
  expect(fireEvent.keyDown(cancel, { key: "Enter", repeat: true })).toBe(false);
  act(() => kill.focus());
  expect(fireEvent.keyDown(kill, { key: "Enter", repeat: true })).toBe(false);
  expect(fireEvent.keyDown(kill, { key: "Enter" })).toBe(true);
  expect(onConfirm).not.toHaveBeenCalled();
  expect(onCancel).not.toHaveBeenCalled();
});

test("a double click or a repeated Enter confirms once; the button then says why it is off", async () => {
  const { onConfirm } = setup(request("connection", 11, 15));
  const kill = screen.getByRole("button", { name: S.confirm.connection(2) });
  expect(kill).not.toHaveAttribute("aria-disabled");
  await userEvent.dblClick(kill);
  expect(onConfirm).toHaveBeenCalledTimes(1);
  expect(kill).toHaveAttribute("aria-disabled", "true");
  expect(kill).toHaveAttribute(TIP_ATTR, S.alreadySent);
  act(() => kill.focus());
  await userEvent.keyboard("{Enter}{Enter}");
  await userEvent.keyboard(" ");
  expect(onConfirm).toHaveBeenCalledTimes(1);
});

test("two clicks in the same tick confirm once", () => {
  const { onConfirm } = setup(request("query", 11));
  const kill = screen.getByRole("button", { name: S.confirm.query(1) });
  act(() => {
    kill.click();
    kill.click();
  });
  expect(onConfirm).toHaveBeenCalledTimes(1);
});

test("server text in the target line is drawn as text", () => {
  const req = request("query", 11);
  req.targets[0] = proc(11, { user: "<img src=x onerror=alert(1)>", database: "<b>shop</b>" });
  setup(req);
  const dialog = screen.getByRole("dialog");
  expect(dialog.querySelector("img, b")).toBeNull();
  expect(dialog).toHaveTextContent("<img src=x onerror=alert(1)>");
});

test("modal focus: Tab stays inside and closing gives the focus back to the opener", async () => {
  await expectModalFocus(
    <KillConfirmDialog
      {...request("connection", 11)}
      connectionName="Shop DB"
      envTag="prod"
      mode="confirmWrites"
      onConfirm={vi.fn()}
      onCancel={vi.fn()}
    />,
  );
});
