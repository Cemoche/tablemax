import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { AccountDetail, AccountList, AccountRef, AccountSummary } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { expectModalFocus } from "../../test/modalFocus";
import { LABEL_MAX, fingerprint } from "../keys/keyLabel";
import { MAX_ACCOUNTS, MAX_PRIVILEGE_ROWS, MAX_SHOWN_ACCOUNTS } from "./accountRows";
import { UsersDialog } from "./UsersDialog";

vi.mock("../../lib/ipc");

const S = strings.users;
const workspace = { id: "w1", name: "Shop (staging)" };

const summary = (name: string, host: string | null = null, over: Partial<AccountSummary> = {}): AccountSummary => ({
  account: { name, host },
  kind: "user",
  system: false,
  locked: false,
  ...over,
});

const detailOf = (account: AccountRef, over: Partial<AccountDetail> = {}): AccountDetail => ({
  account,
  kind: "user",
  attributes: [],
  memberOf: [],
  members: [],
  privileges: [],
  truncated: false,
  database: null,
  limitations: [],
  ...over,
});

const pgList: AccountList = {
  accounts: [
    summary("alice"),
    summary("app_rw", null, { locked: true }),
    summary("bob"),
    summary("pg_monitor", null, { kind: "role", system: true }),
    summary("readers", null, { kind: "role" }),
  ],
  limitations: [],
};

const pgAttributes = [
  { key: "superuser", value: "false" },
  { key: "canLogin", value: "true" },
  { key: "connectionLimit", value: null },
  { key: "validUntil", value: "2027-01-01 00:00:00+00" },
];

/** A promise settled by hand: a request that is still in flight. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

let writeText: ReturnType<typeof vi.fn<(text: string) => Promise<void>>>;

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(ipc.usersList).mockResolvedValue(pgList);
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) => detailOf(account, { attributes: pgAttributes }));
  writeText = vi.fn(async () => {});
});

afterEach(() => {
  vi.restoreAllMocks();
});

const dialog = () => screen.getByRole("dialog", { name: S.title });
// By selector, not by role: a role query walks every element, and some lists here draw 500 rows.
// (`loads_and_shows_general` checks that these are the listbox and the options by role.)
const listbox = () => document.querySelector<HTMLElement>('[role="listbox"]') as HTMLElement;
const options = () => [...listbox().querySelectorAll<HTMLElement>('[role="option"]')];
const filterField = () => document.querySelector<HTMLInputElement>('input[type="text"]') as HTMLInputElement;
const optionNames = () => options().map((o) => o.getAttribute("aria-label"));
const detailPane = () => screen.getByRole("region", { name: S.detail });
const selectedOption = () => options().find((o) => o.getAttribute("aria-selected") === "true");
/** The label / value pairs of the General tab, as shown (none while another tab is shown). */
const attributePairs = () => {
  const panel = within(detailPane()).queryByRole("tabpanel", { name: S.tabs.general });
  const dl = panel?.querySelector("dl");
  return [...(dl?.querySelectorAll("dt") ?? [])].map((dt) => [dt.textContent, dt.nextElementSibling?.textContent]);
};
const showTab = async (user: ReturnType<typeof userEvent.setup>, name: string) => {
  await user.click(within(detailPane()).getByRole("tab", { name }));
  return within(detailPane()).getByRole("tabpanel", { name });
};
const rowName = (account: string, ...marks: string[]) => S.rowLabel([account, ...marks]);

async function open(onClose = vi.fn()) {
  const user = userEvent.setup();
  // userEvent installs its own clipboard: ours goes over it.
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const view = render(<UsersDialog workspace={workspace} onClose={onClose} />);
  return { user, onClose, ...view };
}

test("loads_and_shows_general: the accounts on the left, the first one selected, its attributes on the right", async () => {
  const answer = deferred<AccountList>();
  vi.mocked(ipc.usersList).mockReturnValue(answer.promise);
  await open();
  const box = dialog();
  expect(box).toHaveAttribute("aria-modal", "true");
  // The connection is named in the dialog.
  expect(box).toHaveAccessibleDescription("Shop (staging)");
  // While the list is read: said once, no row.
  expect(screen.getByText(S.loading)).toHaveAttribute("role", "status");
  expect(listbox()).toHaveAttribute("aria-busy", "true");
  expect(options()).toHaveLength(0);

  await act(async () => answer.resolve(pgList));
  await waitFor(() => expect(options()).toHaveLength(4));
  expect(screen.getByRole("listbox", { name: S.accounts })).toBe(listbox());
  expect(within(listbox()).getAllByRole("option")).toEqual(options());
  expect(screen.getByRole("textbox", { name: S.filter })).toBe(filterField());
  expect(ipc.usersList).toHaveBeenCalledWith("w1");
  // The system role is hidden; each row says its type, and "Locked" in words.
  expect(optionNames()).toEqual([
    rowName("alice", S.kind.user),
    rowName("app_rw", S.kind.user, S.locked),
    rowName("bob", S.kind.user),
    rowName("readers", S.kind.role),
  ]);
  expect(within(options()[1]).getByText(S.locked)).toBeVisible();
  expect(within(options()[3]).getByText(S.kind.role)).toBeVisible();
  expect(screen.getByText(S.count(4, 5))).toHaveAttribute("role", "status");
  expect(listbox()).toHaveAttribute("aria-busy", "false");

  // The first account is selected and its detail read.
  expect(selectedOption()).toBe(options()[0]);
  await waitFor(() => expect(attributePairs()).toHaveLength(4));
  expect(ipc.userDetail).toHaveBeenCalledWith("w1", { name: "alice", host: null });
  expect(attributePairs()).toEqual([
    [S.attribute.superuser, S.no],
    [S.attribute.canLogin, S.yes],
    [S.attribute.connectionLimit, S.none],
    [S.attribute.validUntil, "2027-01-01 00:00:00+00"],
  ]);
  const pane = detailPane();
  expect(within(pane).getByText(S.name).nextElementSibling).toHaveTextContent("alice");
  expect(within(pane).queryByText(S.host)).toBeNull();
  expect(within(pane).getByText(S.kindLabel).nextElementSibling).toHaveTextContent(S.kind.user);
  // Read only, and it says so.
  expect(screen.getByText(S.readOnly)).toBeVisible();
  // The filter has the focus.
  expect(screen.getByRole("textbox", { name: S.filter })).toHaveFocus();
});

