import { expect, test, type Page } from "@playwright/test";
import process from "node:process";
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
  return { page, problems };
}

const settle = (page: Page) =>
  page.evaluate(
    () => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))),
  );

/**
 * A defect the suite found on `main` and that has its own issue: its findings are left out
 * of the screen's test and checked by a `test.fixme` of their own (screens.spec.ts, `KNOWN`).
 */
export interface Known {
  /** Matches the finding line: `[<size>] <rule>: <element> <detail>`. */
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
