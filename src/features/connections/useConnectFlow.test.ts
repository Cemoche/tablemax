import { describe, expect, test, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import { strings } from "../../lib/strings";
import type { AppError, ConnectionConfig } from "../../lib/types";
import {
  flowTarget,
  promptFor,
  useConnectFlow,
  type FlowPrompt,
  type FlowSecrets,
  type FlowTarget,
} from "./useConnectFlow";

const none: FlowSecrets = { password: null, sshSecret: null, acceptFingerprint: null };
const FP = "SHA256:abcDEF0123456789abcDEF0123456789abcDEF01234";

test("a required passphrase prompts, then retries with it and keeps the password", async () => {
  const run = vi
    .fn()
    .mockRejectedValueOnce({ kind: "auth", message: "ssh passphrase required" })
    .mockResolvedValueOnce("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start({ ...none, password: "db-pw" }, "ctx");
  });
  await waitFor(() => expect(result.current.prompt).toEqual({ kind: "sshPassphrase", error: null }));
  act(() => result.current.submit("secret phrase"));
  await act(async () => {
    await expect(outcome).resolves.toBe("ok");
  });
  expect(run).toHaveBeenNthCalledWith(1, { ...none, password: "db-pw" }, "ctx");
  expect(run).toHaveBeenNthCalledWith(2, { ...none, password: "db-pw", sshSecret: "secret phrase" }, "ctx");
  expect(result.current.prompt).toBeNull();
});

test("a wrong passphrase prompts again with an error", async () => {
  const run = vi
    .fn()
    .mockRejectedValueOnce({ kind: "auth", message: "ssh passphrase required" })
    .mockRejectedValueOnce({ kind: "auth", message: "ssh passphrase required" })
    .mockResolvedValueOnce("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start(none, "ctx");
  });
  await waitFor(() => expect(result.current.prompt?.kind).toBe("sshPassphrase"));
  act(() => result.current.submit("wrong"));
  await waitFor(() =>
    expect(result.current.prompt).toEqual({
      kind: "sshPassphrase",
      error: strings.secretPrompt.sshPassphrase.retry,
    }),
  );
  act(() => result.current.submit("right"));
  await act(async () => {
    await expect(outcome).resolves.toBe("ok");
  });
  expect(run).toHaveBeenLastCalledWith({ ...none, sshSecret: "right" }, "ctx");
});

test("DB password and SSH password prompts chain and keep each other's answer", async () => {
  const run = vi
    .fn()
    .mockRejectedValueOnce({ kind: "auth", message: "password required" })
    .mockRejectedValueOnce({ kind: "auth", message: "ssh password required" })
    .mockResolvedValueOnce("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start(none, "ctx");
  });
  await waitFor(() => expect(result.current.prompt).toEqual({ kind: "password", error: null }));
  act(() => result.current.submit("db"));
  await waitFor(() => expect(result.current.prompt).toEqual({ kind: "sshPassword", error: null }));
  act(() => result.current.submit("ssh"));
  await act(async () => {
    await expect(outcome).resolves.toBe("ok");
  });
  expect(run).toHaveBeenLastCalledWith({ password: "db", sshSecret: "ssh", acceptFingerprint: null }, "ctx");
});

test("an unknown host key prompts with its fingerprint; Trust retries accepting it", async () => {
  const run = vi
    .fn()
    .mockRejectedValueOnce({ kind: "hostKeyUnknown", message: FP })
    .mockResolvedValueOnce("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start({ ...none, sshSecret: "s" }, "ctx", { host: "bastion:2222" });
  });
  await waitFor(() =>
    expect(result.current.prompt).toEqual({ kind: "hostKey", fingerprint: FP, host: "bastion:2222" }),
  );
  act(() => result.current.trust());
  await act(async () => {
    await expect(outcome).resolves.toBe("ok");
  });
  expect(run).toHaveBeenLastCalledWith({ password: null, sshSecret: "s", acceptFingerprint: FP }, "ctx");
});

test("cancelling a prompt ends the flow with undefined", async () => {
  const run = vi.fn().mockRejectedValue({ kind: "hostKeyUnknown", message: FP });
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start(none, "ctx");
  });
  await waitFor(() => expect(result.current.prompt?.kind).toBe("hostKey"));
  act(() => result.current.cancel());
  await act(async () => {
    await expect(outcome).resolves.toBeUndefined();
  });
  expect(run).toHaveBeenCalledTimes(1);
  expect(result.current.prompt).toBeNull();
});

