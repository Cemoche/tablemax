import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import { LABEL_MAX, fingerprint } from "../keys/keyLabel";
import { type AccountDetailRead, MAX_PRIVILEGE_ROWS, MAX_SHOWN_PRIVILEGES, type ServerFlavor, readAccountDetail } from "./accountRows";
import { PrivilegesPanel } from "./PrivilegesPanel";

const S = strings.users;
const ME = { name: "app", host: "%" };

/** A detail as the dialog holds it: read from a wire answer, as `useAccounts` does. */
function detailFrom(over: Record<string, unknown>): AccountDetailRead {
  const detail = readAccountDetail({ account: ME, kind: "user", ...over }, ME);
  if (!detail) throw new Error("not a detail");
  return detail;
}

const row = (scope: string, object: string | null, privilege: string, over: Record<string, unknown> = {}) => ({
  scope,
  object,
  column: null,
  privilege,
  grantable: false,
  via: null,
  ...over,
});

/** The panel with the dialog's filter state around it. */
function Harness({ detail, flavor = "postgres" }: { detail: AccountDetailRead; flavor?: ServerFlavor | null }) {
  const [scope, setScope] = useState<string | null>(null);
  const [text, setText] = useState("");
  return <PrivilegesPanel detail={detail} flavor={flavor} scope={scope} onScope={setScope} text={text} onText={setText} />;
}

function show(over: Record<string, unknown>, flavor: ServerFlavor | null = "postgres") {
  const user = userEvent.setup();
  const view = render(<Harness detail={detailFrom(over)} flavor={flavor} />);
  return { user, ...view };
}

const table = () => document.querySelector("table") as HTMLTableElement;
/** The data rows drawn (not the section heads or their notes), each as its cells' text. */
const dataRows = () =>
  [...table().querySelectorAll("tbody tr")]
    .filter((tr) => tr.querySelector("th") === null && tr.querySelectorAll("td").length > 1)
    .map((tr) => [...tr.querySelectorAll("td")].map((td) => td.textContent));
/** The section heads drawn, in order. */
const sectionHeads = () => [...table().querySelectorAll('th[scope="rowgroup"]')].map((th) => th.textContent);
// By selector, not by role: a role query walks every element, and some tests draw 500 rows.
// (`privileges_grid_and_scope_filter` checks that these are the controls by role.)
const scopeSelect = () => document.querySelector("select") as HTMLSelectElement;
const filterField = () => document.querySelector<HTMLInputElement>('input[type="text"]') as HTMLInputElement;

const mysqlRows = [
  row("table", "shop.orders", "INSERT"),
  row("global", null, "PROCESS", { grantable: true }),
  row("column", "shop.orders", "UPDATE", { column: "total" }),
  row("database", "shop", "SELECT"),
  row("routine", "shop.refund", "EXECUTE"),
];

