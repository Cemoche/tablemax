import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { DocumentQuery, ObjectRef, SavedMongoQuery } from "../../lib/types";
import { visibleName } from "./fieldNames";
import { MAX_FAVORITES, QueryHistory, querySummary } from "./QueryHistory";

vi.mock("../../lib/ipc");

const H = strings.queryHistory;
const OBJECT: ObjectRef = { schema: "Shop", name: "a.b" };

const query = (filter: string, extra: Partial<DocumentQuery> = {}): DocumentQuery => ({
  filter,
  project: "",
  sort: "",
  collation: "",
  hint: "",
  skip: null,
  limit: null,
  maxTimeMs: null,
  ...extra,
});

const entry = (id: number, q: DocumentQuery, favoriteName: string | null = null): SavedMongoQuery => ({
  id,
  query: q,
  favoriteName,
  usedAt: 1_760_000_000_000 - id,
});

/** A query as typed: spaces, a line break, quotes, a value that looks like a secret. */
const TYPED = query(" {email: 'ann@example.com',\n token: \"t\" } ", { sort: "{ at: -1 }", limit: 5 });

function setup(entries: SavedMongoQuery[]) {
  vi.mocked(ipc.mongoQueriesList).mockResolvedValue(entries);
  vi.mocked(ipc.mongoQueryFavorite).mockResolvedValue(undefined);
  vi.mocked(ipc.mongoQueriesClear).mockResolvedValue(undefined);
  const onRecall = vi.fn();
  render(<QueryHistory workspaceId="ws" connectionId="conn" object={OBJECT} onRecall={onRecall} />);
  return { onRecall, button: screen.getByRole("button", { name: H.button }) };
}

async function open(button: HTMLElement) {
  await userEvent.click(button);
  const dialog = screen.getByRole("dialog", { name: H.label });
  await within(dialog).findAllByRole("listitem");
  return dialog;
}

beforeEach(() => {
  vi.resetAllMocks();
});

test("history_popover_recalls_and_runs", async () => {
  const { onRecall, button } = setup([
    entry(1, TYPED),
    entry(2, query("{n: 1}")),
    entry(3, query("{status: 'paid'}"), "Paid"),
  ]);
  expect(button).toHaveAttribute("aria-expanded", "false");
  const dialog = await open(button);
  expect(button).toHaveAttribute("aria-expanded", "true");
  // Asked for this workspace's connection and this collection, names as they are.
  expect(ipc.mongoQueriesList).toHaveBeenCalledWith("ws", "conn", "Shop", "a.b");
  // Recent first, then favorites.
  const sections = within(dialog).getAllByRole("heading").map((h) => h.textContent);
  expect(sections).toEqual([H.recent, H.favorites]);
  const recent = within(dialog).getByRole("region", { name: H.recent });
  const recentButtons = within(recent).getAllByRole("button", { name: /email|n: 1/ });
  // Drawn on one line (its line break as `\n`), recalled raw.
  expect(recentButtons.map((b) => b.textContent)).toEqual([visibleName(querySummary(TYPED)), "{n: 1}"]);
  // The first entry has the focus (keyboard reachable).
  expect(recentButtons[0]).toHaveFocus();
  await userEvent.click(recentButtons[0]);
  // The query exactly as stored: the tab puts its texts in the bar and runs it.
  expect(onRecall).toHaveBeenCalledTimes(1);
  expect(onRecall.mock.calls[0][0]).toEqual(TYPED);
  expect(onRecall.mock.calls[0][0].filter).toBe(" {email: 'ann@example.com',\n token: \"t\" } ");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(button).toHaveFocus();

  // A favorite recalls the same way, by keyboard.
  await userEvent.keyboard("{Enter}");
  const again = await within(screen.getByRole("dialog")).findByRole("region", { name: H.favorites });
  const fav = within(again).getByRole("button", { name: /Paid/ });
  fav.focus();
  await userEvent.keyboard("{Enter}");
  expect(onRecall).toHaveBeenLastCalledWith(query("{status: 'paid'}"));
});

