/**
 * The grid's canvases at an interface size other than 100 % (#853), in a real engine. The
 * interface size is the webview's native zoom, and zoom moves `window.devicePixelRatio`
 * (WebKitGTK: 1.3 at 130 % on a monitor at scale 1). Emulated here as Chromium does it: the
 * device scale factor is the zoom, the viewport is window / zoom CSS pixels.
 *
 * Each canvas of the grid (cells and header overlay) must have a backing store of exactly its
 * CSS size × the ratio, in whole device pixels: drawn at 2× and shrunk to 1.3× by the compositor
 * (Glide rounded the ratio up), its text was resampled and looked pixelated. Its last device row
 * and column must be painted (a backing store rounded up is painted only in part there, black
 * on an opaque canvas), and a grid scrolled to a place must look as a fresh draw there (blits
 * copy whole device pixels only).
 */
import { expect, test, type Page } from "@playwright/test";
import { openApp, WINDOWS } from "./harness";

/**
 * Device pixel ratios: the interface size extremes (90 and 130 %), and 125 and 150 %, common display
 * scalings (at interface size 100 %). Chromium keeps 0.9 and 1.3 as 32-bit floats, so there no scroll
 * step is a whole number of device pixels and every frame is a full draw; 1.25 and 1.5 are exact and
 * scroll by copying (blitting).
 */
const RATIOS: readonly number[] = [0.9, 1.25, 1.3, 1.5];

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

/** Mean luminance (0–255) of the last device row / column of each grid canvas and of the one just inside. */
function edgeLuminance(page: Page) {
  return page.evaluate(() => {
    const lum = (d: Uint8ClampedArray) => {
      let sum = 0;
      for (let i = 0; i < d.length; i += 4) sum += 0.2126 * d[i] + 0.7152 * d[i + 1] + 0.0722 * d[i + 2];
      return sum / (d.length / 4);
    };
    const out: { which: string; lastRow: number; innerRow: number; lastCol: number; innerCol: number }[] = [];
    document.querySelectorAll<HTMLCanvasElement>('canvas[data-testid="data-grid-canvas"]').forEach((cells, i) => {
      for (const [which, el] of [
        [`grid ${i} cells`, cells],
        [`grid ${i} header`, cells.nextElementSibling],
      ] as const) {
        if (!(el instanceof HTMLCanvasElement) || el.width < 2 || el.height < 2) continue;
        const ctx = el.getContext("2d");
        if (!ctx) continue;
        const { width: w, height: h } = el;
        out.push({
          which,
          lastRow: lum(ctx.getImageData(0, h - 1, w, 1).data),
          innerRow: lum(ctx.getImageData(0, h - 2, w, 1).data),
          lastCol: lum(ctx.getImageData(w - 1, 0, 1, h).data),
          innerCol: lum(ctx.getImageData(w - 2, 0, 1, h).data),
        });
      }
    });
    return out;
  });
}

/**
 * The darkest mean luminance of the header canvas's last 3 device rows (where the line under the
 * header falls), and the floor it may not go under: the darker of the line's colour (`--grid-sep`
 * over `--grid-head`, as `gridTheme.ts` draws it) and the header background. Any partial coverage
 * of the line lies between the two; a pixel composited over the canvas's black goes under.
 */
function headerLine(page: Page) {
  return page.evaluate(() => {
    const cells = document.querySelector<HTMLCanvasElement>('canvas[data-testid="data-grid-canvas"]');
    const header = cells?.nextElementSibling;
    if (!(header instanceof HTMLCanvasElement)) return null;
    const ctx = header.getContext("2d");
    const probe = document.createElement("canvas").getContext("2d");
    if (!ctx || !probe) return null;
    const lum = (d: Uint8ClampedArray) => {
      let sum = 0;
      for (let i = 0; i < d.length; i += 4) sum += 0.2126 * d[i] + 0.7152 * d[i + 1] + 0.0722 * d[i + 2];
      return sum / (d.length / 4);
    };
    const css = getComputedStyle(document.documentElement);
    const colour = (fill: string[]) => {
      for (const f of fill) {
        probe.fillStyle = f;
        probe.fillRect(0, 0, 1, 1);
      }
      return lum(probe.getImageData(0, 0, 1, 1).data);
    };
    const head = css.getPropertyValue("--grid-head").trim();
    const sep = css.getPropertyValue("--grid-sep").trim();
    const floor = Math.min(colour([head]), colour([head, sep]));
    const rows = [1, 2, 3].map((k) => lum(ctx.getImageData(0, header.height - k, header.width, 1).data));
    return { darkest: Math.min(...rows), floor };
  });
}

