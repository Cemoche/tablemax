/**
 * The generic layout check of the suite (#590), run inside the page (`page.evaluate`).
 * Self-contained for the same reason as `fakeBackend.ts`: Playwright sends its source.
 *
 * For every visible interactive element of the active layer (the topmost modal dialog when
 * one is open, else the whole page) it reports:
 * - `small`: narrower than 24 px or lower than 16 px; a text field or select narrower than
 *   80 px (#589's fields were 18 px). A native checkbox or radio is measured with its label,
 *   which is its click target.
 * - `clipped`: cut by the viewport or by an ancestor that hides its overflow and does not
 *   scroll (what a scrolling ancestor hides can be scrolled to).
 * - `covered`: `document.elementFromPoint` at its visible centre is another element, not
 *   the control or one of its descendants.
 * - `overlap`: two in-flow controls of one row (same parent) overlap.
 * - `overflow`: it sticks out of its form or dialog.
 * - `pane`: it sticks out of its workspace pane (`[data-pane]`, #636). The pane's tab content
 *   scrolls, so the generic clipping rule takes what it hides for something one can scroll to:
 *   this rule compares the control's box with the pane's own box instead, unless the control
 *   lives in a scrolling area of its own inside the pane (a list, the grid).
 * and, for text that must be read whole (#636):
 * - `cut`: an element marked `data-whole` (the PROD tag of the status pill) is not wholly
 *   shown: its text overflows its box, or the viewport, an ancestor or an ancestor's rounded
 *   corner cuts its box (no tolerance), or it is hidden while its parent shows. With
 *   `data-whole="or-none"` (one shortcut hint of a line that drops what does not fit) it may
 *   also be wholly hidden, never shown in part.
 * and, once for the page, `page-scroll`: a horizontal scrollbar on the document.
 *
 * Each finding names the element (tag, id, accessible name), its box and, when it is
 * covered, what covers it.
 */

export interface LayoutFinding {
  rule: "small" | "clipped" | "covered" | "overlap" | "overflow" | "pane" | "cut" | "page-scroll";
  element: string;
  detail: string;
}

export interface LayoutReport {
  /** How many controls were checked: a screen that did not render checks none. */
  checked: number;
  findings: LayoutFinding[];
}

