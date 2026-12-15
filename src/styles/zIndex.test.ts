import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join, normalize } from "node:path";
import { expect, test } from "vitest";

// One stacking scale (#425): the named layers of src/index.css (`z-popover`, `z-modal`,
// `z-modal-popover`, `z-confirm`, `z-tooltip`, `z-window-edge`). A raw `z-50`, `z-[100]` or
// inline `zIndex` is refused unless LOCAL (inside a pane, no overlay) or LEGACY says why.
// Read as text, like focusRing.test.ts: class strings in the sources.

function sources(dir: string, ext = /\.(ts|tsx)$/, tests = false): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const path = join(dir, e.name);
    if (e.isDirectory()) return sources(path, ext, tests);
    return ext.test(e.name) && (tests || !/\.test\.(ts|tsx)$/.test(e.name)) ? [path] : [];
  });
}

/** The text without its comments (block comments, and `//` comments at the start of a line or after a space). */
function code(text: string): string {
  return text.replace(/\/\*[\s\S]*?\*\//g, "").replace(/(^|\s)\/\/.*$/gm, "$1");
}

/**
 * A raw z-index utility: `z-10`, `-z-10`, `z-[100]`, `z-(--x)`, `z-auto`, under any variant
 * or important mark, wherever it sits in the text (a nested template literal included), and
 * the arbitrary property `[z-index:5]`. The named layers (`z-modal`...) do not match.
 */
const RAW_Z = /(?<![\w-])(?:-?z-(?:\[[^\]\s]+\]|\(--[\w-]+\)|\d+|auto)|\[z-index:[^\]]+\])(?![\w-])/g;
const INLINE_Z = /zIndex|z-index/;

function rawTokens(text: string): string[] {
  return code(text).match(RAW_Z) ?? [];
}

interface Allowed {
  file: string;
  /** The raw tokens of the file, each as many times as it appears. */
  tokens: string[];
  reason: string;
}

/** Local stacking inside a pane: it never has to be compared with an overlay. */
const LOCAL: Allowed[] = [
  { file: "src/features/boards/BoardGrid.tsx", tokens: ["z-10", "z-20"], reason: "a widget's handle and the dragged widget, inside the board's own context" },
  { file: "src/features/chrome/ResizeEdge.tsx", tokens: ["z-10"], reason: "the grab strip of a sidebar edge, over its neighbours" },
  { file: "src/features/users/PrivilegesPanel.tsx", tokens: ["z-[1]"], reason: "a sticky table header in its scroll pane" },
  { file: "src/features/workspace/SplitSeparator.tsx", tokens: ["z-10"], reason: "the split separator's hit area, over the panes" },
  { file: "src/features/workspace/TabBar.tsx", tokens: ["z-10"], reason: "the tab strip's scroll button over the tabs" },
];

/**
 * Overlays still on a raw number, left as they are to keep the diff small while many pull
 * requests touch these files. Each value equals (or sits next to) a layer of the scale; move
 * the file to the named layer the next time it is edited, then remove its entry.
 */
const LEGACY: Allowed[] = [
  { file: "src/features/chrome/ConnectionPopover.tsx", tokens: ["z-50"], reason: "toolbar popover, = z-modal; to z-popover" },
  { file: "src/features/chrome/SafeModeMenu.tsx", tokens: ["z-50", "z-50"], reason: "toolbar menu, = z-modal; to z-popover" },
  { file: "src/features/documents/ExportDialog.tsx", tokens: ["z-50"], reason: "modal, = z-modal" },
  { file: "src/features/documents/QueryHistory.tsx", tokens: ["z-30"], reason: "page popover under the modals; to z-popover" },
  { file: "src/features/grid/FilterSqlPreview.tsx", tokens: ["z-40"], reason: "page popover, = z-popover" },
  { file: "src/features/grid/PagePopover.tsx", tokens: ["z-30"], reason: "page popover under the modals; to z-popover" },
  { file: "src/features/grid/QuickLook.tsx", tokens: ["z-50"], reason: "modal, = z-modal" },
  { file: "src/features/keys/KeyDeleteDialog.tsx", tokens: ["z-50"], reason: "modal, = z-modal" },
  { file: "src/features/palette/CommandPalette.tsx", tokens: ["z-50"], reason: "modal, = z-modal, last in the document" },
  { file: "src/features/safety/ConfirmRunDialog.tsx", tokens: ["z-50"], reason: "modal, = z-modal" },
  { file: "src/features/settings/SettingsDialog.tsx", tokens: ["z-50"], reason: "modal, = z-modal" },
  { file: "src/features/sidebar/SidebarSearch.tsx", tokens: ["z-50"], reason: "page menu, = z-modal; to z-popover" },
  { file: "src/features/transfer/TransferCenter.tsx", tokens: ["z-50"], reason: "toolbar popover, = z-modal; to z-popover" },
  { file: "src/features/workspace/TabList.tsx", tokens: ["z-40"], reason: "page popover, = z-popover" },
  { file: "src/features/workspace/TabSwitcher.tsx", tokens: ["z-50"], reason: "modal, = z-modal" },
];

