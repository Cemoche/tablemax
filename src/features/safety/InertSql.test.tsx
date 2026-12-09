import { render } from "@testing-library/react";
import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { InertSql, MAX_MARKED_CHARS } from "./InertSql";

const ch = (code: number) => String.fromCodePoint(code);
const draw = (sql: string) => render(<pre><InertSql sql={sql} /></pre>).container.querySelector("pre") as HTMLElement;

test("plain SQL is one text node, character for character", () => {
  const sql = `ALTER TABLE "t"\n  ADD COLUMN "<b>x</b>" text DEFAULT ' a '`;
  const pre = draw(sql);
  expect(pre.childNodes).toHaveLength(1);
  expect(pre.firstChild?.nodeType).toBe(Node.TEXT_NODE);
  expect(pre.textContent).toBe(sql);
});

test("a hidden character is a marked escape, told apart from the same characters typed in the SQL", () => {
  const hidden = draw(`DROP COLUMN "a${ch(0x200b)}"`);
  const typed = draw('DROP COLUMN "a\\xe2\\x80\\x8b"');
  // The same letters on screen…
  expect(hidden.textContent).toBe(typed.textContent);
  expect(hidden.textContent).not.toContain(ch(0x200b));
  // …but the escape is marked: its own element, not by colour alone, named for a screen reader.
  const marks = hidden.querySelectorAll("[data-hidden-char]");
  expect(marks).toHaveLength(1);
  expect(marks[0]).toHaveTextContent("\\xe2\\x80\\x8b");
  expect(marks[0]).toHaveAttribute("role", "img");
  expect(marks[0]).toHaveAccessibleName(strings.safety.hiddenChar("U+200B"));
  expect(marks[0].className).toMatch(/border-dashed/);
  expect(marks[0].className).toMatch(/font-semibold/);
  expect(typed.querySelector("[data-hidden-char]")).toBeNull();
  expect(typed.childNodes).toHaveLength(1);
});

test("a bidi override reorders nothing: it is not in the document", () => {
  const pre = draw(`DROP TABLE "${ch(0x202e)}sresu"; -- ${ch(0x2066)}x${ch(0x2069)}`);
  expect(pre.textContent).not.toMatch(/[\u202a-\u202e\u2066-\u2069]/);
  expect(pre.querySelectorAll("[data-hidden-char]")).toHaveLength(3);
  // Only text nodes and marked spans: nothing of the statement becomes markup.
  for (const node of pre.childNodes) {
    expect(node.nodeType === Node.TEXT_NODE || (node as Element).matches("span[data-hidden-char]")).toBe(true);
  }
});

test("a statement full of hidden characters stays cheap: the first are marked, all are escaped", () => {
  const pre = draw(ch(0x200b).repeat(MAX_MARKED_CHARS * 50));
  expect(pre.querySelectorAll("[data-hidden-char]")).toHaveLength(MAX_MARKED_CHARS);
  expect(pre.textContent).toBe("\\xe2\\x80\\x8b".repeat(MAX_MARKED_CHARS * 50));
});
