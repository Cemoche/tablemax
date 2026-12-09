import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_KEY_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { KeyInfo } from "../../lib/types";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { keyLabel } from "./keyLabel";
import {
  EXPIRY_RELOAD_MAX_MS,
  EXPIRY_RELOAD_MIN_MS,
  KeyHeader,
  expiryReloadFloor,
  formatTtl,
  ttlOf,
} from "./KeyHeader";

const h = strings.keyTab.header;
const T0 = new Date("2026-12-08T10:00:00Z").getTime();

const info = (over: Partial<KeyInfo> = {}): KeyInfo => ({
  key: "user:1",
  kind: "string",
  ttlMs: null,
  length: 2048,
  encoding: "raw",
  memoryBytes: 2104,
  ...over,
});

function mount(over: Partial<KeyInfo> = {}, props: Partial<Parameters<typeof KeyHeader>[0]> = {}) {
  const handlers = { onRefresh: vi.fn(), onDelete: vi.fn(), onExpired: vi.fn() };
  const element = (i: KeyInfo, loadedAt: number) => (
    <KeyHeader name="user:1" info={i} loadedAt={loadedAt} refreshing={false} {...handlers} {...props} />
  );
  const view = render(element(info(over), Date.now()));
  return { ...handlers, ...view, update: (i: KeyInfo, loadedAt: number) => view.rerender(element(i, loadedAt)) };
}

/** The value written next to a label of the header ("TTL", "Size"…); null when the label is absent. */
const fact = (label: string): string | null => {
  const region = screen.getByRole("region", { name: h.label });
  const term = [...region.querySelectorAll("dt")].find((t) => t.textContent === label);
  return term?.nextElementSibling?.textContent ?? null;
};
const advance = (ms: number) => act(() => vi.advanceTimersByTime(ms));

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(T0);
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

test("ttl_counts_down_and_refreshes_at_zero: second by second from the clock, one reload when the time is up", () => {
  const { onExpired } = mount({ ttlMs: 3500 });
  expect(fact(h.ttl)).toBe("4s");
  advance(500);
  expect(fact(h.ttl)).toBe("3s");
  advance(1000);
  expect(fact(h.ttl)).toBe("2s");
  advance(1999);
  expect(fact(h.ttl)).toBe("1s");
  expect(onExpired).not.toHaveBeenCalled();
  advance(1);
  expect(fact(h.ttl)).toBe(h.expired);
  expect(onExpired).toHaveBeenCalledTimes(1);
  // Nothing is left running: no second reload, however long the tab stays open.
  expect(vi.getTimerCount()).toBe(0);
  advance(60_000);
  expect(onExpired).toHaveBeenCalledTimes(1);
});

test("the countdown follows the clock, not the number of ticks (a late timer does not drift)", () => {
  mount({ ttlMs: 90_000 });
  expect(fact(h.ttl)).toBe("1m 30s");
  // The machine slept: the clock moved without a tick.
  vi.setSystemTime(T0 + 61_000);
  advance(1000);
  expect(fact(h.ttl)).toBe("28s");
});

test("no_expiry: null, and PTTL's raw -1, show No expiry and start no timer", () => {
  const { update, onExpired } = mount({ ttlMs: null });
  expect(fact(h.ttl)).toBe(h.noExpiry);
  expect(vi.getTimerCount()).toBe(0);
  update(info({ ttlMs: -1 }), T0);
  expect(fact(h.ttl)).toBe(h.noExpiry);
  // Not a time at all: no countdown from a nonsense value.
  update(info({ ttlMs: Number.NaN }), T0);
  expect(fact(h.ttl)).toBe(h.noExpiry);
  update(info({ ttlMs: -7 }), T0);
  expect(fact(h.ttl)).toBe(h.noExpiry);
  expect(vi.getTimerCount()).toBe(0);
  advance(120_000);
  expect(onExpired).not.toHaveBeenCalled();
});

test("ttl_of reads the wire value: null and -1 no expiry, -2 gone, a time otherwise", () => {
  expect(ttlOf(null)).toEqual({ t: "none" });
  expect(ttlOf(-1)).toEqual({ t: "none" });
  expect(ttlOf(-2)).toEqual({ t: "gone" });
  expect(ttlOf(0)).toEqual({ t: "ms", ms: 0 });
  expect(ttlOf(1500)).toEqual({ t: "ms", ms: 1500 });
  expect(ttlOf(Number.POSITIVE_INFINITY)).toEqual({ t: "none" });
  expect(formatTtl(5)).toBe("5s");
  expect(formatTtl(245)).toBe("4m 05s");
  expect(formatTtl(3 * 3600 + 4 * 60 + 5)).toBe("3h 04m 05s");
  expect(formatTtl(2 * 86400 + 3 * 3600 + 4 * 60 + 5)).toBe("2d 03h 04m 05s");
});