const ALLOWED = [...LOCAL, ...LEGACY];
const norm = (f: string) => normalize(f).replace(/\\/g, "/");


test("no raw z-index utility outside the allow-list, and the list is exact", () => {
  const found = new Map<string, string[]>();
  for (const f of sources("src")) {
    const t = rawTokens(readFileSync(f, "utf8"));
    if (t.length) found.set(norm(f), t.sort());
  }
  const expected = new Map(ALLOWED.map((a) => [a.file, [...a.tokens].sort()]));
  expect(Object.fromEntries(found)).toEqual(Object.fromEntries(expected));
});

test("no inline zIndex in the sources", () => {
  const offenders = sources("src").filter((f) => INLINE_Z.test(code(readFileSync(f, "utf8"))));
  expect(offenders).toEqual([]);
});

test("index.html keeps the Glide portal as its only z-index", () => {
  const html = readFileSync("index.html", "utf8");
  expect(html.match(/z-index:\s*\d+/g)).toEqual(["z-index: 9999"]);
});

test("the style sheets have no z-index of their own, nor an @apply of a raw one", () => {
  // The scale's own definitions (`@utility z-modal { z-index: var(--z-modal); }`) are the only ones.
  const definition = /@utility z-[\w-]+ \{ z-index: var\(--z-[\w-]+\); \}/g;
  const offenders = sources("src", /\.css$/).flatMap((f) => {
    const text = code(readFileSync(f, "utf8")).replace(definition, "");
    return INLINE_Z.test(text.replace(/--z-[\w-]+:\s*\d+;/g, "")) || rawTokens(text).length ? [f] : [];
  });
  expect(offenders).toEqual([]);
});

test("the scanner: raw z-index forms are found, named layers and look-alikes are not", () => {
  const found: [string, string[]][] = [
    ['className="z-10"', ["z-10"]],
    ['className="md:hover:z-[100] -z-10"', ["z-[100]", "-z-10"]],
    ["className={`a ${on ? `z-50 b` : ''}`}", ["z-50"]],
    ['className="z-(--my-layer) !z-20 z-auto"', ["z-(--my-layer)", "z-20", "z-auto"]],
    ['className="[z-index:5]"', ["[z-index:5]"]],
    ["@apply flex z-30;", ["z-30"]],
  ];
  for (const [text, tokens] of found) expect(rawTokens(text), text).toEqual(tokens);
  const clean = [
    'className="z-modal z-popover z-modal-popover z-confirm z-toast z-system z-tooltip z-window-edge"',
    'className="size-10 pz-10 data-z-10 order-10"',
    "// a comment about z-50 and -z-10",
    "/* z-[100] */",
    "const dozen = 12;",
  ];
  for (const text of clean) expect(rawTokens(text), text).toEqual([]);
});

test("every allow-list entry names an existing file and a reason", () => {
  for (const a of ALLOWED) {
    expect(existsSync(a.file), a.file).toBe(true);
    expect(a.reason.length).toBeGreaterThan(10);
  }
});

const LAYERS = ["popover", "modal", "modal-popover", "confirm", "toast", "system", "tooltip", "window-edge"];

test("the scale is ordered and each layer has its utility", () => {
  const css = readFileSync("src/index.css", "utf8");
  const v = (n: string) => Number(new RegExp(`--z-${n}:\\s*(\\d+);`).exec(css)?.[1]);
  const order = LAYERS.map(v);
  expect(order.every(Number.isFinite)).toBe(true);
  expect([...order].sort((a, b) => a - b)).toEqual(order);
  expect(new Set(order).size).toBe(order.length);
  for (const n of LAYERS) {
    expect(css).toContain(`@utility z-${n} { z-index: var(--z-${n}); }`);
  }
  // The legacy modals and popovers on raw numbers still match their layer.
  expect(v("modal")).toBe(50);
  expect(v("popover")).toBe(40);
});

test("shared primitives carry their layer", () => {
  const has = (f: string, cls: string) => expect(readFileSync(f, "utf8"), f).toContain(cls);
  has("src/features/workspace/ConfirmDialog.tsx", 'system ? "z-system" : "z-confirm"');
  has("src/features/workspace/CloseConfirm.tsx", "      system\n");
  for (const f of ["HostKeyPrompt", "SecretPrompt", "TlsPrompt"]) has(`src/features/connections/${f}.tsx`, "fixed inset-0 z-confirm");
  has("src/features/sidebar/ContextMenu.tsx", "fixed z-modal-popover");
  has("src/features/grid/GridContextMenu.tsx", "fixed z-modal-popover");
  has("src/features/grid/MenuButton.tsx", "z-popover");
  has("src/features/chrome/TooltipLayer.tsx", "z-tooltip");
  has("src/features/chrome/ResizeHandles.tsx", "z-window-edge");
});