test("privileges_grid_and_scope_filter: grouped by scope in order, every column in words, the scope filter narrows", async () => {
  const { user } = show({ privileges: mysqlRows });
  expect(screen.getByRole("table", { name: S.privilegesLabel })).toBe(table());
  expect(screen.getByRole("combobox", { name: S.scopeFilter })).toBe(scopeSelect());
  expect(screen.getByRole("textbox", { name: S.privilegeFilter })).toBe(filterField());
  expect([...table().querySelectorAll("thead th")].map((th) => th.textContent)).toEqual([
    S.column.scope,
    S.column.object,
    S.column.column,
    S.column.privilege,
    S.column.grantable,
    S.column.via,
  ]);
  expect(sectionHeads()).toEqual([
    S.scopeSection(S.scope.global, 1),
    S.scopeSection(S.scope.database, 1),
    S.scopeSection(S.scope.table, 1),
    S.scopeSection(S.scope.column, 1),
    S.scopeSection(S.scope.routine, 1),
  ]);
  expect(dataRows()).toEqual([
    [S.scope.global, S.none, "", "PROCESS", S.yes, S.directGrant],
    [S.scope.database, "shop", "", "SELECT", S.no, S.directGrant],
    [S.scope.table, "shop.orders", "", "INSERT", S.no, S.directGrant],
    [S.scope.column, "shop.orders", "total", "UPDATE", S.no, S.directGrant],
    [S.scope.routine, "shop.refund", "", "EXECUTE", S.no, S.directGrant],
  ]);
  expect(screen.getByText(S.privilegeCount(5, 5))).toHaveAttribute("role", "status");
  // The scopes present, with their counts; All by default.
  expect([...scopeSelect().options].map((o) => o.textContent)).toEqual([
    S.allScopes(5),
    S.scopeOption(S.scope.global, 1),
    S.scopeOption(S.scope.database, 1),
    S.scopeOption(S.scope.table, 1),
    S.scopeOption(S.scope.column, 1),
    S.scopeOption(S.scope.routine, 1),
  ]);
  await user.selectOptions(scopeSelect(), S.scopeOption(S.scope.column, 1));
  expect(dataRows()).toEqual([[S.scope.column, "shop.orders", "total", "UPDATE", S.no, S.directGrant]]);
  expect(sectionHeads()).toEqual([S.scopeSection(S.scope.column, 1)]);
  expect(screen.getByText(S.privilegeCount(1, 5))).toBeInTheDocument();
  // And the text filter, on top of it.
  await user.selectOptions(scopeSelect(), S.allScopes(5));
  await user.type(filterField(), "ORDERS");
  expect(dataRows().map((r) => r[3])).toEqual(["INSERT", "UPDATE"]);
  await user.clear(filterField());
  await user.type(filterField(), "nothing like it");
  expect(screen.getByText(S.noPrivilegesMatch)).toBeVisible();
  expect(document.querySelector("table")).toBeNull();
});

test("via_owner_and_public_are_labelled: owner, PUBLIC and a direct grant are three words, drawn alike", () => {
  show({
    database: "shop",
    privileges: [
      row("database", "shop", "CONNECT", { via: "public" }),
      row("database", "shop", "CONNECT"),
      row("table", "public.orders", "SELECT", { via: "owner" }),
      row("table", "public.orders", "DELETE", { via: "galaxy" }),
    ],
  });
  const vias = dataRows().map((r) => r[5]);
  expect(vias).toEqual([S.via.public, S.directGrant, S.via.owner, "galaxy"]);
  expect(new Set(vias).size).toBe(4);
  // Not told apart by a colour: every Via cell has the same classes.
  const viaCells = [...table().querySelectorAll("tbody tr")]
    .filter((tr) => tr.querySelectorAll("td").length > 1)
    .map((tr) => (tr.lastElementChild as HTMLElement).className);
  expect(new Set(viaCells).size).toBe(1);
});

test("database_named_on_postgres: the database whose objects were read heads the tab; none on MySQL", () => {
  const { unmount } = show({ database: "shop‮", privileges: [row("schema", "public", "USAGE", { via: "public" })] });
  expect(screen.getByText(S.databaseHeader("shop\\xe2\\x80\\xae"))).toBeVisible();
  unmount();
  show({ database: null, privileges: mysqlRows });
  expect(screen.queryByText(/Objects of database/)).toBeNull();
});

/** The notes at the top of the tab but the fixed "not included" line (a cheap query: thousands of cells may be drawn below). */
const topNotes = () =>
  [...document.querySelectorAll("ul > li")].map((li) => li.textContent).filter((t) => t !== S.notIncluded.postgres);