/** Keeps the visible pixels of the first grid's cells canvas, or counts those that differ from the kept ones. */
function cellsSnapshot(page: Page, mode: "keep" | "compare") {
  return page.evaluate((m) => {
    const w = window as unknown as { __gridPixels?: Uint8ClampedArray };
    const canvas = document.querySelector<HTMLCanvasElement>('canvas[data-testid="data-grid-canvas"]');
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return { differing: -1, first: "no canvas" };
    // The rows under the header canvas are hidden by it (and Glide leaves them as they are).
    const header = canvas.nextElementSibling;
    const top = header instanceof HTMLCanvasElement ? header.height : 0;
    const now = ctx.getImageData(0, top, canvas.width, canvas.height - top).data;
    if (m === "keep") {
      w.__gridPixels = now;
      return { differing: 0, first: "" };
    }
    const kept = w.__gridPixels;
    if (!kept || kept.length !== now.length) return { differing: -1, first: "size changed" };
    let differing = 0;
    let first = "";
    for (let i = 0; i < now.length; i += 4) {
      const d = Math.max(Math.abs(now[i] - kept[i]), Math.abs(now[i + 1] - kept[i + 1]), Math.abs(now[i + 2] - kept[i + 2]));
      if (d > 3) {
        if (differing === 0) first = `x ${(i / 4) % canvas.width}, y ${top + Math.floor(i / 4 / canvas.width)}`;
        differing++;
      }
    }
    return { differing, first };
  }, mode);
}

/** Two animation frames and a pause for the hover fade: the grid has drawn what it will. */
const settled = async (page: Page) => {
  await page.waitForTimeout(300);
  await page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
};

/** A size change makes the grid redraw its whole canvas, at the same scroll position. */
const redrawAll = async (page: Page) => {
  const viewport = page.viewportSize()!;
  await page.setViewportSize({ width: viewport.width + 1, height: viewport.height });
  await settled(page);
  await page.setViewportSize(viewport);
  await settled(page);
};

const openWorkspace = async (page: Page) => {
  await page.getByRole("option", { name: /Local PostgreSQL/ }).dblclick();
  await expect(page.getByRole("region", { name: "Welcome" })).toBeHidden();
};

for (const scale of RATIOS) {
  test.describe(`device pixel ratio ${scale}`, () => {
    test.use({ deviceScaleFactor: scale });

    const open = async (page: Page) => {
      const app = await openApp(page, { connections: [CONNECTION], settings: { interfaceScale: scale <= 1.3 ? scale : 1 } });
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

    const openTable = async (page: Page) => {
      const app = await open(page);
      await page.getByRole("treeitem", { name: "wide_table" }).click();
      await expect(page.getByRole("tab", { name: /wide_table/ })).toBeVisible();
      await expectExactBackingStores(page, scale);
      return app;
    };

    test("the last device row and column of the grid's canvases are painted, no dark hairline (#853)", async ({ page }) => {
      const app = await openTable(page);
      await settled(page);
      const edges = await edgeLuminance(page);
      expect(edges.length).toBeGreaterThanOrEqual(2);
      for (const e of edges) {
        // Left unpainted, the edge pixel of an opaque canvas is the colour blended with black: a
        // border drawn there is at most a little darker (227 on 245 in the light theme).
        expect(e.lastRow, `${e.which}: last row ${e.lastRow.toFixed(0)} under ${e.innerRow.toFixed(0)}`).toBeGreaterThanOrEqual(0.9 * e.innerRow);
        expect(e.lastCol, `${e.which}: last column ${e.lastCol.toFixed(0)} beside ${e.innerCol.toFixed(0)}`).toBeGreaterThanOrEqual(0.9 * e.innerCol);
      }
      const line = await headerLine(page);
      expect(line, "the header canvas and the theme colours").not.toBeNull();
      expect(line!.darkest, `the line under the header (floor ${line!.floor.toFixed(0)})`).toBeGreaterThanOrEqual(line!.floor - 4);
      expect(app.problems).toEqual([]);
    });

    test("a grid scrolled to a place looks as a fresh draw of that place (#853)", async ({ page }) => {
      const app = await openTable(page);
      // The pointer stays off the grid: no hover redraw in either picture.
      await page.mouse.move(1, 1);
      // A fresh draw once every font the cells use (NULL's italic) has loaded.
      await page.evaluate(() => document.fonts.ready.then(() => undefined));
      await redrawAll(page);
      // Steps each way. 100 and 40 CSS px are whole device pixels at 90, 125 and 130 %: those
      // frames copy (blit) what they can and redraw the rest; 37 px is not, that frame redraws everything.
      for (const [dx, dy] of [[0, 100], [0, 100], [0, 37], [0, 100], [0, 100], [40, 0], [40, 0], [40, 0]]) {
        await page.evaluate(
          ([x, y]) => {
            document.querySelector(".dvn-scroller")?.scrollBy(x, y);
            return new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done())));
          },
          [dx, dy],
        );
      }
      await settled(page);
      await cellsSnapshot(page, "keep");
      await redrawAll(page);
      const diff = await cellsSnapshot(page, "compare");
      expect(diff.differing, `pixels that differ from a fresh draw (first at ${diff.first})`).toBe(0);
      expect(app.problems).toEqual([]);
    });
  });
}
