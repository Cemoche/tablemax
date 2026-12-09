import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { AccountDetail, AccountList, AccountRef, AccountSummary, RoleGrant } from "../../lib/types";
import { type AccountDetailRead, MAX_ROLE_GRANTS, MAX_SHOWN_ROLE_GRANTS, readAccountDetail } from "./accountRows";
import { RolesPanel } from "./RolesPanel";
import { UsersDialog } from "./UsersDialog";

vi.mock("../../lib/ipc");

const S = strings.users;

const summary = (name: string, host: string | null = null, over: Partial<AccountSummary> = {}): AccountSummary => ({
  account: { name, host },
  kind: "user",
  system: false,
  locked: false,
  ...over,
});
const grant = (name: string, host: string | null, admin = false): RoleGrant => ({ role: { name, host }, admin });

function detailFrom(account: AccountRef, over: Record<string, unknown>): AccountDetailRead {
  const detail = readAccountDetail({ account, kind: "user", ...over }, account);
  if (!detail) throw new Error("not a detail");
  return detail;
}

/** The rows of a section's table, each as its cells' text (spaces collapsed, as they are drawn). */
const sectionRows = (title: string) => {
  const section = screen.getByRole("region", { name: title });
  return [...section.querySelectorAll("tbody tr")].map((tr) =>
    [...tr.querySelectorAll("td")].map((td) => td.textContent?.replace(/\s+/g, " ")),
  );
};

let writeText: ReturnType<typeof vi.fn<(text: string) => Promise<void>>>;

beforeEach(() => {
  vi.resetAllMocks();
  writeText = vi.fn(async () => {});
});

afterEach(() => {
  vi.restoreAllMocks();
});

test("member_of_and_members_both_ways: the admin option in words, the type the list gives", () => {
  const accounts = [summary("app", "%"), summary("readers", "%", { kind: "role", locked: true }), summary("auditor", "localhost")];
  const detail = detailFrom(
    { name: "readers", host: "%" },
    { kind: "role", memberOf: [grant("base", "%")], members: [grant("app", "%", true), grant("auditor", "localhost")] },
  );
  render(<RolesPanel detail={detail} accounts={accounts} onPick={() => {}} />);
  expect(within(screen.getByRole("region", { name: S.memberOf })).getByRole("table", { name: S.memberOf })).toBeVisible();
  // `base@%` is not in the account list: said so, and it is not a button.
  expect(sectionRows(S.memberOf)).toEqual([["base @%", S.notListed, S.no]]);
  expect(within(screen.getByRole("region", { name: S.memberOf })).queryByRole("button")).toBeNull();
  expect(sectionRows(S.members)).toEqual([
    ["app @%", S.kind.user, S.yes],
    ["auditor @localhost", S.kind.user, S.no],
  ]);
  // Listed accounts are buttons named by their two parts.
  const members = within(screen.getByRole("region", { name: S.members })).getAllByRole("button");
  expect(members.map((b) => b.getAttribute("aria-label"))).toEqual([S.said("app", "%"), S.said("auditor", "localhost")]);
  expect(members[0].getAttribute(TIP_ATTR)).toBe(S.said("app", "%"));
  // Admin option is a word under its own header, never a colour.
  const head = [...screen.getByRole("region", { name: S.members }).querySelectorAll("thead th")].map((th) => th.textContent);
  expect(head).toEqual([S.memberColumn, S.typeColumn, S.adminColumn]);
});

test("inheritance_is_not_claimed: the tab says inherited privileges are not shown, and never that a membership inherits", () => {
  const detail = detailFrom({ name: "app", host: null }, { memberOf: [grant("readers", null, true)] });
  render(<RolesPanel detail={detail} accounts={[summary("app"), summary("readers", null, { kind: "role" })]} onPick={() => {}} />);
  expect(screen.getByText(S.inheritedNote)).toBeVisible();
  const text = document.body.textContent ?? "";
  // No word that would present inheritance as known (PostgreSQL 16 options are not in the answer).
  expect(text.replace(S.inheritedNote, "")).not.toMatch(/inherit/i);
});

