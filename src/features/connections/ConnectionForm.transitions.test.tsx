/**
 * The connection form as a state machine (#597): each rule of the issue is a table of
 * (state, action) → what must be on screen, run against the real component. The backend's
 * own rules (which secret follows which edit) are tested in `store.rs` / `manager.rs`.
 */
import { beforeEach, describe, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ConnectionConfig } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { ConnectionForm } from "./ConnectionForm";

vi.mock("../../lib/ipc");

const saved: ConnectionConfig = {
  id: "abc",
  name: "Local PG",
  color: "swatch-1",
  envTag: "local",
  kind: "postgres",
  host: "db.example.test",
  port: 5432,
  user: "app",
  database: "app",
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "verifyFull", caFile: null, certFile: null, keyFile: null },
  ssh: null,
};

beforeEach(() => {
  cleanup();
  vi.resetAllMocks();
  vi.mocked(ipc.sshHostsList).mockResolvedValue([]);
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: c.id || "new" }));
  useConnections.setState({ items: [saved] });
});

const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;
const status = () => screen.queryByRole("status")?.textContent ?? null;
const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;
const change = (label: string, value: string) => fireEvent.change(field(label), { target: { value } });
/** A promise each test settles by hand. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

type Action = { name: string; run: () => void; connection: boolean };
/** Edits of the draft: `connection` = it reaches the server (a message about an attempt goes). */
const EDITS: Action[] = [
  { name: "name", run: () => change(strings.form.name, "Renamed"), connection: false },
  { name: "group", run: () => change(strings.form.group, "team"), connection: false },
  { name: "tag", run: () => change(strings.form.env, "staging"), connection: false },
  { name: "colour", run: () => fireEvent.click(screen.getByRole("radio", { name: strings.form.colorLabel(3) })), connection: false },
  { name: "host", run: () => change(strings.form.host, "db2.example.test"), connection: true },
  { name: "port", run: () => change(strings.form.port, "5433"), connection: true },
  { name: "user", run: () => change(strings.form.user, "other"), connection: true },
  { name: "database", run: () => change(strings.form.database, "other"), connection: true },
  { name: "password typed", run: () => change(strings.form.password, "x"), connection: true },
  { name: "SSL mode", run: () => change(strings.ssl.mode, "require"), connection: true },
  { name: "password storage", run: () => change(strings.form.passwordMode, "ask"), connection: true },
  { name: "driver", run: () => change(strings.form.driver, "mySql"), connection: true },
];

/** The messages of the form, each produced on a saved connection's form. */
const MESSAGES: { name: string; show: (user: ReturnType<typeof userEvent.setup>) => Promise<string>; about: "connection" | "name" }[] = [
  {
    name: "Test OK",
    about: "connection",
    show: async (user) => {
      vi.mocked(ipc.connectionTest).mockResolvedValueOnce("16.4");
      await user.click(button(strings.form.test));
      return strings.form.testOk("16.4");
    },
  },
  {
    name: "Test failed",
    about: "connection",
    show: async (user) => {
      vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
      await user.click(button(strings.form.test));
      return "connection refused";
    },
  },
  {
    name: "Save failed",
    about: "connection",
    show: async (user) => {
      vi.mocked(ipc.connectionSave).mockRejectedValueOnce({ kind: "io", message: "disk full" });
      await user.click(button(strings.form.save));
      return "disk full";
    },
  },
  {
    name: "name required",
    about: "name",
    show: async (user) => {
      change(strings.form.name, "");
      await user.click(button(strings.form.save));
      return strings.form.nameRequired;
    },
  },
];