test("a changed host key rejects with the explanation and never prompts", async () => {
  const run = vi.fn().mockRejectedValue({ kind: "hostKeyChanged", message: FP });
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start(none, "ctx");
  });
  await act(async () => {
    await expect(outcome).rejects.toEqual({
      kind: "hostKeyChanged",
      message: strings.ssh.hostKeyChanged(FP),
    });
  });
  expect(strings.ssh.hostKeyChanged(FP)).toContain(FP);
  expect(result.current.prompt).toBeNull();
  expect(run).toHaveBeenCalledTimes(1);
});

test("other errors reject unchanged", async () => {
  const err = { kind: "auth", message: "ssh authentication failed" };
  const run = vi.fn().mockRejectedValue(err);
  const { result } = renderHook(() => useConnectFlow(run));
  await act(async () => {
    await expect(result.current.start(none, "ctx")).rejects.toEqual(err);
  });
  expect(result.current.prompt).toBeNull();
});

/** A run whose result each test settles by hand, per context. */
function deferredRun() {
  const pending = new Map<string, { resolve: (v: string) => void; reject: (e: unknown) => void }>();
  const run = vi.fn(
    (_s: FlowSecrets, ctx: string) =>
      new Promise<string>((resolve, reject) => pending.set(ctx, { resolve, reject })),
  );
  return { run, settle: (ctx: string) => pending.get(ctx)! };
}

test("a new start supersedes a flow waiting on a prompt; answers go to the new flow only", async () => {
  const run = vi.fn(async (s: FlowSecrets, ctx: string) => {
    if (ctx === "A") throw { kind: "hostKeyUnknown", message: FP };
    if (s.sshSecret === null) throw { kind: "auth", message: "ssh passphrase required" };
    return `B:${s.sshSecret}:${s.acceptFingerprint}`;
  });
  const { result } = renderHook(() => useConnectFlow(run));
  let a: Promise<unknown> = Promise.resolve();
  let b: Promise<unknown> = Promise.resolve();
  act(() => {
    a = result.current.start(none, "A", { host: "host-a" });
  });
  await waitFor(() => expect(result.current.prompt?.kind).toBe("hostKey"));
  expect(result.current.context).toBe("A");
  act(() => {
    b = result.current.start(none, "B", { host: "host-b" });
  });
  await act(async () => {
    await expect(a).resolves.toBeUndefined();
  });
  await waitFor(() => expect(result.current.prompt).toEqual({ kind: "sshPassphrase", error: null }));
  expect(result.current.context).toBe("B");
  act(() => result.current.submit("pp"));
  await act(async () => {
    await expect(b).resolves.toBe("B:pp:null");
  });
  expect(run.mock.calls.filter(([, ctx]) => ctx === "A")).toHaveLength(1);
  expect(result.current.prompt).toBeNull();
  expect(result.current.context).toBeNull();
});

test("a superseded flow whose run fails later neither prompts nor clears the new prompt", async () => {
  const { run, settle } = deferredRun();
  const { result } = renderHook(() => useConnectFlow(run));
  let a: Promise<unknown> = Promise.resolve();
  let b: Promise<unknown> = Promise.resolve();
  act(() => {
    a = result.current.start(none, "A");
  });
  act(() => {
    b = result.current.start(none, "B");
  });
  await waitFor(() => expect(run).toHaveBeenCalledTimes(2));
  await act(async () => {
    settle("B").reject({ kind: "auth", message: "password required" });
  });
  await waitFor(() => expect(result.current.prompt?.kind).toBe("password"));
  await act(async () => {
    settle("A").reject({ kind: "auth", message: "ssh password required" });
    await expect(a).resolves.toBeUndefined();
  });
  expect(result.current.prompt).toEqual({ kind: "password", error: null });
  expect(result.current.context).toBe("B");
  act(() => result.current.submit("pw"));
  await waitFor(() => expect(run).toHaveBeenCalledTimes(3));
  expect(run).toHaveBeenLastCalledWith({ ...none, password: "pw" }, "B");
  await act(async () => {
    settle("B").resolve("ok");
    await expect(b).resolves.toBe("ok");
  });
});

test("a superseded flow whose run succeeds resolves undefined", async () => {
  const { run, settle } = deferredRun();
  const { result } = renderHook(() => useConnectFlow(run));
  let a: Promise<unknown> = Promise.resolve();
  act(() => {
    a = result.current.start(none, "A");
    void result.current.start(none, "B");
  });
  await act(async () => {
    settle("A").resolve("late");
    await expect(a).resolves.toBeUndefined();
  });
});

const sshCfg = (ssh: Partial<NonNullable<ConnectionConfig["ssh"]>>, id = "c1"): ConnectionConfig => ({
  id,
  name: "n",
  color: "swatch-1",
  envTag: "local",
  kind: "postgres",
  host: "db",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: { host: "bastion", port: null, user: null, auth: "password", keyFile: null, secretMode: "keyring", ...ssh },
});