test("kind_is_what_the_list_says: a MySQL role that is a user account and a MariaDB role of the same name are told apart by host", () => {
  const accounts = [
    // MySQL: a role nobody received yet is listed as a user (locked) by the backend; it stays one here.
    summary("readers", "%", { kind: "user", locked: true }),
    // MariaDB: a role has no host.
    summary("readers", null, { kind: "role" }),
    summary("pg_monitor", null, { kind: "role", system: true }),
  ];
  const detail = detailFrom(
    { name: "app", host: "%" },
    { memberOf: [grant("readers", "%"), grant("readers", null, true), grant("pg_monitor", null), grant("readers", "")] },
  );
  render(<RolesPanel detail={detail} accounts={accounts} onPick={() => {}} />);
  expect(sectionRows(S.memberOf)).toEqual([
    ["readers @%", `${S.kind.user}${S.locked}`, S.no],
    ["readers", S.kind.role, S.yes],
    ["pg_monitor", `${S.kind.role}${S.system}`, S.no],
    // An empty host is a host, not "no host": not the MariaDB role, and not listed.
    ["readers @", S.notListed, S.no],
  ]);
});

test("roles_hidden_never_reads_as_none: an empty list under rolesHidden says it could not be read", () => {
  const detail = detailFrom({ name: "app", host: "%" }, { limitations: ["rolesHidden"] });
  const { unmount } = render(<RolesPanel detail={detail} accounts={[summary("app", "%")]} onPick={() => {}} />);
  expect(screen.getByText(S.limitation.rolesHidden)).toBeVisible();
  expect(screen.getAllByText(S.rolesNotRead)).toHaveLength(2);
  expect(screen.queryByText(S.noMemberOf)).toBeNull();
  expect(screen.queryByText(S.noMembers)).toBeNull();
  unmount();
  render(<RolesPanel detail={detailFrom({ name: "app", host: "%" }, {})} accounts={[]} onPick={() => {}} />);
  expect(screen.getByText(S.noMemberOf)).toBeVisible();
  expect(screen.getByText(S.noMembers)).toBeVisible();
});

test("long_membership_lists: cut lists say so, a bounded number of rows is drawn, Next reaches the others", async () => {
  const grants = Array.from({ length: MAX_ROLE_GRANTS + 1 }, (_, i) => grant(`m${String(i).padStart(4, "0")}`, null));
  const detail = detailFrom({ name: "big", host: null }, { kind: "role", members: grants });
  expect(detail.membersCut).toBe(true);
  render(<RolesPanel detail={detail} accounts={[]} onPick={() => {}} />);
  const members = screen.getByRole("region", { name: S.members });
  expect(within(members).getByText(S.grantsCut(MAX_ROLE_GRANTS))).toBeVisible();
  expect(members.querySelectorAll("tbody tr")).toHaveLength(MAX_SHOWN_ROLE_GRANTS);
  expect(within(members).getByText(S.rowsShown(1, MAX_SHOWN_ROLE_GRANTS, MAX_ROLE_GRANTS))).toBeVisible();
  const next = [...members.querySelectorAll("button")].find((b) => b.textContent === S.nextRows) as HTMLElement;
  await userEvent.click(next);
  expect(members.querySelector("tbody tr td")).toHaveTextContent(`m${String(MAX_SHOWN_ROLE_GRANTS).padStart(4, "0")}`);
  // "Member of" is not cut, and says nothing about it.
  expect(within(screen.getByRole("region", { name: S.memberOf })).queryByText(S.grantsCut(MAX_ROLE_GRANTS))).toBeNull();
}, 60_000);

test("untrusted_role_names_are_inert_text: markup is text, hidden characters written out, backslashes doubled", () => {
  const detail = detailFrom(
    { name: "app", host: null },
    { memberOf: [grant("<img src=x onerror=alert(1)>", null), grant("‮nimda", null), grant("DOMAIN\\user", null)] },
  );
  render(<RolesPanel detail={detail} accounts={[summary("DOMAIN\\user", null, { kind: "role" })]} onPick={() => {}} />);
  expect(document.body.querySelector("img")).toBeNull();
  expect(document.body.outerHTML).not.toMatch(/[‪-‮⁦-⁩​-‏]/);
  expect(sectionRows(S.memberOf).map((r) => r[0])).toEqual(["<img src=x onerror=alert(1)>", "\\xe2\\x80\\xaenimda", "DOMAIN\\\\user"]);
  expect(screen.getByRole("button", { name: "DOMAIN\\\\user" })).toBeVisible();
});

