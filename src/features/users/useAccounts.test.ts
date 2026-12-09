import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AccountDetail, AccountList, AccountRef, AccountSummary } from "../../lib/types";
import { useAccounts } from "./useAccounts";

vi.mock("../../lib/ipc");

const S = strings.users;

const summary = (name: string, host: string | null = null, over: Partial<AccountSummary> = {}): AccountSummary => ({
  account: { name, host },
  kind: "user",
  system: false,
  locked: false,
  ...over,
});

const listOf = (...accounts: AccountSummary[]): AccountList => ({ accounts, limitations: [] });

const detailOf = (account: AccountRef, over: Partial<AccountDetail> = {}): AccountDetail => ({
  account,
  kind: "user",
  attributes: [{ key: "canLogin", value: "true" }],
  memberOf: [],
  members: [],
  privileges: [],
  truncated: false,
  database: null,
  limitations: [],
  ...over,
});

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

const A = { name: "alice", host: null };
const B = { name: "bob", host: null };
const C = { name: "carol", host: null };

/** Every `userDetail` call waits for the test to answer it, by account name. */
function heldDetails() {
  const calls: { account: AccountRef; answer: ReturnType<typeof deferred<AccountDetail>> }[] = [];
  vi.mocked(ipc.userDetail).mockImplementation((_ws, account) => {
    const answer = deferred<AccountDetail>();
    calls.push({ account, answer });
    return answer.promise;
  });
  return calls;
}

const flush = () => act(async () => {});

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(ipc.usersList).mockResolvedValue(listOf(summary("alice"), summary("bob"), summary("carol")));
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) => detailOf(account));
});

test("selects_the_first_visible_account: the list is read on mount, then the detail of the first account that is not a system one", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue(
    listOf(summary("pg_monitor", null, { kind: "role", system: true }), summary("alice"), summary("bob")),
  );
  const { result } = renderHook(() => useAccounts("w1"));
  expect(result.current).toMatchObject({ list: null, loading: true, error: null, selected: null, detail: null });
  await waitFor(() => expect(result.current.detail).not.toBeNull());
  expect(ipc.usersList).toHaveBeenCalledTimes(1);
  expect(ipc.usersList).toHaveBeenCalledWith("w1");
  expect(result.current.loading).toBe(false);
  expect(result.current.list?.accounts.map((a) => a.account.name)).toEqual(["pg_monitor", "alice", "bob"]);
  expect(result.current.selected).toEqual(A);
  expect(ipc.userDetail).toHaveBeenCalledTimes(1);
  expect(ipc.userDetail).toHaveBeenCalledWith("w1", A);
  expect(result.current.detail?.account).toEqual(A);
  expect(result.current.detailLoading).toBe(false);
});

test("only system accounts, or none: nothing is selected and no detail is asked", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue(listOf(summary("mysql.sys", "localhost", { system: true })));
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.selected).toBeNull();
  expect(result.current.detailLoading).toBe(false);
  expect(ipc.userDetail).not.toHaveBeenCalled();
});

test("ignores_a_stale_detail: an answer that comes after a newer selection is never shown", async () => {
  const calls = heldDetails();
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(calls).toHaveLength(1));
  expect(calls[0].account).toEqual(A);
  act(() => result.current.select(B));
  expect(result.current.selected).toEqual(B);
  expect(result.current.detailLoading).toBe(true);
  // Alice's answer arrives late: Bob is selected, so it is dropped.
  await act(async () => calls[0].answer.resolve(detailOf(A, { attributes: [{ key: "stale", value: "alice" }] })));
  expect(result.current.detail).toBeNull();
  expect(result.current.detailLoading).toBe(true);
  await waitFor(() => expect(calls).toHaveLength(2));
  expect(calls[1].account).toEqual(B);
  await act(async () => calls[1].answer.resolve(detailOf(B)));
  expect(result.current.detail?.account).toEqual(B);
  expect(result.current.detailLoading).toBe(false);
});