test("flowTarget describes the SSH side of a connection and whether it sends a DB password", () => {
  expect(flowTarget(sshCfg({ port: 2222 }))).toEqual({
    host: "bastion:2222",
    sshAuth: "password",
    sshSecretStored: true,
    dbPassword: true,
  });
  expect(flowTarget(sshCfg({ auth: "key", secretMode: "ask" }))).toEqual({
    host: "bastion",
    sshAuth: "key",
    sshSecretStored: false,
    dbPassword: true,
  });
  expect(flowTarget(sshCfg({}, "")).sshSecretStored).toBe(false); // unsaved: nothing stored
  expect(flowTarget({ ...sshCfg({}), ssh: null })).toEqual({
    host: "",
    sshAuth: null,
    sshSecretStored: false,
    dbPassword: true,
  });
  expect(flowTarget({ ...sshCfg({}), ssh: null, passwordMode: "none" }).dbPassword).toBe(false);
  expect(flowTarget({ ...sshCfg({}), ssh: null, kind: "sqlite" }).dbPassword).toBe(false);
});

/**
 * #597, rule 2: the secrets rule of Test, Save and Connect as a table. The backend says
 * which secret is missing (see `promptFor`'s docs); this is what the user is asked.
 */
describe("promptFor: the secrets rule, one table for Test, Save and Connect", () => {
  const T = { host: "bastion:22", sshAuth: null, sshSecretStored: false, dbPassword: true } as const;
  const refused = { kind: "auth", message: 'password authentication failed for user "app"' } as const;
  const rows: [string, AppError, FlowSecrets, FlowTarget, FlowPrompt | null][] = [
    ["nothing typed nor stored (Ask; Keyring new or edited)", { kind: "auth", message: "password required" }, none, T, { kind: "password", error: null }],
    ["a password given and still required", { kind: "auth", message: "password required" }, { ...none, password: "x" }, T, { kind: "password", error: strings.secretPrompt.password.retry }],
    ["the server refused the login (typed or stored)", refused, none, T, { kind: "password", error: refused.message }],
    ["a refused login of a connection without password", refused, none, { ...T, dbPassword: false }, null],
    ["an SSH password required", { kind: "auth", message: "ssh password required" }, none, T, { kind: "sshPassword", error: null }],
    ["a passphrase required, stored one rejected", { kind: "auth", message: "ssh passphrase required" }, none, { ...T, sshAuth: "key", sshSecretStored: true }, { kind: "sshPassphrase", error: strings.secretPrompt.sshPassphrase.retry }],
    ["an SSH password refused", { kind: "auth", message: "ssh authentication failed" }, none, { ...T, sshAuth: "password" }, { kind: "sshPassword", error: strings.secretPrompt.sshPassword.retry }],
    ["an SSH key refused: no password to ask", { kind: "auth", message: "ssh authentication failed" }, none, { ...T, sshAuth: "key" }, null],
    ["the SSH agent is not there: not a DB login", { kind: "auth", message: "ssh agent not available" }, none, T, null],
    ["an unknown host key", { kind: "hostKeyUnknown", message: FP, host: "b:22" }, none, T, { kind: "hostKey", fingerprint: FP, host: "b:22" }],
    ["a connection error", { kind: "connection", message: "refused" }, none, T, null],
  ];
  test.each(rows)("%s", (_name, err, secrets, target, prompt) => {
    expect(promptFor(err, secrets, target)).toEqual(prompt);
  });
});

test("Cancel on the prompt after a refused login rejects with the refusal (the caller says why)", async () => {
  const refused = { kind: "auth", message: "Access denied for user 'app'" };
  const run = vi.fn().mockRejectedValue(refused);
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start({ ...none, password: "typed" }, "ctx", { dbPassword: true });
  });
  await waitFor(() => expect(result.current.prompt).toEqual({ kind: "password", error: refused.message }));
  act(() => result.current.cancel());
  await act(async () => {
    await expect(outcome).rejects.toEqual(refused);
  });
});

test("abort ends a running flow at once; its late answer is dropped (#597)", async () => {
  const { run, settle } = deferredRun();
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start(none, "a");
  });
  act(() => result.current.abort());
  await act(async () => {
    await expect(outcome).resolves.toBeUndefined();
  });
  await act(async () => settle("a").resolve("late"));
  expect(result.current.prompt).toBeNull();
});