test("filter and Show system accounts narrow the list; the count follows", async () => {
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(4));
  const system = screen.getByRole("checkbox", { name: S.showSystem });
  expect(system).not.toBeChecked();
  await user.click(system);
  expect(optionNames()).toContain(rowName("pg_monitor", S.kind.role, S.system));
  expect(screen.getByText(S.count(5, 5))).toBeInTheDocument();
  await user.type(screen.getByRole("textbox", { name: S.filter }), "B");
  expect(optionNames()).toEqual([rowName("bob", S.kind.user)]);
  expect(screen.getByText(S.count(1, 5))).toBeInTheDocument();
  // The selected account is filtered out: no row is selected, its detail stays.
  expect(selectedOption()).toBeUndefined();
  expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("alice");
  await user.type(screen.getByRole("textbox", { name: S.filter }), "zzz");
  expect(options()).toHaveLength(0);
  expect(screen.getByText(S.empty)).toBeVisible();
});

test("an empty list says why: no account at all, or only hidden system accounts", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [summary("mysql.sys", "localhost", { system: true })], limitations: [] });
  const first = await open();
  expect(await screen.findByText(S.emptyHidden(1))).toBeVisible();
  expect(screen.getByText(S.noSelection)).toBeVisible();
  expect(ipc.userDetail).not.toHaveBeenCalled();
  first.unmount();
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [], limitations: [] });
  await open();
  expect(await screen.findByText(S.noAccounts)).toBeVisible();
});

test("keyboard_moves_in_the_list: one Tab stop, arrows, Home and End move and select, the detail follows", async () => {
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(4));
  // Roving focus: the selected row is the list's only Tab stop.
  expect(options().map((o) => o.tabIndex)).toEqual([0, -1, -1, -1]);
  await user.tab();
  await user.tab();
  expect(options()[0]).toHaveFocus();
  await user.keyboard("{ArrowDown}");
  expect(options()[1]).toHaveFocus();
  expect(selectedOption()).toBe(options()[1]);
  expect(options().map((o) => o.tabIndex)).toEqual([-1, 0, -1, -1]);
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("app_rw"));
  expect(within(detailPane()).getByText(S.locked)).toBeVisible();
  await user.keyboard("{End}");
  expect(options()[3]).toHaveFocus();
  expect(selectedOption()).toBe(options()[3]);
  await waitFor(() => expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: "readers", host: null }));
  expect(within(detailPane()).getByText(S.kindLabel).nextElementSibling).toHaveTextContent(S.kind.role);
  // As the other lists (moveMenuFocus): the ends wrap.
  await user.keyboard("{ArrowDown}");
  expect(options()[0]).toHaveFocus();
  await user.keyboard("{ArrowUp}");
  expect(options()[3]).toHaveFocus();
  await user.keyboard("{Home}");
  expect(options()[0]).toHaveFocus();
  expect(selectedOption()).toBe(options()[0]);
  // A key with a modifier is not the list's.
  await user.keyboard("{Control>}{ArrowDown}{/Control}");
  expect(options()[0]).toHaveFocus();
  // A click selects too.
  await user.click(options()[2]);
  expect(selectedOption()).toBe(options()[2]);
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("bob"));
});

test("Enter or Space selects the focused row when the selection is filtered out of the list", async () => {
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(4));
  // alice is selected; the filter leaves bob only.
  await user.type(screen.getByRole("textbox", { name: S.filter }), "b");
  expect(optionNames()).toEqual([rowName("bob", S.kind.user)]);
  expect(selectedOption()).toBeUndefined();
  // The first row is the Tab stop; reaching it selects nothing by itself.
  await user.tab();
  await user.tab();
  expect(options()[0]).toHaveFocus();
  expect(selectedOption()).toBeUndefined();
  await user.keyboard("{Enter}");
  expect(selectedOption()).toBe(options()[0]);
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("bob"));
  // Space does the same.
  await user.clear(screen.getByRole("textbox", { name: S.filter }));
  await user.type(screen.getByRole("textbox", { name: S.filter }), "read");
  act(() => options()[0].focus());
  await user.keyboard(" ");
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("readers"));
});

test("type_ahead_in_the_list: typing goes to the next account that starts with the text", async () => {
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(4));
  act(() => options()[0].focus());
  const now = vi.spyOn(Date, "now").mockReturnValue(1_000);
  await user.keyboard("b");
  expect(options()[2]).toHaveFocus();
  expect(selectedOption()).toBe(options()[2]);
  // After a pause a new text starts: "a" after bob wraps to alice, "a" again steps to app_rw.
  now.mockReturnValue(5_000);
  await user.keyboard("a");
  expect(options()[0]).toHaveFocus();
  await user.keyboard("a");
  expect(options()[1]).toHaveFocus();
  // Typed quickly, the letters make one text.
  now.mockReturnValue(9_000);
  await user.keyboard("re");
  expect(options()[3]).toHaveFocus();
  // Nothing starts with it: the focus stays; the filter did not take the keys.
  now.mockReturnValue(13_000);
  await user.keyboard("q");
  expect(options()[3]).toHaveFocus();
  expect(screen.getByRole("textbox", { name: S.filter })).toHaveValue("");
});

test("own_account_only_note: an account that may not read the others sees its own, and why", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue({
    accounts: [summary("reporting", "10.0.0.%")],
    limitations: ["ownAccountOnly"],
  });
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) =>
    detailOf(account, {
      attributes: [{ key: "authPlugin", value: "caching_sha2_password" }],
      limitations: ["ownAccountOnly", "rolesHidden", "routinesHidden"],
    }),
  );
  const { user } = await open();
  await waitFor(() => expect(attributePairs()).toHaveLength(1));
  // A partial result, not a blank dialog and not an error.
  expect(optionNames()).toEqual([rowName("reporting", S.hostPart("10.0.0.%"), S.kind.user)]);
  expect(screen.queryByRole("alert")).toBeNull();
  // The list's note once; the account's own notes in the tab each one concerns.
  expect(screen.getAllByText(S.limitation.ownAccountOnly)).toHaveLength(1);
  // General read an attribute: it is not said to be unreadable.
  expect(within(detailPane()).queryByText(S.attributesHidden)).toBeNull();
  expect(within(detailPane()).queryByText(S.limitation.rolesHidden)).toBeNull();
  // The notes are not live regions: the count is the only status of the list.
  expect(screen.getByText(S.limitation.ownAccountOnly).closest("[role='status'], [role='alert'], [aria-live]")).toBeNull();
  const privileges = await showTab(user, S.tabs.privileges);
  expect(within(privileges).getByText(S.privilegesMayBeMissing)).toBeVisible();
  expect(within(privileges).getByText(S.limitation.routinesHidden)).toBeVisible();
  // An empty list under a limitation is never "no privilege".
  expect(within(privileges).getByText(S.noPrivilegesRead)).toBeVisible();
  expect(within(privileges).queryByText(S.noPrivileges)).toBeNull();
  const roles = await showTab(user, S.tabs.roles);
  expect(within(roles).getByText(S.limitation.rolesHidden)).toBeVisible();
  expect(within(roles).getAllByText(S.rolesNotRead)).toHaveLength(2);
  expect(within(roles).queryByText(S.noMemberOf)).toBeNull();
});