test("save_and_rename_favorite", async () => {
  const { button } = setup([entry(1, query("{a: 1}")), entry(2, query("{b: 1}"))]);
  let dialog = await open(button);
  const rows = within(dialog).getAllByRole("listitem");
  // Save as favorite: a name field, Enter saves (it does not submit the query bar's form).
  await userEvent.click(within(rows[1]).getByRole("button", { name: H.saveFavorite }));
  const field = within(dialog).getByRole("textbox", { name: H.nameLabel });
  expect(field).toHaveFocus();
  vi.mocked(ipc.mongoQueriesList).mockResolvedValue([entry(1, query("{a: 1}")), entry(2, query("{b: 1}"), "Paid")]);
  await userEvent.type(field, "Paid{Enter}");
  expect(ipc.mongoQueryFavorite).toHaveBeenCalledWith("ws", "conn", 2, "Paid");
  const favorites = await within(dialog).findByRole("region", { name: H.favorites });
  const favRow = within(favorites).getByRole("listitem");
  expect(within(favRow).getByRole("button", { name: /Paid/ })).toHaveFocus();
  expect(within(dialog).queryByRole("textbox")).toBeNull();

  // Rename: the field holds the name; the backend's refusal shows under it, the field stays.
  await userEvent.click(within(favRow).getByRole("button", { name: H.rename }));
  const rename = within(dialog).getByRole("textbox", { name: H.nameLabel });
  expect(rename).toHaveValue("Paid");
  vi.mocked(ipc.mongoQueryFavorite).mockRejectedValueOnce({
    kind: "invalid",
    message: "favorite name: another favorite of this collection has this name",
  });
  await userEvent.clear(rename);
  await userEvent.type(rename, "Taken");
  await userEvent.click(within(dialog).getByRole("button", { name: H.save }));
  const alert = await within(dialog).findByRole("alert");
  expect(alert).toHaveTextContent("favorite name: another favorite of this collection has this name");
  expect(rename).toHaveAttribute("aria-invalid", "true");
  expect(rename).toHaveAttribute("aria-describedby", alert.id);
  // Escape leaves the field, not the popover.
  await userEvent.keyboard("{Escape}");
  expect(within(dialog).queryByRole("textbox")).toBeNull();
  expect(screen.getByRole("dialog")).toBe(dialog);

  await userEvent.click(within(favRow).getByRole("button", { name: H.rename }));
  const again = within(dialog).getByRole("textbox", { name: H.nameLabel });
  vi.mocked(ipc.mongoQueriesList).mockResolvedValue([
    entry(1, query("{a: 1}")),
    entry(2, query("{b: 1}"), "Paid orders"),
  ]);
  await userEvent.clear(again);
  await userEvent.type(again, "Paid orders");
  await userEvent.click(within(dialog).getByRole("button", { name: H.save }));
  expect(ipc.mongoQueryFavorite).toHaveBeenLastCalledWith("ws", "conn", 2, "Paid orders");
  dialog = screen.getByRole("dialog");
  await within(dialog).findByText("Paid orders");

  // Remove from favorites: a recent query again.
  vi.mocked(ipc.mongoQueriesList).mockResolvedValue([entry(1, query("{a: 1}")), entry(2, query("{b: 1}"))]);
  await userEvent.click(within(dialog).getByRole("button", { name: H.unfavorite }));
  expect(ipc.mongoQueryFavorite).toHaveBeenLastCalledWith("ws", "conn", 2, null);
  await waitFor(() => expect(within(dialog).queryByRole("region", { name: H.favorites })).toBeNull());
});