export function checkLayout(): LayoutReport {
  const SELECTOR = [
    "input:not([type=hidden])",
    "select",
    "textarea",
    "button",
    "a[href]",
    '[role="button"]',
    '[role="link"]',
    '[role="tab"]',
    '[role="checkbox"]',
    '[role="radio"]',
    '[role="switch"]',
    '[role="combobox"]',
    '[role="option"]',
    '[role="menuitem"]',
    '[role="treeitem"]',
    '[role="slider"]',
    '[role="spinbutton"]',
    '[role="textbox"]',
  ].join(",");
  const TEXT_TYPES = new Set(["text", "search", "url", "email", "tel", "password", "number", ""]);
  const MIN_W = 24;
  const MIN_H = 16;
  const MIN_FIELD_W = 80;
  const TOL = 1;

  const findings: LayoutFinding[] = [];
  const r1 = (n: number) => Math.round(n * 10) / 10;
  const box = (r: DOMRect) => `[x ${r1(r.left)}, y ${r1(r.top)}, ${r1(r.width)} × ${r1(r.height)}]`;

  const nameOf = (el: Element): string => {
    const aria = el.getAttribute("aria-label");
    if (aria) return aria;
    const by = el.getAttribute("aria-labelledby");
    if (by) {
      const t = by
        .split(/\s+/)
        .map((i) => document.getElementById(i)?.textContent ?? "")
        .join(" ")
        .trim();
      if (t) return t;
    }
    if (el.id) {
      const l = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
      if (l?.textContent?.trim()) return l.textContent.trim();
    }
    const wrap = el.closest("label");
    if (wrap?.textContent?.trim()) return wrap.textContent.trim();
    const ph = el.getAttribute("placeholder");
    if (ph) return ph;
    return (el.textContent ?? "").replace(/\s+/g, " ").trim();
  };
  const describe = (el: Element): string => {
    const tag = el.tagName.toLowerCase();
    const type = el.getAttribute("type");
    const role = el.getAttribute("role");
    let name = nameOf(el);
    if (name.length > 60) name = `${name.slice(0, 57)}…`;
    return `<${tag}${type ? ` type=${type}` : ""}${role ? ` role=${role}` : ""}${el.id ? ` #${el.id}` : ""}> "${name}"`;
  };

  /** Rendered and meant to be seen: not hidden, transparent or visually hidden (sr-only). */
  const shown = (el: Element): boolean => {
    const rects = el.getClientRects();
    if (rects.length === 0) return false;
    if (el.closest("[inert]")) return false;
    for (let e: Element | null = el; e; e = e.parentElement) {
      const cs = getComputedStyle(e);
      if (cs.visibility === "hidden" || cs.visibility === "collapse") return false;
      if (Number(cs.opacity) === 0) return false;
      if (cs.clipPath === "inset(50%)" || cs.clip === "rect(0px, 0px, 0px, 0px)") return false;
    }
    const r = el.getBoundingClientRect();
    // A visually hidden element (sr-only: 1 × 1 px, clipped): not a control anybody sees.
    if (r.width <= 1 && r.height <= 1) return false;
    return true;
  };

  // The active layer: inside a modal everything else is inert to the user.
  const modals = Array.from(
    document.querySelectorAll<HTMLElement>('dialog[open], [role="dialog"], [role="alertdialog"]'),
  ).filter((d) => d.getClientRects().length > 0 && (d.matches("dialog:modal") || d.getAttribute("aria-modal") === "true"));
  const layer: Element = modals.length > 0 ? modals[modals.length - 1] : document.body;

  const controls = Array.from(layer.querySelectorAll(SELECTOR)).filter(shown);
  const vw = document.documentElement.clientWidth;
  const vh = document.documentElement.clientHeight;

  const scrolls = (e: Element, axis: "x" | "y") => {
    const cs = getComputedStyle(e);
    const o = axis === "x" ? cs.overflowX : cs.overflowY;
    return o === "auto" || o === "scroll";
  };
  const clips = (e: Element) => {
    const cs = getComputedStyle(e);
    return cs.overflowX !== "visible" || cs.overflowY !== "visible";
  };

  /** The click target of a control: a native checkbox / radio with its label. */
  const targetRect = (el: Element): DOMRect => {
    const r = el.getBoundingClientRect();
    if (el instanceof HTMLInputElement && (el.type === "checkbox" || el.type === "radio")) {
      const label = el.closest("label") ?? (el.id ? document.querySelector(`label[for="${CSS.escape(el.id)}"]`) : null);
      if (label) {
        const l = label.getBoundingClientRect();
        const left = Math.min(r.left, l.left);
        const top = Math.min(r.top, l.top);
        return new DOMRect(left, top, Math.max(r.right, l.right) - left, Math.max(r.bottom, l.bottom) - top);
      }
    }
    return r;
  };

  for (const el of controls) {
    const r = el.getBoundingClientRect();
    const who = describe(el);

    // Size
    const t = targetRect(el);
    const isField =
      (el instanceof HTMLInputElement && TEXT_TYPES.has(el.type)) ||
      el instanceof HTMLSelectElement ||
      el instanceof HTMLTextAreaElement;
    const minW = isField ? MIN_FIELD_W : MIN_W;
    if (t.width + TOL < minW || t.height + TOL < MIN_H) {
      findings.push({ rule: "small", element: who, detail: `${box(t)}, needs ≥ ${minW} × ${MIN_H}` });
    }

    // Clipping: the part of the box left by the viewport and every clipping ancestor.
    let vis = { l: r.left, t: r.top, r: r.right, b: r.bottom };
    let scrolledAway = false;
    let clipper: string | null = null;
    const cut = (l: number, tp: number, rt: number, bt: number, by: string, canScrollX: boolean, canScrollY: boolean) => {
      const n = { l: Math.max(vis.l, l), t: Math.max(vis.t, tp), r: Math.min(vis.r, rt), b: Math.min(vis.b, bt) };
      const cutX = n.l > vis.l + TOL || n.r < vis.r - TOL;
      const cutY = n.t > vis.t + TOL || n.b < vis.b - TOL;
      if ((cutX && !canScrollX) || (cutY && !canScrollY)) clipper ??= by;
      else if (cutX || cutY) scrolledAway = true;
      vis = n;
    };
    for (let a = el.parentElement; a && a !== document.documentElement; a = a.parentElement) {
      if (!clips(a)) continue;
      const ar = a.getBoundingClientRect();
      const l = ar.left + a.clientLeft;
      const tp = ar.top + a.clientTop;
      cut(
        l,
        tp,
        l + a.clientWidth,
        tp + a.clientHeight,
        describe(a).replace(/ ".*"$/, ""),
        scrolls(a, "x") && a.scrollWidth > a.clientWidth,
        scrolls(a, "y") && a.scrollHeight > a.clientHeight,
      );
    }
    cut(0, 0, vw, vh, "the viewport", false, false);
    if (clipper) {
      findings.push({ rule: "clipped", element: who, detail: `${box(r)} cut by ${clipper}` });
    }

    // Covered: what is drawn at the centre of its visible part.
    if (!scrolledAway && !clipper && vis.r > vis.l && vis.b > vis.t) {
      const cx = (vis.l + vis.r) / 2;
      const cy = (vis.t + vis.b) / 2;
      const hit = document.elementFromPoint(cx, cy);
      const ok =
        hit !== null &&
        (hit === el ||
          el.contains(hit) ||
          // Its own label (a checkbox drawn by its label), or a control nested in this one.
          (hit instanceof HTMLLabelElement && hit.control === el) ||
          (hit.contains(el) && hit.closest("label") !== null));
      if (!ok) {
        findings.push({
          rule: "covered",
          element: who,
          detail: `${box(r)}: at its centre (${r1(cx)}, ${r1(cy)}) is ${hit ? describe(hit) : "nothing"}${
            hit ? ` ${box(hit.getBoundingClientRect())}` : ""
          }`,
        });
      }
    }

    // Overflow of its form or dialog (the padding box).
    const container = el.parentElement?.closest('form, dialog, [role="dialog"], [role="alertdialog"]');
    if (container) {
      const cr = container.getBoundingClientRect();
      const left = cr.left + container.clientLeft;
      const right = left + container.clientWidth;
      if (r.left < left - TOL || r.right > right + TOL) {
        findings.push({
          rule: "overflow",
          element: who,
          detail: `${box(r)} past its ${describe(container).replace(/ ".*"$/, "")} (inner x ${r1(left)}–${r1(right)})`,
        });
      }
    }
  }

  // Out of its workspace pane, through the clipping of the pane's scrolling tab content.
  for (const el of controls) {
    const pane = el.closest("[data-pane]");
    if (!pane) continue;
    let ownScroller = false;
    for (let a = el.parentElement; a && a !== pane; a = a.parentElement) {
      if (a.hasAttribute("data-tab-content")) break;
      if (scrolls(a, "x") || scrolls(a, "y")) {
        ownScroller = true;
        break;
      }
    }
    if (ownScroller) continue;
    const r = el.getBoundingClientRect();
    const p = pane.getBoundingClientRect();
    if (r.left < p.left - TOL || r.right > p.right + TOL || r.top < p.top - TOL || r.bottom > p.bottom + TOL) {
      findings.push({
        rule: "pane",
        element: describe(el),
        detail: `${box(r)} out of its pane ${box(p)}`,
      });
    }
  }

  // Text that must be read whole. A strict one (`data-whole=""`) has no tolerance (a 1 px cut
  // is its border gone; 0.01 px absorbs float noise only) and must be seen at all: hidden
  // through display, visibility, opacity or a visually hidden style while its parent shows
  // is a finding. A clipping ancestor's rounded corners clip too (the pill is rounded-full).
  const radiusOf = (v: string) => parseFloat(v) || 0;
  /** Is the point inside the padding box of `a` with its inner rounded corners? */
  const insideRounded = (a: Element, x: number, y: number, tol: number): boolean => {
    const cs = getComputedStyle(a);
    const ar = a.getBoundingClientRect();
    const L = ar.left + a.clientLeft;
    const T = ar.top + a.clientTop;
    const W = a.clientWidth;
    const H = a.clientHeight;
    let tl = radiusOf(cs.borderTopLeftRadius);
    let tr = radiusOf(cs.borderTopRightRadius);
    let br = radiusOf(cs.borderBottomRightRadius);
    let bl = radiusOf(cs.borderBottomLeftRadius);
    // CSS scales all radii down together when they do not fit (rounded-full: 9999px).
    const ow = ar.width;
    const oh = ar.height;
    const f = Math.min(1, ow / (tl + tr || 1), ow / (bl + br || 1), oh / (tl + bl || 1), oh / (tr + br || 1));
    const bw = a.clientLeft;
    const bt = a.clientTop;
    [tl, tr, br, bl] = [tl, tr, br, bl].map((r) => Math.max(0, r * f - Math.max(bw, bt)));
    const corner = (cx: number, cy: number, r: number, inX: boolean, inY: boolean) =>
      !(inX && inY) || Math.hypot(x - cx, y - cy) <= r + tol;
    return (
      corner(L + tl, T + tl, tl, x < L + tl, y < T + tl) &&
      corner(L + W - tr, T + tr, tr, x > L + W - tr, y < T + tr) &&
      corner(L + W - br, T + H - br, br, x > L + W - br, y > T + H - br) &&
      corner(L + bl, T + H - bl, bl, x < L + bl, y > T + H - bl)
    );
  };
  for (const el of Array.from(layer.querySelectorAll<HTMLElement>("[data-whole]"))) {
    const orNone = el.getAttribute("data-whole") === "or-none";
    const who = `<${el.tagName.toLowerCase()}> "${(el.textContent ?? "").replace(/\s+/g, " ").trim()}"`;
    if (el.getClientRects().length === 0) {
      // Not rendered: a finding for a strict one whose parent is on screen.
      if (!orNone && el.parentElement && el.parentElement.getClientRects().length > 0)
        findings.push({ rule: "cut", element: who, detail: "hidden (not rendered)" });
      continue;
    }
    if (!shown(el)) {
      if (!orNone) findings.push({ rule: "cut", element: who, detail: "hidden (invisible, transparent or visually hidden)" });
      continue;
    }
    const tol = orNone ? TOL : 0.01;
    const r = el.getBoundingClientRect();
    let vis = { l: r.left, t: r.top, r: r.right, b: r.bottom };
    const keep = (l: number, tp: number, rt: number, bt: number) => {
      vis = { l: Math.max(vis.l, l), t: Math.max(vis.t, tp), r: Math.min(vis.r, rt), b: Math.min(vis.b, bt) };
    };
    const clippers: Element[] = [];
    for (let a = el.parentElement; a && a !== document.documentElement; a = a.parentElement) {
      if (!clips(a)) continue;
      clippers.push(a);
      const ar = a.getBoundingClientRect();
      const l = ar.left + a.clientLeft;
      const tp = ar.top + a.clientTop;
      keep(l, tp, l + a.clientWidth, tp + a.clientHeight);
    }
    keep(0, 0, vw, vh);
    const none = vis.r - vis.l <= tol || vis.b - vis.t <= tol;
    const whole = vis.l <= r.left + tol && vis.r >= r.right - tol && vis.t <= r.top + tol && vis.b >= r.bottom - tol;
    const cornerCut = clippers.find(
      (a) =>
        !insideRounded(a, r.left, r.top, tol) ||
        !insideRounded(a, r.right, r.top, tol) ||
        !insideRounded(a, r.right, r.bottom, tol) ||
        !insideRounded(a, r.left, r.bottom, tol),
    );
    const textFits = el.scrollWidth <= el.clientWidth + (orNone ? TOL : 0);
    if (none && orNone) continue;
    if (none) findings.push({ rule: "cut", element: who, detail: `${box(r)} hidden` });
    else if (!whole) findings.push({ rule: "cut", element: who, detail: `${box(r)} shown only in part: x ${r1(vis.l)}–${r1(vis.r)}, y ${r1(vis.t)}–${r1(vis.b)}` });
    else if (cornerCut) findings.push({ rule: "cut", element: who, detail: `${box(r)} cut by the rounded corner of ${describe(cornerCut).replace(/ ".*"$/, "")}` });
    else if (!textFits) findings.push({ rule: "cut", element: who, detail: `${box(r)}: its text needs ${el.scrollWidth} px` });
  }

  // Overlap of in-flow siblings (same parent): absolute overlays (a clear button inside a
  // field) overlap on purpose.
  const inFlow = (el: Element) => {
    const p = getComputedStyle(el).position;
    return p !== "absolute" && p !== "fixed";
  };
  const byParent = new Map<Element, Element[]>();
  for (const el of controls) {
    if (!el.parentElement || !inFlow(el)) continue;
    const list = byParent.get(el.parentElement) ?? [];
    list.push(el);
    byParent.set(el.parentElement, list);
  }
  for (const list of byParent.values()) {
    for (let i = 0; i < list.length; i++) {
      for (let j = i + 1; j < list.length; j++) {
        const a = list[i].getBoundingClientRect();
        const b = list[j].getBoundingClientRect();
        const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
        const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
        if (ox > TOL && oy > TOL) {
          findings.push({
            rule: "overlap",
            element: describe(list[i]),
            detail: `${box(a)} overlaps ${describe(list[j])} ${box(b)} by ${r1(ox)} × ${r1(oy)}`,
          });
        }
      }
    }
  }

  const doc = document.scrollingElement ?? document.documentElement;
  if (doc.scrollWidth > doc.clientWidth + TOL) {
    findings.push({
      rule: "page-scroll",
      element: "<html>",
      detail: `the page scrolls sideways: ${doc.scrollWidth} px of content in ${doc.clientWidth} px`,
    });
  }
  return { checked: controls.length, findings };
}