test("no_timer_left_after_unmount: a closed tab's countdown is gone with it", () => {
  const { unmount, onExpired } = mount({ ttlMs: 60_000 });
  expect(vi.getTimerCount()).toBe(1);
  advance(5000);
  // Still one timer, not one more per tick.
  expect(vi.getTimerCount()).toBe(1);
  unmount();
  expect(vi.getTimerCount()).toBe(0);
  advance(120_000);
  expect(onExpired).not.toHaveBeenCalled();
});

test("fresh info restarts the countdown with one timer; an expired key is asked about once a second at most", () => {
  const { update, onExpired } = mount({ ttlMs: 10_000 });
  advance(4000);
  expect(fact(h.ttl)).toBe("6s");
  // A Refresh came back: EXPIRE moved the deadline.
  update(info({ ttlMs: 120_000 }), Date.now());
  expect(fact(h.ttl)).toBe("2m 00s");
  expect(vi.getTimerCount()).toBe(1);
  // The server still reports the key with no time left: no reload before the floor.
  update(info({ ttlMs: 0 }), Date.now());
  expect(fact(h.ttl)).toBe(h.expired);
  advance(EXPIRY_RELOAD_MIN_MS - 1);
  expect(onExpired).not.toHaveBeenCalled();
  advance(1);
  expect(onExpired).toHaveBeenCalledTimes(1);
  expect(vi.getTimerCount()).toBe(0);
});

test("memory_hidden_when_absent, and so are a size and an encoding the server did not give", () => {
  const { update } = mount();
  expect(fact(h.memory)).toBe("2.1 KiB");
  expect(fact(h.size)).toBe("2 KiB");
  expect(fact(h.encoding)).toBe("raw");
  update(info({ memoryBytes: null, encoding: null, length: null }), T0);
  expect(fact(h.memory)).toBeNull();
  expect(fact(h.encoding)).toBeNull();
  expect(fact(h.size)).toBeNull();
  expect(fact(h.type)).toBe("string");
});

test("the size of a collection counts elements; the type is the server's word, shown as text", () => {
  const { update, container } = mount({ kind: "hash", length: 1 });
  expect(fact(h.size)).toBe("1 element");
  update(info({ kind: "zset", length: 12345 }), T0);
  expect(fact(h.size)).toBe("12,345 elements");
  update(info({ kind: "<img src=x onerror=alert(1)>", length: null, encoding: "<b>bold</b>" }), T0);
  expect(fact(h.type)).toBe("<img src=x onerror=alert(1)>");
  expect(fact(h.encoding)).toBe("<b>bold</b>");
  expect(container.querySelector("img, b, a")).toBeNull();
  // A type as long as a novel stays a few characters in the page.
  update(info({ kind: "x".repeat(5000) }), T0);
  expect(fact(h.type)?.length).toBeLessThan(320);
});

test("the key name is the escaped form as is, cut by the layout with a tooltip, and Copy takes it whole", async () => {
  vi.useRealTimers();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const name = "sess\\x00\\xff:<b>é</b> https://example.com/\\\\x41";
  const { container } = mount({}, { name });
  const heading = screen.getByRole("heading", { level: 2 });
  expect(heading).toHaveTextContent(name, { normalizeWhitespace: false });
  // Text only: no markup, no link made out of the name.
  expect(container.querySelector("b, a")).toBeNull();
  expect(heading).toHaveClass("truncate");
  expect(heading.getAttribute(TIP_ATTR)).toBe(name);
  expect(heading.hasAttribute(TIP_OVERFLOW_ATTR)).toBe(true);
  // Bytes that are not text (a NUL, 0xff): the clipboard gets the escaped form, and a line says so.
  fireEvent.click(screen.getByRole("button", { name: h.copyName }));
  expect(writeText).toHaveBeenCalledWith(name);
  expect(await screen.findByText(strings.keySidebar.copiedEscaped)).toHaveAttribute("role", "status");
});

test("Copy puts the name itself on the clipboard when its bytes are text (a\\b travels as a\\\\b)", async () => {
  vi.useRealTimers();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  mount({}, { name: "shop\\\\cart:caf\u00e9" });
  expect(screen.getByRole("heading", { level: 2 }).textContent).toBe("shop\\\\cart:caf\u00e9");
  fireEvent.click(screen.getByRole("button", { name: h.copyName }));
  expect(writeText).toHaveBeenCalledWith("shop\\cart:caf\u00e9");
  expect(await screen.findByText(h.copied)).toHaveAttribute("role", "status");
});