test("own_account_only_empties_general: attributes that could not be read are said so, not 'no attribute'", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [summary("reporting", "%")], limitations: ["ownAccountOnly"] });
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) => detailOf(account, { limitations: ["ownAccountOnly"] }));
  await open();
  expect(await within(detailPane()).findByText(S.attributesHidden)).toBeVisible();
  expect(within(detailPane()).getByText(S.noAttributesRead)).toBeVisible();
  expect(within(detailPane()).queryByText(S.noAttributes)).toBeNull();
});

test("a limitation this version does not know is still said, by its key", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [summary("a")], limitations: ["constructor" as never] });
  await open();
  expect(await screen.findByText(S.limitationOther("constructor"))).toBeVisible();
});

test("no_editable_controls: the filters and the checkbox are the only inputs, and nothing writes", async () => {
  const { user } = await open();
  await waitFor(() => expect(attributePairs()).toHaveLength(4));
  const box = dialog();
  const inputs = () => [...box.querySelectorAll("input, textarea, select, [contenteditable], [role='textbox'], [role='combobox']")];
  expect(inputs()).toEqual([screen.getByRole("textbox", { name: S.filter }), screen.getByRole("checkbox", { name: S.showSystem })]);
  // The buttons close or copy; none edits.
  expect(within(box).getAllByRole("button").map((b) => b.textContent)).toEqual([S.close, S.copyName]);
  // The Privileges tab adds its two filters, nothing else; the Roles tab adds none.
  await showTab(user, S.tabs.privileges);
  expect(inputs()).toEqual([
    screen.getByRole("textbox", { name: S.filter }),
    screen.getByRole("checkbox", { name: S.showSystem }),
    screen.getByRole("combobox", { name: S.scopeFilter }),
    screen.getByRole("textbox", { name: S.privilegeFilter }),
  ]);
  await showTab(user, S.tabs.roles);
  expect(inputs()).toHaveLength(2);
  await showTab(user, S.tabs.general);
  // Only the two reads were ever called.
  await user.click(options()[1]);
  await user.keyboard("{Delete}{Enter}{F2}");
  const called = Object.entries(ipc)
    .filter(([, fn]) => vi.isMockFunction(fn) && fn.mock.calls.length > 0)
    .map(([name]) => name);
  expect(called.sort()).toEqual(["userDetail", "usersList"]);
});

test("error_is_announced: a list that cannot be read is an alert with Retry, and Retry reads it again", async () => {
  vi.mocked(ipc.usersList).mockRejectedValueOnce({ kind: "query", message: "permission denied\n  for view pg_roles" });
  const { user } = await open();
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(S.loadFailed("permission denied for view pg_roles"));
  expect(options()).toHaveLength(0);
  expect(ipc.userDetail).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: S.retry }));
  await waitFor(() => expect(options()).toHaveLength(4));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(ipc.usersList).toHaveBeenCalledTimes(2);
});

test("a detail that cannot be read is an alert in its own section: the list stays, Retry asks again", async () => {
  vi.mocked(ipc.userDetail).mockRejectedValueOnce({ kind: "query", message: "SELECT command denied to user 'x'@'%'" });
  const { user } = await open();
  const alert = await screen.findByRole("alert");
  expect(detailPane()).toContainElement(alert);
  expect(alert).toHaveTextContent(S.detailFailed("SELECT command denied to user 'x'@'%'"));
  // The list is whole, and the account is still named.
  expect(options()).toHaveLength(4);
  expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("alice");
  await user.click(within(detailPane()).getByRole("button", { name: S.retry }));
  await waitFor(() => expect(attributePairs()).toHaveLength(4));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(ipc.userDetail).toHaveBeenCalledTimes(2);
});

test("switching account while a detail loads shows only the last one", async () => {
  const answers = new Map<string, ReturnType<typeof deferred<AccountDetail>>>();
  vi.mocked(ipc.userDetail).mockImplementation((_ws, account) => {
    const d = deferred<AccountDetail>();
    answers.set(account.name, d);
    return d.promise;
  });
  const { user } = await open();
  await waitFor(() => expect(answers.has("alice")).toBe(true));
  // Pending: said in the section (not a live region), which is busy.
  const loading = within(detailPane()).getByText(S.detailLoading);
  expect(loading.closest("[aria-busy='true']")).not.toBeNull();
  expect(loading.closest("[role='status'], [role='alert'], [aria-live]")).toBeNull();
  await user.click(options()[2]);
  await user.click(options()[3]);
  // Alice answers late, with attributes that must never show under another name.
  await act(async () => answers.get("alice")?.resolve(detailOf({ name: "alice", host: null }, { attributes: [{ key: "superuser", value: "true" }] })));
  expect(attributePairs()).toEqual([]);
  expect(within(detailPane()).getByText(S.detailLoading)).toBeVisible();
  await waitFor(() => expect(answers.has("readers")).toBe(true));
  // Bob, selected in between, was never asked for.
  expect(answers.has("bob")).toBe(false);
  await act(async () => answers.get("readers")?.resolve(detailOf({ name: "readers", host: null }, { kind: "role", attributes: [{ key: "canLogin", value: "false" }] })));
  expect(attributePairs()).toEqual([[S.attribute.canLogin, S.no]]);
  expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("readers");
  expect(within(detailPane()).queryByText(S.detailLoading)).toBeNull();
});

test("escape_closes, and so does Close; closing abandons the reads in flight", async () => {
  const list = deferred<AccountList>();
  vi.mocked(ipc.usersList).mockReturnValue(list.promise);
  const { user, onClose, unmount } = await open();
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
  await user.click(screen.getByRole("button", { name: S.close }));
  expect(onClose).toHaveBeenCalledTimes(2);
  // The owner unmounts it; the list answers afterwards: no detail is asked for a closed dialog.
  unmount();
  await act(async () => list.resolve(pgList));
  expect(ipc.userDetail).not.toHaveBeenCalled();
});