describe("rule 1: a message goes when its cause changes, and only then", () => {
  const rows = MESSAGES.flatMap((m) =>
    EDITS.map((e) => {
      // A connection message goes with any edit that reaches the server; "name required" with the name.
      const goes = m.about === "name" ? e.name === "name" : e.connection;
      return [m.name, e.name, goes, m, e] as const;
    }),
  );
  test.each(rows)("%s, then edit %s → gone: %s", async (_m, _e, goes, message, edit) => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    const text = await message.show(user);
    await waitFor(() => expect(status()).toBe(text));
    act(() => edit.run());
    expect(status()).toBe(goes ? null : text);
  });

  test("a new Test replaces the previous result; reopening the form for another connection starts clean", async () => {
    const user = userEvent.setup();
    const { rerender } = render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
    await user.click(button(strings.form.test));
    await waitFor(() => expect(status()).toBe("connection refused"));
    const pending = deferred<string>();
    vi.mocked(ipc.connectionTest).mockReturnValueOnce(pending.promise);
    await user.click(button(strings.form.test));
    expect(status()).toBeNull();
    await act(async () => pending.resolve("16.4"));
    expect(status()).toBe(strings.form.testOk("16.4"));
    rerender(<ConnectionForm connection={{ ...saved, id: "other", name: "Other" }} onConnect={vi.fn()} />);
    expect(status()).toBeNull();
  });

  test("onStale: the app's connect error goes on a connection edit or a new attempt, not on a name edit", async () => {
    const user = userEvent.setup();
    const onStale = vi.fn();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onStale={onStale} />);
    change(strings.form.name, "Renamed");
    change(strings.form.env, "staging");
    expect(onStale).not.toHaveBeenCalled();
    change(strings.form.host, "db2.example.test");
    expect(onStale).toHaveBeenCalledTimes(1);
    change(strings.form.password, "x");
    expect(onStale).toHaveBeenCalledTimes(2);
    vi.mocked(ipc.connectionTest).mockResolvedValueOnce("16.4");
    await user.click(button(strings.form.test));
    expect(onStale).toHaveBeenCalledTimes(3);
  });
});

describe("rule 2: one secrets rule for Test, Save and Connect", () => {
  const required = { kind: "auth", message: "password required" };
  const refused = { kind: "auth", message: 'password authentication failed for user "app"' };

  test("Test of a new Keyring connection with nothing typed asks (as Connect would), and keeps the answer for Save", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce(required).mockResolvedValueOnce("16.4");
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    change(strings.form.name, "New");
    await user.click(button(strings.form.test));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    expect(within(prompt).queryByText(strings.form.passwordRequired)).toBeNull(); // nothing changed: no reason line
    await user.type(within(prompt).getByLabelText("Password"), "tablemax{Enter}");
    await waitFor(() => expect(status()).toBe(strings.form.testOk("16.4")));
    expect(vi.mocked(ipc.connectionTest).mock.calls[1][1]).toBe("tablemax");
    expect(field(strings.form.password).value).toBe("tablemax");
    await user.click(button(strings.form.save));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(vi.mocked(ipc.connectionSave).mock.calls[0][1]).toBe("tablemax");
  });

  test("an account without a password: No password in the prompt sets Password storage to None and tests without one (#608)", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce(required).mockResolvedValueOnce("16.4");
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    change(strings.form.name, "New");
    await user.click(button(strings.form.test));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.noPassword }));
    await waitFor(() => expect(status()).toBe(strings.form.testOk("16.4")));
    const [config, password] = vi.mocked(ipc.connectionTest).mock.calls[1];
    expect(config.passwordMode).toBe("none");
    expect(password).toBeNull();
    expect(field(strings.form.passwordMode).value).toBe("none");
    // Saved so: the next Connect asks nothing.
    await user.click(button(strings.form.save));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(vi.mocked(ipc.connectionSave).mock.calls[0][0].passwordMode).toBe("none");
  });

  test("a typed password is sent as typed: no prompt", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockResolvedValueOnce("16.4");
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    change(strings.form.password, "typed");
    await user.click(button(strings.form.test));
    await waitFor(() => expect(status()).toBe(strings.form.testOk("16.4")));
    expect(vi.mocked(ipc.connectionTest).mock.calls[0][1]).toBe("typed");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  test("a refused login asks again with the server's words; the answer that works replaces the typed one", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce(refused).mockResolvedValueOnce("16.4");
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    change(strings.form.password, "wrong");
    await user.click(button(strings.form.test));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    expect(within(prompt).getByText(refused.message)).toBeInTheDocument();
    await user.type(within(prompt).getByLabelText("Password"), "right{Enter}");
    await waitFor(() => expect(status()).toBe(strings.form.testOk("16.4")));
    expect(field(strings.form.password).value).toBe("right");
  });

  test("Ask each time: the answer of a Test is not kept (nothing is stored)", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce(required).mockResolvedValueOnce("16.4");
    const ask: ConnectionConfig = { ...saved, passwordMode: "ask" };
    useConnections.setState({ items: [ask] });
    render(<ConnectionForm connection={ask} onConnect={vi.fn()} />);
    await user.click(button(strings.form.test));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    await user.type(within(prompt).getByLabelText("Password"), "once{Enter}");
    await waitFor(() => expect(status()).toBe(strings.form.testOk("16.4")));
    change(strings.form.passwordMode, "keyring");
    expect(field(strings.form.password).value).toBe("");
  });

  const reasons: [string, () => unknown, string][] = [
    ["a weaker SSL mode", () => change(strings.ssl.mode, "require"), strings.form.passwordWeakerTls],
    ["another host", () => change(strings.form.host, "db2.example.test"), strings.form.passwordRequired],
  ];
  test.each(reasons)("a saved connection with %s: the Test prompt says why it asks again", async (_name, edit, why) => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce(required);
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    act(() => void edit());
    await user.click(button(strings.form.test));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    expect(within(prompt).getByText(why)).toBeInTheDocument();
  });

  test("Connect: the secret a Save asks for goes on to the connect, asked once", async () => {
    const user = userEvent.setup();
    const onConnect = vi.fn().mockResolvedValue(undefined);
    vi.mocked(ipc.connectionSave).mockRejectedValueOnce(required);
    render(<ConnectionForm connection={saved} onConnect={onConnect} />);
    change(strings.form.host, "db2.example.test");
    await user.click(button(strings.form.connect));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    await user.type(within(prompt).getByLabelText("Password"), "pw2{Enter}");
    await waitFor(() => expect(onConnect).toHaveBeenCalledTimes(1));
    expect(onConnect.mock.calls[0][1]).toBe("pw2");
    expect(vi.mocked(ipc.connectionSave).mock.calls[1][1]).toBe("pw2");
  });
});

