import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { LABEL_MAX } from "../keys/keyLabel";
import { MAX_SHOWN_MESSAGE, shownMessage, shownName } from "./shownText";

/** A character by its code point (some are invisible: never typed here). */
const ch = (code: number) => String.fromCodePoint(code);

test("shownMessage cuts a long message, never inside a character, and shows it inert", () => {
  expect(shownMessage("plain")).toBe("plain");
  const long = shownMessage("m".repeat(1 << 20));
  expect(long).toBe("m".repeat(MAX_SHOWN_MESSAGE) + strings.structureEdit.changes.ellipsis);
  // The cut falls in the middle of a surrogate pair: the pair is left out whole.
  const pair = shownMessage("m".repeat(MAX_SHOWN_MESSAGE - 1) + ch(0x1f600) + "tail");
  expect(pair).toBe("m".repeat(MAX_SHOWN_MESSAGE - 1) + strings.structureEdit.changes.ellipsis);
  expect(shownMessage(`column "a${ch(0x202e)}b" is used`)).toBe('column "a\\xe2\\x80\\xaeb" is used');
});

test("shownName is the shared label of an untrusted name", () => {
  expect(shownName("order_lines")).toBe("order_lines");
  expect(shownName(`a${ch(0x200b)}b`)).toBe("a\\xe2\\x80\\x8bb");
  const huge = shownName("n".repeat(1 << 20));
  expect(huge.startsWith("n".repeat(LABEL_MAX))).toBe(true);
  expect(huge.length).toBeLessThan(LABEL_MAX + 100);
  // An escape is never mistaken for the same characters typed in the name: the name's own
  // backslashes are doubled.
  expect(shownName("a ")).toBe("a\\x20");
  expect(shownName("a\\x20")).toBe("a\\\\x20");
  expect(shownName("a\\x20")).not.toBe(shownName("a "));
  expect(shownName(`a${ch(0x200b)}`)).not.toBe(shownName("a\\xe2\\x80\\x8b"));
  expect(shownName("C:\\dir")).toBe("C:\\\\dir");
  // Two long names with the same start still differ.
  expect(shownName(`${"n".repeat(1000)}a`)).not.toBe(shownName(`${"n".repeat(1000)}b`));
});
