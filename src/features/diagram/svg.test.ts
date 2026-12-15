/// <reference types="node" />
import { readFileSync } from "node:fs";
import { expect, test, vi } from "vitest";
import type { DiagramTheme } from "./diagramTheme";
import { type DrawContext, MAX_LABEL_CHARS } from "./draw";
import { LINK_CHUNK, TABLE_CHUNK } from "./exportSteps";
import { buildScene, type Scene } from "./scene";
import { ExportTooLargeError, exportFrame, renderSvg, svgAttr, svgText, toSvg } from "./svg";
import type { DiagramEdge, DiagramModel, DiagramNode, Point } from "./types";

// ---- A mirror of the backend's check (`check_svg`, src-tauri/src/transfer/image.rs) ----
// The same allow-list and the same refusals, written again here so that a generator change
// that the backend would refuse fails in this suite first. Keep it in step with image.rs.

const SVG_ELEMENTS = [
  "svg",
  "g",
  "title",
  "desc",
  "rect",
  "path",
  "line",
  "polyline",
  "polygon",
  "circle",
  "ellipse",
  "text",
  "tspan",
];
const SVG_NAMESPACE = "http://www.w3.org/2000/svg";
const PREFIXED_ATTRIBUTES = ["xml:space", "xml:lang"];
const ENTITIES = ["amp;", "lt;", "gt;", "quot;", "apos;"];
const ACTIVE_VALUE_PARTS = [
  "url(",
  "image-set(",
  "image(",
  "cross-fade(",
  "src(",
  "element(",
  "paint(",
  "javascript:",
  "vbscript:",
  "data:",
  "http:",
  "https:",
  "file:",
  "//",
  "@import",
  "expression(",
  "\\",
];
const MAX_SVG_DEPTH = 64;
const isSpace = (c: string | undefined) => c === " " || c === "\t" || c === "\n" || c === "\r";

/**
 * `SvgScan::declaration`: `<?xml …?>` at byte 0, closed within the first 256 bytes; only
 * `version`, `encoding` (UTF-8) and `standalone`, each at most once, each with a quoted value.
 * The index after `?>`, or why it is refused.
 */