test("Escape closes the topmost dialog only (the shared isTopModal rule): a dialog opened over it takes the key first", async () => {
  /** A modal over the dialog, as a confirmation would be: it traps the focus, so it is the top one. */
  function Over() {
    const ref = useRef<HTMLDivElement>(null);
    useModalFocus(ref);
    return <div ref={ref} role="dialog" aria-modal="true" aria-label="over" tabIndex={-1} className="outline-none focus-visible:focus-ring" />;
  }
  const onClose = vi.fn();
  const { rerender } = render(
    <>
      <UsersDialog workspace={workspace} onClose={onClose} />
      <Over />
    </>,
  );
  await waitFor(() => expect(options()).toHaveLength(4));
  await userEvent.keyboard("{Escape}");
  expect(onClose).not.toHaveBeenCalled();
  rerender(<UsersDialog workspace={workspace} onClose={onClose} />);
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
  // A held key closes nothing more.
  act(() => {
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", repeat: true, bubbles: true, cancelable: true }));
  });
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("modal focus: Tab stays inside and closing gives the focus back to the opener", async () => {
  await expectModalFocus(<UsersDialog workspace={workspace} onClose={() => {}} />);
});

// ---- The server's data is untrusted ----

test("no_secret_is_shown_or_copied: a key the wire types do not name is nowhere in the DOM, the clipboard or a request", async () => {
  const secret = "hunter2-S3cret";
  const hash = "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19";
  const leaky = { name: "app", host: "%", password: secret, authenticationString: hash };
  vi.mocked(ipc.usersList).mockResolvedValue({
    accounts: [{ account: leaky, kind: "user", system: false, locked: false, password: secret, rolpassword: hash }],
    limitations: [],
    password: secret,
  } as unknown as AccountList);
  vi.mocked(ipc.userDetail).mockResolvedValue({
    ...detailOf({ name: "app", host: "%" }, { attributes: [{ key: "authPlugin", value: "unix_socket", hash } as never] }),
    account: leaky,
    password: secret,
    authenticationString: hash,
  } as unknown as AccountDetail);
  const { user } = await open();
  await waitFor(() => expect(attributePairs()).toEqual([[S.attribute.authPlugin, "unix_socket"]]));
  await user.click(screen.getByRole("button", { name: S.copyName }));
  await user.click(screen.getByRole("button", { name: S.copyHost }));
  await user.click(options()[0]);
  // Everything the page holds: text, attributes, tooltips.
  const everything = document.documentElement.outerHTML;
  for (const leaked of [secret, hash, "password", "authenticationString", "rolpassword"]) {
    expect(everything, leaked).not.toContain(leaked);
  }
  // The copies are the two parts of the identity, exactly, and nothing else.
  expect(writeText.mock.calls).toEqual([["app"], ["%"]]);
  // What went back to the backend is the identity alone.
  for (const [, sent] of vi.mocked(ipc.userDetail).mock.calls) expect(sent).toEqual({ name: "app", host: "%" });
});

test("copy_name_and_host: each part is copied exactly as the backend gave it, and the result is said", async () => {
  const name = " odd\u202Ename@with'quote ";
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [summary(name, "c@d")], limitations: [] });
  const { user } = await open();
  await waitFor(() => expect(ipc.userDetail).toHaveBeenCalledWith("w1", { name, host: "c@d" }));
  await user.click(await screen.findByRole("button", { name: S.copyName }));
  expect(writeText).toHaveBeenLastCalledWith(name);
  expect(await within(detailPane()).findByText(S.copied)).toHaveAttribute("role", "status");
  await user.click(screen.getByRole("button", { name: S.copyHost }));
  expect(writeText).toHaveBeenLastCalledWith("c@d");
  // A refused copy says so.
  writeText.mockRejectedValueOnce(new Error("denied"));
  await user.click(screen.getByRole("button", { name: S.copyName }));
  expect(await within(detailPane()).findByText(S.copyFailed)).toBeVisible();
});

test("untrusted_names_are_inert_text: markup is text, hidden and reordering characters are written out, the two parts stay apart", async () => {
  const markup = `<img src=x onerror="alert(1)"><b>root</b>`;
  vi.mocked(ipc.usersList).mockResolvedValue({
    accounts: [summary(markup, "<i>%</i>"), summary("\u202Enimda", "\u200Blocalhost"), summary("a@b", "c"), summary("a", "b@c"), summary("", "localhost")],
    limitations: [],
  });
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) =>
    detailOf(account, { attributes: [{ key: "<u>key</u>", value: "<script>alert(2)</script>\u202E" }] }),
  );
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(5));
  const box = dialog();
  // No element was made from the server's text.
  expect(box.querySelector("img, b, i, u, script, a")).toBeNull();
  expect(options()[0]).toHaveTextContent(`${markup} @<i>%</i>`);
  await waitFor(() => expect(attributePairs()).toEqual([["<u>key</u>", "<script>alert(2)</script>\\xe2\\x80\\xae"]]));
  // No raw override, zero-width or control character reaches the page.
  expect(box.textContent).not.toMatch(/[\u202A-\u202E\u2066-\u2069\u200B-\u200F\u0000-\u0008]/);
  expect(box.outerHTML).not.toMatch(/[\u202A-\u202E\u2066-\u2069\u200B-\u200F]/);
  expect(options()[1]).toHaveTextContent("\\xe2\\x80\\xaenimda @\\xe2\\x80\\x8blocalhost");
  // `a@b`@`c` and `a`@`b@c` are two rows whose parts are separate elements, as given, with a
  // rule drawn between them: their text, their accessible name and their tooltip all differ.
  const parts = (o: HTMLElement) => [...(o.firstElementChild?.children ?? [])].map((el) => el.textContent);
  expect(parts(options()[2])).toEqual(["a@b", "", S.atHost("c")]);
  expect(parts(options()[3])).toEqual(["a", "", S.atHost("b@c")]);
  for (const o of [options()[2], options()[3]]) expect(o.querySelector("[data-host-rule]")).toHaveClass("border-l");
  expect(options()[2]).toHaveTextContent(/^a@b @c/);
  expect(options()[3]).toHaveTextContent(/^a @b@c/);
  expect(options()[2].textContent).not.toBe(options()[3].textContent);
  expect(options()[2]).toHaveAccessibleName("a@b, host c, User");
  expect(options()[3]).toHaveAccessibleName("a, host b@c, User");
  expect(options()[2].firstElementChild?.getAttribute(TIP_ATTR)).toBe("a@b, host c");
  expect(options()[3].firstElementChild?.getAttribute(TIP_ATTR)).toBe("a, host b@c");
  // The one selected is the one asked for, by its parts.
  await user.click(options()[3]);
  await waitFor(() => expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: "a", host: "b@c" }));
  expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent(/^a$/);
  expect(within(detailPane()).getByText(S.host).nextElementSibling).toHaveTextContent(/^b@c$/);
  await user.click(options()[2]);
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent(/^a@b$/));
  expect(within(detailPane()).getByText(S.host).nextElementSibling).toHaveTextContent(/^c$/);
  // The anonymous account is named as such, and has no name to copy.
  expect(options()[4]).toHaveAccessibleName(rowName(S.anonymous, S.hostPart("localhost"), S.kind.user));
  await user.click(options()[4]);
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent(S.anonymous));
  expect(screen.queryByRole("button", { name: S.copyName })).toBeNull();
  expect(screen.getByRole("button", { name: S.copyHost })).toBeVisible();
});