test("truncated_note: a list the backend cut says so with its count; one it did not cut says nothing", () => {
  const rows = Array.from({ length: MAX_PRIVILEGE_ROWS }, (_, i) => row("table", `s.t${i}`, "SELECT"));
  const first = show({ truncated: true, privileges: rows });
  expect(topNotes()).toEqual([S.privilegesTruncated(MAX_PRIVILEGE_ROWS)]);
  first.unmount();
  const second = show({ truncated: true, privileges: rows.slice(0, 12) });
  expect(topNotes()).toEqual([S.privilegesTruncated(12)]);
  second.unmount();
  const third = show({ truncated: false, privileges: rows.slice(0, 12) });
  expect(topNotes()).toEqual([]);
  third.unmount();
  // More rows than the dialog keeps is the same as a cut by the backend.
  show({ privileges: [...rows, row("table", "s.extra", "SELECT")] });
  expect(topNotes()).toEqual([S.privilegesTruncated(MAX_PRIVILEGE_ROWS)]);
}, 60_000);

test("mariadb_role_global_section: the Global section heads the table and says its privileges are not shown, even with no row", async () => {
  const { user } = show({
    kind: "role",
    limitations: ["globalPrivilegesHidden"],
    privileges: [row("database", "shop", "SELECT"), row("table", "shop.t", "INSERT")],
  });
  expect(sectionHeads()).toEqual([
    S.scopeSection(S.scope.global, 0),
    S.scopeSection(S.scope.database, 1),
    S.scopeSection(S.scope.table, 1),
  ]);
  // The note is the row right under the Global head.
  const head = table().querySelector('th[scope="rowgroup"]') as HTMLElement;
  expect(head.closest("tr")?.nextElementSibling).toHaveTextContent(S.limitation.globalPrivilegesHidden);
  expect(head.closest("tbody")).toBe(screen.getByText(S.limitation.globalPrivilegesHidden).closest("tbody"));
  // Chosen alone in the filter, it still says why it is empty.
  await user.selectOptions(scopeSelect(), S.scopeOption(S.scope.global, 0));
  expect(sectionHeads()).toEqual([S.scopeSection(S.scope.global, 0)]);
  expect(screen.getByText(S.limitation.globalPrivilegesHidden)).toBeVisible();
  // The other scopes chosen: the Global note goes with its section.
  await user.selectOptions(scopeSelect(), S.scopeOption(S.scope.table, 1));
  expect(screen.queryByText(S.limitation.globalPrivilegesHidden)).toBeNull();
});

test("hidden_grant_tables_never_look_like_no_privileges: an empty list under a limitation says it could not be read", () => {
  // MySQL: another account's privileges with the account table alone (#506).
  const { unmount } = show({ limitations: ["ownAccountOnly"], privileges: [] });
  expect(screen.getByText(S.privilegesMayBeMissing)).toBeVisible();
  expect(screen.getByText(S.noPrivilegesRead)).toBeVisible();
  expect(screen.queryByText(S.noPrivileges)).toBeNull();
  unmount();
  // Routines that may not be read: said at the top of a Routine section, rows or not.
  const second = show({ limitations: ["routinesHidden"], privileges: [] });
  expect(sectionHeads()).toEqual([S.scopeSection(S.scope.routine, 0)]);
  expect(screen.getByText(S.limitation.routinesHidden)).toBeVisible();
  expect(screen.getByText(S.noPrivilegesRead)).toBeVisible();
  second.unmount();
  // No limitation, no row: then, and only then, "no privilege".
  show({ privileges: [] });
  expect(screen.getByText(S.noPrivileges)).toBeVisible();
});