function declaration(svg: string): number | string {
  const head = svg.slice(0, 256);
  const end = head.indexOf("?>");
  if (end < 0) return "the XML declaration is not closed";
  const inner = head.slice(5, end);
  if (!/^[A-Za-z0-9 \t\n\r="'.\-_]*$/.test(inner)) return "unexpected characters in the XML declaration";
  const bad = "the XML declaration is malformed";
  const seen: string[] = [];
  let i = 0;
  for (;;) {
    while (isSpace(inner[i])) i++;
    if (i === inner.length) break;
    const name = /^[A-Za-z]*/.exec(inner.slice(i))?.[0] ?? "";
    i += name.length;
    while (isSpace(inner[i])) i++;
    if (inner[i] !== "=") return bad;
    i++;
    while (isSpace(inner[i])) i++;
    const quote = inner[i];
    if (quote !== '"' && quote !== "'") return bad;
    const close = inner.indexOf(quote, i + 1);
    if (close < 0) return bad;
    const value = inner.slice(i + 1, close);
    i = close + 1;
    if (!["version", "encoding", "standalone"].includes(name)) return bad;
    if (seen.includes(name)) return "the XML declaration repeats an attribute";
    seen.push(name);
    if (name === "encoding" && value.toLowerCase() !== "utf-8") return "an encoding other than UTF-8";
  }
  return end + 2;
}

/** Null when the backend would accept `svg`, else why it would refuse it. */
export function checkSvg(svg: string): string | null {
  // UTF-8 is a given for a JS string; the backend's check on bytes < 0x20.
  if (svg.startsWith("\uFEFF")) return "byte order mark";
  for (let i = 0; i < svg.length; i++) {
    const c = svg.charCodeAt(i);
    if (c < 0x20 && c !== 0x09 && c !== 0x0a && c !== 0x0d) return `control character at ${i}`;
  }
  let at = 0;
  const open: string[] = [];
  let root: "before" | "inside" | "after" = "before";
  const entities = (text: string): string | null => {
    for (let i = text.indexOf("&"); i >= 0; i = text.indexOf("&", i + 1)) {
      if (!ENTITIES.some((e) => text.startsWith(e, i + 1))) return `reference at ${i}`;
    }
    return null;
  };
  const name = (): string => {
    const m = /^[A-Za-z_][A-Za-z0-9\-_.:]*/.exec(svg.slice(at, at + 200));
    const n = m ? m[0] : "";
    at += n.length;
    return n;
  };
  const skipSpace = () => {
    let n = 0;
    while (isSpace(svg[at])) {
      at++;
      n++;
    }
    return n;
  };
  if (svg.startsWith("<?xml") && isSpace(svg[5])) {
    const bad = declaration(svg);
    if (typeof bad === "string") return bad;
    at = bad;
  }
  while (at < svg.length) {
    const lt = svg.indexOf("<", at);
    const next = lt < 0 ? svg.length : lt;
    const text = svg.slice(at, next);
    if (root !== "inside") {
      if (/[^ \t\n\r]/.test(text)) return "text outside the root";
    } else {
      const bad = entities(text);
      if (bad) return bad;
    }
    at = next;
    if (at >= svg.length) break;
    const rest = svg.slice(at, at + 4);
    if (rest.startsWith("<!--")) {
      const end = svg.indexOf("-->", at + 4);
      if (end < 0) return "comment not closed";
      const body = svg.slice(at + 4, end);
      if (/[<>]|--/.test(body) || body.endsWith("-")) return "comment";
      at = end + 3;
    } else if (rest.startsWith("<!")) {
      return "declaration or CDATA";
    } else if (rest.startsWith("<?")) {
      return "processing instruction";
    } else if (rest.startsWith("</")) {
      at += 2;
      const n = name();
      skipSpace();
      if (!n || svg[at] !== ">") return "malformed end tag";
      at++;
      if (open.pop() !== n) return `</${n}> does not close the open element`;
      if (open.length === 0) root = "after";
    } else {
      at++;
      const n = name();
      if (!n) return "malformed";
      if (!SVG_ELEMENTS.includes(n)) return `<${n}> is not allowed`;
      if (root === "before" && n !== "svg") return "root is not svg";
      if (root === "before") root = "inside";
      else if (root === "after") return "markup after the root";
      for (;;) {
        const spaced = skipSpace() > 0;
        if (svg[at] === ">") {
          at++;
          open.push(n);
          if (open.length > MAX_SVG_DEPTH) return "too deep";
          break;
        }
        if (svg.startsWith("/>", at)) {
          at += 2;
          if (open.length === 0) root = "after";
          break;
        }
        if (!spaced || at >= svg.length) return "malformed tag";
        const attr = name();
        if (!attr) return "malformed attribute";
        const lower = attr.toLowerCase();
        if (lower.startsWith("on")) return `event attribute ${attr}`;
        if ((attr.includes(":") && !PREFIXED_ATTRIBUTES.includes(attr)) || lower === "href" || lower === "style") {
          return `attribute ${attr}`;
        }
        skipSpace();
        if (svg[at] !== "=") return "malformed attribute";
        at++;
        skipSpace();
        const quote = svg[at];
        if (quote !== '"' && quote !== "'") return "unquoted attribute";
        const end = svg.indexOf(quote, at + 1);
        if (end < 0) return "attribute not closed";
        const value = svg.slice(at + 1, end);
        at = end + 1;
        if (value.includes("<")) return "< in an attribute";
        const bad = entities(value);
        if (bad) return bad;
        if (attr === "xmlns") {
          if (value !== SVG_NAMESPACE) return "namespace";
          continue;
        }
        const compact = value.replace(/[ \t\n\r]/g, "").toLowerCase();
        const part = ACTIVE_VALUE_PARTS.find((p) => compact.includes(p));
        if (part) return `${attr} holds ${part}`;
        if (/["']|&quot;|&apos;/.test(value)) return `${attr} holds a quote`;
      }
    }
  }
  return root === "after" ? null : root === "before" ? "no svg element" : "incomplete";
}

test("the_mirror_refuses_what_the_backend_refuses", () => {
  const ok = `<svg xmlns="${SVG_NAMESPACE}" width="10"><title>a &amp; b</title><rect width="1"/></svg>`;
  expect(checkSvg(ok)).toBeNull();
  expect(checkSvg(`<?xml version="1.0" encoding="UTF-8"?>\n${ok}`)).toBeNull();
  expect(checkSvg(`<?xml version='1.0' encoding='utf-8' standalone='no' ?>${ok}`)).toBeNull();
  // "?>" ending exactly at byte 256 is accepted; one byte later is not (above).
  expect(checkSvg(`<?xml version="1.0"${" ".repeat(254 - 19)}?>${ok}`)).toBeNull();
  const refused = [
    `<svg><script>alert(1)</script></svg>`,
    `<svg><foreignObject/></svg>`,
    `<svg onload="x"></svg>`,
    `<svg><rect style="fill:red"/></svg>`,
    `<svg><rect fill="url(#a)"/></svg>`,
    `<svg><rect font-family="'a'"/></svg>`,
    `<svg><rect xlink:href="x"/></svg>`,
    `<svg><text>&#x3c;</text></svg>`,
    `<svg><text>\u0001</text></svg>`,
    `<svg><text><![CDATA[x]]></text></svg>`,
    `<svg></svg><svg></svg>`,
    `<svg><g></svg>`,
    // The XML declaration, parsed like the backend's.
    `<?xml version="1.0" encoding="latin1"?>${ok}`,
    `<?xml version="1.0" foo="1"?>${ok}`,
    `<?xml version="1.0" version="1.0"?>${ok}`,
    `<?xml version?>${ok}`,
    `<?xml version="1.0"${" ".repeat(250)}?>${ok}`,
  ];
  for (const s of refused) expect(checkSvg(s), s).not.toBeNull();
});

// ---- The generator ----

/** Plain colours and a font with a quoted family, as tokens may hold. */
const THEME: DiagramTheme = {
  bg: "#FFFFFF",
  headerBg: "#F5F5F5",
  bodyBg: "#FAFAFA",
  text: "#1E1E1E",
  text2: "#6B6B6B",
  line: "#595959",
  lineActive: "#0A60FF",
  match: "#FFE08A",
  focus: "#0A60FF",
  focusInner: "#FFFFFF",
  fontName: `600 13px "Inter Variable", system-ui, sans-serif`,
  fontRow: `12px "Inter Variable", system-ui, sans-serif`,
};

function table(id: string, columns: string[] = ["id"], over: Partial<DiagramNode> = {}): DiagramNode {
  return {
    id,
    kind: "table",
    schema: "public",
    name: id,
    rows: columns.map((name) => ({ name, type: "int4", pk: name === "id", fk: name.endsWith("_id"), nullable: false })),
    moreRows: 0,
    ...over,
  };
}

function link(from: string, to: string, over: Partial<DiagramEdge> = {}): DiagramEdge {
  return {
    id: `${from}.${to}`,
    name: `${from}_${to}_fkey`,
    from,
    fromRow: `${to}_id`,
    to,
    toRow: "id",
    columns: [`${to}_id`],
    refColumns: ["id"],
    childOne: false,
    optional: false,
    self: from === to,
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
    ...over,
  };
}

function sceneOf(nodes: DiagramNode[], edges: DiagramEdge[]): Scene {
  const model: DiagramModel = { schema: "public", nodes, edges };
  const positions: Record<string, Point> = {};
  nodes.forEach((n, i) => (positions[n.id] = { x: (i % 5) * 400, y: Math.floor(i / 5) * 300 }));
  return buildScene(model, new Map(), positions);
}

const parse = (svg: string) => new DOMParser().parseFromString(svg, "image/svg+xml");
const texts = (svg: string) => Array.from(parse(svg).querySelectorAll("text")).map((t) => t.textContent ?? "");

test("contains_every_shown_table_and_link", () => {
  const scene = sceneOf(
    [table("users", ["id", "name"]), table("orders", ["id", "users_id"]), table("items", ["id", "orders_id"])],
    [link("orders", "users", { optional: true }), link("items", "orders"), link("items", "items", { fromRow: "id" })],
  );
  const svg = toSvg(scene, THEME, "Diagram: public");
  const all = texts(svg);
  for (const name of ["users", "orders", "items", "users_id", "orders_id", "name"]) expect(all).toContain(name);
  const doc = parse(svg);
  // One curve per link (plus its marks), drawn as paths; the "zero or one" circle as a path too.
  const curves = Array.from(doc.querySelectorAll("path")).filter((p) => / C /.test(p.getAttribute("d") ?? ""));
  expect(curves.length).toBeGreaterThanOrEqual(1);
  const d = curves.map((p) => p.getAttribute("d")).join(" ");
  expect(d.match(/C /g)?.length).toBe(3);
  // Every table's box is there, the whole diagram in the view box (links overhang the boxes).
  const frame = exportFrame(scene);
  expect(doc.documentElement.getAttribute("viewBox")).toBe(`0 0 ${frame.w} ${frame.h}`);
  expect(frame.x).toBeLessThan(scene.bounds.x);
  expect(frame.x + frame.w).toBeGreaterThan(scene.bounds.x + scene.bounds.w + 48);
});

test("escapes_names_and_strips_control_chars", () => {
  const hostile = `a<b>&"c"'\u0001`;
  const scene = sceneOf([table(hostile, ["id", hostile], {})], []);
  const svg = toSvg(scene, THEME, hostile);
  expect(svg).not.toContain("\u0001");
  expect(svg).toContain("a&lt;b&gt;&amp;&quot;c&quot;&apos;\uFFFD");
  expect(parse(svg).querySelector("title")?.textContent).toBe(`a<b>&"c"'\uFFFD`);
  expect(texts(svg)).toContain(`a<b>&"c"'\uFFFD`);
  expect(checkSvg(svg)).toBeNull();
  expect(svgText("x\uFFFEy\uFFFF\ud800z\r\n\t")).toBe("x\uFFFDy\uFFFD\uFFFDz\uFFFD\uFFFD\uFFFD");
});

test("has_no_script_link_or_foreign_object", () => {
  const scene = sceneOf([table("<script>alert(1)</script>", ["javascript:alert(1)"]), table("t")], [
    link("<script>alert(1)</script>", "t", { fromRow: "javascript:alert(1)" }),
  ]);
  const svg = toSvg(scene, THEME, "x");
  const doc = parse(svg);
  expect(doc.querySelector("script, foreignObject, a, use, image, style")).toBeNull();
  for (const el of Array.from(doc.querySelectorAll("*"))) {
    for (const a of Array.from(el.attributes)) {
      expect(a.name).not.toMatch(/^on|href$|^style$/i);
      expect(a.value).not.toMatch(/url\(|@import|javascript:/i);
    }
  }
  expect(svg.toLowerCase()).not.toContain("<script");
  expect(checkSvg(svg)).toBeNull();
});

test("has_a_title_and_the_theme_colours", () => {
  const svg = toSvg(sceneOf([table("a"), table("b", ["id", "a_id"])], [link("b", "a")]), THEME, "Diagram: public");
  const doc = parse(svg);
  const root = doc.documentElement;
  expect(root.namespaceURI).toBe("http://www.w3.org/2000/svg");
  expect(root.firstElementChild?.tagName).toBe("title");
  expect(root.querySelector("title")?.textContent).toBe("Diagram: public");
  for (const c of [THEME.bg, THEME.headerBg, THEME.bodyBg, THEME.text, THEME.text2, THEME.line]) {
    expect(svg).toContain(`"${c}"`);
  }
  // The selection, hover and search colours are not used: the export is neutral.
  expect(svg).not.toContain(THEME.lineActive);
  expect(svg).not.toContain(THEME.match);
  // The font's families without their quotes (a quote is refused in an attribute).
  expect(root.querySelector("g")?.getAttribute("font-family")).toBe("Inter Variable, system-ui, sans-serif");
  expect(svg).toContain(`font-weight="600"`);
  expect(svg).toContain(`font-size="13"`);
  expect(svg).toContain(`font-size="12"`);
});

test("parses_as_xml", () => {
  const scene = sceneOf(
    [table("a", ["id", "b_id"]), table("b"), table("ghost", ["id"], { kind: "missing" })],
    [link("a", "b", { childOne: true }), link("a", "ghost", { optional: true })],
  );
  const doc = parse(toSvg(scene, THEME, "t"));
  expect(doc.querySelector("parsererror")).toBeNull();
  // A table that is not there: a dashed border.
  expect(doc.querySelector("[stroke-dasharray]")).not.toBeNull();
});

test("hostile_names_are_inert_and_accepted_by_the_backend_rules", () => {
  const long = "x".repeat(500);
  const names = [
    "<script>alert(1)</script>",
    `" onload="alert(1)`,
    "' onmouseover='x",
    "]]>",
    "a & b &amp; &#x3c; &lt;",
    "url(http://evil.example/x)",
    "<!-- c -->",
    "<?php ?>",
    "<foreignObject><body/></foreignObject>",
    long,
    "\u202Eevil\u202C", // right-to-left override
    "\u05E9\u05DC\u05D5\u05DD \u05E2\u05D1\u05E8\u05D9\u05EA",
    "\u0645\u0631\u062D\u0628\u0627 \u0628\u0627\u0644\u0639\u0627\u0644\u0645",
    "Z\u0337\u0322\u0359\u0300\u0301\u0302\u0303\u0304\u0305a\u0306\u0307\u0308",
    "tab\there",
    "nul\u0000byte",
    "\uFFFE\uFFFF",
    "\ud83d", // a lone surrogate
    "\\ backslash",
  ];
  const nodes = names.map((n, i) =>
    table(n, ["id", n, `c${i}_id`], {
      // A ghost of another schema whose schema is hostile too.
      ...(i % 3 === 0 ? { kind: "external" as const, schema: n } : {}),
      rows: [
        { name: "id", type: n, pk: true, fk: false, nullable: false },
        { name: n, type: "text", pk: false, fk: true, nullable: true },
      ],
    }),
  );
  const edges = names.slice(1).map((n, i) => link(n, names[i], { fromRow: n, toRow: "id" }));
  const scene = sceneOf(nodes, edges);
  const svg = toSvg(scene, THEME, names.join(" "));
  expect(checkSvg(svg)).toBeNull();
  const doc = parse(svg);
  expect(doc.querySelector("parsererror")).toBeNull();
  // Only the allowed elements; nothing from a name became markup or an attribute.
  for (const el of Array.from(doc.querySelectorAll("*"))) {
    expect(SVG_ELEMENTS).toContain(el.tagName);
    for (const a of Array.from(el.attributes)) {
      expect(a.name).toMatch(
        /^(xmlns|xml:space|width|height|viewBox|x|y|overflow|fill|stroke|stroke-width|stroke-dasharray|stroke-opacity|fill-opacity|d|font-family|font-size|font-weight|text-anchor|dominant-baseline|direction)$/,
      );
      for (const n of names) if (n.length > 3) expect(a.value).not.toContain(n.slice(0, 12));
    }
  }
  // Names are cut like the screen's: none longer than its label.
  const all = texts(svg);
  for (const t of all) expect(Array.from(t).length).toBeLessThanOrEqual(MAX_LABEL_CHARS * 2 + 2);
  expect(all.some((t) => t.startsWith("xxxx"))).toBe(true);
  expect(all.join("")).not.toContain("\u202E");
  // Cut to its box like on screen, as text.
  expect(all.some((t) => t.startsWith("<script>"))).toBe(true);
});

test("attribute_values_from_tokens_are_checked", () => {
  expect(svgAttr("#ABCDEF", "black")).toBe("#ABCDEF");
  expect(svgAttr("rgb(0 0 0 / 50%)", "black")).toBe("rgb(0 0 0 / 50%)");
  for (const bad of ["url(#x)", `#fff" onload="x`, "a\\b", "javascript:x", "a//b", "x<y", "a&b"]) {
    expect(svgAttr(bad, "black")).toBe("black");
  }
  // A theme whose token is hostile still gives an accepted image.
  const svg = toSvg(sceneOf([table("a")], []), { ...THEME, bg: "url(javascript:x)", fontRow: `12px "a\\" b` }, "t");
  expect(checkSvg(svg)).toBeNull();
});

test("empty_scene_is_still_an_image", () => {
  const svg = toSvg(sceneOf([], []), THEME, "t");
  expect(checkSvg(svg)).toBeNull();
  expect(parse(svg).querySelector("parsererror")).toBeNull();
});

// ---- The mirror and the backend share their lists ----

const IMAGE_RS = "src-tauri/src/transfer/image.rs";

/** The string items of a `const NAME: &[&str] = &[ … ];` of image.rs. */
function rustList(source: string, name: string): string[] {
  const m = new RegExp(`const ${name}: &\\[&str\\] = &\\[([\\s\\S]*?)\\];`).exec(source);
  if (!m) throw new Error(`${name} not found in ${IMAGE_RS}`);
  return Array.from(m[1].matchAll(/"((?:[^"\\]|\\.)*)"/g), (x) => x[1].replace(/\\\\/g, "\\"));
}

test("the_mirror_has_the_backend_lists", () => {
  const rs = readFileSync(IMAGE_RS, "utf8");
  expect(rustList(rs, "SVG_ELEMENTS")).toEqual(SVG_ELEMENTS);
  expect(rustList(rs, "PREFIXED_ATTRIBUTES")).toEqual(PREFIXED_ATTRIBUTES);
  expect(rustList(rs, "ENTITIES")).toEqual(ENTITIES);
  expect(rustList(rs, "ACTIVE_VALUE_PARTS")).toEqual(ACTIVE_VALUE_PARTS);
  expect(rs).toContain(`pub const SVG_NAMESPACE: &str = "${SVG_NAMESPACE}";`);
  expect(rs).toContain(`pub const MAX_SVG_DEPTH: usize = ${MAX_SVG_DEPTH};`);
  expect(rs).toContain("const MAX_XML_DECLARATION: usize = 256;");
});

// ---- The drawing uses nothing the SVG context does not handle ----

/** The context, refusing any property or method it does not have (a drift made loud). */
function strict(ctx: DrawContext): DrawContext {
  return new Proxy(ctx, {
    get(target, key) {
      if (typeof key !== "string" || !(key in target)) throw new Error(`the SVG context has no ${String(key)}`);
      return Reflect.get(target, key);
    },
    set(target, key, value) {
      if (typeof key !== "string" || !(key in target)) throw new Error(`the SVG context has no ${String(key)}`);
      return Reflect.set(target, key, value);
    },
  });
}

test("the_drawing_uses_only_what_the_svg_context_has", () => {
  // Every kind of table and link: keys, a ghost of another schema, a missing table with its
  // note, more columns, 1:1, optional (its circle), a self-link.
  const nodes = [
    table("users", ["id", "name", "org_id"], { moreRows: 3 }),
    table("orgs", ["id"], { kind: "external", schema: "other" }),
    table("gone", ["id"], { kind: "missing" }),
  ];
  const scene = buildScene(
    { schema: "public", nodes, edges: [link("users", "orgs", { fromRow: "org_id", optional: true }), link("users", "gone", { childOne: true }), link("users", "users", { fromRow: "id" })] },
    new Map([["gone", { w: 360, h: 48 }]]),
    { users: { x: 0, y: 0 }, orgs: { x: 400, y: 0 }, gone: { x: 0, y: 300 } },
  );
  const wrap = vi.fn(strict);
  const svg = toSvg(scene, THEME, "t", { wrapContext: wrap });
  expect(wrap).toHaveBeenCalledOnce();
  expect(checkSvg(svg)).toBeNull();
  // A gradient is refused, not drawn as something else.
  const gradient = {} as CanvasGradient;
  expect(() =>
    toSvg(scene, THEME, "t", {
      wrapContext: (ctx) => {
        ctx.fillStyle = gradient;
        return ctx;
      },
    }),
  ).toThrow(TypeError);
});

// ---- Made by steps ----

function bigScene(tables: number, links: number): Scene {
  const nodes = Array.from({ length: tables }, (_, i) => table(`t${i}`, ["id", "t0_id"]));
  const edges = Array.from({ length: links }, (_, i) => ({ ...link(`t${(i % (tables - 1)) + 1}`, "t0"), id: `e${i}` }));
  return sceneOf(nodes, edges);
}

test("svg_is_made_by_steps_with_progress_and_the_same_image", async () => {
  const scene = bigScene(250, 2500);
  const progress: [number, number][] = [];
  const frames = vi.fn(() => Promise.resolve());
  const bytes = await renderSvg(scene, THEME, "t", {
    signal: new AbortController().signal,
    onProgress: (done, total) => progress.push([done, total]),
    nextFrame: frames,
  });
  // 3 steps of links (1,000 each at most), then 3 of tables (100 each at most).
  expect(LINK_CHUNK).toBe(1000);
  expect(TABLE_CHUNK).toBe(100);
  expect(progress.map(([d]) => d)).toEqual([1000, 2000, 2500, 2600, 2700, 2750]);
  expect(progress.every(([, t]) => t === 2750)).toBe(true);
  expect(frames).toHaveBeenCalledTimes(5);
  const text = new TextDecoder().decode(bytes);
  expect(text).toBe(toSvg(scene, THEME, "t"));
  expect(checkSvg(text)).toBeNull();
});

test("svg_abort_stops_between_steps", async () => {
  const controller = new AbortController();
  const progress: number[] = [];
  await expect(
    renderSvg(bigScene(250, 0), THEME, "t", {
      signal: controller.signal,
      onProgress: (done) => {
        progress.push(done);
        controller.abort();
      },
      nextFrame: () => Promise.resolve(),
    }),
  ).rejects.toMatchObject({ name: "AbortError" });
  expect(progress).toEqual([100]);
});

test("svg_over_the_limit_is_refused_before_it_is_all_made", async () => {
  const progress: number[] = [];
  const scene = bigScene(300, 0);
  const whole = new TextEncoder().encode(toSvg(scene, THEME, "t")).length;
  await expect(
    renderSvg(scene, THEME, "t", {
      signal: new AbortController().signal,
      onProgress: (done) => progress.push(done),
      nextFrame: () => Promise.resolve(),
      maxBytes: Math.floor(whole / 2),
    }),
  ).rejects.toBeInstanceOf(ExportTooLargeError);
  // Refused at the step that passed the limit: the rest was never made.
  expect(progress.length).toBeLessThan(3);
});

// ---- Texts are clipped to their table, whatever the viewer's font ----

test("every_table_text_sits_in_a_clipping_nested_svg_of_its_box", () => {
  const long = "a_very_long_column_name_".repeat(6);
  const scene = sceneOf([table("orders", ["id", long], { name: long }), table("users")], []);
  const svg = toSvg(scene, THEME, "t");
  expect(checkSvg(svg)).toBeNull();
  const doc = parse(svg);
  const frame = exportFrame(scene);
  const clips = Array.from(doc.querySelectorAll("svg svg"));
  // One clip per table, not one per text; no clipPath (the backend refuses it) and no id.
  expect(clips).toHaveLength(2);
  expect(doc.querySelector("clipPath, [clip-path], [id]")).toBeNull();
  for (const node of scene.nodes) {
    const box = { x: node.rect.x - frame.x, y: node.rect.y - frame.y, w: node.rect.w, h: node.rect.h };
    const clip = clips.find((c) => c.getAttribute("viewBox") === `${box.x} ${box.y} ${box.w} ${box.h}`);
    expect(clip).toBeDefined();
    // The clip is its own viewBox: the texts inside keep the image's coordinates.
    expect(clip?.getAttribute("overflow")).toBe("hidden");
    expect(clip?.getAttribute("x")).toBe(String(box.x));
    expect(clip?.getAttribute("y")).toBe(String(box.y));
    expect(clip?.getAttribute("width")).toBe(String(box.w));
    expect(clip?.getAttribute("height")).toBe(String(box.h));
  }
  const all = Array.from(doc.querySelectorAll("text"));
  expect(all.length).toBeGreaterThan(0);
  for (const t of all) expect(t.closest("svg svg")).not.toBeNull();
});

test("clipped_names_are_still_escaped_and_the_image_is_deterministic", () => {
  const hostile = `<b>&"'‮`.repeat(20);
  const scene = sceneOf([table(hostile, ["id", hostile])], [link(hostile, hostile, { fromRow: "id" })]);
  const a = toSvg(scene, THEME, "t");
  expect(toSvg(scene, THEME, "t")).toBe(a);
  expect(checkSvg(a)).toBeNull();
  expect(a).not.toContain("<b>");
  expect(a).not.toContain("‮");
  expect(parse(a).querySelector("parsererror")).toBeNull();
  expect(parse(a).querySelectorAll("svg svg text").length).toBeGreaterThan(0);
});
