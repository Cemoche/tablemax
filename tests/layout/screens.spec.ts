/**
 * Layout suite (#590): each screen of a default build (no experimental flag), checked by the
 * one generic geometry check (`geometry.ts`) at 3 window sizes × the smallest and largest
 * interface size. No screenshot is compared.
 *
 * Adding a screen: an entry of `SCREENS` with the fake backend's scenario it needs and `open`,
 * which drives the app there with user-level locators and waits for a landmark of the screen
 * (so a screen that did not open fails as such). Put one very long name or message on it:
 * long texts are what breaks layouts. A defect found on `main` that is not fixed in the same
 * pull request goes into `KNOWN` with its issue: its findings are then left out of the
 * screen's test and kept as a `test.fixme`.
 */
import { expect, test, type Page } from "@playwright/test";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { FAKE_MARKER } from "./fakeBackend";
import type { FakeScenario } from "./fakeBackend";
import { expectCleanLayout, layoutFindings, openApp, type Known } from "./harness";

const LONG_NAME =
  "Production analytics replica in the eu-west region behind the corporate bastion (read only)";
const LONG_ERROR =
  "could not connect to server: Connection refused. Is the server running on host " +
  "db-replica-07.analytics.eu-west.internal.example.test and accepting TCP/IP connections on port 5432? " +
  "The connection attempt timed out after 30 seconds and every one of the 3 retries failed the same way.";

/** A saved connection, wire shape of `ConnectionConfig`. */
function connection(over: Record<string, unknown>): Record<string, unknown> {
  return {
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
    ...over,
  };
}

const THREE = [
  connection({}),
  connection({
    id: "c-long",
    name: LONG_NAME,
    color: "swatch-3",
    envTag: "prod",
    host: "db-replica-07.analytics.eu-west.internal.example.test",
    group: "Analytics and reporting databases of the data platform team",
    ssh: { host: "bastion", port: 2222, user: "deploy", auth: "agent", keyFile: null, secretMode: "none" },
  }),
  // Remote, direct, TLS disabled: the "Not encrypted" indicator of PR #610 once it is on main.
  connection({
    id: "c-clear",
    name: "Staging MySQL (no TLS)",
    color: "swatch-5",
    envTag: "staging",
    kind: "mySql",
    host: "mysql.staging.example.test",
    port: 3306,
    ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null },
  }),
];

const newConnectionForm = async (page: Page) => {
  await page.getByRole("button", { name: "Create connection…" }).click();
  await expect(page.locator("form[data-connection-form]")).toBeVisible();
};

/** Opens the connection `name` from the list into its workspace. */
const openWorkspace = async (page: Page, name: RegExp) => {
  await page.getByRole("option", { name }).dblclick();
  await expect(page.getByRole("region", { name: "Welcome" })).toBeHidden();
};
const LONG_ROW = new RegExp(LONG_NAME.slice(0, 30));

/** Waits until the fake answered `cmd` at least once. */
const answered = (page: Page, cmd: string) =>
  expect
    .poll(() =>
      page.evaluate(
        (c) => ((window as unknown as { __layoutCalls: { cmd: string }[] }).__layoutCalls ?? []).some((x) => x.cmd === c),
        cmd,
      ),
    )
    .toBe(true);

/** The workspace of the long-named connection, with the 30-column table open. */
const tableTab = async (page: Page) => {
  await openWorkspace(page, LONG_ROW);
  await page.getByRole("treeitem", { name: "wide_table" }).click();
  await answered(page, "table_page");
  await expect(page.getByRole("tab", { name: /wide_table/ })).toBeVisible();
};

/** The sections of the settings dialog (`strings.settings.sections`). */
const SETTINGS_SECTIONS = ["General", "Table", "Editor", "Fonts & Themes", "Keymap"];

interface Screen {
  name: string;
  scenario?: FakeScenario;
  open: (page: Page) => Promise<void>;
}

