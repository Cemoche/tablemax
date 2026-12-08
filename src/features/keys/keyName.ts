/**
 * The name of a key as text, for the clipboard. A key reaches the interface in the escaped
 * form of `driver/redis/key.rs` (`\\` for a backslash, `\xHH` for a control byte or a byte
 * that is not UTF-8): that is not the name. The key `a\b` travels as `a\\b`.
 */

const encoder = new TextEncoder();
// Fatal: bytes that are not UTF-8 throw. The byte order mark is a character of the name.
const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
/** A backslash and, when it starts an escape, the rest of it (`\\`, or `\x` and two hex digits). */
const ESCAPE = /\\(?:\\|x([0-9a-fA-F]{2}))?/g;

/**
 * The bytes of an escaped key (mirror of `unescape` in key.rs); null when a backslash
 * starts no escape (`\q`, `\x4`, one at the end).
 */
export function unescapeKey(escaped: string): Uint8Array | null {
  if (!escaped.includes("\\")) return encoder.encode(escaped);
  // A UTF-16 unit gives at most 3 bytes; an escape gives 1.
  const out = new Uint8Array(escaped.length * 3);
  let size = 0;
  let from = 0;
  for (const match of escaped.matchAll(ESCAPE)) {
    if (match[0].length === 1) return null;
    size += encoder.encodeInto(escaped.slice(from, match.index), out.subarray(size)).written;
    out[size++] = match[1] === undefined ? 0x5c : Number.parseInt(match[1], 16);
    from = match.index + match[0].length;
  }
  size += encoder.encodeInto(escaped.slice(from), out.subarray(size)).written;
  return out.slice(0, size);
}

/**
 * What "Copy Key Name" puts on the clipboard for the key `escaped`: the name itself when its
 * bytes are UTF-8 text without a NUL (`exact`), else the escaped form. A clipboard holds
 * text: bytes that are not UTF-8 cannot go on it as they are, and a NUL cuts the text short
 * in many programs, so those names are copied the way the tree shows them.
 */
export function keyClipboardText(escaped: string): { text: string; exact: boolean } {
  const bytes = unescapeKey(escaped);
  if (bytes) {
    try {
      const text = decoder.decode(bytes);
      if (!text.includes("\0")) return { text, exact: true };
    } catch {
      // Not UTF-8: the escaped form below.
    }
  }
  return { text: escaped, exact: false };
}