test("a name of megabytes is shown by its label (start, length, fingerprint); Copy still takes every byte", async () => {
  vi.useRealTimers();
  const writeText = vi.fn().mockRejectedValue(new Error("denied"));
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const name = "k:" + "\\xff".repeat(500_000);
  mount({}, { name });
  const heading = screen.getByRole("heading", { level: 2 });
  const shown = heading.textContent ?? "";
  expect(shown).toBe(keyLabel(name));
  expect(shown.length).toBeLessThan(320);
  // Cut between two escapes, then the length and a mark of the whole name.
  expect(shown).toMatch(/^k:(\\xff)+… \(2,000,002 characters, #[0-9a-f]{16}\)$/);
  expect(heading.getAttribute(TIP_ATTR)).toBe(shown);
  fireEvent.click(screen.getByRole("button", { name: h.copyName }));
  expect(writeText).toHaveBeenCalledWith(name);
  expect(await screen.findByText(h.copyFailed)).toBeInTheDocument();
});

test("Refresh names the live tab.reload shortcut; while a reload runs it is off, with the reason", () => {
  const { onRefresh, onDelete, rerender } = mount();
  const refresh = screen.getByRole("button", { name: strings.keyTab.refresh });
  expect(refresh.getAttribute(TIP_ATTR)).toBe(strings.keyTab.refresh);
  expect(refresh.getAttribute(TIP_KEY_ATTR)).toBe("Alt+R");
  fireEvent.click(refresh);
  expect(onRefresh).toHaveBeenCalledTimes(1);
  rerender(
    <KeyHeader name="user:1" info={info()} loadedAt={T0} refreshing onRefresh={onRefresh} onDelete={onDelete} onExpired={vi.fn()} />,
  );
  const off = screen.getByRole("button", { name: strings.keyTab.refresh });
  expect(off).toHaveAttribute("aria-disabled", "true");
  expect(off.getAttribute(TIP_ATTR)).toBe(strings.keyTab.refreshing);
  fireEvent.click(off);
  expect(onRefresh).toHaveBeenCalledTimes(1);
  // Delete… only opens the confirmation.
  fireEvent.click(screen.getByRole("button", { name: h.delete }));
  expect(onDelete).toHaveBeenCalledTimes(1);
  // A rebound shortcut shows at once.
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "tab.reload": "Mod+Shift+L" } } }));
  expect(screen.getByRole("button", { name: strings.keyTab.refresh }).getAttribute(TIP_KEY_ATTR)).toBe("Ctrl+Shift+L");
});

test("the countdown is not a live region: a screen reader is not told every second", () => {
  mount({ ttlMs: 30_000 });
  const region = screen.getByRole("region", { name: h.label });
  const live = [...region.querySelectorAll("[role=status], [role=alert], [aria-live]")];
  expect(live.every((el) => !el.textContent?.includes("30s"))).toBe(true);
  advance(1000);
  expect(fact(h.ttl)).toBe("29s");
});

test("expiry_floor: the reload at the end of a TTL waits for the floor it is given (1, 2, 4… up to 60 s)", () => {
  expect([0, 1, 2, 3, 5, 6, 7, 50].map(expiryReloadFloor)).toEqual([1000, 2000, 4000, 8000, 32_000, 60_000, 60_000, 60_000]);
  expect(expiryReloadFloor(1e9)).toBe(EXPIRY_RELOAD_MAX_MS);
  // A key renewed again and again with a short TTL: nothing before the floor, once at it.
  const { onExpired } = mount({ ttlMs: 400 }, { expiryFloorMs: 8000 });
  expect(fact(h.ttl)).toBe("1s");
  advance(400);
  expect(fact(h.ttl)).toBe(h.expired);
  advance(7599);
  expect(onExpired).not.toHaveBeenCalled();
  advance(1);
  expect(onExpired).toHaveBeenCalledTimes(1);
  expect(vi.getTimerCount()).toBe(0);
  // A long TTL is not delayed by a floor shorter than it.
  const long = mount({ ttlMs: 10_000 }, { expiryFloorMs: 2000 });
  advance(9999);
  expect(long.onExpired).not.toHaveBeenCalled();
  advance(1);
  expect(long.onExpired).toHaveBeenCalledTimes(1);
});

test("bidi_and_invisible_characters_are_drawn_as_bytes: a name cannot be reordered or hide a character", () => {
  vi.useRealTimers();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const spoofed = "invoice\u202efdp.exe";
  const first = mount({ kind: "str\u200bing", encoding: "raw\u2066" }, { name: spoofed });
  const heading = screen.getByRole("heading", { level: 2 });
  expect(heading.textContent).toBe("invoice\\xe2\\x80\\xaefdp.exe");
  expect(heading.getAttribute(TIP_ATTR)).toBe("invoice\\xe2\\x80\\xaefdp.exe");
  expect(fact(h.type)).toBe("str\\xe2\\x80\\x8bing");
  expect(fact(h.encoding)).toBe("raw\\xe2\\x81\\xa6");
  expect(first.container.textContent).not.toMatch(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f]/);
  // Copy gives the key itself, not its drawing.
  fireEvent.click(screen.getByRole("button", { name: h.copyName }));
  expect(writeText).toHaveBeenCalledWith(spoofed);
  first.unmount();
  // Keys that differ only by such a character do not read the same.
  const drawn = ["cart:1", "cart\u200b:1", "cart\u2066:1", "cart\u200e:1", "cart\u00a0:1"].map((name) => {
    const view = mount({}, { name });
    const text = screen.getByRole("heading", { level: 2 }).textContent;
    view.unmount();
    return text;
  });
  expect(new Set(drawn).size).toBe(drawn.length);
});