// ---- Through the dialog: picking a role selects it in the list ----

const workspace = { id: "w1", name: "Shop" };
const listbox = () => document.querySelector<HTMLElement>('[role="listbox"]') as HTMLElement;
const options = () => [...listbox().querySelectorAll<HTMLElement>('[role="option"]')];
const detailPane = () => screen.getByRole("region", { name: S.detail });
const nameShown = () => within(detailPane()).getByText(S.name).nextElementSibling?.textContent;

async function openDialog(list: AccountList, details: (a: AccountRef) => Partial<AccountDetail>) {
  vi.mocked(ipc.usersList).mockResolvedValue(list);
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) => ({
    account,
    kind: "user",
    attributes: [],
    memberOf: [],
    members: [],
    privileges: [],
    truncated: false,
    database: null,
    limitations: [],
    ...details(account),
  }));
  const user = userEvent.setup();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  render(<UsersDialog workspace={workspace} onClose={() => {}} />);
  await waitFor(() => expect(options().length).toBeGreaterThan(0));
  return user;
}

test("roles_lists_and_navigation: a role picked in the Roles tab is selected in the list, its row focused, the tab kept", async () => {
  const list: AccountList = {
    accounts: [
      summary("alice"),
      summary("bob"),
      summary("pg_read_all_data", null, { kind: "role", system: true }),
      summary("readers", null, { kind: "role" }),
    ],
    limitations: [],
  };
  const user = await openDialog(list, (a) =>
    a.name === "alice"
      ? { memberOf: [grant("readers", null, true), grant("pg_read_all_data", null)] }
      : a.name === "readers"
        ? { kind: "role", members: [grant("alice", null, true)] }
        : {},
  );
  await user.click(within(detailPane()).getByRole("tab", { name: S.tabs.roles }));
  const roles = await within(detailPane()).findByRole("tabpanel", { name: S.tabs.roles });
  await waitFor(() => expect(within(roles).getAllByRole("button")).toHaveLength(2));
  // A visible role: selected, its detail read, its row focused; the Roles tab stays chosen.
  await user.click(within(roles).getByRole("button", { name: "readers" }));
  await waitFor(() => expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: "readers", host: null }));
  const readersRow = options().find((o) => o.getAttribute("aria-label")?.startsWith("readers")) as HTMLElement;
  await waitFor(() => expect(readersRow).toHaveFocus());
  expect(readersRow).toHaveAttribute("aria-selected", "true");
  expect(within(detailPane()).getByRole("tab", { name: S.tabs.roles })).toHaveAttribute("aria-selected", "true");
  await waitFor(() => expect(nameShown()).toBe("readers"));
  expect(sectionRows(S.members)).toEqual([["alice", S.kind.user, S.yes]]);

  // Back to alice, then a system role: "Show system accounts" is ticked to show it.
  await user.click(within(detailPane()).getByRole("button", { name: "alice" }));
  await waitFor(() => expect(nameShown()).toBe("alice"));
  const checkbox = screen.getByRole("checkbox", { name: S.showSystem });
  expect(checkbox).not.toBeChecked();
  await user.click(await within(detailPane()).findByRole("button", { name: "pg_read_all_data" }));
  expect(checkbox).toBeChecked();
  await waitFor(() => expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: "pg_read_all_data", host: null }));
  const systemRow = options().find((o) => o.getAttribute("aria-label")?.startsWith("pg_read_all_data")) as HTMLElement;
  await waitFor(() => expect(systemRow).toHaveFocus());
});

test("a role hidden by the filter: the filter is cleared to show it", async () => {
  const list: AccountList = { accounts: [summary("alice"), summary("readers", null, { kind: "role" })], limitations: [] };
  const user = await openDialog(list, (a) => (a.name === "alice" ? { memberOf: [grant("readers", null)] } : {}));
  const filter = screen.getByRole("textbox", { name: S.filter });
  await user.type(filter, "ali");
  expect(options()).toHaveLength(1);
  await user.click(within(detailPane()).getByRole("tab", { name: S.tabs.roles }));
  await user.click(await within(detailPane()).findByRole("button", { name: "readers" }));
  expect(filter).toHaveValue("");
  await waitFor(() => expect(options().find((o) => o.getAttribute("aria-selected") === "true")).toHaveAccessibleName(/^readers/));
  await waitFor(() => expect(document.activeElement?.getAttribute("role")).toBe("option"));
});

