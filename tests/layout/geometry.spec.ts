/**
 * The geometry check itself (#636), on small fixed pages: what the `cut` and `pane` rules must
 * report and what they must let through. No app, no fake backend.
 */
import { expect, test, type Page } from "@playwright/test";
import { checkLayout } from "./geometry";

const findings = async (page: Page, body: string) => {
  await page.setViewportSize({ width: 600, height: 300 });
  await page.setContent(`<!doctype html><html><body style="margin:0;font:14px sans-serif">${body}</body></html>`);
  const report = await page.evaluate(checkLayout);
  return report.findings.map((f) => `${f.rule}: ${f.element} ${f.detail}`);
};

/** A 34 px rounded-full pill that clips, with a tag inside it. */
const pill = (tagStyle: string, pillStyle = "") =>
  `<div style="position:absolute;left:100px;top:20px;width:200px;height:34px;border-radius:9999px;overflow:hidden;display:flex;align-items:center;${pillStyle}">` +
  `<span data-whole="" style="display:inline-block;padding:0 6px;border:1px solid;${tagStyle}">PROD</span></div>`;

test("a whole tag in its pill: no finding", async ({ page }) => {
  expect(await findings(page, pill("margin-left:16px"))).toEqual([]);
});

test("a hidden strict tag is a finding, whatever hides it", async ({ page }) => {
  for (const hide of ["display:none", "visibility:hidden", "opacity:0"]) {
    const found = await findings(page, pill(hide));
    expect(found, hide).toHaveLength(1);
    expect(found[0], hide).toMatch(/^cut: <span> "PROD" hidden/);
  }
  // Visually hidden (sr-only) too.
  const srOnly = "position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip-path:inset(50%);border:0";
  expect(await findings(page, pill(srOnly))).toHaveLength(1);
  // Hidden through an ancestor's opacity.
  expect(await findings(page, pill("margin-left:16px", "opacity:0"))).toHaveLength(1);
});

test("a strict tag cut by one pixel is a finding (no tolerance)", async ({ page }) => {
  const found = await findings(page, pill("margin-left:-1px"));
  expect(found).toHaveLength(1);
  expect(found[0]).toMatch(/^cut: <span> "PROD" .* shown only in part/);
});

test("a strict tag inside the pill's box but under its rounded corner is a finding", async ({ page }) => {
  const found = await findings(page, pill("margin-left:1px"));
  expect(found).toHaveLength(1);
  expect(found[0]).toMatch(/cut by the rounded corner/);
});

test("or-none: wholly hidden passes, shown in part fails", async ({ page }) => {
  const line = (first: string) =>
    `<p style="display:flex;flex-wrap:wrap;height:16px;width:120px;overflow:hidden;margin:0;line-height:16px">${first}` +
    `<span data-whole="or-none" style="white-space:pre;flex-shrink:0">Show: Ctrl+F</span>` +
    `<span data-whole="or-none" style="white-space:pre;flex-shrink:0;margin-left:12px">Hide: Esc</span></p>`;
  // Without a spacer the first hint, wider than the line... here it fits: the second one wraps away.
  expect(await findings(page, line(""))).toEqual([]);
  // A first hint wider than its line stays on it and is cut.
  const narrow = (first: string) => line(first).replace("width:120px", "width:40px");
  expect((await findings(page, narrow(""))).filter((f) => f.startsWith("cut"))).toHaveLength(1);
  // An empty first item (gap taken back) lets it wrap away: hidden whole.
  expect(await findings(page, narrow('<span style="width:0;height:16px;flex-shrink:0"></span>'))).toEqual([]);
  // Hidden by display: fine for or-none.
  expect(await findings(page, line("").replaceAll("flex-shrink:0", "display:none"))).toEqual([]);
});

test("pane: a control out of its pane's box is a finding, one in its own scroller is not", async ({ page }) => {
  const pane = (inner: string) =>
    `<div data-pane="0" style="position:absolute;left:0;top:0;width:100px;height:200px;display:flex;flex-direction:column">` +
    `<div data-tab-content="" style="flex:1;overflow:auto">${inner}</div></div>`;
  const out = await findings(page, pane('<div style="display:flex"><button style="flex-shrink:0;width:160px">Structure</button></div>'));
  expect(out.filter((f) => f.startsWith("pane"))).toHaveLength(1);
  const scrolled = await findings(
    page,
    pane('<div style="overflow:auto;width:100px"><div style="display:flex"><button style="flex-shrink:0;width:160px">Cell</button></div></div>'),
  );
  expect(scrolled.filter((f) => f.startsWith("pane"))).toEqual([]);
});