test("a stale failure is dropped too: the error of an account that is not selected any more is not shown", async () => {
  const calls = heldDetails();
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(calls).toHaveLength(1));
  act(() => result.current.select(B));
  await act(async () => calls[0].answer.reject({ kind: "query", message: "boom" }));
  expect(result.current.detailError).toBeNull();
  await waitFor(() => expect(calls).toHaveLength(2));
  await act(async () => calls[1].answer.resolve(detailOf(B)));
  expect(result.current.detail?.account).toEqual(B);
});

test("one detail request at a time: while one is out, only the last selection is asked next", async () => {
  const calls = heldDetails();
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(calls).toHaveLength(1));
  // An arrow key held down: bob, carol, bob, carol.
  act(() => result.current.select(B));
  act(() => result.current.select(C));
  act(() => result.current.select(B));
  act(() => result.current.select(C));
  await flush();
  expect(calls).toHaveLength(1);
  expect(result.current.selected).toEqual(C);
  await act(async () => calls[0].answer.resolve(detailOf(A)));
  await waitFor(() => expect(calls).toHaveLength(2));
  // Bob was never asked for.
  expect(calls[1].account).toEqual(C);
  await act(async () => calls[1].answer.resolve(detailOf(C)));
  expect(result.current.detail?.account).toEqual(C);
  await flush();
  expect(calls).toHaveLength(2);
});

test("selecting the selected account again asks nothing", async () => {
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.detail).not.toBeNull());
  act(() => result.current.select({ name: "alice", host: null }));
  await flush();
  expect(ipc.userDetail).toHaveBeenCalledTimes(1);
  expect(result.current.detail?.account).toEqual(A);
});

test("only the two parts of the identity go back to the backend", async () => {
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.detail).not.toBeNull());
  const withExtras = { name: "bob", host: null, password: "hunter2", kind: "user" } as AccountRef;
  act(() => result.current.select(withExtras));
  await waitFor(() => expect(result.current.detail?.account).toEqual(B));
  const sent = vi.mocked(ipc.userDetail).mock.calls[1][1];
  expect(Object.keys(sent).sort()).toEqual(["host", "name"]);
  expect(result.current.selected).toEqual(B);
});

test("the same name on two hosts: the host selected is the one asked for and shown", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue(listOf(summary("app", "%"), summary("app", "localhost")));
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.detail?.account).toEqual({ name: "app", host: "%" }));
  act(() => result.current.select({ name: "app", host: "localhost" }));
  await waitFor(() => expect(result.current.detail?.account).toEqual({ name: "app", host: "localhost" }));
  expect(ipc.userDetail).toHaveBeenLastCalledWith("w1", { name: "app", host: "localhost" });
});

test("a detail that is not the account asked for is an error, not shown under its name", async () => {
  vi.mocked(ipc.userDetail).mockResolvedValue(detailOf({ name: "root", host: null }, { attributes: [{ key: "superuser", value: "true" }] }));
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.detailError).not.toBeNull());
  expect(result.current.detail).toBeNull();
  expect(result.current.detailError).toEqual({ kind: "invalid", message: S.unreadable });
  expect(result.current.selected).toEqual(A);
});

test("a list that fails: its error, no selection, and reload reads it again", async () => {
  vi.mocked(ipc.usersList).mockRejectedValueOnce({ kind: "query", message: "permission denied for view pg_roles" });
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.error).not.toBeNull());
  expect(result.current).toMatchObject({
    list: null,
    loading: false,
    error: { kind: "query", message: "permission denied for view pg_roles" },
    selected: null,
  });
  expect(ipc.userDetail).not.toHaveBeenCalled();
  act(() => result.current.reload());
  expect(result.current.loading).toBe(true);
  expect(result.current.error).toBeNull();
  await waitFor(() => expect(result.current.detail).not.toBeNull());
  expect(result.current.list?.accounts).toHaveLength(3);
  expect(result.current.selected).toEqual(A);
});