describe("rule 3: lowering the TLS mode from the prompt of #588 never releases the stored password", () => {
  const UNTRUSTED = "The server's certificate is not issued by an authority this computer trusts.";

  test("nothing typed: the retried Test asks once, saying why; the answer is kept for Save", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest)
      .mockRejectedValueOnce({ kind: "certificateUntrusted", message: UNTRUSTED })
      .mockRejectedValueOnce({ kind: "auth", message: "password required" })
      .mockResolvedValueOnce("16.4");
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    await user.click(button(strings.form.test));
    const tls = await screen.findByRole("dialog", { name: strings.tls.certificateTitle });
    await user.click(within(tls).getByRole("button", { name: strings.tls.connectUnverified }));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    expect(within(prompt).getByText(strings.form.passwordWeakerTls)).toBeInTheDocument();
    await user.type(within(prompt).getByLabelText("Password"), "tablemax{Enter}");
    await waitFor(() => expect(status()).toBe(strings.form.testOk("16.4")));
    const calls = vi.mocked(ipc.connectionTest).mock.calls;
    expect(calls.map((c) => [c[0].ssl.mode, c[1]])).toEqual([
      ["verifyFull", null],
      ["require", null],
      ["require", "tablemax"],
    ]);
    expect(field(strings.form.password).value).toBe("tablemax");
    expect(ipc.connectionSave).not.toHaveBeenCalled();
  });

  test("a typed password follows the lowering in the same Test: no prompt", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest)
      .mockRejectedValueOnce({ kind: "certificateUntrusted", message: UNTRUSTED })
      .mockResolvedValueOnce("16.4");
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    change(strings.form.password, "typed");
    await user.click(button(strings.form.test));
    const tls = await screen.findByRole("dialog", { name: strings.tls.certificateTitle });
    await user.click(within(tls).getByRole("button", { name: strings.tls.connectUnverified }));
    await waitFor(() => expect(status()).toBe(strings.form.testOk("16.4")));
    expect(vi.mocked(ipc.connectionTest).mock.calls[1][1]).toBe("typed");
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("rule 4: a typed password survives every edit but the ones that say otherwise", () => {
  const rows: [string, () => unknown, boolean][] = [
    ["name", () => change(strings.form.name, "Renamed"), true],
    ["host", () => change(strings.form.host, "db2.example.test"), true],
    ["port", () => change(strings.form.port, "5433"), true],
    ["SSL mode, weaker", () => change(strings.ssl.mode, "disable"), true],
    ["SSL mode, stronger", () => change(strings.ssl.mode, "verifyFull"), true],
    ["driver to MySQL", () => change(strings.form.driver, "mySql"), true],
    ["driver to SQLite", () => change(strings.form.driver, "sqlite"), false],
  ];
  test.each(rows)("edit %s → kept: %s", async (_name, edit, kept) => {
    render(<ConnectionForm connection={{ ...saved, ssl: { ...saved.ssl, mode: "require" } }} onConnect={vi.fn()} />);
    change(strings.form.password, "typed");
    act(() => void edit());
    if (!kept) {
      expect(screen.queryByLabelText(strings.form.password)).toBeNull();
      change(strings.form.driver, "postgres");
    }
    expect(field(strings.form.password).value).toBe(kept ? "typed" : "");
  });

  test("a failed Test, a cancelled prompt and its retry keep it; a successful Save clears it", async () => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    change(strings.form.password, "typed");
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
    await user.click(button(strings.form.test));
    await waitFor(() => expect(status()).toBe("connection refused"));
    expect(field(strings.form.password).value).toBe("typed");
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "hostKeyUnknown", message: "SHA256:x" });
    await user.click(button(strings.form.test));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: strings.secretPrompt.cancel }));
    expect(field(strings.form.password).value).toBe("typed");
    await user.click(button(strings.form.save));
    await waitFor(() => expect(field(strings.form.password).value).toBe(""));
  });
});

