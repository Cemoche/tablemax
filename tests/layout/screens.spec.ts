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
 * screen's test and kept as a test that expects it to be still there.
 */
import { expect, test, type Page } from "@playwright/test";
import { readFileSync, readdirSync } from "node:fs";
import { basename, join } from "node:path";
import { fileURLToPath } from "node:url";
import { FAKE_MARKER } from "./fakeBackend";
import type { FakeScenario } from "./fakeBackend";
import { expectCleanLayout, FONT_FAMILY, FONT_FILE, layoutFindings, openApp, type Known } from "./harness";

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
    // Behind the bastion without TLS: the longest indicator text, "Not encrypted past the SSH server" (#612).
    ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null },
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
    name: "data folder that cannot be written: notice above the welcome pane (#593)",
    scenario: {
      dataFolder: {
        problem: "locked",
        folder:
          "/srv/shared/teams/analytics-and-reporting/very-long-folder-name-for-the-data-of-the-application/tablemax",
      },
    },
    open: async (page) => {
      await expect(page.getByRole("status").filter({ hasText: "app.db" })).toBeVisible();
      await expect(page.getByRole("region", { name: "Welcome" })).toBeVisible();
    },
  },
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
    name: "update question of the second launch",
    scenario: { updates: { askNow: true } },
    open: async (page) => {
      await expect(page.getByRole("dialog", { name: "Check for updates automatically?" })).toBeVisible();
    },
  },
  {
    name: "update dialog: a new version with long release notes, from Settings' Check Now",
    scenario: {
      updates: {
        available: {
          version: "10.20.30-beta.4",
          currentVersion: "0.0.0-layout",
          date: null,
          notes: Array.from(
            { length: 60 },
            (_, i) => `- Change ${i + 1}: <b>${LONG_NAME}</b> **not markdown** [link](https://example.test)`,
          ).join("\n"),
          install: { kind: "inPlace" },
        },
      },
    },
    open: async (page) => {
      await page.getByRole("button", { name: "Settings" }).click();
      await page.getByRole("button", { name: "Check Now" }).click();
      await expect(page.getByRole("dialog", { name: "A new version of TableMax is available" })).toBeVisible();
    },
  },
  {
    name: "update dialog: a package install offers its download page",
    scenario: {
      updates: {
        available: {
          version: "10.20.30",
          currentVersion: "0.0.0-layout",
          date: null,
          notes: "Fixes.",
          install: { kind: "downloadPage", url: "https://github.com/Cemoche/tablemax/releases/tag/v10.20.30" },
        },
      },
    },
    open: async (page) => {
      await page.getByRole("button", { name: "Settings" }).click();
      await page.getByRole("button", { name: "Check Now" }).click();
      await expect(page.getByRole("button", { name: "Copy Download Link" })).toBeVisible();
    },
  },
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
  ...(["CSV", "SQL"] as const).map(
    (format): Screen => ({
      name: `export window from the sidebar, long table name: ${format}`,
      scenario: { connections: THREE },
      open: async (page) => {
        await openWorkspace(page, LONG_ROW);
        await page.getByRole("treeitem", { name: /^table_an_extremely_long/ }).click({ button: "right" });
        await page.getByRole("menuitem", { name: "Export…" }).click();
        const dialog = page.getByRole("dialog", { name: "Export" });
        await expect(dialog).toBeVisible();
        await dialog.getByRole("radio", { name: format, exact: true }).check();
        await expect(dialog.getByRole("checkbox", { name: "id", exact: true })).toBeVisible();
      },
    }),
  ),
  ...(["Truncate", "Drop"] as const).map(
    (action): Screen => ({
      // Structure editing (Task 16; on in a default build since #560).
      name: `${action} table dialog from the sidebar, long table name`,
      scenario: { connections: THREE },
      open: async (page) => {
        await openWorkspace(page, LONG_ROW);
        await page.getByRole("treeitem", { name: /^table_an_extremely_long/ }).click({ button: "right" });
        await page.getByRole("menuitem", { name: `${action}…` }).click();
        const dialog = page.getByRole("dialog", { name: `${action} table` });
        await expect(dialog).toBeVisible();
        await dialog.getByRole("checkbox", { name: "Cascade" }).check();
        await expect(dialog.getByText(/ CASCADE$/)).toBeVisible();
      },
    }),
  ),
  {
    // Structure editing (#560): the editable columns, a pending new column and the structure
    // changes panel with its SQL and long notes (never seen on screen before the activation).
    name: "table Structure view with a pending column and the structure changes panel",
    scenario: { connections: THREE },
    open: async (page) => {
      await tableTab(page);
      await page.getByRole("tab", { name: "Structure" }).click();
      await page.getByRole("button", { name: "+ Column" }).click();
      await answered(page, "structure_preview");
      const panel = page.getByRole("region", { name: /^Structure changes/ });
      await expect(panel).toBeVisible();
      await expect(panel.getByRole("list", { name: "Statements the commit will run" })).toBeVisible();
    },
  },
  {
    name: "CSV import window from the sidebar, long names",
    scenario: { connections: THREE },
    open: async (page) => {
      await openWorkspace(page, LONG_ROW);
      await page.getByRole("treeitem", { name: /^table_an_extremely_long/ }).click({ button: "right" });
      await page.getByRole("menuitem", { name: "Import from CSV…" }).click();
      const dialog = page.getByRole("dialog", { name: "Import from CSV" });
      await expect(dialog).toBeVisible();
      await expect(dialog.getByRole("combobox", { name: "Column for id" })).toHaveValue("id");
    },
  },
  {
    // The filter bar in a pane half as wide (#636): its hint line and footer.
    name: "workspace: split view, table with the filter bar open",
    scenario: { connections: THREE },
    open: async (page) => {
      await tableTab(page);
      await page.keyboard.press("ControlOrMeta+F");
      await expect(page.getByRole("checkbox", { name: "Use condition 1" })).toBeVisible();
      await page.getByRole("button", { name: "Split view" }).click();
      await expect(page.locator("[data-pane]")).toHaveCount(2);
      await expect(page.getByRole("checkbox", { name: "Use condition 1" })).toBeVisible();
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
 * are left out of the screens' tests. Each one has a test of its own that runs the same
 * check and asserts that EXACTLY `counts[screen]` matching findings are still there: when the
 * defect is fixed that test fails ("fixed: delete this entry"), and when a new instance shows
 * up (another size, another element) the screen's test or the count fails. `match` starts
 * with the exact size(s) of the defect.
 */
const KNOWN: (Known & { counts: Record<string, number>; what: string })[] = [];

for (const screen of SCREENS) {
  test(screen.name, async ({ page }) => {
    const app = await openApp(page, screen.scenario);
    await screen.open(page);
    await expectCleanLayout(app, KNOWN.filter((k) => screen.name in k.counts));
  });
}

for (const k of KNOWN) {
  for (const [name, count] of Object.entries(k.counts)) {
    test(`known defect still present (${k.issue}): ${k.what} — ${name} — delete this entry from KNOWN when it is fixed`, async ({
      page,
    }) => {
      const screen = SCREENS.find((s) => s.name === name)!;
      const app = await openApp(page, screen.scenario);
      await screen.open(page);
      const found = (await layoutFindings(app)).filter((f) => k.match.test(f));
      expect(found.length, `expected ${count} findings, got ${found.length}:\n${found.join("\n")}\n`).toBe(count);
    });
  }
}

test("the settings dialog has exactly the sections checked above", async ({ page }) => {
  await openApp(page);
  await page.getByRole("button", { name: "Settings" }).click();
  await expect(page.getByRole("dialog").getByRole("tab")).toHaveText(SETTINGS_SECTIONS);
});

test("the production build holds no part of the layout fake or of its pinned font", () => {
  const dir = fileURLToPath(new URL("../../dist", import.meta.url));
  const files: string[] = [];
  const walk = (d: string) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      if (e.isDirectory()) walk(join(d, e.name));
      else files.push(join(d, e.name));
    }
  };
  walk(dir);
  expect(files.length).toBeGreaterThan(0);
  const needles = [FAKE_MARKER, FONT_FILE, FONT_FAMILY];
  for (const f of files) {
    expect(basename(f), `${f} is the test font`).not.toBe(FONT_FILE);
    const text = readFileSync(f).toString("latin1");
    for (const n of needles) expect(text.includes(n), `${f} holds "${n}"`).toBe(false);
  }
});