test("two_different_accounts_never_look_the_same: a trailing space and a literal backslash escape differ in the row, its name and the detail", async () => {
  const spaced = "a ";
  const literal = "a\\x20";
  const override = "\u202Eroot";
  const spelled = "\\xe2\\x80\\xaeroot";
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [spaced, literal, override, spelled].map((n) => summary(n)), limitations: [] });
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(4));
  const shown = async (index: number) => {
    await user.click(options()[index]);
    await waitFor(() => expect(selectedOption()).toBe(options()[index]));
    return {
      text: options()[index].firstElementChild?.textContent,
      name: options()[index].getAttribute("aria-label"),
      detail: within(detailPane()).getByText(S.name).nextElementSibling?.textContent,
    };
  };
  const rows = [await shown(0), await shown(1), await shown(2), await shown(3)];
  expect(rows[0]).toEqual({ text: "a\\x20", name: rowName("a\\x20", S.kind.user), detail: "a\\x20" });
  expect(rows[1]).toEqual({ text: "a\\\\x20", name: rowName("a\\\\x20", S.kind.user), detail: "a\\\\x20" });
  expect(rows[2].text).toBe("\\xe2\\x80\\xaeroot");
  expect(rows[3].text).toBe("\\\\xe2\\\\x80\\\\xaeroot");
  for (const key of ["text", "name", "detail"] as const) {
    expect(new Set(rows.map((r) => r[key])).size, key).toBe(4);
  }
  // The one selected is asked for, and copied, by its own exact name.
  await waitFor(() => expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: spelled, host: null }));
  expect(vi.mocked(ipc.userDetail).mock.calls[0][1]).toEqual({ name: spaced, host: null });
  await user.click(screen.getByRole("button", { name: S.copyName }));
  expect(writeText).toHaveBeenLastCalledWith(spelled);
});

test("long_names_are_cut_for_display: a bounded label with a tooltip when cut, the exact value by Copy", async () => {
  const long = "u".repeat(LABEL_MAX * 40);
  const longHost = "h".repeat(LABEL_MAX * 40);
  const cut = (text: string) => strings.keySidebar.longName(text.slice(0, LABEL_MAX), text.length, fingerprint(text));
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [summary(long, longHost)], limitations: [] });
  vi.mocked(ipc.userDetail).mockRejectedValue({ kind: "query", message: `no such account ${long}` });
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(1));
  await screen.findByRole("alert");
  // The megabyte of name is not in the page, in any text, label or tooltip.
  expect(dialog().outerHTML.length).toBeLessThan(40_000);
  const label = options()[0].firstElementChild as HTMLElement;
  expect(label).toHaveClass("truncate");
  expect(label.getAttribute(TIP_ATTR)).toBe(S.said(cut(long), cut(longHost)));
  expect(label).toHaveAttribute(TIP_OVERFLOW_ATTR);
  expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent(cut(long));
  expect(within(detailPane()).getByText(S.host).nextElementSibling).toHaveTextContent(cut(longHost));
  // The whole name is one Copy away.
  await user.click(screen.getByRole("button", { name: S.copyName }));
  expect(writeText).toHaveBeenLastCalledWith(long);
});

test("unknown_attribute_keys_are_shown_as_text: __proto__ and constructor are rows like any other, never a lookup", async () => {
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) =>
    detailOf(account, {
      attributes: [
        { key: "__proto__", value: "p" },
        { key: "constructor", value: "c" },
        { key: "toString", value: null },
        { key: "futureKey", value: "true" },
        { key: "superuser", value: "true" },
      ],
    }),
  );
  await open();
  await waitFor(() => expect(attributePairs()).toHaveLength(5));
  expect(attributePairs()).toEqual([
    ["__proto__", "p"],
    ["constructor", "c"],
    ["toString", S.none],
    ["futureKey", "true"],
    [S.attribute.superuser, S.yes],
  ]);
  expect(dialog().textContent).not.toMatch(/function|\[object|native code/);
});

test("an account whose kind is not a text is of unknown type, not a user", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [summary("svc", null, { kind: 5 as never })], limitations: [] });
  await open();
  await waitFor(() => expect(optionNames()).toEqual([rowName("svc", S.unknownKind)]));
  expect(within(detailPane()).getByText(S.kindLabel).nextElementSibling).toHaveTextContent(S.unknownKind);
  expect(screen.queryByText(S.kind.user)).toBeNull();
});

test("a kind this version does not know is shown as it came, not as a user", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: [summary("svc", null, { kind: "constructor" as never })], limitations: [] });
  await open();
  await waitFor(() => expect(optionNames()).toEqual([rowName("svc", "constructor")]));
});

// ---- Size ----

const numbered = (count: number) => Array.from({ length: count }, (_, i) => summary(`user${String(i).padStart(6, "0")}`));

test("a long list draws a bounded number of rows and says so; the filter reaches the others", async () => {
  const accounts = numbered(MAX_SHOWN_ACCOUNTS + 120);
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts, limitations: [] });
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(MAX_SHOWN_ACCOUNTS));
  expect(screen.getByText(S.capped(1, MAX_SHOWN_ACCOUNTS, accounts.length))).toBeVisible();
  expect(screen.getByText(S.count(accounts.length, accounts.length))).toBeInTheDocument();
  // An account past the rows drawn is one filter away (pasted: one redraw, not one per letter).
  expect(filterField()).toHaveFocus();
  await user.paste("user000619");
  expect(optionNames()).toEqual([rowName("user000619", S.kind.user)]);
  expect(screen.queryByText(S.capped(1, MAX_SHOWN_ACCOUNTS, accounts.length))).toBeNull();
});

