import { expect, test, type Page } from "@playwright/test";
import process from "node:process";
import { readFileSync } from "node:fs";
import { installFakeBackend, type FakeScenario } from "./fakeBackend";
import { checkLayout, type LayoutReport } from "./geometry";

/** Window sizes (CSS px at 100 %) every screen is checked at. */
export const WINDOWS: readonly [number, number][] = [
  [1280, 800],
  [1024, 700],
  [800, 600],
];

/**
 * The smallest and largest interface size (`INTERFACE_SCALE_PERCENTS`, 90–130 %). The app
 * applies it as the webview's native zoom, which lays the page out in a viewport of
 * window / zoom CSS pixels: that viewport is what the suite sets.
 */
export const SCALES: readonly number[] = [0.9, 1.3];

/** A fixed clock for any screen that shows a time. */
const NOW = new Date("2026-01-15T10:00:00Z");

/**
 * The one font of the test page (Inter, SIL OFL 1.1, see `fonts/README.md`): the layout does
 * not depend on the fonts of the machine that runs the suite. The app takes its UI font from
 * `--font-ui`; its monospace font (JetBrains Mono) is bundled by the app itself.
 */
export const FONT_FILE = "Inter-latin-variable.woff2";
export const FONT_FAMILY = "Layout Pinned Inter";
const FONT_CSS = `@font-face{font-family:"${FONT_FAMILY}";font-weight:100 900;font-style:normal;src:url(data:font/woff2;base64,${readFileSync(
  new URL(`./fonts/${FONT_FILE}`, import.meta.url),
).toString("base64")}) format("woff2")}
:root{--font-ui:"${FONT_FAMILY}",sans-serif !important}
html,body,button,input,select,textarea{font-family:"${FONT_FAMILY}",sans-serif}`;

export interface App {
  page: Page;
  /** Page errors and unhandled fake commands seen so far. */
  problems: string[];
}

/** Loads the built app in `page` with the fake backend set up for `scenario`. */
export async function openApp(page: Page, scenario: FakeScenario = {}): Promise<App> {
  const problems: string[] = [];
  page.on("pageerror", (e) => problems.push(`page error: ${e.message}`));
  page.on("console", (m) => {
    if (m.type() === "warning" && m.text().startsWith("[layout fake]")) problems.push(m.text());
  });
  await page.clock.setFixedTime(NOW);
  await page.addInitScript(installFakeBackend, scenario);
  await page.setViewportSize({ width: WINDOWS[0][0], height: WINDOWS[0][1] });
  await page.goto("/");
  await expect(page.locator("#root > *").first()).toBeVisible();
  await page.addStyleTag({ content: FONT_CSS });
  await page.evaluate((family) => document.fonts.load(`400 14px "${family}"`), FONT_FAMILY);
  return { page, problems };
}

const settle = (page: Page) =>
  page.evaluate(async () => {
    await document.fonts.ready;
    await new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done())));
  });

/**
 * A defect the suite found on `main` and that has its own issue: its findings are left out
 * of the screen's test and checked by a test of their own that expects them to be still
 * there (screens.spec.ts, `KNOWN`).
 */
export interface Known {
  /** Matches the finding line `[<size>] <rule>: <element> <detail>`; starts with the size(s). */
  match: RegExp;
  /** The issue that tracks it. */
  issue: string;
}

/** Every finding of the screen on display, at every window size × interface size. */
export async function layoutFindings(app: App): Promise<string[]> {
  const { page } = app;
  const all: string[] = [];
  for (const scale of SCALES) {
    for (const [w, h] of WINDOWS) {
      await page.setViewportSize({ width: Math.round(w / scale), height: Math.round(h / scale) });
      await settle(page);
      const report: LayoutReport = await page.evaluate(checkLayout);
      const at = `${w}×${h} @${Math.round(scale * 100)}%`;
      // LAYOUT_SHOTS=<dir>: a screenshot of every size, for a pull request's before / after.
      if (process.env.LAYOUT_SHOTS) {
        const name = `${test.info().title}-${w}x${h}-${Math.round(scale * 100)}`.replace(/[^\w.-]+/g, "-");
        await page.screenshot({ path: `${process.env.LAYOUT_SHOTS}/${name}.png` });
      }
      if (report.checked === 0) all.push(`[${at}] no visible control on this screen: did it open?`);
      for (const f of report.findings) all.push(`[${at}] ${f.rule}: ${f.element} ${f.detail}`);
      if (process.env.LAYOUT_DEBUG) console.log(`${at}: ${report.checked} controls`);
    }
  }
  await page.setViewportSize({ width: WINDOWS[0][0], height: WINDOWS[0][1] });
  expect(app.problems, "the fake backend served this screen without errors").toEqual([]);
  return all;
}

/**
 * Fails with every finding of the screen on display (window size × interface size), each
 * prefixed by the size it was seen at, except those of a `known` defect.
 */
export async function expectCleanLayout(app: App, known: readonly Known[] = []): Promise<void> {
  const all = await layoutFindings(app);
  const left = all.filter((f) => !known.some((k) => k.match.test(f)));
  for (const k of known) {
    const n = all.filter((f) => k.match.test(f)).length;
    if (n > 0) test.info().annotations.push({ type: "known layout defect", description: `${n} × ${k.match} (${k.issue})` });
  }
  expect(left.length, `layout findings (${left.length}):\n${left.join("\n")}\n`).toBe(0);
}