test("Escape closes the popover and gives the focus back to the button", async () => {
  const { button } = setup([entry(1, query("{a: 1}"))]);
  button.focus();
  await userEvent.keyboard("{Enter}");
  const dialog = screen.getByRole("dialog", { name: H.label });
  await within(dialog).findByRole("listitem");
  await userEvent.tab();
  expect(within(dialog).getByRole("button", { name: H.saveFavorite })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(button).toHaveFocus();
  expect(button).toHaveAttribute("aria-expanded", "false");
});

test("Escape closes it while the list still loads", async () => {
  vi.mocked(ipc.mongoQueriesList).mockReturnValue(new Promise(() => {}));
  render(<QueryHistory workspaceId="ws" connectionId="conn" object={OBJECT} onRecall={vi.fn()} />);
  const button = screen.getByRole("button", { name: H.button });
  await userEvent.click(button);
  expect(screen.getByText(H.loading)).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(button).toHaveFocus();
});

test("Clear history asks first, deletes the recent queries only and keeps favorites", async () => {
  const { button } = setup([entry(1, query("{a: 1}")), entry(2, query("{b: 1}"), "Fav")]);
  const dialog = await open(button);
  await userEvent.click(within(dialog).getByRole("button", { name: H.clear }));
  expect(within(dialog).getByText(H.clearQuestion)).toBeInTheDocument();
  // Cancel: nothing deleted.
  await userEvent.click(within(dialog).getByRole("button", { name: H.cancel }));
  expect(ipc.mongoQueriesClear).not.toHaveBeenCalled();
  expect(within(dialog).getByRole("button", { name: H.clear })).toHaveFocus();
  await userEvent.click(within(dialog).getByRole("button", { name: H.clear }));
  vi.mocked(ipc.mongoQueriesList).mockResolvedValue([entry(2, query("{b: 1}"), "Fav")]);
  await userEvent.click(within(dialog).getByRole("button", { name: H.clearConfirm }));
  expect(ipc.mongoQueriesClear).toHaveBeenCalledWith("ws", "conn", "Shop", "a.b");
  await within(dialog).findByText(H.noRecent);
  expect(within(dialog).getByText("Fav")).toBeInTheDocument();
  // No recent query: Clear history is off (and keeps its tooltip).
  const clear = within(dialog).getByRole("button", { name: H.clear });
  expect(clear).toHaveAttribute("aria-disabled", "true");
  await userEvent.click(clear);
  expect(within(dialog).queryByText(H.clearQuestion)).toBeNull();
});

test("names and queries are text, never markup", async () => {
  const markup = "<img src=x onerror=alert(1)>";
  const { button } = setup([entry(1, query(markup), markup)]);
  const dialog = await open(button);
  expect(dialog.querySelector("img")).toBeNull();
  expect(within(dialog).getAllByText(markup)).toHaveLength(2);
});

test("hidden and bidi characters are drawn as escapes, and the raw query is recalled", async () => {
  // Read raw, this filter would look like `{"user": "tom"}`; the name like "Paid".
  const filter = '{"user": "\u202E"} ,"admin" :"role" {';
  const name = "Pa\u200Bid";
  const { onRecall, button } = setup([entry(1, query(filter)), entry(2, query("{b: 1}"), name)]);
  const dialog = await open(button);
  expect(dialog.textContent).not.toContain("\u202E");
  expect(dialog.textContent).not.toContain("\u200B");
  const shown = within(dialog).getByText(visibleName(querySummary(query(filter))));
  expect(shown).toHaveAttribute("data-tooltip", visibleName(querySummary(query(filter))));
  expect(within(dialog).getByText(visibleName(name))).toBeInTheDocument();
  await userEvent.click(shown);
  expect(onRecall).toHaveBeenCalledWith(query(filter));
});

test("past MAX_FAVORITES favorites the star is off and says why", async () => {
  const favorites = Array.from({ length: MAX_FAVORITES }, (_, i) => entry(100 + i, query(`{f: ${i}}`), `f${i}`));
  const { button } = setup([entry(1, query("{a: 1}")), ...favorites]);
  const dialog = await open(button);
  const star = within(dialog).getByRole("button", { name: H.saveFavorite });
  expect(star).toHaveAttribute("aria-disabled", "true");
  expect(star).toHaveAttribute("data-tooltip", H.favoritesFull);
  await userEvent.click(star);
  expect(within(dialog).queryByRole("textbox")).toBeNull();
  expect(ipc.mongoQueryFavorite).not.toHaveBeenCalled();
});

test("a load failure is shown; an empty history says so", async () => {
  vi.mocked(ipc.mongoQueriesList).mockRejectedValue({ kind: "invalid", message: "this workspace is not open on that connection" });
  render(<QueryHistory workspaceId="ws" connectionId="conn" object={OBJECT} onRecall={vi.fn()} />);
  await userEvent.click(screen.getByRole("button", { name: H.button }));
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(H.loadFailed);
  expect(alert).toHaveTextContent("this workspace is not open on that connection");
  await userEvent.keyboard("{Escape}");

  vi.mocked(ipc.mongoQueriesList).mockResolvedValue([]);
  await userEvent.click(screen.getByRole("button", { name: H.button }));
  expect(await screen.findByText(H.empty)).toBeInTheDocument();
});

test("no History button for an object without a database", () => {
  render(
    <QueryHistory workspaceId="ws" connectionId="conn" object={{ schema: null, name: "a" }} onRecall={vi.fn()} />,
  );
  expect(screen.queryByRole("button", { name: H.button })).toBeNull();
});

test("querySummary tells the query in one line, cut for display only", () => {
  expect(querySummary(query(""))).toBe(H.emptyFilter);
  expect(querySummary(query("{a: 1}", { project: "{a: 1}", hint: "a_1", skip: 0, maxTimeMs: 2000 }))).toBe(
    ["{a: 1}", H.part(H.parts.project, "{a: 1}"), H.part(H.parts.hint, "a_1"), H.part(H.parts.skip, "0"), H.part(H.parts.maxTimeMs, "2000")].join(
      H.partSeparator,
    ),
  );
  const long = querySummary(query("😀".repeat(400)));
  expect(Array.from(long)).toHaveLength(301);
  expect(long.endsWith(H.cut)).toBe(true);
  expect(long.includes("�")).toBe(false);
});

test("a popover closed before its list arrives sets nothing", async () => {
  let resolve: (v: SavedMongoQuery[]) => void = () => {};
  vi.mocked(ipc.mongoQueriesList).mockReturnValue(new Promise((r) => (resolve = r)));
  render(<QueryHistory workspaceId="ws" connectionId="conn" object={OBJECT} onRecall={vi.fn()} />);
  await userEvent.click(screen.getByRole("button", { name: H.button }));
  await userEvent.click(screen.getByRole("button", { name: H.button }));
  expect(screen.queryByRole("dialog")).toBeNull();
  await act(async () => resolve([entry(1, query("{a: 1}"))]));
  expect(screen.queryByRole("dialog")).toBeNull();
});
