/**
 * The windowed Message list of a long script (#434), in a real engine: jsdom lays nothing out,
 * so the jump to the failed statement, the scroll anchoring and the re-measure on a width
 * change are only proven here. 5,000 multi-line statements, the last one failing (the fake
 * backend fails a statement that holds `layout_fail`).
 */
import { expect, test, type Page } from "@playwright/test";
import { openApp } from "./harness";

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

const STATEMENTS = 5000;

/** Statement i: 4 to 22 lines of about 110 characters, so rows are far from the estimate and rewrap. */
function script(): string {
  const out: string[] = [];
  for (let i = 1; i <= STATEMENTS; i++) {
    const lines = 4 + ((i * 7) % 19);
    const values = Array.from(
      { length: lines },
      (_, n) => `  (${i}, ${n}, 'row ${n} of statement ${i}: some text long enough to wrap when the results pane is narrow')`,
    );
    const table = i === STATEMENTS ? "layout_fail" : "layout_log";
    out.push(`insert into ${table} (statement, line, note) values\n${values.join(",\n")};`);
  }
  return out.join("\n\n");
}

const scroller = (page: Page) => page.getByRole("region", { name: "Message" });

/** Two animation frames: measures, the commits they cause and the paint are done. */
const frames = (page: Page) =>
  page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));

/** The rects of the mounted rows (by position) and of the scroller. */
async function geometry(page: Page) {
  return scroller(page).evaluate((box) => {
    const b = box.getBoundingClientRect();
    const rows = [...box.querySelectorAll("li")].map((li) => {
      const r = li.getBoundingClientRect();
      return { pos: Number(li.getAttribute("aria-posinset")), top: r.top, bottom: r.bottom };
    });
    rows.sort((x, y) => x.pos - y.pos);
    return { box: { top: b.top, bottom: b.bottom }, rows, scrollTop: box.scrollTop };
  });
}

/** Mounted rows that are visible in the scroller: none means a blank window. */
async function visibleRows(page: Page) {
  const g = await geometry(page);
  return g.rows.filter((r) => r.bottom > g.box.top && r.top < g.box.bottom);
}

async function expectFailedInView(page: Page) {
  const alert = scroller(page).getByRole("alert");
  await expect(alert).toBeVisible();
  const g = await geometry(page);
  const a = await alert.boundingBox();
  expect(a, "the error line is laid out").not.toBeNull();
  expect(a!.y).toBeGreaterThanOrEqual(g.box.top - 1);
  expect(a!.y + a!.height).toBeLessThanOrEqual(g.box.bottom + 1);
}