test("the_filter_runs_over_every_account_the_server_listed: one far down a large PostgreSQL list is found, not said to be missing", async () => {
  // Past 10,000 (the cut this dialog had first): the backend returns up to 100,000 roles.
  const accounts = [...numbered(12_000), summary("zz_last_role", null, { kind: "role" })];
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts, limitations: [] });
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(MAX_SHOWN_ACCOUNTS));
  expect(filterField()).toHaveFocus();
  expect(screen.getByText(S.count(12_001, 12_001))).toBeInTheDocument();
  expect(screen.queryByText(S.listCut(MAX_ACCOUNTS))).toBeNull();
  await user.paste("zz_last");
  expect(optionNames()).toEqual([rowName("zz_last_role", S.kind.role)]);
  expect(screen.getByText(S.count(1, 12_001))).toBeInTheDocument();
  expect(screen.queryByText(S.empty)).toBeNull();
  await user.clear(filterField());
  await user.paste("user011999");
  expect(optionNames()).toEqual([rowName("user011999", S.kind.user)]);
  await user.click(options()[0]);
  await waitFor(() => expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: "user011999", host: null }));
});

test("a list longer than the dialog keeps says that the server has more (a defence: the backends refuse before that)", async () => {
  expect(MAX_ACCOUNTS).toBe(100_000);
  const accounts = Array.from({ length: MAX_ACCOUNTS + 1 }, (_, i) => summary(`u${i}`));
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts, limitations: [] });
  await open();
  expect(await screen.findByText(S.listCut(MAX_ACCOUNTS))).toBeVisible();
  expect(screen.getByText(S.count(MAX_ACCOUNTS, MAX_ACCOUNTS))).toBeInTheDocument();
  expect(options()).toHaveLength(MAX_SHOWN_ACCOUNTS);
});

test("type_ahead_and_keys_reach_past_the_rows_drawn: the match is brought into the rows drawn, focused and selected", async () => {
  const accounts = [...numbered(MAX_SHOWN_ACCOUNTS + 120), summary("zed")];
  const last = accounts.length - 1;
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts, limitations: [] });
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(MAX_SHOWN_ACCOUNTS));
  const focused = () => document.activeElement as HTMLElement;
  act(() => options()[0].focus());
  // "zed" is row 621 of 621: not drawn until asked for.
  expect(optionNames()).not.toContain(rowName("zed", S.kind.user));
  await user.keyboard("z");
  await waitFor(() => expect(focused()).toHaveAccessibleName(rowName("zed", S.kind.user)));
  expect(focused()).toHaveAttribute("aria-selected", "true");
  expect(focused().dataset.index).toBe(String(last));
  expect(options()).toHaveLength(MAX_SHOWN_ACCOUNTS);
  // The note says which rows are drawn now.
  expect(screen.getByText(S.capped(accounts.length - MAX_SHOWN_ACCOUNTS + 1, accounts.length, accounts.length))).toBeVisible();
  await waitFor(() => expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: "zed", host: null }));
  // The keys work on the whole list too: down from the last row wraps to the first, End reaches the last.
  await user.keyboard("{ArrowDown}");
  await waitFor(() => expect(focused().dataset.index).toBe("0"));
  expect(focused()).toHaveAccessibleName(rowName("user000000", S.kind.user));
  expect(screen.getByText(S.capped(1, MAX_SHOWN_ACCOUNTS, accounts.length))).toBeVisible();
  await user.keyboard("{End}");
  await waitFor(() => expect(focused()).toHaveAccessibleName(rowName("zed", S.kind.user)));
  // Inside the rows drawn nothing is redrawn elsewhere: up one row.
  await user.keyboard("{ArrowUp}");
  expect(focused().dataset.index).toBe(String(last - 1));
  expect(focused()).toHaveAttribute("aria-selected", "true");
  // A new filter starts at the top again.
  await user.click(filterField());
  await user.paste("user");
  expect(options()[0]).toHaveAccessibleName(rowName("user000000", S.kind.user));
  expect(screen.getByText(S.capped(1, MAX_SHOWN_ACCOUNTS, accounts.length - 1))).toBeVisible();
}, 60_000);

test("a_held_arrow_key_asks_for_few_details: the dialog stays on the row reached and reads that account only", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue({ accounts: numbered(8), limitations: [] });
  const answers: { account: AccountRef; answer: ReturnType<typeof deferred<AccountDetail>> }[] = [];
  vi.mocked(ipc.userDetail).mockImplementation((_ws, account) => {
    const answer = deferred<AccountDetail>();
    answers.push({ account, answer });
    return answer.promise;
  });
  const { user } = await open();
  await waitFor(() => expect(answers).toHaveLength(1));
  act(() => options()[0].focus());
  await user.keyboard("{ArrowDown>5/}");
  // Five rows down, selected, and nothing asked while the first read is out.
  expect(options()[5]).toHaveFocus();
  expect(selectedOption()).toBe(options()[5]);
  expect(answers).toHaveLength(1);
  await act(async () => answers[0].answer.resolve(detailOf(answers[0].account, { attributes: [{ key: "superuser", value: "true" }] })));
  // The first account's answer is not shown; only the row reached is asked for.
  expect(attributePairs()).toEqual([]);
  await waitFor(() => expect(answers).toHaveLength(2));
  expect(answers.map((a) => a.account.name)).toEqual(["user000000", "user000005"]);
  await act(async () => answers[1].answer.resolve(detailOf(answers[1].account, { attributes: [{ key: "canLogin", value: "true" }] })));
  expect(attributePairs()).toEqual([[S.attribute.canLogin, S.yes]]);
  expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("user000005");
  expect(answers).toHaveLength(2);
});