const SCREENS: Screen[] = [
  {
    name: "welcome pane and empty connection list",
    open: async (page) => {
      await expect(page.getByRole("region", { name: "Welcome" })).toBeVisible();
    },
  },
  {
    name: "connection list with three connections, one very long, one unencrypted",
    scenario: { connections: THREE },
    open: async (page) => {
      await expect(page.getByRole("option", { name: LONG_ROW })).toBeVisible();
      // The indicator of PR #610: checked with the rest of the row once it is on main.
      const indicator = await page.getByRole("img", { name: "Not encrypted" }).count();
      test.info().annotations.push({
        type: "unencrypted indicator (#610)",
        description: indicator > 0 ? "present, checked" : "not in this build yet",
      });
    },
  },
  ...["PostgreSQL", "MySQL", "MariaDB", "SQLite"].map(
    (driver): Screen => ({
      name: `new connection form: ${driver}`,
      open: async (page) => {
        await newConnectionForm(page);
        await page.getByLabel("Driver").selectOption({ label: driver });
        await page.getByLabel("Name", { exact: true }).fill(LONG_NAME);
      },
    }),
  ),
  {
    name: "new connection form: PostgreSQL over SSH",
    open: async (page) => {
      await newConnectionForm(page);
      await page.getByLabel("Name", { exact: true }).fill(LONG_NAME);
      await page.getByRole("checkbox", { name: "Over SSH" }).check();
    },
  },
  ...["Disable", "Prefer", "Require (no verification)", "Verify CA", "Verify CA and host name"].map(
    (mode): Screen => ({
      name: `new connection form: PostgreSQL, SSL mode ${mode}`,
      open: async (page) => {
        await newConnectionForm(page);
        await page.getByLabel("Host", { exact: true }).fill("db-replica-07.analytics.eu-west.internal.example.test");
        await page.getByLabel("SSL mode").selectOption({ label: mode });
      },
    }),
  ),
  {
    name: "new connection form: a failed Test with a long error",
    scenario: { openErrors: { [LONG_NAME]: { kind: "connection", message: LONG_ERROR } } },
    open: async (page) => {
      await newConnectionForm(page);
      await page.getByLabel("Name", { exact: true }).fill(LONG_NAME);
      await page.getByRole("button", { name: "Test", exact: true }).click();
      await expect(page.getByText(LONG_ERROR.slice(0, 40))).toBeVisible();
    },
  },
  {
    name: "Import from URL dialog",
    open: async (page) => {
      await newConnectionForm(page);
      await page.getByRole("button", { name: "Import from URL…" }).click();
      const dialog = page.getByRole("dialog");
      await expect(dialog).toBeVisible();
      await dialog
        .getByRole("textbox")
        .first()
        .fill("postgresql://demo:tablemax@db-replica-07.analytics.eu-west.internal.example.test:5432/app?sslmode=verify-full");
    },
  },
  {
    name: "TablePlus import dialog",
    open: async (page) => {
      await page.getByRole("button", { name: "Import connections…" }).click();
      await expect(page.getByRole("dialog")).toBeVisible();
    },
  },
  ...SETTINGS_SECTIONS.map(
    (section): Screen => ({
      name: `settings dialog: ${section}`,
      open: async (page) => {
        await page.getByRole("button", { name: "Settings" }).click();
        const tab = page.getByRole("dialog").getByRole("tab", { name: section, exact: true });
        await tab.click();
        await expect(tab).toHaveAttribute("aria-selected", "true");
      },
    }),
  ),
  {
    name: "secret prompt",
    scenario: { connections: THREE, openErrors: { "c-long": { kind: "auth", message: "password required" } } },
    open: async (page) => {
      await page.getByRole("option", { name: LONG_ROW }).dblclick();
      await expect(page.getByRole("dialog")).toBeVisible();
    },
  },
  {
    name: "host key prompt",
    scenario: {
      connections: THREE,
      openErrors: {
        "c-long": {
          kind: "hostKeyUnknown",
          message: "SHA256:Zm9yIHRoZSBsYXlvdXQgc3VpdGUgb25seSwgbm90IGEga2V5",
          host: "bastion.corporate-network.eu-west.internal.example.test:2222",
        },
      },
    },
    open: async (page) => {
      await page.getByRole("option", { name: LONG_ROW }).dblclick();
      await expect(page.getByRole("dialog")).toBeVisible();
    },
  },
  {
    name: "TLS prompt",
    scenario: {
      connections: [
        connection({ host: "db.example.test", ssl: { mode: "verifyFull", caFile: null, certFile: null, keyFile: null } }),
      ],
      openErrors: {
        "c-pg": { kind: "certificateUntrusted", message: "The server's certificate is not signed by a trusted authority." },
      },
    },
    open: async (page) => {
      await page.getByRole("option", { name: /Local PostgreSQL/ }).dblclick();
      await expect(page.getByRole("dialog")).toBeVisible();
    },
  },
  {
    name: "workspace: table tab with the filter bar open",
    scenario: { connections: THREE },
    open: async (page) => {
      await tableTab(page);
      await page.keyboard.press("ControlOrMeta+F");
      await expect(page.getByRole("checkbox", { name: "Use condition 1" })).toBeVisible();
    },
  },
  {
    name: "workspace: SQL editor tab with a result",
    scenario: { connections: THREE },
    open: async (page) => {
      await openWorkspace(page, LONG_ROW);
      await page.getByRole("button", { name: "New SQL query" }).click();
      await page.locator(".cm-content").first().click();
      await page.keyboard.type("select * from wide_table");
      await page.keyboard.press("ControlOrMeta+Enter");
      await answered(page, "sql_execute");
    },
  },
  {
    name: "workspace: split view, table and SQL editor",
    scenario: { connections: THREE },
    open: async (page) => {
      await tableTab(page);
      await page.getByRole("button", { name: "Split view" }).click();
      await page.getByRole("button", { name: "New SQL query" }).click();
    },
  },
];