describe("rule 5: busy states", () => {
  test("a running Test holds Test, Save and Connect; Cancel ends it and its late answer is dropped", async () => {
    const user = userEvent.setup();
    const pending = deferred<string>();
    vi.mocked(ipc.connectionTest).mockReturnValueOnce(pending.promise);
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    await user.dblClick(button(strings.form.test));
    expect(ipc.connectionTest).toHaveBeenCalledTimes(1);
    expect(button(strings.form.testing).disabled).toBe(true);
    expect(button(strings.form.save).disabled).toBe(true);
    expect(button(strings.form.connect).disabled).toBe(true);
    await user.click(button(strings.form.cancelTest));
    await waitFor(() => expect(button(strings.form.test).disabled).toBe(false));
    expect(screen.queryByRole("button", { name: strings.form.cancelTest })).toBeNull();
    await act(async () => pending.resolve("16.4"));
    expect(status()).toBeNull();
  });

  test("a running Connect has a Cancel: the open of the saved connection stops and the form is free (#608)", async () => {
    const user = userEvent.setup();
    const opening = deferred<void>();
    const onConnect = vi.fn(() => opening.promise);
    // The app ends the open's flow at once: its promise settles.
    const onCancelConnect = vi.fn(() => opening.resolve());
    render(<ConnectionForm connection={saved} onConnect={onConnect} onCancelConnect={onCancelConnect} />);
    await user.click(button(strings.form.connect));
    await waitFor(() => expect(onConnect).toHaveBeenCalledTimes(1));
    expect(button(strings.form.connecting).disabled).toBe(true);
    expect(button(strings.form.test).disabled).toBe(true);
    await user.click(button(strings.form.cancelConnect));
    expect(onCancelConnect).toHaveBeenCalledExactlyOnceWith("abc");
    await waitFor(() => expect(button(strings.form.connect).disabled).toBe(false));
    expect(screen.queryByRole("button", { name: strings.form.cancelConnect })).toBeNull();
  });

  test("Cancel during a Connect's save connects nothing once the save ends (#608)", async () => {
    const user = userEvent.setup();
    const saving = deferred<ConnectionConfig>();
    vi.mocked(ipc.connectionSave).mockReturnValueOnce(saving.promise);
    const onConnect = vi.fn();
    render(<ConnectionForm connection={saved} onConnect={onConnect} onCancelConnect={vi.fn()} />);
    await user.click(button(strings.form.connect));
    await user.click(button(strings.form.cancelConnect));
    await waitFor(() => expect(button(strings.form.connect).disabled).toBe(false));
    await act(async () => saving.resolve(saved));
    expect(onConnect).not.toHaveBeenCalled();
  });

  test("an edit during a Test ends it: the answer about the old settings never shows", async () => {
    const user = userEvent.setup();
    const pending = deferred<string>();
    vi.mocked(ipc.connectionTest).mockReturnValueOnce(pending.promise);
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    await user.click(button(strings.form.test));
    change(strings.form.host, "db2.example.test");
    await waitFor(() => expect(button(strings.form.test).disabled).toBe(false));
    await act(async () => pending.resolve("16.4"));
    expect(status()).toBeNull();
  });

  test("Connect holds the form until the connect settles; a second click does nothing", async () => {
    const user = userEvent.setup();
    const connecting = deferred<void>();
    const onConnect = vi.fn().mockReturnValue(connecting.promise);
    render(<ConnectionForm connection={saved} onConnect={onConnect} />);
    await user.click(button(strings.form.connect));
    await waitFor(() => expect(onConnect).toHaveBeenCalledTimes(1));
    expect(button(strings.form.connecting).disabled).toBe(true);
    expect(button(strings.form.test).disabled).toBe(true);
    await user.click(button(strings.form.connecting));
    expect(ipc.connectionSave).toHaveBeenCalledTimes(1);
    await act(async () => connecting.resolve());
    expect(button(strings.form.connect).disabled).toBe(false);
  });
});