test("truncated_is_said: privileges the backend cut are announced in the Privileges tab, with their count", async () => {
  const rows = Array.from({ length: MAX_PRIVILEGE_ROWS }, (_, i) => ({
    scope: "table" as const,
    object: `s.t${i}`,
    column: null,
    privilege: "SELECT",
    grantable: false,
    via: null,
  }));
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) =>
    detailOf(account, account.name === "alice" ? { truncated: true, privileges: rows } : {}),
  );
  const { user } = await open();
  // No attribute at all is said, not left blank; the cut is not a General matter any more.
  expect(await within(detailPane()).findByText(S.noAttributes)).toBeVisible();
  expect(within(detailPane()).queryByText(S.privilegesTruncated(MAX_PRIVILEGE_ROWS))).toBeNull();
  const panel = await showTab(user, S.tabs.privileges);
  expect(within(panel).getByText(S.privilegesTruncated(MAX_PRIVILEGE_ROWS))).toBeVisible();
  await user.click(options()[2]);
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("bob"));
  await waitFor(() => expect(within(detailPane()).getByText(S.noPrivileges)).toBeVisible());
  expect(within(detailPane()).queryByText(S.privilegesTruncated(MAX_PRIVILEGE_ROWS))).toBeNull();
});

// ---- Accessibility ----

test("selected_row_contrast: the secondary text of the selected row is --text, the others --text-2 (tokens.test.ts)", async () => {
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(4));
  const kindOf = (o: HTMLElement) => o.lastElementChild as HTMLElement;
  expect(options()[0]).toHaveClass("bg-sel");
  expect(kindOf(options()[0])).toHaveClass("text-text");
  expect(kindOf(options()[0])).not.toHaveClass("text-text-2");
  expect(options()[1]).not.toHaveClass("bg-sel");
  expect(kindOf(options()[1])).toHaveClass("text-text-2");
  await user.click(options()[1]);
  expect(kindOf(options()[1])).toHaveClass("text-text");
  expect(kindOf(options()[0])).toHaveClass("text-text-2");
  // No text on the selection is --text-2, the badge included (it takes the row's colour).
  for (const el of options()[1].querySelectorAll("*")) expect(el.className).not.toMatch(/text-text-2|text-muted/);
});

test("attributes_are_not_colour_alone: locked, system and booleans are words; live regions are few", async () => {
  const { user } = await open();
  await waitFor(() => expect(options()).toHaveLength(4));
  await user.click(screen.getByRole("checkbox", { name: S.showSystem }));
  const locked = options().find((o) => o.getAttribute("aria-label")?.includes("app_rw")) as HTMLElement;
  const system = options().find((o) => o.getAttribute("aria-label")?.includes("pg_monitor")) as HTMLElement;
  expect(within(locked).getByText(S.locked)).toBeVisible();
  expect(within(system).getByText(S.system)).toBeVisible();
  expect(locked).toHaveAccessibleName(rowName("app_rw", S.kind.user, S.locked));
  await waitFor(() => expect(attributePairs()).toHaveLength(4));
  expect(attributePairs().map(([, v]) => v)).toEqual(expect.arrayContaining([S.yes, S.no]));
  // Two polite regions (the list's count, the Copy result) and no alert while all is well.
  expect(within(dialog()).getAllByRole("status")).toHaveLength(2);
  expect(within(dialog()).queryByRole("alert")).toBeNull();
  expect(dialog().querySelectorAll("[aria-live]")).toHaveLength(0);
});

// ---- Tabs ----

const tabs = () => within(detailPane()).getAllByRole("tab");
const tabList = () => within(detailPane()).getByRole("tablist", { name: S.tabsLabel });

test("tabs_keyboard: a tab list with one Tab stop, ← → Home End choose as they go, the panel is labelled by its tab", async () => {
  const { user } = await open();
  await waitFor(() => expect(attributePairs()).toHaveLength(4));
  expect(tabs().map((t) => t.textContent)).toEqual([S.tabs.general, S.tabs.privileges, S.tabs.roles]);
  expect(tabList()).toContainElement(tabs()[0]);
  const selected = () => tabs().filter((t) => t.getAttribute("aria-selected") === "true");
  const panel = () => within(detailPane()).getByRole("tabpanel");
  expect(selected()).toEqual([tabs()[0]]);
  expect(tabs().map((t) => t.tabIndex)).toEqual([0, -1, -1]);
  expect(panel()).toHaveAccessibleName(S.tabs.general);
  for (const t of tabs()) expect(t).toHaveAttribute("aria-controls", panel().id);

  act(() => tabs()[0].focus());
  await user.keyboard("{ArrowRight}");
  expect(tabs()[1]).toHaveFocus();
  expect(selected()).toEqual([tabs()[1]]);
  expect(tabs().map((t) => t.tabIndex)).toEqual([-1, 0, -1]);
  expect(panel()).toHaveAccessibleName(S.tabs.privileges);
  expect(within(panel()).getByRole("combobox", { name: S.scopeFilter })).toBeVisible();
  await user.keyboard("{ArrowRight}{ArrowRight}");
  // Wraps from the last tab to the first.
  expect(tabs()[0]).toHaveFocus();
  await user.keyboard("{ArrowLeft}");
  expect(tabs()[2]).toHaveFocus();
  expect(panel()).toHaveAccessibleName(S.tabs.roles);
  await user.keyboard("{Home}");
  expect(tabs()[0]).toHaveFocus();
  await user.keyboard("{End}");
  expect(selected()).toEqual([tabs()[2]]);
  // A modifier leaves the keys to someone else.
  await user.keyboard("{Control>}{ArrowLeft}{/Control}");
  expect(selected()).toEqual([tabs()[2]]);
  // Tab goes from the selected tab into its panel.
  await user.tab();
  expect(panel()).toHaveFocus();

  // The selection is not a colour alone: the selected tab is bold and underlined, the others are not.
  expect(tabs()[2].className).toMatch(/(^| )font-semibold( |$)/);
  expect(tabs()[2].className).toMatch(/(^| )border-current( |$)/);
  expect(tabs()[2].className).toMatch(/(^| )text-text( |$)/);
  expect(tabs()[0].className).not.toMatch(/font-semibold|border-current/);
  // --text-2 at rest (4.5:1 on --content), hovered on --row-b (4.5:1 too), never --seg-sel.
  expect(tabs()[0].className).toMatch(/(^| )text-text-2( |$)/);
  expect(tabs()[0].className).toMatch(/hover:bg-row-b/);
  expect(tabs()[0].className).not.toMatch(/seg-sel/);

  // The tab chosen stays while the dialog is open, whatever account is selected.
  await user.click(options()[2]);
  await waitFor(() => expect(within(detailPane()).getByText(S.name).nextElementSibling).toHaveTextContent("bob"));
  expect(selected()).toEqual([within(detailPane()).getByRole("tab", { name: S.tabs.roles })]);
});

