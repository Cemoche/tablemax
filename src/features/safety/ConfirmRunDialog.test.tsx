import { act, render, screen } from "@testing-library/react";
import { useState } from "react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { ConfirmRunDialog } from "./ConfirmRunDialog";

const stmts = ["select 1", "delete from t", "select 2"];

const setup = () => {
  const onRun = vi.fn();
  const onCancel = vi.fn();
  render(
    <ConfirmRunDialog
      connectionName="Shop DB"
      envTag="prod"
      safeMode="confirmWrites"
      statements={stmts}
      flagged={[1]}
      onRun={onRun}
      onCancel={onCancel}
    />,
  );
  return { onRun, onCancel };
};

test("is a modal dialog listing every statement with the flagged ones marked", () => {
  setup();
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveAttribute("aria-modal", "true");
  expect(dialog).toHaveTextContent("Shop DB");
  expect(dialog).toHaveTextContent("PROD");
  const items = screen.getAllByRole("listitem");
  expect(items.map((i) => i.textContent)).toEqual([
    expect.stringContaining("select 1"),
    expect.stringContaining("delete from t"),
    expect.stringContaining("select 2"),
  ]);
  expect(items[1]).toHaveAttribute("data-flagged", "true");
  expect(items[1]).toHaveTextContent(strings.safety.needsConfirmation);
  expect(items[0]).not.toHaveAttribute("data-flagged");
  expect(items[1].className).toContain("warning");
});

test("Cancel has the initial focus and Enter on it runs nothing", async () => {
  const { onRun, onCancel } = setup();
  const cancel = screen.getByRole("button", { name: strings.safety.confirmCancel });
  expect(cancel).toHaveFocus();
  await userEvent.keyboard("{Enter}");
  expect(onCancel).toHaveBeenCalledTimes(1);
  expect(onRun).not.toHaveBeenCalled();
});

test("Escape cancels", async () => {
  const { onRun, onCancel } = setup();
  await userEvent.keyboard("{Escape}");
  expect(onCancel).toHaveBeenCalledTimes(1);
  expect(onRun).not.toHaveBeenCalled();
});

test("Escape cancels even after the focus fell to the body", async () => {
  const { onRun, onCancel } = setup();
  act(() => (document.activeElement as HTMLElement).blur());
  expect(document.body).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(onCancel).toHaveBeenCalledTimes(1);
  expect(onRun).not.toHaveBeenCalled();
});

test("Escape from inside the dialog cancels once and does not reach window listeners", async () => {
  const onWindowKey = vi.fn();
  window.addEventListener("keydown", onWindowKey);
  try {
    const { onCancel } = setup();
    expect(screen.getByRole("button", { name: strings.safety.confirmCancel })).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onWindowKey).not.toHaveBeenCalled();
  } finally {
    window.removeEventListener("keydown", onWindowKey);
  }
});

test("Tab keeps toggling between the two buttons", async () => {
  setup();
  const cancel = screen.getByRole("button", { name: strings.safety.confirmCancel });
  const run = screen.getByRole("button", { name: strings.safety.confirmRun });
  await userEvent.keyboard("{Tab}");
  expect(run).toHaveFocus();
  await userEvent.keyboard("{Tab}");
  expect(cancel).toHaveFocus();
  await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
  expect(run).toHaveFocus();
});

test("after a click on the background (focus on body), Tab and Shift+Tab come back to Cancel, never Run first", async () => {
  render(
    <>
      <button type="button">behind</button>
      <ConfirmRunDialog connectionName="Shop DB" envTag="prod" statements={stmts} flagged={[1]} onRun={vi.fn()} onCancel={vi.fn()} />
    </>,
  );
  const cancel = screen.getByRole("button", { name: strings.safety.confirmCancel });
  const run = screen.getByRole("button", { name: strings.safety.confirmRun });
  await userEvent.click(screen.getByRole("dialog"));
  (document.activeElement as HTMLElement).blur();
  await userEvent.tab();
  expect(cancel).toHaveFocus();
  (document.activeElement as HTMLElement).blur();
  await userEvent.tab({ shift: true });
  expect(cancel).toHaveFocus();
  await userEvent.tab({ shift: true });
  expect(run).toHaveFocus();
});

test("Escape stops cancelling once the dialog is gone", async () => {
  const onCancel = vi.fn();
  const { unmount } = render(
    <ConfirmRunDialog connectionName="Shop DB" envTag="prod" statements={stmts} flagged={[1]} onRun={vi.fn()} onCancel={onCancel} />,
  );
  unmount();
  await userEvent.keyboard("{Escape}");
  expect(onCancel).not.toHaveBeenCalled();
});