describe("rule 6: Import from URL… into an open form", () => {
  async function importUrl(user: ReturnType<typeof userEvent.setup>, url: string) {
    await user.click(button(strings.form.importUrl));
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    await user.click(within(dialog).getByLabelText(strings.url.label));
    await user.paste(url);
    await user.click(within(dialog).getByRole("button", { name: strings.url.open }));
  }
  const rows: [string, string, string][] = [
    ["same login, no password: the typed one stays", "postgresql://app@db.example.test:5432/other", "typed"],
    ["another host, no password: the typed one goes", "postgresql://app@db2.example.test:5432/app", ""],
    ["another user, no password: the typed one goes", "postgresql://bob@db.example.test:5432/app", ""],
    ["a password in the URL replaces it", "postgresql://app:tablemax@db.example.test:5432/app", "tablemax"],
  ];
  const mongoSaved: ConnectionConfig = {
    ...saved,
    kind: "mongoDb",
    port: 27017,
    ssl: { ...saved.ssl, mode: "disable" },
    mongo: { srv: false, extraHosts: [], authSource: null, authMechanism: "default", replicaSet: null, options: [] },
  };
  const mongoRows: [string, string, string][] = [
    ["MongoDB, same hosts and login: the typed one stays", "mongodb://app@db.example.test:27017/other?tls=false", "typed"],
    ["MongoDB, a host added: the typed one goes", "mongodb://app@db.example.test:27017,evil.example:27017/app?tls=false", ""],
    ["MongoDB, SRV: the typed one goes", "mongodb+srv://app@db.example.test/app", ""],
    ["MongoDB, PLAIN: the typed one goes", "mongodb://app@db.example.test:27017/app?tls=false&authMechanism=PLAIN", ""],
  ];
  test.each(mongoRows)("%s (security review of #604)", async (_name, url, password) => {
    const user = userEvent.setup();
    useConnections.setState({ items: [mongoSaved] });
    render(<ConnectionForm connection={mongoSaved} onConnect={vi.fn()} />);
    change(strings.form.password, "typed");
    await importUrl(user, url);
    expect(field(strings.form.password).value).toBe(password);
  });

  test.each(rows)("%s; the previous message goes", async (_name, url, password) => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    change(strings.form.password, "typed");
    vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
    await user.click(button(strings.form.test));
    await waitFor(() => expect(status()).toBe("connection refused"));
    await importUrl(user, url);
    expect(field(strings.form.password).value).toBe(password);
    expect(status()).not.toBe("connection refused");
  });
});