test("switching account while the Privileges tab loads shows only the last account's privileges", async () => {
  const answers = new Map<string, ReturnType<typeof deferred<AccountDetail>>>();
  vi.mocked(ipc.userDetail).mockImplementation((_ws, account) => {
    const d = deferred<AccountDetail>();
    answers.set(account.name, d);
    return d.promise;
  });
  const { user } = await open();
  await waitFor(() => expect(answers.has("alice")).toBe(true));
  await act(async () => answers.get("alice")?.resolve(detailOf({ name: "alice", host: null })));
  const panel = await showTab(user, S.tabs.privileges);
  await user.click(options()[2]);
  // Pending: said in the panel, which is busy; no table of another account meanwhile.
  expect(within(panel).getByText(S.detailLoading)).toBeVisible();
  expect(panel).toHaveAttribute("aria-busy", "true");
  await user.click(options()[3]);
  const priv = (object: string) => ({ scope: "table" as const, object, column: null, privilege: "SELECT", grantable: false, via: null });
  await act(async () => answers.get("bob")?.resolve(detailOf({ name: "bob", host: null }, { privileges: [priv("bob.secret_table")] })));
  await waitFor(() => expect(answers.has("readers")).toBe(true));
  expect(within(detailPane()).queryByText("bob.secret_table")).toBeNull();
  await act(async () => answers.get("readers")?.resolve(detailOf({ name: "readers", host: null }, { kind: "role", privileges: [priv("shop.orders")] })));
  const shown = within(detailPane()).getByRole("tabpanel", { name: S.tabs.privileges });
  expect(within(shown).getByText("shop.orders")).toBeVisible();
  expect(within(shown).queryByText("bob.secret_table")).toBeNull();
  expect(shown).toHaveAttribute("aria-busy", "false");
});

test("errors are said in the tab shown, with Retry; an account that cannot be found says why", async () => {
  vi.mocked(ipc.userDetail).mockRejectedValueOnce({ kind: "notFound", message: "role not found" });
  const { user } = await open();
  const alert = await within(detailPane()).findByRole("alert");
  expect(alert).toHaveTextContent(S.detailNotFound);
  const panel = await showTab(user, S.tabs.privileges);
  expect(within(panel).getByRole("alert")).toHaveTextContent(S.detailNotFound);
  // No "no privilege" under an error: nothing of the tab's data is drawn.
  expect(within(panel).queryByText(S.noPrivileges)).toBeNull();
  expect(within(panel).queryByRole("combobox")).toBeNull();
  await user.click(within(panel).getByRole("button", { name: S.retry }));
  await waitFor(() => expect(within(detailPane()).getByRole("tabpanel", { name: S.tabs.privileges })).toHaveTextContent(S.noPrivileges));
  expect(within(detailPane()).queryByRole("alert")).toBeNull();
  // Roles too.
  vi.mocked(ipc.userDetail).mockRejectedValueOnce({ kind: "query", message: "permission denied for table pg_auth_members" });
  await user.click(options()[2]);
  const roles = await showTab(user, S.tabs.roles);
  expect(await within(roles).findByRole("alert")).toHaveTextContent(S.detailFailed("permission denied for table pg_auth_members"));
  expect(within(roles).getByRole("button", { name: S.retry })).toBeVisible();
  expect(within(roles).queryByText(S.noMemberOf)).toBeNull();
});

test("a limitation of the account this version does not know is said above the tabs, by its key, whatever the tab", async () => {
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) =>
    detailOf(account, { limitations: ["privilegesHidden", "constructor"] as never }),
  );
  const { user } = await open();
  const unknown = await within(detailPane()).findByText(S.limitationOther("privilegesHidden"));
  expect(within(detailPane()).getByText(S.limitationOther("constructor"))).toBeVisible();
  // Outside the panel: it stays while the tabs change.
  expect(within(detailPane()).getByRole("tabpanel")).not.toContainElement(unknown);
  await showTab(user, S.tabs.privileges);
  expect(within(detailPane()).getByText(S.limitationOther("privilegesHidden"))).toBeVisible();
  // It may be why a list is empty: no tab says "none" as if it knew.
  expect(within(detailPane()).getByText(S.noPrivilegesRead)).toBeVisible();
  expect(within(detailPane()).queryByText(S.noPrivileges)).toBeNull();
  await showTab(user, S.tabs.roles);
  expect(within(detailPane()).getAllByText(S.rolesNotRead)).toHaveLength(2);
  await showTab(user, S.tabs.general);
  expect(within(detailPane()).getByText(S.noAttributesRead)).toBeVisible();
});

test("retry_keeps_the_focus_in_the_dialog: the Retry pressed goes away with its error, the focus goes to the tab or the filter", async () => {
  vi.mocked(ipc.userDetail).mockRejectedValueOnce({ kind: "connection", message: "down" });
  const { user } = await open();
  await within(detailPane()).findByRole("alert");
  const panel = await showTab(user, S.tabs.privileges);
  const retry = within(panel).getByRole("button", { name: S.retry });
  await user.click(retry);
  await waitFor(() => expect(within(detailPane()).getByRole("tabpanel")).toHaveTextContent(S.noPrivileges));
  expect(document.activeElement).not.toBe(document.body);
  expect(within(detailPane()).getByRole("tabpanel", { name: S.tabs.privileges })).toHaveFocus();
  // The list's Retry: the focus goes to the filter.
  cleanup();
  vi.mocked(ipc.usersList).mockRejectedValueOnce({ kind: "connection", message: "down" });
  const second = await open();
  await second.user.click(await screen.findByRole("button", { name: S.retry }));
  await waitFor(() => expect(options()).toHaveLength(4));
  expect(screen.getByRole("textbox", { name: S.filter })).toHaveFocus();
});

test("the server family comes from the workspace: a MariaDB server reads MariaDB's 'not included' line", async () => {
  const user = userEvent.setup();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  render(
    <UsersDialog
      workspace={{ ...workspace, dialect: "mySql", serverVersion: "11.4.4-MariaDB-ubu2404" }}
      onClose={() => {}}
    />,
  );
  await waitFor(() => expect(options()).toHaveLength(4));
  await showTab(user, S.tabs.privileges);
  expect(await within(detailPane()).findByText(S.notIncluded.mariadb)).toBeVisible();
  expect(within(detailPane()).queryByText(S.notIncluded.mysql)).toBeNull();
});