test("an answer that is not an account list is an error", async () => {
  vi.mocked(ipc.usersList).mockResolvedValue("nope" as unknown as AccountList);
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.error).toEqual({ kind: "invalid", message: S.unreadable }));
  expect(result.current.list).toBeNull();
});

test("a detail that fails leaves the list as it is; retryDetail asks again", async () => {
  vi.mocked(ipc.userDetail).mockRejectedValueOnce({ kind: "query", message: "SELECT command denied" });
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.detailError).not.toBeNull());
  expect(result.current).toMatchObject({
    loading: false,
    error: null,
    selected: A,
    detail: null,
    detailLoading: false,
    detailError: { kind: "query", message: "SELECT command denied" },
  });
  expect(result.current.list?.accounts).toHaveLength(3);
  act(() => result.current.retryDetail());
  expect(result.current.detailLoading).toBe(true);
  expect(result.current.detailError).toBeNull();
  await waitFor(() => expect(result.current.detail?.account).toEqual(A));
  expect(ipc.userDetail).toHaveBeenCalledTimes(2);
});

test("reload keeps the selection while its account is still listed, and moves it when it is gone", async () => {
  const { result } = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(result.current.detail).not.toBeNull());
  act(() => result.current.select(B));
  await waitFor(() => expect(result.current.detail?.account).toEqual(B));
  vi.mocked(ipc.usersList).mockResolvedValue(listOf(summary("bob"), summary("dave")));
  act(() => result.current.reload());
  await waitFor(() => expect(result.current.list?.accounts).toHaveLength(2));
  expect(result.current.selected).toEqual(B);
  // Bob's detail is still the one on screen: nothing was asked again.
  expect(result.current.detail?.account).toEqual(B);
  expect(ipc.userDetail).toHaveBeenCalledTimes(2);

  vi.mocked(ipc.usersList).mockResolvedValue(listOf(summary("dave")));
  act(() => result.current.reload());
  await waitFor(() => expect(result.current.selected).toEqual({ name: "dave", host: null }));
  await waitFor(() => expect(result.current.detail?.account).toEqual({ name: "dave", host: null }));
});

test("a list answer older than the last reload is dropped", async () => {
  const first = deferred<AccountList>();
  const second = deferred<AccountList>();
  vi.mocked(ipc.usersList).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  const { result } = renderHook(() => useAccounts("w1"));
  act(() => result.current.reload());
  await act(async () => second.resolve(listOf(summary("new"))));
  expect(result.current.list?.accounts.map((a) => a.account.name)).toEqual(["new"]);
  await act(async () => first.resolve(listOf(summary("old"), summary("older"))));
  expect(result.current.list?.accounts.map((a) => a.account.name)).toEqual(["new"]);
  expect(result.current.selected).toEqual({ name: "new", host: null });
});

test("closing abandons the requests in flight: late answers change nothing and ask nothing more", async () => {
  const list = deferred<AccountList>();
  vi.mocked(ipc.usersList).mockReturnValue(list.promise);
  const calls = heldDetails();
  const first = renderHook(() => useAccounts("w1"));
  // Closed while the list is being read.
  first.unmount();
  await act(async () => list.resolve(listOf(summary("alice"))));
  expect(calls).toHaveLength(0);
  expect(first.result.current.list).toBeNull();

  // Closed while a detail is being read, another selection waiting behind it.
  vi.mocked(ipc.usersList).mockResolvedValue(listOf(summary("alice"), summary("bob")));
  const second = renderHook(() => useAccounts("w1"));
  await waitFor(() => expect(calls).toHaveLength(1));
  act(() => second.result.current.select(B));
  const before = second.result.current;
  second.unmount();
  await act(async () => calls[0].answer.resolve(detailOf(A)));
  await flush();
  // The waiting request was never sent, and nothing was applied.
  expect(calls).toHaveLength(1);
  expect(second.result.current).toBe(before);
});