test("abort closes an open prompt without asking again", async () => {
  const run = vi.fn().mockRejectedValue({ kind: "auth", message: "password required" });
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start(none, "ctx");
  });
  await waitFor(() => expect(result.current.prompt?.kind).toBe("password"));
  act(() => result.current.abort());
  await act(async () => {
    await expect(outcome).resolves.toBeUndefined();
  });
  expect(result.current.prompt).toBeNull();
  expect(run).toHaveBeenCalledTimes(1);
});

test("the host-key prompt names the server the backend checked, not the alias", async () => {
  const run = vi
    .fn()
    .mockRejectedValueOnce({ kind: "hostKeyUnknown", message: FP, host: "10.0.0.5:2222" })
    .mockResolvedValueOnce("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  act(() => {
    void result.current.start(none, "ctx", { host: "bastion" });
  });
  await waitFor(() =>
    expect(result.current.prompt).toEqual({ kind: "hostKey", fingerprint: FP, host: "10.0.0.5:2222" }),
  );
  act(() => result.current.cancel());
});

test("a changed host key names the server", async () => {
  const run = vi.fn().mockRejectedValue({ kind: "hostKeyChanged", message: FP, host: "10.0.0.5:2222" });
  const { result } = renderHook(() => useConnectFlow(run));
  await act(async () => {
    await expect(result.current.start(none, "ctx")).rejects.toEqual({
      kind: "hostKeyChanged",
      message: strings.ssh.hostKeyChanged(FP, "10.0.0.5:2222"),
    });
  });
  expect(strings.ssh.hostKeyChanged(FP, "10.0.0.5:2222")).toContain("10.0.0.5:2222");
});

test("a rejected SSH password prompts for it again", async () => {
  const run = vi
    .fn()
    .mockRejectedValueOnce({ kind: "auth", message: "ssh authentication failed" })
    .mockRejectedValueOnce({ kind: "auth", message: "ssh authentication failed" })
    .mockResolvedValueOnce("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  let outcome: Promise<unknown> = Promise.resolve();
  const target = { host: "bastion", sshAuth: "password" as const, sshSecretStored: true };
  act(() => {
    outcome = result.current.start({ ...none, password: "db" }, "ctx", target);
  });
  const retry = { kind: "sshPassword", error: strings.secretPrompt.sshPassword.retry };
  await waitFor(() => expect(result.current.prompt).toEqual(retry));
  act(() => result.current.submit("wrong"));
  await waitFor(() => expect(run).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(result.current.prompt).toEqual(retry));
  act(() => result.current.submit("right"));
  await act(async () => {
    await expect(outcome).resolves.toBe("ok");
  });
  expect(run).toHaveBeenLastCalledWith({ ...none, password: "db", sshSecret: "right" }, "ctx");
});

test("a failed key or agent login is not a password prompt", async () => {
  for (const sshAuth of ["key", "agent"] as const) {
    const err = { kind: "auth", message: "ssh authentication failed" };
    const run = vi.fn().mockRejectedValue(err);
    const { result } = renderHook(() => useConnectFlow(run));
    await act(async () => {
      await expect(
        result.current.start(none, "ctx", { host: "b", sshAuth, sshSecretStored: false }),
      ).rejects.toEqual(err);
    });
    expect(result.current.prompt).toBeNull();
  }
});

test("a stored passphrase that no longer works prompts with the wrong-passphrase text", async () => {
  const run = vi
    .fn()
    .mockRejectedValueOnce({ kind: "auth", message: "ssh passphrase required" })
    .mockResolvedValueOnce("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  act(() => {
    void result.current.start(none, "ctx", { host: "b", sshAuth: "key", sshSecretStored: true });
  });
  await waitFor(() =>
    expect(result.current.prompt).toEqual({
      kind: "sshPassphrase",
      error: strings.secretPrompt.sshPassphrase.retry,
    }),
  );
  act(() => result.current.cancel());
});

test("a flow started after an error begins at its prompt: the refused secrets are not tried again (#597)", async () => {
  const run = vi.fn().mockResolvedValue("ok");
  const { result } = renderHook(() => useConnectFlow(run));
  const refused: AppError = { kind: "auth", message: "Access denied for user 'app'" };
  let outcome: Promise<unknown> = Promise.resolve();
  act(() => {
    outcome = result.current.start(none, "ctx", { dbPassword: true }, refused);
  });
  await waitFor(() => expect(result.current.prompt).toEqual({ kind: "password", error: refused.message }));
  expect(run).not.toHaveBeenCalled();
  act(() => result.current.submit("new"));
  await act(async () => {
    await expect(outcome).resolves.toBe("ok");
  });
  expect(run).toHaveBeenCalledTimes(1);
  expect(run).toHaveBeenLastCalledWith({ ...none, password: "new" }, "ctx");
});