test("no_secret_in_role_grants: fields the wire types do not name are nowhere in the page or the clipboard", async () => {
  const secret = "hunter2-S3cret";
  const hash = "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19";
  const list: AccountList = { accounts: [summary("app", "%"), summary("readers", "%", { kind: "role" })], limitations: [] };
  vi.mocked(ipc.usersList).mockResolvedValue(list);
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) =>
    JSON.parse(`{
      "account": { "name": ${JSON.stringify(account.name)}, "host": ${JSON.stringify(account.host)}, "password": "${secret}" },
      "kind": "user", "attributes": [], "privileges": [], "truncated": false, "database": null, "limitations": [],
      "memberOf": [
        { "role": { "name": "readers", "host": "%", "password": "${secret}", "__proto__": { "name": "${secret}" } },
          "admin": true, "rolpassword": "${hash}", "constructor": "${hash}", "__proto__": { "admin": "${secret}" } }
      ],
      "members": [ { "role": { "name": "app", "host": "%", "authenticationString": "${hash}" }, "admin": false, "password": "${secret}" } ],
      "rolpassword": "${hash}"
    }`) as AccountDetail,
  );
  const user = userEvent.setup();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  render(<UsersDialog workspace={workspace} onClose={() => {}} />);
  await waitFor(() => expect(options().length).toBe(2));
  await user.click(within(detailPane()).getByRole("tab", { name: S.tabs.roles }));
  await user.click(await within(detailPane()).findByRole("button", { name: S.said("readers", "%") }));
  await waitFor(() => expect(nameShown()).toBe("readers"));
  await user.click(screen.getByRole("button", { name: S.copyName }));
  await user.click(screen.getByRole("button", { name: S.copyHost }));
  const everything = document.documentElement.outerHTML;
  for (const leaked of [secret, hash, "password", "rolpassword", "authenticationString"]) {
    expect(everything, leaked).not.toContain(leaked);
  }
  expect(writeText.mock.calls).toEqual([["readers"], ["%"]]);
  // Only the two parts of the identity went back to the backend.
  for (const [, sent] of vi.mocked(ipc.userDetail).mock.calls) expect(Object.keys(sent).sort()).toEqual(["host", "name"]);
});

test("unreadable_memberships: an admin option that is not a boolean reads Unknown; malformed entries are counted, never 'none'", () => {
  const detail = detailFrom(
    { name: "app", host: null },
    { memberOf: [{ role: { name: "readers", host: null }, admin: "yes" }, { role: 5 }], members: [null] },
  );
  render(<RolesPanel detail={detail} accounts={[summary("readers", null, { kind: "role" })]} onPick={() => {}} />);
  expect(sectionRows(S.memberOf)).toEqual([["readers", S.kind.role, S.unknownValue]]);
  expect(within(screen.getByRole("region", { name: S.memberOf })).getByText(S.rowsUnreadable(1))).toBeVisible();
  // "Members" got one entry it could not read: not "No account is a member of this one".
  const members = screen.getByRole("region", { name: S.members });
  expect(within(members).getByText(S.rowsUnreadable(1))).toBeVisible();
  expect(within(members).getByText(S.rolesNotRead)).toBeVisible();
  expect(within(members).queryByText(S.noMembers)).toBeNull();
});

test("memberships past 5,000 are reachable: the window covers every one received", () => {
  const grants = Array.from({ length: 6000 }, (_, i) => grant(`m${i}`, null));
  const detail = detailFrom({ name: "big", host: null }, { kind: "role", members: grants });
  render(<RolesPanel detail={detail} accounts={[]} onPick={() => {}} />);
  const members = screen.getByRole("region", { name: S.members });
  expect(within(members).getByText(S.rowsShown(1, MAX_SHOWN_ROLE_GRANTS, 6000))).toHaveAttribute("role", "status");
  expect(within(members).queryByText(S.grantsCut(MAX_ROLE_GRANTS))).toBeNull();
}, 60_000);
