import { expect, test } from "vitest";
import type { DiagramTheme } from "./diagramTheme";
import { MAX_LABEL_CHARS } from "./draw";
import { buildScene, type Scene } from "./scene";
import { exportFrame, svgAttr, svgText, toSvg } from "./svg";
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
    const end = svg.indexOf("?>");
    if (end < 0 || end > 256) return "declaration";
    if (!/^[A-Za-z0-9\s="'.\-_]*$/.test(svg.slice(5, end))) return "declaration characters";
    at = end + 2;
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
        /^(xmlns|xml:space|width|height|viewBox|x|y|fill|stroke|stroke-width|stroke-dasharray|stroke-opacity|fill-opacity|d|font-family|font-size|font-weight|text-anchor|dominant-baseline|direction)$/,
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