test("Run confirms", async () => {
  const { onRun, onCancel } = setup();
  await userEvent.click(screen.getByRole("button", { name: strings.safety.confirmRun }));
  expect(onRun).toHaveBeenCalledTimes(1);
  expect(onCancel).not.toHaveBeenCalled();
});

test("shows the safe mode being enforced", () => {
  setup();
  expect(screen.getByRole("dialog")).toHaveTextContent("Safe mode: confirm writes");
});

test("Cancel gives the focus back to the element that had it before the dialog", async () => {
  function Host() {
    const [open, setOpen] = useState(false);
    return (
      <>
        <textarea aria-label="editor" />
        <button onClick={() => setOpen(true)}>open</button>
        {open && (
          <ConfirmRunDialog
            connectionName="Shop DB"
            envTag="prod"
            statements={stmts}
            flagged={[1]}
            onRun={() => setOpen(false)}
            onCancel={() => setOpen(false)}
          />
        )}
      </>
    );
  }
  render(<Host />);
  const editor = screen.getByRole("textbox", { name: "editor" });
  editor.focus();
  act(() => screen.getByRole("button", { name: "open" }).click());
  expect(screen.getByRole("button", { name: strings.safety.confirmCancel })).toHaveFocus();
  await userEvent.click(screen.getByRole("button", { name: strings.safety.confirmCancel }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(editor).toHaveFocus();
});

test("the title's dot takes the environment tag's colour from the --tag-* tokens (#156)", () => {
  setup();
  const dot = screen.getByRole("heading", { name: strings.safety.dialogTitle }).querySelector("[aria-hidden]");
  expect(dot).toHaveClass("bg-tag-prod-text");
  expect(dot?.className).not.toMatch(/env-/);
});

test("a key held down answers nothing: the repeats of Enter or Space neither run nor cancel", async () => {
  const { fireEvent } = await import("@testing-library/react");
  const { onRun, onCancel } = setup();
  const cancel = screen.getByRole("button", { name: strings.safety.confirmCancel });
  const run = screen.getByRole("button", { name: strings.safety.confirmRun });
  for (const button of [cancel, run]) {
    for (const key of ["Enter", " "]) {
      // Prevented: the button is not activated by this key down.
      expect(fireEvent.keyDown(button, { key, repeat: true })).toBe(false);
    }
  }
  expect(onRun).not.toHaveBeenCalled();
  expect(onCancel).not.toHaveBeenCalled();
  // A new press is an answer; other held keys are not the dialog's business.
  expect(fireEvent.keyDown(run, { key: "Enter" })).toBe(true);
  expect(fireEvent.keyDown(cancel, { key: "ArrowDown", repeat: true })).toBe(true);
  run.focus();
  await userEvent.keyboard("{Enter}");
  expect(onRun).toHaveBeenCalledTimes(1);
});

test("notes about the statements are listed under them; none, no list", () => {
  setup();
  expect(screen.getAllByRole("list")).toHaveLength(1);
  render(
    <ConfirmRunDialog
      connectionName="Shop DB"
      envTag="prod"
      statements={["ALTER TABLE t DROP COLUMN c"]}
      flagged={[0]}
      notes={{ label: "Notes from the database", items: ["This also drops index t_c_idx", "<b>not markup</b>"] }}
      onRun={vi.fn()}
      onCancel={vi.fn()}
    />,
  );
  const notes = screen.getByRole("list", { name: "Notes from the database" });
  expect(Array.from(notes.querySelectorAll("li")).map((li) => li.textContent)).toEqual([
    "This also drops index t_c_idx",
    "<b>not markup</b>",
  ]);
  expect(notes.querySelector("b")).toBeNull();
});

test("Escape answers the topmost question only, and not by its repeats", async () => {
  const { fireEvent } = await import("@testing-library/react");
  const { ConfirmDialog } = await import("../workspace/ConfirmDialog");
  const { onCancel } = setup();
  // A held Escape cancels nothing.
  fireEvent.keyDown(document.body, { key: "Escape", repeat: true });
  expect(onCancel).not.toHaveBeenCalled();
  // Another question opens above (the window's close question): Escape is its own.
  const above = vi.fn();
  const top = render(
    <ConfirmDialog title="Close?" message="m" confirmLabel="Close" cancelLabel="Keep" onConfirm={vi.fn()} onCancel={above} aboveDialogs />,
  );
  await userEvent.keyboard("{Escape}");
  expect(above).toHaveBeenCalledTimes(1);
  expect(onCancel).not.toHaveBeenCalled();
  top.unmount();
  await userEvent.keyboard("{Escape}");
  expect(onCancel).toHaveBeenCalledTimes(1);
});

test("dangerous_lines_are_marked", () => {
  render(
    <ConfirmRunDialog
      connectionName="Cache"
      envTag="local"
      statements={["GET a", "SET a 1", "FLUSHDB"]}
      flagged={[1, 2]}
      dangerous={[2]}
      labels={["Line 4", "Line 5", "Line 9"]}
      note="Only some lines are listed."
      onRun={() => {}}
      onCancel={() => {}}
    />,
  );
  const items = screen.getAllByRole("listitem");
  // The dangerous line says so in words (not by colour alone), the others do not.
  expect(items[2]).toHaveAttribute("data-dangerous", "true");
  expect(items[2]).toHaveTextContent(strings.console.confirm.dangerous);
  expect(items[2]).toHaveTextContent(strings.safety.needsConfirmation);
  expect(items[2].className).toContain("border-danger");
  for (const other of [items[0], items[1]]) {
    expect(other).not.toHaveAttribute("data-dangerous");
    expect(other).not.toHaveTextContent(strings.console.confirm.dangerous);
  }
  expect(items[1]).toHaveAttribute("data-flagged", "true");
  // The console's labels (editor lines) replace "Statement n"; the note is shown.
  expect(items.map((i) => i.querySelector("span")?.textContent)).toEqual(["Line 4", "Line 5", "Line 9"]);
  expect(screen.getByRole("dialog")).toHaveTextContent("Only some lines are listed.");
});

test("without the console's props the dialog is as before", () => {
  setup();
  const items = screen.getAllByRole("listitem");
  expect(items.map((i) => i.querySelector("span")?.textContent)).toEqual([1, 2, 3].map((n) => strings.safety.statementLabel(n)));
  for (const item of items) expect(item).not.toHaveAttribute("data-dangerous");
});

test("a statement with hidden or reordering characters shows them as marked escapes, never raw", () => {
  const rlo = String.fromCharCode(0x202e);
  const zwsp = String.fromCharCode(0x200b);
  const { container } = render(
    <ConfirmRunDialog
      connectionName="Shop DB"
      envTag="prod"
      statements={[`DROP TABLE "${rlo}sresu"`, `select 1 -- pa${zwsp}id`, "select 2"]}
      flagged={[0]}
      onRun={vi.fn()}
      onCancel={vi.fn()}
    />,
  );
  const dialog = screen.getByRole("dialog");
  // Neither character is in the dialog: the decisive question shows nothing reordered or unseen.
  expect(dialog.textContent).not.toContain(rlo);
  expect(dialog.textContent).not.toContain(zwsp);
  const items = Array.from(container.querySelectorAll("li pre")).map((pre) => pre.textContent);
  expect(items).toEqual(['DROP TABLE "\\xe2\\x80\\xaesresu"', "select 1 -- pa\\xe2\\x80\\x8bid", "select 2"]);
  const marks = container.querySelectorAll("[data-hidden-char]");
  expect(marks).toHaveLength(2);
  expect(marks[0]).toHaveAccessibleName(strings.safety.hiddenChar("U+202E"));
  expect(marks[1]).toHaveAccessibleName(strings.safety.hiddenChar("U+200B"));
  // And says so, once.
  expect(screen.getByText(strings.safety.hiddenCharsShown)).toBeInTheDocument();
});

test("plain statements are shown as they are, without the sentence about hidden characters", () => {
  setup();
  expect(screen.queryByText(strings.safety.hiddenCharsShown)).toBeNull();
  expect(document.querySelector("[data-hidden-char]")).toBeNull();
  expect(screen.getByText("delete from t").childNodes).toHaveLength(1);
});

test("is named by its title and described by the intro and the mode line, not the statements (ids unique when stacked)", () => {
  const props = { connectionName: "Shop DB", envTag: "prod" as const, safeMode: "confirmWrites" as const, statements: stmts, flagged: [1], onRun: vi.fn(), onCancel: vi.fn() };
  render(
    <>
      <ConfirmRunDialog {...props} />
      <ConfirmRunDialog {...props} />
    </>,
  );
  const [first, second] = screen.getAllByRole("dialog");
  for (const dialog of [first, second]) {
    expect(dialog).toHaveAccessibleName(strings.safety.dialogTitle);
    const description = dialog.getAttribute("aria-describedby");
    expect(description).toBeTruthy();
    expect(dialog).toHaveAccessibleDescription(expect.stringContaining(strings.safety.dialogIntro("Shop DB", "PROD")));
    expect(dialog).not.toHaveAccessibleDescription(expect.stringContaining("delete from t"));
  }
  expect(first.getAttribute("aria-labelledby")).not.toBe(second.getAttribute("aria-labelledby"));
  expect(first.getAttribute("aria-describedby")).not.toBe(second.getAttribute("aria-describedby"));
});