/**
 * Defects the suite found on `main` (#590), each tracked by its own issue. Their findings
 * are left out of the screens' tests and kept here as a `test.fixme` per defect: drop the
 * entry with the fix, and the screen's test checks it again.
 */
const TABLE = "workspace: table tab with the filter bar open";
const SQL = "workspace: SQL editor tab with a result";
const SPLIT = "workspace: split view, table and SQL editor";
const KNOWN: (Known & { screens: string[]; what: string })[] = [
  {
    what: "the table tab's bottom bar overlaps itself in a narrow pane",
    // Data / Structure / Index sit under + Row, Filters, Columns and the row count.
    match: /\] covered: <button type=button( role=tab)?> "(Data|Structure|Index|\+ Row|Filters|Columns)"/,
    issue: "follow-up of #590: bottom bar",
    screens: [TABLE, SPLIT],
  },
  {
    what: "the filter row's column, operator and value fields shrink under 80 px",
    match: /\] small: <(select|input type=text)> "(Column|Operator|Value) \d+"/,
    issue: "follow-up of #590: filter row",
    screens: [TABLE],
  },
  {
    what: "click targets under 24 px: a filter row's checkbox, a tab's close button",
    match: /\] small: <(input type=checkbox> "Use condition \d+"|button type=button> "Close [^"]+" \[[^\]]*, 20 × 20\])/,
    issue: "follow-up of #590: small targets",
    screens: [TABLE, SPLIT],
  },
  {
    what: "the theme radios do not wrap: Dark goes past the settings dialog (800 × 600 at 130 %, CI fonts)",
    match: /\] overflow: <input type=radio> "(System|Light|Dark)"/,
    issue: "follow-up of #590: settings theme row",
    screens: ["settings dialog: Fonts & Themes"],
  },
  {
    what: "the workspace toolbar is wider than 615 px (800 × 600 at 130 %): the page scrolls sideways",
    match: /^\[800×600 @130%\] (page-scroll|clipped: <button type=button> "(Close|Search tabs)")/,
    issue: "follow-up of #590: toolbar width",
    screens: [TABLE, SQL, SPLIT],
  },
];

for (const screen of SCREENS) {
  test(screen.name, async ({ page }) => {
    const app = await openApp(page, screen.scenario);
    await screen.open(page);
    await expectCleanLayout(app, KNOWN.filter((k) => k.screens.includes(screen.name)));
  });
}

for (const k of KNOWN) {
  for (const name of k.screens) {
    test.fixme(`known defect (${k.issue}): ${k.what} — ${name}`, async ({ page }) => {
      const screen = SCREENS.find((s) => s.name === name)!;
      const app = await openApp(page, screen.scenario);
      await screen.open(page);
      expect((await layoutFindings(app)).filter((f) => k.match.test(f))).toEqual([]);
    });
  }
}

test("the settings dialog has exactly the sections checked above", async ({ page }) => {
  await openApp(page);
  await page.getByRole("button", { name: "Settings" }).click();
  await expect(page.getByRole("dialog").getByRole("tab")).toHaveText(SETTINGS_SECTIONS);
});

test("the production bundle holds no part of the layout fake", () => {
  const dir = fileURLToPath(new URL("../../dist/assets", import.meta.url));
  const files = readdirSync(dir).filter((f) => f.endsWith(".js"));
  expect(files.length).toBeGreaterThan(0);
  for (const f of files) {
    expect(readFileSync(join(dir, f), "utf8").includes(FAKE_MARKER), `${f} holds the fake's marker`).toBe(false);
  }
});