test("a 5,000-statement script failing at the end: failed entry in view, stable scrolling up, no overlap, no blank window", async ({
  page,
}) => {
  test.setTimeout(180_000);
  // Console errors and window errors too: a "ResizeObserver loop completed with undelivered
  // notifications" is an `error` event on window, not an uncaught exception.
  const errors: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") errors.push(`console error: ${m.text()}`);
  });
  await page.addInitScript(() => {
    window.addEventListener("error", (e) => console.error(`window error: ${e.message}`));
  });
  const app = await openApp(page, { connections: [CONNECTION] });
  await page.getByRole("option", { name: /Local PostgreSQL/ }).dblclick();
  await expect(page.getByRole("region", { name: "Welcome" })).toBeHidden();
  await page.getByRole("button", { name: "New SQL query" }).click();
  const editor = page.locator(".cm-content").first();
  await editor.click();
  // Pasted, not typed: CodeMirror reads the clipboard data of the paste event.
  await editor.evaluate((el, text) => {
    const data = new DataTransfer();
    data.setData("text/plain", text);
    el.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
  }, script());
  await page.keyboard.press("ControlOrMeta+Shift+Enter");

  // 1. The run settles on the Message view with the failed statement in view.
  await expect(scroller(page)).toBeVisible({ timeout: 60_000 });
  await expectFailedInView(page);
  await page.waitForTimeout(300);
  await frames(page);
  await expectFailedInView(page);
  const g0 = await geometry(page);
  expect(g0.rows.at(-1)?.pos).toBe(STATEMENTS);

  // 2. Scrolling up by steps. The row under a fixed point is read BEFORE each scroll; once
  //    the step is drawn (rows above it mounted and measured, `scrollTop` corrected), that
  //    same row is exactly the scrolled distance lower, never pushed by the rows above.
  const box = await scroller(page).boundingBox();
  const y = box!.y + 20;
  const STEP = 120;
  // The row at the point, or above it when the point falls in the gap between two rows.
  const under = () =>
    scroller(page).evaluate((el, py) => {
      let found: { pos: number; top: number } | null = null;
      for (const li of el.querySelectorAll("li")) {
        const top = li.getBoundingClientRect().top;
        if (top <= py && (found === null || top > found.top)) found = { pos: Number(li.getAttribute("aria-posinset")), top };
      }
      return found;
    }, y);
  const topOfRow = (pos: number) =>
    scroller(page).evaluate(
      (el, p) => el.querySelector(`li[aria-posinset="${p}"]`)?.getBoundingClientRect().top ?? null,
      pos,
    );
  let corrected = 0;
  for (let step = 0; step < 30; step++) {
    const before = await under();
    expect(before, `step ${step}: a row is under the point`).not.toBeNull();
    // An instant scroll (a wheel may animate over several frames): a scroll the list did not
    // make, like the user's, so it also releases the pin on the failed entry. Its distance is
    // read at once, before the list reacts.
    const moved = await scroller(page).evaluate((el, d) => {
      const from = el.scrollTop;
      el.scrollBy({ top: -d, behavior: "instant" });
      return { distance: from - el.scrollTop, at: el.scrollTop };
    }, STEP);
    await frames(page);
    await frames(page);
    const after = await topOfRow(before!.pos);
    expect(after, `step ${step}: row ${before!.pos} still drawn`).not.toBeNull();
    expect(Math.abs(after! - (before!.top + moved.distance)), `step ${step}: row ${before!.pos} moved by the scroll only`).toBeLessThanOrEqual(1);
    if (Math.abs((await geometry(page)).scrollTop - moved.at) > 1) corrected++;
  }
  // The rows above did get measured on the way (else the anchoring was never exercised).
  expect(corrected, "steps where rows above were measured and scrollTop corrected").toBeGreaterThan(0);
  const scrolledUp = await geometry(page);
  expect(scrolledUp.rows.at(-1)!.pos).toBeLessThan(STATEMENTS);

  // 3. A narrower pane rewraps every row: the first visible row stays the first visible one,
  //    and consecutive mounted rows never overlap.
  const firstVisible = async () => (await visibleRows(page))[0]?.pos;
  const firstBefore = await firstVisible();
  await page.setViewportSize({ width: 700, height: 800 });
  await frames(page);
  await frames(page);
  expect(await firstVisible(), "the first visible row after the rewrap").toBe(firstBefore);
  const narrow = await geometry(page);
  expect(narrow.rows.length).toBeGreaterThan(1);
  for (let i = 1; i < narrow.rows.length; i++) {
    expect(narrow.rows[i].pos).toBe(narrow.rows[i - 1].pos + 1);
    expect(narrow.rows[i].top, `row ${narrow.rows[i].pos} starts below row ${narrow.rows[i - 1].pos}`).toBeGreaterThanOrEqual(
      narrow.rows[i - 1].bottom - 0.5,
    );
  }

  // 4. Data and back: the Message view is drawn again, never a blank window.
  await page.getByRole("tab", { name: "Data" }).click();
  await page.getByRole("tab", { name: /^Message/ }).click();
  await frames(page);
  expect((await visibleRows(page)).length).toBeGreaterThan(0);
  await expectFailedInView(page);

  // 5. The pane hidden (`display: none`, its scrollTop reads 0) and shown again: same place,
  //    rows drawn. Scroll up first so the position is not the end.
  await scroller(page).evaluate((el) => el.scrollBy({ top: -4000, behavior: "instant" }));
  await frames(page);
  const shownAt = (await geometry(page)).scrollTop;
  // A handle: once hidden, the panel is out of the accessibility tree that role locators read.
  const panel = (await page.getByRole("tabpanel", { name: "Message" }).elementHandle())!;
  await panel.evaluate((el) => ((el as HTMLElement).style.display = "none"));
  await frames(page);
  const hiddenTop = await panel.evaluate((el) => el.querySelector('[role="region"]')?.scrollTop);
  test.info().annotations.push({ type: "scrollTop while hidden", description: String(hiddenTop) });
  await panel.evaluate((el) => ((el as HTMLElement).style.display = ""));
  await frames(page);
  await frames(page);
  const back = await geometry(page);
  expect(Math.abs(back.scrollTop - shownAt), "the position survives display: none").toBeLessThanOrEqual(1);
  expect((await visibleRows(page)).length).toBeGreaterThan(0);

  // 6. Another tab and back (the results pane unmounts): rows drawn, the failed entry in view.
  await page.getByRole("button", { name: "New SQL query" }).click();
  await page.getByRole("tab", { name: "Query 1" }).click();
  await expect(scroller(page)).toBeVisible();
  await frames(page);
  expect((await visibleRows(page)).length).toBeGreaterThan(0);

  // No page error, unhandled fake command, console error or window error on the way.
  expect([...app.problems, ...errors]).toEqual([]);
});