test("unknown scopes and vias are shown as text, never looked up", () => {
  show({
    privileges: [
      row("constructor", "x", "A", { via: "__proto__" }),
      row("__proto__", "y", "B", { via: "toString" }),
      row("galaxy", "z", "C"),
      row("table", "t", "D"),
    ],
  });
  expect(dataRows().map((r) => [r[0], r[5]])).toEqual([
    [S.scope.table, S.directGrant],
    ["constructor", "__proto__"],
    ["__proto__", "toString"],
    ["galaxy", S.directGrant],
  ]);
  expect(document.body.textContent).not.toMatch(/function|\[object|native code/);
});

test("the object is shown as the backend joined it, never split; fields the wire type does not have are ignored", () => {
  show({
    privileges: [
      { ...row("table", "a.b.c", "SELECT"), schema: "a.b", name: "c" },
      row("table", "a.b.c", "INSERT"),
    ],
  });
  expect([...table().querySelectorAll("thead th")].map((th) => th.textContent)).not.toContain("Schema");
  expect(dataRows().map((r) => r[1])).toEqual(["a.b.c", "a.b.c"]);
});

test("untrusted_names_are_inert_text: markup is text, hidden characters are written out, backslashes doubled, long names bounded", async () => {
  const long = "o".repeat(LABEL_MAX * 40);
  show({
    database: "<b>db</b>",
    privileges: [
      row("table", `<img src=x onerror="alert(1)">`, "SELECT", { column: "<i>c</i>" }),
      row("table", "s.‮elbat", "SELECT​"),
      row("routine", "DOMAIN\\user.f()", "EXECUTE"),
      row("table", long, "SELECT"),
    ],
  });
  expect(document.body.querySelector("img, b, i, script")).toBeNull();
  expect(document.body.textContent).not.toMatch(/[‪-‮⁦-⁩​-‏]/);
  expect(document.body.outerHTML).not.toMatch(/[‪-‮⁦-⁩​-‏]/);
  const rows = dataRows();
  expect(rows[0].slice(1, 4)).toEqual([`<img src=x onerror="alert(1)">`, "<i>c</i>", "SELECT"]);
  expect(rows[1].slice(1, 4)).toEqual(["s.\\xe2\\x80\\xaeelbat", "", "SELECT\\xe2\\x80\\x8b"]);
  // A backslash is doubled, so the label never reads like an escape of another name.
  expect(rows[3][1]).toBe("DOMAIN\\\\user.f()");
  // A megabyte of name: its start, its length and a fingerprint; the whole label in the tooltip when cut.
  const cut = strings.keySidebar.longName("o".repeat(LABEL_MAX), long.length, fingerprint(long));
  expect(rows[2][1]).toBe(cut);
  const cell = [...table().querySelectorAll("td")].find((td) => td.textContent === cut) as HTMLElement;
  expect(cell).toHaveClass("truncate");
  expect(cell.getAttribute(TIP_ATTR)).toBe(cut);
  expect(cell).toHaveAttribute(TIP_OVERFLOW_ATTR);
  expect(document.body.outerHTML.length).toBeLessThan(60_000);
});

test("thousands_of_rows: a bounded window is drawn, Previous and Next move it, the filter reaches every row", async () => {
  const rows = Array.from({ length: MAX_PRIVILEGE_ROWS }, (_, i) =>
    row(i < 10 ? "database" : "table", `s.t${String(i).padStart(4, "0")}`, "SELECT"),
  );
  const { user } = show({ privileges: rows, truncated: true });
  expect(dataRows()).toHaveLength(MAX_SHOWN_PRIVILEGES);
  const shownNote = () => document.querySelector("button")?.parentElement?.querySelector("p")?.textContent;
  expect(shownNote()).toBe(S.rowsShown(1, MAX_SHOWN_PRIVILEGES, MAX_PRIVILEGE_ROWS));
  const [previous, next] = [...document.querySelectorAll("button")];
  expect([previous.textContent, next.textContent]).toEqual([S.previousRows, S.nextRows]);
  // Off at the start, but still a focusable button.
  expect(previous).toHaveAttribute("aria-disabled", "true");
  await user.click(next);
  expect(shownNote()).toBe(S.rowsShown(MAX_SHOWN_PRIVILEGES + 1, 2 * MAX_SHOWN_PRIVILEGES, MAX_PRIVILEGE_ROWS));
  expect(dataRows()[0][1]).toBe(`s.t${String(MAX_SHOWN_PRIVILEGES).padStart(4, "0")}`);
  // The section continues on this window: its head is drawn again, with its whole count.
  expect(sectionHeads()).toEqual([S.scopeSection(S.scope.table, MAX_PRIVILEGE_ROWS - 10)]);
  expect(previous).not.toHaveAttribute("aria-disabled");
  await user.click(previous);
  expect(sectionHeads()).toEqual([S.scopeSection(S.scope.database, 10), S.scopeSection(S.scope.table, MAX_PRIVILEGE_ROWS - 10)]);
  // The last row of 5,000 is found by the filter, though it is not drawn.
  expect(dataRows().some((r) => r[1] === "s.t4999")).toBe(false);
  await user.click(filterField());
  await user.paste("t4999");
  expect(dataRows()).toEqual([[S.scope.table, "s.t4999", "", "SELECT", S.no, S.directGrant]]);
  expect(document.querySelector("button")).toBeNull();
  expect(document.querySelector('[role="status"]')).toHaveTextContent(S.privilegeCount(1, MAX_PRIVILEGE_ROWS));
}, 60_000);

test("no_secret_in_privilege_rows: fields the wire types do not name are nowhere in the page", () => {
  const secret = "hunter2-S3cret";
  const hash = "SCRAM-SHA-256$4096:c2FsdA==$c3RvcmVk";
  // Own `__proto__` and `constructor` keys at every level, as a JSON answer can carry them.
  const raw = JSON.parse(`{
    "account": { "name": "app", "host": "%", "password": "${secret}", "__proto__": { "x": "${secret}" } },
    "kind": "user",
    "password": "${secret}",
    "rolpassword": "${hash}",
    "constructor": "${hash}",
    "__proto__": { "polluted": "${secret}" },
    "database": "shop",
    "privileges": [
      { "scope": "table", "object": "s.t", "column": null, "privilege": "SELECT", "grantable": true, "via": "owner",
        "password": "${secret}", "rolpassword": "${hash}", "constructor": "${hash}", "__proto__": { "privilege": "${secret}" },
        "extra": { "password": "${secret}" } },
      { "scope": "column", "object": "s.t", "column": "c", "privilege": "UPDATE", "grantable": false, "via": null,
        "authenticationString": "${hash}" }
    ],
    "limitations": []
  }`);
  const detail = readAccountDetail(raw, ME);
  if (!detail) throw new Error("not a detail");
  render(<Harness detail={detail} />);
  expect(dataRows()).toHaveLength(2);
  const everything = document.documentElement.outerHTML;
  for (const leaked of [secret, hash, "password", "rolpassword", "authenticationString", "polluted"]) {
    expect(everything, leaked).not.toContain(leaked);
  }
  // Nothing was copied into the global prototype by the answer either.
  expect(({} as Record<string, unknown>).polluted).toBeUndefined();
  expect(within(table()).getAllByText("s.t")).toHaveLength(2);
});

// ---- Never understate what the account can do ----

test("superuser_is_said_first: a PostgreSQL superuser who owns nothing reads that checks do not apply, not 'no privilege'", () => {
  const { unmount } = show({
    attributes: [{ key: "superuser", value: "true" }],
    database: "shop",
    privileges: [row("database", "shop", "CONNECT", { via: "public" }), row("database", "shop", "TEMPORARY", { via: "public" })],
  });
  const notes = [...document.querySelectorAll("ul > li")].map((li) => li.textContent);
  expect(notes[0]).toBe(S.bypass.superuser);
  // Said in the base text colour and bold, before every other note.
  expect(screen.getByText(S.bypass.superuser)).toHaveClass("font-semibold", "text-text");
  unmount();
  // No row at all: not "No privilege is listed".
  show({ attributes: [{ key: "superuser", value: "true" }], privileges: [] });
  expect(screen.getByText(S.bypass.superuser)).toBeVisible();
  expect(screen.getByText(S.noDirectPrivilegesSuperuser)).toBeVisible();
  expect(screen.queryByText(S.noPrivileges)).toBeNull();
});

test("bypass_attributes: BYPASSRLS and REPLICATION each get their own line; a false one says nothing", () => {
  show({
    attributes: [
      { key: "superuser", value: "false" },
      { key: "bypassRls", value: "true" },
      { key: "replication", value: "true" },
    ],
    privileges: [row("table", "s.t", "SELECT")],
  });
  expect(screen.getByText(S.bypass.bypassRls)).toBeVisible();
  expect(screen.getByText(S.bypass.replication)).toBeVisible();
  expect(screen.queryByText(S.bypass.superuser)).toBeNull();
});

test("member_of_roles_without_direct_grant: the empty list points to the Roles tab, never 'no privilege'", () => {
  const { unmount } = show({ memberOf: [{ role: { name: "pg_write_all_data", host: null }, admin: false }], privileges: [] });
  expect(screen.getByText(S.noDirectPrivileges)).toBeVisible();
  expect(S.noDirectPrivileges).toMatch(/Roles tab/);
  expect(screen.queryByText(S.noPrivileges)).toBeNull();
  unmount();
  // Memberships that could not be read: unknown, so never "none".
  const second = show({ limitations: ["rolesHidden"], privileges: [] });
  expect(screen.getByText(S.noDirectPrivilegesRolesUnknown)).toBeVisible();
  expect(screen.queryByText(S.noPrivileges)).toBeNull();
  second.unmount();
  // A membership the server sent in a form this version cannot read counts as one.
  const third = show({ memberOf: [{ role: "readers", admin: true }], privileges: [] });
  expect(screen.queryByText(S.noPrivileges)).toBeNull();
  third.unmount();
  // Nothing at all: then "No privilege is listed", with the line that says what is not included.
  show({ privileges: [] });
  expect(screen.getByText(S.noPrivileges)).toBeVisible();
  expect(screen.getByText(S.notIncluded.postgres)).toBeVisible();
});

test("not_included_line: one fixed line per server family says what its reader leaves out", () => {
  for (const flavor of ["postgres", "mysql", "mariadb"] as const) {
    const { unmount } = show({ privileges: [row("table", "s.t", "SELECT")] }, flavor);
    expect(screen.getByText(S.notIncluded[flavor])).toBeVisible();
    expect(S.notIncluded[flavor]).toMatch(/through roles/);
    unmount();
  }
  expect(S.notIncluded.postgres).toMatch(/PUBLIC/);
  expect(S.notIncluded.postgres).toMatch(/default privileges/);
  expect(S.notIncluded.mysql).toMatch(/PROXY/);
  expect(S.notIncluded.mariadb).toMatch(/PROXY/);
  expect(S.notIncluded.mariadb).toMatch(/PUBLIC role/);
  // A workspace that does not say its family: roles only, which every reader leaves out.
  show({ privileges: [] }, null);
  expect(screen.getByText(S.notIncluded.unknown)).toBeVisible();
});

test("typed_as_shown: a name typed the way the cell shows it (DOMAIN\\\\user) finds its row", async () => {
  const { user } = show({ privileges: [row("table", "DOMAIN\\user.t", "SELECT"), row("table", "x.y", "SELECT")] });
  const shown = dataRows()[0][1] ?? "";
  expect(shown).toBe("DOMAIN\\\\user.t");
  await user.click(filterField());
  await user.paste(shown);
  expect(document.querySelector('[role="status"]')).toHaveTextContent(S.privilegeCount(1, 2));
  expect(dataRows().map((r) => r[1])).toEqual(["DOMAIN\\\\user.t"]);
});

test("unreadable_rows_are_counted: malformed rows are said, an unknown via or grantable reads Unknown", () => {
  show({
    privileges: [
      row("table", "s.t", "SELECT", { via: 5, grantable: "yes" }),
      { scope: 7, object: "s.t", column: null, privilege: "SELECT", grantable: false, via: null },
      "garbage",
    ],
  });
  expect(screen.getByText(S.rowsUnreadable(2))).toBeVisible();
  expect(dataRows()).toEqual([[S.scope.table, "s.t", "", "SELECT", S.unknownValue, S.unknownValue]]);
  expect(dataRows()[0][5]).not.toBe(S.directGrant);
});
