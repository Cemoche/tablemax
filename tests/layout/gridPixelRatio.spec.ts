/**
 * The grid's canvases at an interface size other than 100 % (#853), in a real engine. The
 * interface size is the webview's native zoom, and zoom moves `window.devicePixelRatio`
 * (WebKitGTK: 1.3 at 130 % on a monitor at scale 1). Emulated here as Chromium does it: the
 * device scale factor is the zoom, the viewport is window / zoom CSS pixels.
 *
 * Each canvas of the grid (cells and header overlay) must have a backing store of exactly its
 * CSS size × the ratio, in whole device pixels: drawn at 2× and shrunk to 1.3× by the compositor
 * (Glide rounded the ratio up), its text was resampled and looked pixelated.
 */
import { expect, test, type Page } from "@playwright/test";
import { openApp, SCALES, WINDOWS } from "./harness";

const CONNECTION = {
  id: "c-pg",
  name: "Local PostgreSQL",
  color: "swatch-1",
  envTag: "local",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "postgres",
  database: "app",
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
  safeMode: null,
  mongo: null,
  redis: null,
};

interface CanvasSize {
  which: string;
  width: number;
  height: number;
  cssWidth: number;
  cssHeight: number;
}

/** The backing store and the laid-out CSS size of every canvas of every grid on the page. */
function gridCanvases(page: Page): Promise<CanvasSize[]> {
  return page.evaluate(() => {
    const out: CanvasSize[] = [];
    document.querySelectorAll<HTMLCanvasElement>('canvas[data-testid="data-grid-canvas"]').forEach((cells, i) => {
      const header = cells.nextElementSibling;
      const pairs: [string, Element | null][] = [
        [`grid ${i} cells`, cells],
        [`grid ${i} header`, header],
      ];
      for (const [which, el] of pairs) {
        if (!(el instanceof HTMLCanvasElement)) continue;
        const r = el.getBoundingClientRect();
        out.push({ which, width: el.width, height: el.height, cssWidth: r.width, cssHeight: r.height });
      }
    });
    return out;
  });
}

async function expectExactBackingStores(page: Page, scale: number) {
  // Chromium keeps the scale factor as a 32-bit float: 1.2999999523… for 1.3.
  const dpr = await page.evaluate(() => window.devicePixelRatio);
  expect(dpr).toBeCloseTo(scale, 5);
  await expect.poll(async () => (await gridCanvases(page)).filter((c) => c.width > 0).length).toBeGreaterThanOrEqual(2);
  for (const c of await gridCanvases(page)) {
    // Layout rounds CSS lengths to 1/64 px: a few hundredths of a device pixel at most.
    expect(Math.abs(c.width - c.cssWidth * dpr), `${c.which}: ${c.width} px wide for ${c.cssWidth} CSS px`).toBeLessThan(0.05);
    expect(Math.abs(c.height - c.cssHeight * dpr), `${c.which}: ${c.height} px high for ${c.cssHeight} CSS px`).toBeLessThan(0.05);
    expect(Number.isInteger(c.width) && Number.isInteger(c.height)).toBe(true);
  }
}

const openWorkspace = async (page: Page) => {
  await page.getByRole("option", { name: /Local PostgreSQL/ }).dblclick();
  await expect(page.getByRole("region", { name: "Welcome" })).toBeHidden();
};

for (const scale of SCALES) {
  test.describe(`interface size ${Math.round(scale * 100)} %`, () => {
    test.use({ deviceScaleFactor: scale });

    const open = async (page: Page) => {
      const app = await openApp(page, { connections: [CONNECTION], settings: { interfaceScale: scale } });
      const [w, h] = WINDOWS[0];
      await page.setViewportSize({ width: Math.round(w / scale), height: Math.round(h / scale) });
      await openWorkspace(page);
      return app;
    };

    test("the table grid's canvases are drawn at the exact device pixel ratio (#853)", async ({ page }) => {
      const app = await open(page);
      await page.getByRole("treeitem", { name: "wide_table" }).click();
      await expect(page.getByRole("tab", { name: /wide_table/ })).toBeVisible();
      await expectExactBackingStores(page, scale);
      expect(app.problems).toEqual([]);
    });

    test("the SQL results grid's canvases are drawn at the exact device pixel ratio (#853)", async ({ page }) => {
      const app = await open(page);
      await page.getByRole("button", { name: "New SQL query" }).click();
      await page.locator(".cm-content").first().click();
      await page.keyboard.type("select * from wide_table");
      await page.keyboard.press("ControlOrMeta+Enter");
      await expectExactBackingStores(page, scale);
      expect(app.problems).toEqual([]);
    });
  });
}
