import { beforeEach, describe, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as ipc from "../../lib/ipc";
import { mongoUriPassword } from "../../lib/mongoUri";
import { strings } from "../../lib/strings";
import type { ConnectionConfig } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { TooltipLayer } from "../chrome/TooltipLayer";
import { ConnectionForm } from "./ConnectionForm";
import { sqliteFileDraft } from "./connectionDraft";

vi.mock("../../lib/ipc");

const saved: ConnectionConfig = {
  id: "abc",
  name: "Local PG",
  color: "swatch-1",
  envTag: "local",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "me",
  database: "app",
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
};

const FP = "SHA256:abcDEF0123456789abcDEF0123456789abcDEF01234";

beforeEach(() => {
  cleanup();
  vi.resetAllMocks();
  vi.mocked(ipc.sshHostsList).mockResolvedValue([]);
  useConnections.setState({ items: [] });
});

const sslModes = () =>
  [...(screen.getByLabelText("SSL mode") as HTMLSelectElement).options].map((o) => o.value);
const sslMode = () => (screen.getByLabelText("SSL mode") as HTMLSelectElement).value;
const lastSaved = () => {
  const calls = vi.mocked(ipc.connectionSave).mock.calls;
  return calls[calls.length - 1];
};

test("switching driver to MySQL sets default port 3306", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const port = screen.getByLabelText("Port") as HTMLInputElement;
  expect(port.value).toBe("5432");
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mySql" } });
  expect((screen.getByLabelText("Port") as HTMLInputElement).value).toBe("3306");
});

test("sqlite hides host fields and shows file path", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "sqlite" } });
  expect(screen.queryByLabelText("Host")).toBeNull();
  expect(screen.queryByLabelText("Port")).toBeNull();
  expect(screen.getByLabelText("Database file")).toBeInTheDocument();
});

test("Save sends password only when typed", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockResolvedValue(saved);
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  expect(screen.getByLabelText("Password")).toHaveAttribute("placeholder", "Stored in keyring");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.connectionSave).mock.calls[0][1]).toBeNull();

  await user.type(screen.getByLabelText("Password"), "hunter2");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(2));
  expect(vi.mocked(ipc.connectionSave).mock.calls[1][1]).toBe("hunter2");
});

test("Test shows server version on success and error message on Auth", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionTest).mockResolvedValueOnce("16.2");
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  expect(await screen.findByText(/16\.2/)).toBeInTheDocument();

  vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "auth", message: "bad credentials" });
  await user.click(screen.getByRole("button", { name: "Test" }));
  expect(await screen.findByText("bad credentials")).toBeInTheDocument();
});

test("identity edit without password: Save asks for it in a prompt, then saves with it (#597)", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave)
    .mockRejectedValueOnce({ kind: "auth", message: "password required" })
    .mockResolvedValueOnce({ ...saved, host: "127.0.0.1" });
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.clear(screen.getByLabelText("Host"));
  await user.type(screen.getByLabelText("Host"), "127.0.0.1");
  await user.click(screen.getByRole("button", { name: "Save" }));
  const dialog = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
  expect(within(dialog).getByText("Re-enter the password to apply this change")).toBeInTheDocument();
  await user.type(within(dialog).getByLabelText("Password"), "hunter2");
  await user.click(within(dialog).getByRole("button", { name: strings.secretPrompt.okSave }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(2));
  expect(lastSaved()[1]).toBe("hunter2");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("status")).toBeNull();
});

test("Connect saves then hands the saved config to onConnect", async () => {
  const user = userEvent.setup();
  const onConnect = vi.fn();
  vi.mocked(ipc.connectionSave).mockResolvedValue(saved);
  render(<ConnectionForm connection={saved} onConnect={onConnect} />);
  await user.click(screen.getByRole("button", { name: "Connect" }));
  await waitFor(() => expect(onConnect).toHaveBeenCalledWith(saved, null, null));
});

test("a draft (Open SQLite file…) fills a new connection's form, unsaved; Connect saves then connects (#117)", async () => {
  const user = userEvent.setup();
  const onConnect = vi.fn();
  const onDirty = vi.fn();
  const stored = { ...sqliteFileDraft("/data/app.db"), id: "s1" };
  vi.mocked(ipc.connectionSave).mockResolvedValue(stored);
  render(
    <ConnectionForm
      connection={null}
      draft={sqliteFileDraft("/data/app.db")}
      onConnect={onConnect}
      onDirtyChange={onDirty}
    />,
  );
  expect(screen.getByRole("heading", { name: strings.form.newTitle })).toBeInTheDocument();
  expect(screen.getByLabelText(strings.form.driver)).toHaveValue("sqlite");
  expect(screen.getByLabelText(strings.form.name)).toHaveValue("app");
  expect(screen.getByLabelText(strings.form.sqlitePath)).toHaveValue("/data/app.db");
  // Nothing is stored yet: the draft is an unsaved new connection.
  expect(ipc.connectionSave).not.toHaveBeenCalled();
  expect(onDirty).toHaveBeenLastCalledWith(true);
  await user.click(screen.getByRole("button", { name: strings.form.connect }));
  await waitFor(() => expect(onConnect).toHaveBeenCalledWith(stored, null, null));
  const [sent, password, sshSecret] = lastSaved();
  expect(sent).toMatchObject({ id: "", name: "app", kind: "sqlite", sqlitePath: "/data/app.db" });
  expect([password, sshSecret]).toEqual([null, null]);
  expect(onDirty).toHaveBeenLastCalledWith(false);
});

test("sqlite never uses a password and switching back restores keyring mode", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
  vi.mocked(ipc.connectionTest).mockResolvedValue("3.46");
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.type(screen.getByLabelText("Name"), "lite");
  await user.type(screen.getByLabelText("Password"), "typed-before-switch");
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "sqlite" } });
  fireEvent.change(screen.getByLabelText("Database file"), { target: { value: "/tmp/a.db" } });

  await user.click(screen.getByRole("button", { name: "Test" }));
  await waitFor(() => expect(ipc.connectionTest).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.connectionTest).mock.calls[0][0].passwordMode).toBe("none");
  expect(vi.mocked(ipc.connectionTest).mock.calls[0][1]).toBeNull();

  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.connectionSave).mock.calls[0][0].passwordMode).toBe("none");
  expect(vi.mocked(ipc.connectionSave).mock.calls[0][1]).toBeNull();

  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "postgres" } });
  expect((screen.getByLabelText("Password storage") as HTMLSelectElement).value).toBe("keyring");
});

test("a stored sqlite connection in keyring mode is saved without a password", async () => {
  const user = userEvent.setup();
  const lite: ConnectionConfig = {
    ...saved,
    kind: "sqlite",
    host: "",
    port: 0,
    sqlitePath: "/tmp/a.db",
    passwordMode: "keyring",
  };
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
  render(<ConnectionForm connection={lite} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.connectionSave).mock.calls[0][0].passwordMode).toBe("none");
  expect(vi.mocked(ipc.connectionSave).mock.calls[0][1]).toBeNull();
});

test("verify-ca is offered for PostgreSQL but not for MySQL or MariaDB", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  expect(sslModes()).toEqual(["disable", "prefer", "require", "verifyCa", "verifyFull"]);
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mySql" } });
  expect(sslModes()).not.toContain("verifyCa");
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mariaDb" } });
  expect(sslModes()).not.toContain("verifyCa");
});

test("switching to MySQL while verify-ca is selected falls back to verify-full", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "verifyCa" } });
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mySql" } });
  expect(sslMode()).toBe("verifyFull");
});

test("the default SSL mode follows host and SSH until the user picks one", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  expect(sslMode()).toBe("prefer");
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "db.example.com" } });
  expect(sslMode()).toBe("verifyFull");
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  expect(sslMode()).toBe("prefer");
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  expect(sslMode()).toBe("verifyFull");
  fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "localhost" } });
  expect(sslMode()).toBe("require");
});

test("an existing connection whose mode is the default keeps following host and SSH", () => {
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />); // localhost, prefer
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "db.example.com" } });
  expect(sslMode()).toBe("verifyFull");
});

test("an existing connection with a mode picked by the user keeps it", () => {
  const remote: ConnectionConfig = {
    ...saved,
    host: "db.example.com",
    ssl: { ...saved.ssl, mode: "require" },
  };
  render(<ConnectionForm connection={remote} onConnect={vi.fn()} />);
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "db2.example.com" } });
  expect(sslMode()).toBe("require");
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "localhost" } });
  expect(sslMode()).toBe("require");
});

test("an existing tunnelled connection in prefer verifies once the tunnel is removed", () => {
  const tunnelled: ConnectionConfig = {
    ...saved,
    host: "db.internal",
    ssh: { host: "bastion", port: null, user: "me", auth: "agent", keyFile: null, secretMode: "none" },
  };
  render(<ConnectionForm connection={tunnelled} onConnect={vi.fn()} />);
  expect(sslMode()).toBe("prefer");
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  expect(sslMode()).toBe("verifyFull");
});

test("Browse… picks the CA file and Clear removes it", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.filePick).mockResolvedValue("/certs/ca.pem");
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Browse for CA certificate" }));
  expect(ipc.filePick).toHaveBeenCalledWith("caCert");
  await waitFor(() => expect(screen.getByLabelText("CA certificate")).toHaveValue("/certs/ca.pem"));
  await user.click(screen.getByRole("button", { name: "Clear CA certificate" }));
  // No file, no line: the SSL mode line keeps its CA… button.
  expect(screen.queryByLabelText("CA certificate")).toBeNull();
  expect(screen.getByRole("button", { name: "Browse for CA certificate" })).toHaveTextContent(strings.ssl.caShort);
});

test("a failed file pick turns its Browse button red, without the base text colour (#129)", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.filePick).mockRejectedValue({ kind: "io", message: "no portal" });
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const browse = screen.getByRole("button", { name: "Browse for CA certificate" });
  expect(browse).toHaveClass("text-text");
  await user.click(browse);
  await waitFor(() => expect(browse).toHaveClass("text-danger-text"));
  // text-text comes later in the CSS and would win.
  expect(browse).not.toHaveClass("text-text");
});

test("a cancelled file pick keeps the current path", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.filePick).mockResolvedValueOnce("/certs/client.pem").mockResolvedValueOnce(null);
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const browse = screen.getByRole("button", { name: "Browse for Client certificate" });
  await user.click(browse);
  await waitFor(() => expect(screen.getByLabelText("Client certificate")).toHaveValue("/certs/client.pem"));
  await user.click(browse);
  expect(ipc.filePick).toHaveBeenLastCalledWith("clientCert");
  expect(screen.getByLabelText("Client certificate")).toHaveValue("/certs/client.pem");
});

test("SQLite hides the SSL and SSH sections", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  expect(screen.getByLabelText("SSL mode")).toBeInTheDocument();
  expect(screen.getByLabelText(strings.ssh.enable)).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "sqlite" } });
  expect(screen.queryByLabelText("SSL mode")).toBeNull();
  expect(screen.queryByLabelText(strings.ssh.enable)).toBeNull();
});

test("cleartext warning for a remote host in prefer mode, gone with SSH", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const warning = () => screen.queryByText(strings.ssl.cleartextWarning);
  expect(warning()).toBeNull(); // localhost
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "db.example.com" } });
  expect(warning()).toBeNull(); // verifyFull
  fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "prefer" } });
  expect(warning()).toBeInTheDocument();
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  expect(warning()).toBeNull();
});

test("require on a remote host warns that the certificate is not verified", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const unverified = () => screen.queryByText(strings.ssl.unverifiedWarning);
  fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
  expect(unverified()).toBeNull(); // localhost
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "db.example.com" } });
  expect(unverified()).toBeInTheDocument();
  expect(screen.queryByText(strings.ssl.cleartextWarning)).toBeNull();
  fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "verifyFull" } });
  expect(unverified()).toBeNull();
});

test("checking SSH tunnel shows its fields with the ~/.ssh/config aliases", async () => {
  vi.mocked(ipc.sshHostsList).mockResolvedValue(["bastion", "db-jump"]);
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  expect(screen.queryByLabelText("SSH host")).toBeNull();
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  const host = screen.getByLabelText("SSH host");
  expect(screen.getByLabelText("SSH port")).toBeInTheDocument();
  expect(screen.getByLabelText("SSH user")).toBeInTheDocument();
  expect(screen.getByLabelText("SSH authentication")).toBeInTheDocument();
  expect(screen.getByLabelText("SSH password")).toBeInTheDocument();
  await waitFor(() => {
    const list = document.getElementById(host.getAttribute("list") ?? "");
    expect([...(list?.querySelectorAll("option") ?? [])].map((o) => o.value)).toEqual(["bastion", "db-jump"]);
  });
  expect(screen.getByLabelText("SSH user")).not.toHaveAttribute("placeholder", "from ~/.ssh/config");
  fireEvent.change(host, { target: { value: "bastion" } });
  expect(screen.getByLabelText("SSH user")).toHaveAttribute("placeholder", "from ~/.ssh/config");
  expect(screen.getByLabelText("SSH port")).toHaveAttribute("placeholder", "from ~/.ssh/config");
});

test("Save sends the SSH settings and the typed SSH password", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.type(screen.getByLabelText("Name"), "via ssh");
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  await user.type(screen.getByLabelText("SSH host"), "127.0.0.1");
  await user.type(screen.getByLabelText("SSH port"), "2222");
  await user.type(screen.getByLabelText("SSH user"), "tunnel");
  await user.type(screen.getByLabelText("SSH password"), "tunnel-pass");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  const [config, password, sshSecret] = lastSaved();
  expect(config.ssh).toEqual({
    host: "127.0.0.1",
    port: 2222,
    user: "tunnel",
    auth: "password",
    keyFile: null,
    secretMode: "keyring",
  });
  expect(password).toBeNull();
  expect(sshSecret).toBe("tunnel-pass");
});

test("key auth: Browse… picks the key; no passphrase typed saves secret mode none", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
  vi.mocked(ipc.filePick).mockResolvedValue("/home/me/.ssh/id_ed25519");
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.type(screen.getByLabelText("Name"), "key");
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  await user.type(screen.getByLabelText("SSH host"), "bastion");
  fireEvent.change(screen.getByLabelText("SSH authentication"), { target: { value: "key" } });
  expect(screen.getByLabelText("Passphrase")).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Browse for Private key file" }));
  expect(ipc.filePick).toHaveBeenCalledWith("sshKey");
  await waitFor(() => expect(screen.getByLabelText("Private key file")).toHaveValue("/home/me/.ssh/id_ed25519"));
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(lastSaved()[0].ssh).toMatchObject({
    auth: "key",
    keyFile: "/home/me/.ssh/id_ed25519",
    secretMode: "none",
  });
  expect(lastSaved()[2]).toBeNull();
});

test("key auth with a typed passphrase keeps keyring mode and sends it", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.type(screen.getByLabelText("Name"), "key");
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  await user.type(screen.getByLabelText("SSH host"), "bastion");
  fireEvent.change(screen.getByLabelText("SSH authentication"), { target: { value: "key" } });
  await user.type(screen.getByLabelText("Passphrase"), "pp");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(lastSaved()[0].ssh?.secretMode).toBe("keyring");
  expect(lastSaved()[2]).toBe("pp");
});

test("a stored key + keyring passphrase is kept when saving untouched", async () => {
  const user = userEvent.setup();
  const withKey: ConnectionConfig = {
    ...saved,
    ssh: { host: "bastion", port: null, user: null, auth: "key", keyFile: null, secretMode: "keyring" },
  };
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
  render(<ConnectionForm connection={withKey} onConnect={vi.fn()} />);
  expect(screen.getByLabelText("Passphrase")).toHaveAttribute("placeholder", "Stored in keyring");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(lastSaved()[0].ssh?.secretMode).toBe("keyring");
});

test("agent auth hides the secret and saves secret mode none", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.type(screen.getByLabelText("Name"), "agent");
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  await user.type(screen.getByLabelText("SSH host"), "bastion");
  await user.type(screen.getByLabelText("SSH password"), "typed");
  fireEvent.change(screen.getByLabelText("SSH authentication"), { target: { value: "agent" } });
  expect(screen.queryByLabelText("SSH password")).toBeNull();
  expect(screen.queryByLabelText("Secret storage")).toBeNull();
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(lastSaved()[0].ssh).toMatchObject({ auth: "agent", secretMode: "none" });
  expect(lastSaved()[2]).toBeNull();
});

test("Save asking for the SSH password again asks in a prompt that says why (#597)", async () => {
  const user = userEvent.setup();
  const withSsh: ConnectionConfig = {
    ...saved,
    ssh: { host: "bastion", port: null, user: null, auth: "password", keyFile: null, secretMode: "keyring" },
  };
  vi.mocked(ipc.connectionSave).mockRejectedValue({ kind: "auth", ssh: true, message: "ssh password required" });
  render(<ConnectionForm connection={withSsh} onConnect={vi.fn()} />);
  await user.type(screen.getByLabelText("SSH host"), "2");
  await user.click(screen.getByRole("button", { name: "Save" }));
  const dialog = await screen.findByRole("dialog", { name: strings.secretPrompt.sshPassword.title });
  expect(within(dialog).getByText(strings.form.sshPasswordRequired)).toBeInTheDocument();
  await user.click(within(dialog).getByRole("button", { name: strings.secretPrompt.cancel }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.connectionSave).toHaveBeenCalledTimes(1);
});

test("Test asks to trust an unknown host key, then retries accepting it", async () => {
  const user = userEvent.setup();
  const withSsh: ConnectionConfig = {
    ...saved,
    ssh: { host: "127.0.0.1", port: 2222, user: "tunnel", auth: "password", keyFile: null, secretMode: "keyring" },
  };
  vi.mocked(ipc.connectionTest)
    .mockRejectedValueOnce({ kind: "hostKeyUnknown", message: FP })
    .mockResolvedValueOnce("16.4");
  render(<ConnectionForm connection={withSsh} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(FP)).toBeInTheDocument();
  expect(within(dialog).getByText("127.0.0.1:2222")).toBeInTheDocument();
  await user.click(within(dialog).getByRole("button", { name: "Trust and connect" }));
  expect(await screen.findByText(/16\.4/)).toBeInTheDocument();
  expect(vi.mocked(ipc.connectionTest).mock.calls[1].slice(1)).toEqual([null, null, FP]);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("Test prompts for a missing passphrase and retries with it", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionTest)
    .mockRejectedValueOnce({ kind: "auth", ssh: true, message: "ssh passphrase required" })
    .mockResolvedValueOnce("16.4");
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  const dialog = await screen.findByRole("dialog", { name: "Key passphrase required" });
  await user.type(within(dialog).getByLabelText("Passphrase"), "pp{Enter}");
  expect(await screen.findByText(/16\.4/)).toBeInTheDocument();
  expect(vi.mocked(ipc.connectionTest).mock.calls[1].slice(1)).toEqual([null, "pp", null]);
});

test("Test shows an unreadable SSH key format as it is, with no passphrase prompt (#583)", async () => {
  const user = userEvent.setup();
  const message =
    "unsupported SSH key /home/demo/.ssh/id_ecdsa: an encrypted legacy PEM ECDSA key; keep a copy of the file first (it is rewritten in place), then convert it to the OpenSSH format with: ssh-keygen -p -o -f '/home/demo/.ssh/id_ecdsa'";
  const withKey: ConnectionConfig = {
    ...saved,
    ssh: { host: "bastion", port: 22, user: "tunnel", auth: "key", keyFile: "/home/demo/.ssh/id_ecdsa", secretMode: "keyring" },
  };
  vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "invalid", message });
  render(<ConnectionForm connection={withKey} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  expect(await screen.findByText(message)).toBeInTheDocument();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.connectionTest).toHaveBeenCalledTimes(1);
});

test("Test shows the changed host key explanation", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "hostKeyChanged", message: FP });
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  expect(await screen.findByText(strings.ssh.hostKeyChanged(FP))).toBeInTheDocument();
  expect(screen.queryByRole("dialog")).toBeNull();
});

describe("a TLS refusal on Test (#588)", () => {
  const UNTRUSTED =
    "The server's certificate is not issued by an authority this computer trusts (it may be self-signed).";
  const NO_TLS = "The server, or something on the network path, refused an encrypted connection (TLS).";
  const remote: ConnectionConfig = {
    ...saved,
    host: "db.example.test",
    ssl: { ...saved.ssl, mode: "verifyFull" },
  };

  test("Connect without verifying sets Require in the draft, shows its warning and tests once more", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest)
      .mockRejectedValueOnce({ kind: "certificateUntrusted", message: UNTRUSTED })
      .mockResolvedValueOnce("16.4");
    render(<ConnectionForm connection={remote} onConnect={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: "Test" }));
    const dialog = await screen.findByRole("dialog", { name: strings.tls.certificateTitle });
    expect(within(dialog).getByText(UNTRUSTED)).toBeInTheDocument();
    // Nothing changes before the click.
    expect(sslMode()).toBe("verifyFull");
    await user.click(within(dialog).getByRole("button", { name: strings.tls.connectUnverified }));
    expect(await screen.findByText(/16\.4/)).toBeInTheDocument();
    expect(sslMode()).toBe("require");
    expect(screen.getByText(strings.ssl.unverifiedWarning)).toBeInTheDocument();
    const calls = vi.mocked(ipc.connectionTest).mock.calls;
    expect(calls).toHaveLength(2);
    expect(calls[0][0].ssl.mode).toBe("verifyFull");
    expect(calls[1][0].ssl.mode).toBe("require");
    // Test never saves: Save does.
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  test("Connect without encryption sets Disable and tests once more", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest)
      .mockRejectedValueOnce({ kind: "tlsUnavailable", message: NO_TLS })
      .mockResolvedValueOnce("8.0.40");
    render(<ConnectionForm connection={remote} onConnect={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: "Test" }));
    const dialog = await screen.findByRole("dialog", { name: strings.tls.unavailableTitle });
    await user.click(within(dialog).getByRole("button", { name: strings.tls.connectUnencrypted }));
    expect(await screen.findByText(/8\.0\.40/)).toBeInTheDocument();
    expect(sslMode()).toBe("disable");
    expect(screen.getByText(strings.ssl.cleartextWarning)).toBeInTheDocument();
    expect(vi.mocked(ipc.connectionTest).mock.calls[1][0].ssl.mode).toBe("disable");
  });

  test("Provide the CA certificate focuses CA…; Cancel and Enter change nothing", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValue({ kind: "certificateUntrusted", message: UNTRUSTED });
    render(<ConnectionForm connection={remote} onConnect={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: "Test" }));
    let dialog = await screen.findByRole("dialog", { name: strings.tls.certificateTitle });
    await user.click(within(dialog).getByRole("button", { name: strings.tls.provideCa }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: strings.ssl.browseFor(strings.ssl.caFile) })).toHaveFocus(),
    );
    expect(screen.queryByRole("dialog")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Test" }));
    dialog = await screen.findByRole("dialog", { name: strings.tls.certificateTitle });
    await user.keyboard("{Enter}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(sslMode()).toBe("verifyFull");
    expect(ipc.connectionTest).toHaveBeenCalledTimes(2);
  });
});

test("a stored MySQL connection in verify-ca mode shows verify-full", () => {
  const my: ConnectionConfig = {
    ...saved,
    kind: "mySql",
    port: 3306,
    ssl: { ...saved.ssl, mode: "verifyCa" },
  };
  render(<ConnectionForm connection={my} onConnect={vi.fn()} />);
  expect(sslMode()).toBe("verifyFull");
});

test("Copy URL copies the URL without the password", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  try {
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    await userEvent.click(screen.getByRole("button", { name: "Copy URL" }));
    expect(writeText).toHaveBeenCalledWith("postgresql://me@localhost:5432/app");
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original);
    else delete (navigator as unknown as Record<string, unknown>).clipboard;
  }
});

test("a new connection has no Copy URL button", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  expect(screen.queryByRole("button", { name: "Copy URL" })).toBeNull();
});

/** Import from URL… with `url` typed in its dialog. */
async function importUrl(url: string) {
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  await user.type(within(dialog).getByLabelText(strings.url.label), url);
  await user.click(within(dialog).getByRole("button", { name: strings.url.open }));
}

test("a URL import pre-fills the password and keeps the group suggestions, without saving", async () => {
  useConnections.setState({ items: [{ ...saved, group: "Work" }] });
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await importUrl("postgresql://me:s3cret@localhost:5432/app");
  expect((screen.getByLabelText("Password") as HTMLInputElement).value).toBe("s3cret");
  expect(document.querySelector("#cf-groups option")?.getAttribute("value")).toBe("Work");
  expect(ipc.connectionSave).not.toHaveBeenCalled();
});

describe("SQL Server (experimental, plan SQL Server step 1, #327)", () => {
  const savedMs: ConnectionConfig = {
    ...saved,
    id: "ms1",
    name: "Shop SQL Server",
    kind: "sqlServer",
    host: "db.example.com",
    port: 1433,
    user: "sa",
    database: "shop",
    ssl: { mode: "verifyFull", caFile: null, certFile: null, keyFile: null },
  };
  const driverOptions = () => [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options];
  const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;
  const headerTile = () => document.querySelector("form[data-connection-form] span[aria-hidden='true']");
  const hostError = () => screen.queryByText(strings.sqlServer.form.namedInstance);
  /** A new connection's form on SQL Server, the experimental flag on. */
  const msForm = () => {
    const view = render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "sqlServer" } });
    return view;
  };

  test("sql_server_hidden_without_flag: not in the driver list, nothing names it, and its URL is refused", async () => {
    const user = userEvent.setup();
    // Even with MongoDB offered (every build, #76) and the other experimental engines on.
    render(<ConnectionForm connection={null} redis clickhouse onConnect={vi.fn()} />);
    expect(driverOptions().map((o) => o.value)).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "clickHouse", "mongoDb", "redis"]);
    expect(document.body.textContent).not.toMatch(/sql server/i);
    await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    await user.type(within(dialog).getByLabelText(strings.url.label), "sqlserver://sa@db.example.com/shop");
    expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(within(dialog).getByRole("button", { name: strings.url.open })).toBeDisabled();
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
    expect(document.body.textContent).not.toMatch(/sql server/i);
  });

  test("without the flag a SQL Server URL pasted in Host is refused like any unknown scheme: it never enters the field", async () => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    await user.click(field("Host"));
    await user.paste("sqlserver://sa:off-s3cret@db.example.com/shop");
    expect(field("Host")).toHaveValue("localhost");
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
    expect(screen.getByRole("status").textContent).toBe(strings.url.invalid);
    expect(document.body.textContent).not.toMatch(/sql server/i);
    expect(document.body.innerHTML).not.toContain("off-s3cret");
    expect((screen.getByLabelText(strings.form.password) as HTMLInputElement).value).toBe("");
  });

  test("sql_server_shown_with_flag: port 1433, verify-full for a remote host, prefer locally, its own tile", () => {
    render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    // After the other SQL engines; the form still opens on PostgreSQL.
    expect(driverOptions().map((o) => o.value)).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "sqlServer", "mongoDb"]);
    expect(driverOptions().map((o) => o.textContent)).toContain(strings.driver.sqlServer);
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "sqlServer" } });
    expect(field("Port").value).toBe("1433");
    expect(sslModes()).toEqual(["disable", "prefer", "require", "verifyFull"]);
    expect(sslMode()).toBe("prefer"); // localhost
    fireEvent.change(field("Host"), { target: { value: "db.example.com" } });
    expect(sslMode()).toBe("verifyFull");
    expect(headerTile()).toHaveTextContent("Ms");
    expect(headerTile()?.className).toContain("bg-driver-ms");
    // Leaving SQL Server puts the other engine's port back.
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "mySql" } });
    expect(field("Port").value).toBe("3306");
  });

  test("with MongoDB offered too, SQL Server stays with the SQL engines", () => {
    render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    expect(driverOptions().map((o) => o.value)).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "sqlServer", "mongoDb"]);
  });

  test("a saved SQL Server connection keeps its driver without the flag; Copy URL writes sqlserver:// without a password", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    try {
      render(<ConnectionForm connection={savedMs} onConnect={vi.fn()} />);
      expect(screen.getByLabelText(strings.form.driver)).toHaveValue("sqlServer");
      await userEvent.click(screen.getByRole("button", { name: strings.form.copyUrl }));
      expect(writeText).toHaveBeenCalledWith("sqlserver://sa@db.example.com:1433/shop?sslmode=verify-full");
    } finally {
      if (original) Object.defineProperty(navigator, "clipboard", original);
      else delete (navigator as unknown as Record<string, unknown>).clipboard;
    }
  });

  test("the database is optional: its field says what an empty one means, and none is sent", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    msForm();
    expect(field(strings.form.database)).toHaveAttribute("placeholder", strings.sqlServer.form.databasePlaceholder);
    await user.type(field(strings.form.name), "ms");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ kind: "sqlServer", port: 1433, database: null });
    // The other engines' Database field has no such hint.
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "postgres" } });
    expect(field(strings.form.database)).not.toHaveAttribute("placeholder");
  });

  test("named_instance_host_is_refused_with_hint: the error sits under Host and holds Test, Save and Connect", async () => {
    const user = userEvent.setup();
    const onConnect = vi.fn();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    render(<ConnectionForm connection={null} sqlserver onConnect={onConnect} />);
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "sqlServer" } });
    await user.type(field(strings.form.name), "express");
    expect(hostError()).toBeNull();
    expect(field("Host")).not.toHaveAttribute("aria-invalid");
    fireEvent.change(field("Host"), { target: { value: "srv\\SQLEXPRESS" } });
    // Under the field it is about, announced, and tied to it.
    const error = screen.getByRole("alert");
    expect(error).toHaveTextContent(strings.sqlServer.form.namedInstance);
    expect(error.closest("[data-form-row]")?.previousElementSibling).toBe(field("Host").closest("[data-form-row]"));
    expect(field("Host")).toHaveAttribute("aria-invalid", "true");
    expect(field("Host")).toHaveAttribute("aria-describedby", error.id);
    // It says what to do, and never repeats what was typed.
    expect(strings.sqlServer.form.namedInstance).toMatch(/port/i);
    expect(error.textContent).not.toContain("SQLEXPRESS");
    // Each button sends the focus back to the field in error instead of acting.
    for (const name of [strings.form.test, strings.form.save, strings.form.connect]) {
      await user.click(screen.getByRole("button", { name }));
      expect(field("Host")).toHaveFocus();
      expect(screen.queryByRole("status")).toBeNull();
    }
    // The instance name went nowhere.
    expect(ipc.connectionTest).not.toHaveBeenCalled();
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(onConnect).not.toHaveBeenCalled();
    // The instance's port instead: the error goes and Save goes through.
    fireEvent.change(field("Host"), { target: { value: "srv" } });
    fireEvent.change(field("Port"), { target: { value: "50123" } });
    expect(hostError()).toBeNull();
    expect(field("Host")).not.toHaveAttribute("aria-invalid");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ kind: "sqlServer", host: "srv", port: 50123 });
  });

  test("a backslash in the host of another engine is not this form's to refuse", () => {
    render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    fireEvent.change(field("Host"), { target: { value: "srv\\SQLEXPRESS" } });
    expect(hostError()).toBeNull();
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "sqlServer" } });
    expect(hostError()).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "mySql" } });
    expect(hostError()).toBeNull();
  });

  test("sql_server_ssl_section_has_no_client_certificate: CA… only, and a certificate picked before is dropped", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
    const withCert = { ...saved, ssl: { mode: "verifyFull" as const, caFile: "/ca.pem", certFile: "/c.pem", keyFile: "/k.pem" } };
    render(<ConnectionForm connection={withCert} sqlserver onConnect={vi.fn()} />);
    expect(screen.getByRole("button", { name: "Browse for Client certificate" })).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "sqlServer" } });
    expect(screen.getByRole("button", { name: "Browse for CA certificate" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Browse for Client certificate" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Browse for Client key" })).toBeNull();
    expect(screen.getByLabelText(strings.ssl.caFile)).toHaveValue("/ca.pem");
    expect(screen.queryByLabelText(strings.ssl.certFile)).toBeNull();
    expect(screen.queryByLabelText(strings.ssl.keyFile)).toBeNull();
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0].ssl).toEqual({ mode: "verifyFull", caFile: "/ca.pem", certFile: null, keyFile: null });
  });

  test("trusting the server's certificate is a choice, never a default, and is warned about", () => {
    msForm();
    const unverified = () => screen.queryByText(strings.ssl.unverifiedWarning);
    const cleartext = () => screen.queryByText(strings.ssl.cleartextWarning);
    fireEvent.change(field("Host"), { target: { value: "db.example.com" } });
    // A remote host starts verified: encrypted, certificate and host name checked.
    expect(sslMode()).toBe("verifyFull");
    expect(unverified()).toBeNull();
    expect(cleartext()).toBeNull();
    // Require = encrypt and trust whatever certificate the server shows.
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
    expect(unverified()).toBeInTheDocument();
    expect(unverified()).toHaveAttribute("role", "note");
    for (const mode of ["prefer", "disable"]) {
      fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: mode } });
      expect(cleartext()).toBeInTheDocument();
      expect(unverified()).toBeNull();
    }
    // The choice is the user's: another host does not bring verification back, nor hide the warning.
    fireEvent.change(field("Host"), { target: { value: "db2.example.com" } });
    expect(sslMode()).toBe("disable");
    expect(cleartext()).toBeInTheDocument();
  });

  test("through an SSH tunnel verify-full stays offered and checks the host as typed", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    msForm();
    await user.type(field(strings.form.name), "tunnelled");
    fireEvent.change(field("Host"), { target: { value: "mssql.internal" } });
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    await user.type(screen.getByLabelText("SSH host"), "bastion");
    expect(sslMode()).toBe("prefer");
    const verifyFull = [...(screen.getByLabelText("SSL mode") as HTMLSelectElement).options].find(
      (o) => o.value === "verifyFull",
    );
    expect(verifyFull?.disabled).toBe(false);
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "verifyFull" } });
    expect(sslMode()).toBe("verifyFull");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    // The name the certificate is checked against is the server's, not the tunnel's end.
    expect(lastSaved()[0]).toMatchObject({ host: "mssql.internal", port: 1433, ssl: { mode: "verifyFull" } });
    expect(lastSaved()[0].ssh?.host).toBe("bastion");
  });

  test("SQL login only: no authentication mode to choose, no stub of one", () => {
    msForm();
    expect(screen.queryByLabelText(/authentication/i)).toBeNull();
    expect(document.body.textContent).not.toMatch(/windows|entra|kerberos|ntlm|active directory|integrated/i);
    const storage = [...(screen.getByLabelText(strings.form.passwordMode) as HTMLSelectElement).options];
    expect(storage.map((o) => o.value)).toEqual(["keyring", "ask", "none"]);
    expect(screen.getByLabelText(strings.form.user)).toBeInTheDocument();
    expect(screen.getByLabelText(strings.form.password)).toBeInTheDocument();
  });

  test("the password goes to the keyring call only: not in the markup, not in the saved settings", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    msForm();
    await user.type(field(strings.form.name), "ms");
    const password = field(strings.form.password);
    expect(password).toHaveAttribute("data-secret");
    await user.type(password, "Sa-s3cret!");
    expect(password.value).toBe("Sa-s3cret!");
    expect(password.hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain("Sa-s3cret!");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(JSON.stringify(lastSaved()[0])).not.toContain("Sa-s3cret!");
    expect(lastSaved()[1]).toBe("Sa-s3cret!");
    await waitFor(() => expect(password.value).toBe(""));
    expect(document.body.innerHTML).not.toContain("Sa-s3cret!");
  });

  test("a failed Test shows the backend's message and nothing of the typed password", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValue({ kind: "auth", message: "Login failed for user 'sa'" });
    msForm();
    await user.type(field(strings.form.password), "Sa-s3cret!");
    await user.click(screen.getByRole("button", { name: strings.form.test }));
    // A refused login asks again with the server's words (#597); Cancel leaves them in the form.
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    expect(within(prompt).getByText("Login failed for user 'sa'")).toBeInTheDocument();
    await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.cancel }));
    expect(await screen.findByRole("status")).toHaveTextContent("Login failed for user 'sa'");
    expect(document.body.textContent).not.toContain("Sa-s3cret!");
    expect(document.body.innerHTML).not.toContain("Sa-s3cret!");
  });

  test("Import from URL… takes sqlserver:// and mssql:// with the flag: the password goes to its field only", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    await importUrl("mssql://sa:url-s3cret@db.example.com/shop");
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("sqlServer");
    expect(field("Host")).toHaveValue("db.example.com");
    expect(field("Port").value).toBe("1433");
    expect(field(strings.form.user)).toHaveValue("sa");
    expect(field(strings.form.database)).toHaveValue("shop");
    expect(sslMode()).toBe("verifyFull");
    const password = field(strings.form.password);
    expect(password.value).toBe("url-s3cret");
    expect(password.hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain("url-s3cret");
    // No other field shows it.
    const others = [...document.querySelectorAll("input, select, textarea")].filter((el) => el !== password);
    for (const el of others) expect((el as HTMLInputElement).value).not.toContain("url-s3cret");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(JSON.stringify(lastSaved()[0])).not.toContain("url-s3cret");
    expect(lastSaved()[1]).toBe("url-s3cret");
  });

  test("a SQL Server URL that cannot be read says so without any part of it", async () => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    // A named instance is not a host a URL can carry.
    await user.click(within(dialog).getByLabelText(strings.url.label));
    await user.paste("sqlserver://sa:bad-s3cret@srv\\SQLEXPRESS/shop");
    const alert = within(dialog).getByRole("alert");
    expect(alert.textContent).toBe(strings.url.invalid);
    expect(within(dialog).getByRole("button", { name: strings.url.open })).toBeDisabled();
    expect(document.body.textContent).not.toContain("bad-s3cret");
    expect(document.body.innerHTML).not.toContain("bad-s3cret");
  });

  test("a SQL Server URL pasted or dropped in Host is imported, never shown: its password goes to Password", async () => {
    const user = userEvent.setup();
    msForm();
    await user.click(field("Host"));
    await user.paste("  sqlserver://sa:paste-s3cret@db.example.com:1444/shop?sslmode=require");
    expect(field("Host")).toHaveValue("db.example.com");
    expect(field("Port").value).toBe("1444");
    expect(field(strings.form.user)).toHaveValue("sa");
    expect(field(strings.form.database)).toHaveValue("shop");
    expect(sslMode()).toBe("require");
    const password = field(strings.form.password);
    expect(password.value).toBe("paste-s3cret");
    expect(password.hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain("paste-s3cret");
    // Dropped text is taken the same way.
    const drop = { getData: () => "mssql://reader:drop-s3cret@db2.example.com/crm" };
    fireEvent.drop(field("Host"), { dataTransfer: drop });
    expect(field("Host")).toHaveValue("db2.example.com");
    expect(field(strings.form.user)).toHaveValue("reader");
    expect(field(strings.form.password).value).toBe("drop-s3cret");
    expect(document.body.innerHTML).not.toContain("drop-s3cret");
    // Any other pasted text is the host, as typed.
    await user.clear(field("Host"));
    await user.paste("db3.example.com");
    expect(field("Host")).toHaveValue("db3.example.com");
  });

  test("a pasted SQL Server URL that cannot be read changes nothing and shows no part of itself", async () => {
    const user = userEvent.setup();
    msForm();
    fireEvent.change(field("Host"), { target: { value: "db.example.com" } });
    await user.click(field("Host"));
    await user.paste("sqlserver://sa:bad-s3cret@srv\\SQLEXPRESS/shop");
    expect(field("Host")).toHaveValue("db.example.com");
    expect(field(strings.form.password).value).toBe("");
    expect(screen.getByRole("status").textContent).toBe(strings.url.invalid);
    expect(document.body.textContent).not.toContain("bad-s3cret");
    expect(document.body.innerHTML).not.toContain("bad-s3cret");
  });

  test("a URL pasted in Host is imported whatever the driver: SQL Server's from a PostgreSQL form, PostgreSQL's too", async () => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
    await user.click(field("Host"));
    await user.paste("sqlserver://sa:cross-s3cret@db.example.com,1444/shop");
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("sqlServer");
    expect(field("Host")).toHaveValue("db.example.com");
    expect(field("Port").value).toBe("1444");
    expect(field(strings.form.password).value).toBe("cross-s3cret");
    expect(document.body.innerHTML).not.toContain("cross-s3cret");
    // And back: a PostgreSQL URL pasted in the SQL Server form's Host.
    await user.click(field("Host"));
    await user.paste("postgresql://me:pg-s3cret@pg.example.com:5433/app");
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
    expect(field("Host")).toHaveValue("pg.example.com");
    expect(field("Port").value).toBe("5433");
    expect(field(strings.form.password).value).toBe("pg-s3cret");
    expect(document.body.innerHTML).not.toContain("pg-s3cret");
    // A scheme that is no database's never enters the field either.
    await user.click(field("Host"));
    await user.paste("https://user:web-s3cret@example.com/x");
    expect(field("Host")).toHaveValue("pg.example.com");
    expect(screen.getByRole("status").textContent).toBe(strings.url.invalid);
    expect(document.body.innerHTML).not.toContain("web-s3cret");
  });

  test.each([
    ["a sqlserver:// URL", "sqlserver://sa:typed-s3cret@db.example.com"],
    ["a mssql:// URL", "mssql://sa:typed-s3cret@db.example.com"],
    ["user:password@host", "sa:typed-s3cret@db.example.com"],
  ])("%s typed in Host is held: never saved, never tested, its password in no message nor in the markup", async (_what, typed) => {
    const user = userEvent.setup();
    const onConnect = vi.fn();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    vi.mocked(ipc.connectionTest).mockResolvedValue("16.0");
    render(<ConnectionForm connection={null} sqlserver onConnect={onConnect} />);
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "sqlServer" } });
    await user.type(field(strings.form.name), "typed");
    // Typed a character at a time: a paste would be taken as an import.
    await user.clear(field("Host"));
    await user.type(field("Host"), typed);
    expect(field("Host")).toHaveValue(typed);
    expect(field("Host").hasAttribute("value")).toBe(false);
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toBe(strings.form.hostOnly);
    expect(field("Host")).toHaveAttribute("aria-invalid", "true");
    expect(field("Host")).toHaveAttribute("aria-describedby", alert.id);
    for (const name of [strings.form.test, strings.form.save, strings.form.connect]) {
      await user.click(screen.getByRole("button", { name }));
      expect(field("Host")).toHaveFocus();
    }
    expect(ipc.connectionTest).not.toHaveBeenCalled();
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(onConnect).not.toHaveBeenCalled();
    expect(document.body.textContent).not.toContain("typed-s3cret");
    expect(document.body.innerHTML).not.toContain("typed-s3cret");
    // Corrected, the connection saves, and nothing of the password went with it.
    await user.clear(field("Host"));
    await user.type(field("Host"), "db.example.com");
    expect(screen.queryByRole("alert")).toBeNull();
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(JSON.stringify(lastSaved())).not.toContain("typed-s3cret");
    expect(lastSaved()[0]).toMatchObject({ kind: "sqlServer", host: "db.example.com" });
  });

  test("the Host field keeps its text out of the markup for every engine", async () => {
    const user = userEvent.setup();
    const { container } = render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    expect(field("Host")).toHaveValue("localhost");
    expect(field("Host")).toHaveAttribute("type", "text");
    await user.clear(field("Host"));
    await user.type(field("Host"), "me:pg-typed@db.example.com");
    expect(field("Host")).toHaveValue("me:pg-typed@db.example.com");
    expect(field("Host").hasAttribute("value")).toBe(false);
    expect(container.innerHTML).not.toContain("pg-typed");
  });

  test("server,port typed in Host becomes Host and Port on leaving the field", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    msForm();
    await user.type(field(strings.form.name), "comma");
    await user.clear(field("Host"));
    await user.type(field("Host"), "db.example.com,1444");
    // While typing: no error, nothing moved yet.
    expect(screen.queryByRole("alert")).toBeNull();
    expect(field("Port").value).toBe("1433");
    await user.tab();
    expect(field("Host")).toHaveValue("db.example.com");
    expect(field("Port").value).toBe("1444");
    expect(sslMode()).toBe("verifyFull");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ host: "db.example.com", port: 1444 });
  });

  test("server,port is never sent as the host, even when the field was not left", async () => {
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    msForm();
    fireEvent.change(field(strings.form.name), { target: { value: "comma" } });
    fireEvent.change(field("Host"), { target: { value: " db.example.com,1444 " } });
    fireEvent.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ host: "db.example.com", port: 1444 });
  });

  test.each([
    ["a comma without a port", "db.example.com,abc", () => strings.sqlServer.form.commaPort],
    ["a comma and port 0", "db.example.com,0", () => strings.sqlServer.form.commaPort],
    ["a protocol prefix", "tcp:db.example.com", () => strings.sqlServer.form.protocolPrefix],
    ["(local)", "(local)", () => strings.sqlServer.form.localAlias],
    ["a dot", ".", () => strings.sqlServer.form.localAlias],
  ])("%s in Host is refused with what to enter instead, and holds Test, Save and Connect", async (_what, host, message) => {
    const user = userEvent.setup();
    const onConnect = vi.fn();
    msForm();
    await user.type(field(strings.form.name), "syntax");
    await user.clear(field("Host"));
    await user.type(field("Host"), host);
    await user.tab();
    expect(field("Host")).toHaveValue(host);
    expect(screen.getByRole("alert").textContent).toBe(message());
    expect(field("Host")).toHaveAttribute("aria-invalid", "true");
    for (const name of [strings.form.test, strings.form.save, strings.form.connect]) {
      await user.click(screen.getByRole("button", { name }));
      expect(field("Host")).toHaveFocus();
    }
    expect(ipc.connectionTest).not.toHaveBeenCalled();
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(onConnect).not.toHaveBeenCalled();
  });

  test("a URL's password under Ask each time: storage goes to the keyring with the password, and the form says so", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    msForm();
    await user.type(field(strings.form.name), "ask");
    await user.selectOptions(screen.getByLabelText(strings.form.passwordMode), "ask");
    expect(screen.queryByLabelText(strings.form.password, { selector: "input" })).toBeNull();
    await user.click(field("Host"));
    await user.paste("sqlserver://sa:ask-s3cret@db.example.com/shop");
    expect(field("Host")).toHaveValue("db.example.com");
    expect(screen.getByLabelText(strings.form.passwordMode)).toHaveValue("keyring");
    expect(screen.getByRole("status").textContent).toBe(strings.url.passwordToKeyring);
    const password = screen.getByLabelText(strings.form.password, { selector: "input" }) as HTMLInputElement;
    expect(password.value).toBe("ask-s3cret");
    expect(document.body.innerHTML).not.toContain("ask-s3cret");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0].passwordMode).toBe("keyring");
    expect(JSON.stringify(lastSaved()[0])).not.toContain("ask-s3cret");
    expect(lastSaved()[1]).toBe("ask-s3cret");
  });

  test("Import from URL… follows the same storage rule; a URL without a password leaves Ask each time alone", async () => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={null} sqlserver onConnect={vi.fn()} />);
    await user.selectOptions(screen.getByLabelText(strings.form.passwordMode), "ask");
    await importUrl("sqlserver://sa@db.example.com/shop");
    expect(screen.getByLabelText(strings.form.passwordMode)).toHaveValue("ask");
    expect(screen.queryByRole("status")).toBeNull();
    await importUrl("postgresql://me:dlg-s3cret@db.example.com/app");
    expect(screen.getByLabelText(strings.form.passwordMode)).toHaveValue("keyring");
    expect(screen.getByRole("status").textContent).toBe(strings.url.passwordToKeyring);
    expect((screen.getByLabelText(strings.form.password, { selector: "input" }) as HTMLInputElement).value).toBe("dlg-s3cret");
    expect(document.body.innerHTML).not.toContain("dlg-s3cret");
  });
});

test("the URL dialog opens masked again after Show URL and Cancel (#28)", async () => {
  const user = userEvent.setup();
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  let dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  await user.type(within(dialog).getByLabelText(strings.url.label), "postgresql://me:s3cret@localhost/app");
  await user.click(within(dialog).getByRole("button", { name: strings.url.show }));
  expect(within(dialog).getByLabelText(strings.url.label)).toHaveAttribute("type", "text");
  await user.click(within(dialog).getByRole("button", { name: strings.url.cancel }));
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  const field = within(dialog).getByLabelText(strings.url.label) as HTMLInputElement;
  expect(field).toHaveAttribute("type", "password");
  expect(field.value).toBe("");
  expect(within(dialog).getByRole("button", { name: strings.url.show })).toHaveAttribute("aria-pressed", "false");
});

describe("typed secrets stay out of the markup (#372)", () => {
  test("the password: typed, saved, then emptied under its stored placeholder", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockResolvedValue(saved);
    const { container } = render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    const field = screen.getByLabelText("Password") as HTMLInputElement;
    await user.type(field, "hunter2");
    expect(field.value).toBe("hunter2");
    expect(container.innerHTML).not.toContain("hunter2");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(field.value).toBe(""));
    expect(lastSaved()[1]).toBe("hunter2");
    expect(field).toHaveAttribute("placeholder", strings.form.passwordStored);
  });

  test("the password a URL import pre-fills", async () => {
    const { container } = render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    await importUrl("postgresql://me:s3cret@localhost:5432/app");
    expect((screen.getByLabelText("Password") as HTMLInputElement).value).toBe("s3cret");
    expect(container.innerHTML).not.toContain("s3cret");
  });

  test("the SSH password and the key passphrase; a new authentication empties the field", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
    const ssh = { host: "bastion", port: null, user: null, auth: "password", keyFile: null, secretMode: "keyring" } as const;
    const { container } = render(<ConnectionForm connection={{ ...saved, ssh }} onConnect={vi.fn()} />);
    await user.type(screen.getByLabelText("SSH password"), "tunnel-pass");
    expect(container.innerHTML).not.toContain("tunnel-pass");
    await user.selectOptions(screen.getByLabelText("SSH authentication"), "key");
    const passphrase = screen.getByLabelText("Passphrase") as HTMLInputElement;
    expect(passphrase.value).toBe("");
    await user.type(passphrase, "key-phrase");
    expect(container.innerHTML).not.toContain("key-phrase");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[2]).toBe("key-phrase");
  });
});

test("a URL without sslmode follows the host default", async () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await importUrl("postgresql://me@localhost:5432/app");
  expect(sslMode()).toBe("prefer");
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "db.example.com" } });
  expect(sslMode()).toBe("verifyFull");
});

test("an explicit sslmode survives a host change", async () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await importUrl("postgresql://me@localhost:5432/app?sslmode=prefer");
  expect(sslMode()).toBe("prefer");
  fireEvent.change(screen.getByLabelText("Host"), { target: { value: "db.example.com" } });
  expect(sslMode()).toBe("prefer");
});

test("onDirtyChange: an edit, a typed password or a URL import make the form dirty; Save cleans it", async () => {
  const user = userEvent.setup();
  const onDirty = vi.fn();
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
  const { unmount } = render(<ConnectionForm connection={saved} onConnect={vi.fn()} onDirtyChange={onDirty} />);
  expect(onDirty).toHaveBeenLastCalledWith(false);
  await user.type(screen.getByLabelText("Name"), "!");
  expect(onDirty).toHaveBeenLastCalledWith(true);
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(onDirty).toHaveBeenLastCalledWith(false));
  await user.type(screen.getByLabelText("Password"), "pw");
  expect(onDirty).toHaveBeenLastCalledWith(true);
  await user.clear(screen.getByLabelText("Password"));
  expect(onDirty).toHaveBeenLastCalledWith(false);
  // Picking the Default safe mode again, or a field put back, is no edit.
  await user.selectOptions(screen.getByLabelText(strings.safety.sectionLabel), "off");
  expect(onDirty).toHaveBeenLastCalledWith(true);
  await user.selectOptions(screen.getByLabelText(strings.safety.sectionLabel), "");
  expect(onDirty).toHaveBeenLastCalledWith(false);
  unmount();
  render(<ConnectionForm connection={null} onConnect={vi.fn()} onDirtyChange={onDirty} />);
  expect(onDirty).toHaveBeenLastCalledWith(false);
  await importUrl("postgresql://me@localhost:5432/app");
  expect(onDirty).toHaveBeenLastCalledWith(true);
});

test("Delete asks first: Cancel keeps the connection, Delete removes it", async () => {
  const user = userEvent.setup();
  const onDeleted = vi.fn();
  vi.mocked(ipc.connectionDelete).mockResolvedValue(undefined);
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} onDeleted={onDeleted} />);
  const del = screen.getByRole("button", { name: strings.form.delete });
  // Red, without text-icon (a later rule in the CSS, it would win, #129).
  expect(del).toHaveClass("text-danger-text");
  expect(del).not.toHaveClass("text-icon");
  await user.click(del);
  const dialog = screen.getByRole("dialog", { name: strings.connections.deleteTitle("Local PG") });
  expect(within(dialog).getByText(strings.connections.deleteMessage)).toBeInTheDocument();
  await user.click(within(dialog).getByRole("button", { name: strings.connections.deleteCancel }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.connectionDelete).not.toHaveBeenCalled();
  expect(del).toHaveFocus();
  await user.click(del);
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: strings.connections.deleteOk }));
  await waitFor(() => expect(onDeleted).toHaveBeenCalledWith("abc"));
  expect(ipc.connectionDelete).toHaveBeenCalledWith("abc");
});

test("on open the focus goes to Name for a saved connection, to Driver for a new one", () => {
  const { unmount } = render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  expect(screen.getByLabelText("Name")).toHaveFocus();
  unmount();
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  expect(screen.getByLabelText("Driver")).toHaveFocus();
});

test("the Over SSH box's short labels focus their fields", async () => {
  const user = userEvent.setup();
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  const box = screen.getByRole("group", { name: strings.ssh.box });
  await user.click(within(box).getByText(strings.ssh.authShort, { selector: "label" }));
  expect(within(box).getByLabelText("SSH authentication")).toHaveFocus();
  await user.click(within(box).getByText(strings.form.port, { selector: "label" }));
  expect(within(box).getByLabelText("SSH port")).toHaveFocus();
  await user.click(within(box).getByText(strings.form.password, { selector: "label" }));
  expect(within(box).getByLabelText("SSH password")).toHaveFocus();
});

describe("safe mode selector", () => {
  const modeSelect = () => screen.getByLabelText(strings.safety.sectionLabel) as HTMLSelectElement;
  const defaultLabel = () => modeSelect().options[0].textContent;

  test("the Default option names the effective mode of the selected tag", async () => {
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    expect(modeSelect().value).toBe("");
    expect(defaultLabel()).toBe("Default (by tag): Off");
    await userEvent.selectOptions(screen.getByLabelText(strings.form.env), "prod");
    expect(defaultLabel()).toBe("Default (by tag): Confirm writes");
    await userEvent.selectOptions(screen.getByLabelText(strings.form.env), "staging");
    expect(defaultLabel()).toBe("Default (by tag): Off");
    expect([...modeSelect().options].map((o) => o.textContent).slice(1)).toEqual([
      "Off",
      "Confirm writes",
      "Confirm all queries",
    ]);
  });

  test("the chosen mode is saved; Default saves null", async () => {
    vi.mocked(ipc.connectionSave).mockResolvedValue(saved);
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    await userEvent.selectOptions(modeSelect(), "confirmAll");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(vi.mocked(ipc.connectionSave).mock.calls[0][0].safeMode).toBe("confirmAll");
    await userEvent.selectOptions(modeSelect(), "");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(2));
    expect(vi.mocked(ipc.connectionSave).mock.calls[1][0].safeMode).toBeNull();
  });

  test("editing another field keeps the stored safe mode", async () => {
    vi.mocked(ipc.connectionSave).mockResolvedValue(saved);
    render(<ConnectionForm connection={{ ...saved, safeMode: "confirmWrites" }} onConnect={vi.fn()} />);
    expect(modeSelect().value).toBe("confirmWrites");
    await userEvent.clear(screen.getByLabelText("Name"));
    await userEvent.type(screen.getByLabelText("Name"), "Renamed");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(vi.mocked(ipc.connectionSave).mock.calls[0][0]).toMatchObject({
      name: "Renamed",
      safeMode: "confirmWrites",
    });
  });
});

/** Tailwind spacing class → px (1 unit = 4 px); null when `cls` has no such class. */
function spacing(cls: string, prefix: string): number | null {
  const m = new RegExp(`(?:^|\\s)${prefix}-(\\d+(?:\\.\\d+)?)(?:\\s|$)`).exec(cls);
  return m ? Number(m[1]) * 4 : null;
}

/**
 * The form's height at 100 %, from its classes (jsdom has no layout): each part of the
 * form has a fixed height class (`h-*`), the parts are `gap-*` apart, the form has a
 * `py-*` padding. A part without a fixed height fails the test, so a line that could wrap
 * cannot slip in unnoticed.
 */
function formHeight(form: HTMLElement): number {
  const parts = [...form.children] as HTMLElement[];
  const heights = parts.map((p) => {
    const h = spacing(p.className, "h");
    expect(h, `fixed height of ${p.outerHTML.slice(0, 80)}`).not.toBeNull();
    return h as number;
  });
  const gap = spacing(form.className, "gap") ?? 0;
  const pad = (spacing(form.className, "py") ?? 0) * 2;
  return pad + heights.reduce((a, b) => a + b, 0) + gap * (parts.length - 1);
}

const formOf = () => document.querySelector("form[data-connection-form]") as HTMLElement;

test("form_fits_without_scroll: PostgreSQL and MySQL without SSH fit a 900 px window at 100 %", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const form = formOf();
  // Spec §5.2: 620 px wide, 104 px label column, 28 px fields.
  expect(form.className).toContain("w-[620px]");
  expect(form.querySelector("[data-form-row]")?.className).toContain("grid-cols-[104px_minmax(0,1fr)]");
  // 900 px window minus the 52 px toolbar.
  const room = 900 - 52;
  expect(formHeight(form)).toBeLessThanOrEqual(room);
  fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mySql" } });
  const closed = formHeight(formOf());
  expect(closed).toBeLessThanOrEqual(room);
  // With the tunnel open (password auth) it still fits: the closed box (h-9) becomes its
  // lines of 28 px, 8 px apart, plus its 6 px padding and 1 px border on each side.
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  const box = screen.getByRole("group", { name: strings.ssh.box });
  const lines = box.children.length;
  expect(box.className).toMatch(/\bgap-2\b.*\bpy-1\.5\b/);
  expect(closed - 36 + lines * 28 + (lines - 1) * 8 + 2 * 6 + 2).toBeLessThanOrEqual(room);
});

/** The width utilities of an element's classes (`w-40`, `w-full`; not `min-w-0`, `max-w-full`). */
const widths = (el: Element) => (el.getAttribute("class") ?? "").split(/\s+/).filter((c) => c.startsWith("w-"));

test("field_widths_do_not_clash: a fixed-width field beside another keeps its width (#589)", () => {
  // Tailwind 4 writes `.w-full` after `.w-24`/`.w-40`/`.w-44`/`.w-56` in the stylesheet: in one
  // class list `w-full` wins whatever the order, and the shrinkable field beside it (Name,
  // Host, Password…) was squeezed to its 18 px of padding. jsdom has no layout: the classes
  // are the guard, the proof is a Chromium run (issue #589).
  const clashes = () =>
    [...formOf().querySelectorAll("[class]")]
      .filter((el) => widths(el).length > 1)
      .map((el) => `${el.id || el.getAttribute("aria-label") || el.tagName}: ${widths(el).join(" + ")}`);
  const seen: string[] = [];
  const fixed = () => {
    for (const el of formOf().querySelectorAll("[class]")) if (widths(el).some((w) => w !== "w-full")) seen.push(el.id);
  };

  // PostgreSQL with the tunnel open (SSH port, SSH password storage).
  const pg = render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  fireEvent.click(screen.getByLabelText(strings.ssh.enable));
  expect(clashes()).toEqual([]);
  const byId = (id: string) => document.getElementById(id) as HTMLElement;
  expect(widths(byId("cf-name"))).toEqual(["w-full"]);
  expect(widths(byId("cf-group"))).toEqual(["w-40"]);
  expect(widths(byId("cf-host"))).toEqual(["w-full"]);
  expect(widths(byId("cf-port"))).toEqual(["w-24"]);
  expect(widths(byId("cf-password"))).toEqual(["w-full"]);
  expect(widths(byId("cf-password-mode"))).toEqual(["w-44"]);
  fixed();
  pg.unmount();

  // MongoDB with an option line, Redis with its separator.
  const mongo = render(
    <ConnectionForm
      connection={{
        ...saved,
        kind: "mongoDb",
        mongo: {
          srv: false,
          extraHosts: [],
          authSource: "admin",
          authMechanism: "default",
          replicaSet: null,
          options: [["readPreference", "secondary"]],
        },
      }}
      onConnect={vi.fn()}
    />,
  );
  expect(clashes()).toEqual([]);
  fixed();
  mongo.unmount();
  render(<ConnectionForm connection={{ ...saved, kind: "redis", redis: { separator: ":" } }} onConnect={vi.fn()} />);
  expect(clashes()).toEqual([]);
  fixed();

  // Every fixed-width field of the forms was looked at (the Mongo option name has no id).
  for (const id of [
    "cf-group",
    "cf-tag",
    "cf-port",
    "cf-password-mode",
    "cf-ssh-port",
    "cf-ssh-secret-mode",
    "cf-mongo-mechanism",
    "cf-redis-separator",
  ])
    expect(seen).toContain(id);
  expect(seen).toContain("");
});

test("form_fields_in_mockup_order", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const order = [
    screen.getByLabelText("Driver"),
    screen.getByLabelText("Name"),
    screen.getByLabelText(strings.form.group),
    screen.getByRole("radiogroup", { name: strings.form.color }),
    screen.getByLabelText(strings.form.env),
    screen.getByLabelText(strings.safety.sectionLabel),
    screen.getByLabelText("Host"),
    screen.getByLabelText("Port"),
    screen.getByLabelText("User"),
    screen.getByLabelText("Password"),
    screen.getByLabelText("Password storage"),
    screen.getByLabelText("Database"),
    screen.getByLabelText("SSL mode"),
    screen.getByRole("button", { name: "Browse for CA certificate" }),
    screen.getByRole("button", { name: "Browse for Client certificate" }),
    screen.getByRole("button", { name: "Browse for Client key" }),
    screen.getByLabelText(strings.ssh.enable),
    screen.getByRole("button", { name: strings.form.importUrl }),
    screen.getByRole("button", { name: "Test" }),
    screen.getByRole("button", { name: "Save" }),
    screen.getByRole("button", { name: "Connect" }),
  ];
  for (let i = 1; i < order.length; i++) {
    const follows = order[i - 1].compareDocumentPosition(order[i]) & Node.DOCUMENT_POSITION_FOLLOWING;
    expect(follows, `${i}`).toBeTruthy();
  }
  // Two fields on a line: Host and Port, Password and its storage, the colours and the tag.
  const line = (el: HTMLElement) => el.closest("[data-form-row]");
  expect(line(screen.getByLabelText("Port"))).toBe(line(screen.getByLabelText("Host")));
  expect(line(screen.getByLabelText("Password storage"))).toBe(line(screen.getByLabelText("Password")));
  expect(line(screen.getByLabelText(strings.form.env))).toBe(
    line(screen.getByRole("radiogroup", { name: strings.form.color })),
  );
});

test("color_swatches_select: six swatch radios replace the picker, the choice is saved", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  const group = screen.getByRole("radiogroup", { name: strings.form.color });
  const radios = within(group).getAllByRole("radio");
  expect(radios).toHaveLength(6);
  expect(within(group).getByRole("radio", { name: strings.form.colorLabel(1) })).toBeChecked();
  // Each swatch shows its colour in the shade that stands out (tokens.test.ts).
  expect(group.querySelectorAll('[class*="bg-swatch-"][class*="-icon"]')).toHaveLength(6);
  await user.click(within(group).getByRole("radio", { name: strings.form.colorLabel(3) }));
  expect(within(group).getByRole("radio", { name: strings.form.colorLabel(3) })).toBeChecked();
  expect(within(group).getByRole("radio", { name: strings.form.colorLabel(1) })).not.toBeChecked();
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
  expect(lastSaved()[0].color).toBe("swatch-3");
});

test("ssh_box_toggles: the Over SSH box opens and closes the tunnel's lines", () => {
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  const box = screen.getByRole("group", { name: strings.ssh.box });
  const toggle = within(box).getByLabelText(strings.ssh.enable);
  expect(toggle).not.toBeChecked();
  expect(within(box).queryByLabelText("SSH host")).toBeNull();
  fireEvent.click(toggle);
  for (const name of ["SSH host", "SSH port", "SSH user", "SSH authentication", "SSH password", "Secret storage"]) {
    expect(within(box).getByLabelText(name), name).toBeInTheDocument();
  }
  // The box's lines keep the form's label column, less its border and padding.
  expect(within(box).getByLabelText("SSH user").closest("div")?.className).toContain("grid-cols-[calc(104px-0.5rem-1px)");
  fireEvent.click(toggle);
  expect(within(box).queryByLabelText("SSH host")).toBeNull();
});

test("Import from URL… fills the form; a new connection is named after its database", async () => {
  const user = userEvent.setup();
  render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  await user.type(within(dialog).getByLabelText(strings.url.label), "mysql://root:pw@db.example.com:3307/shop");
  await user.click(within(dialog).getByRole("button", { name: strings.url.open }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.getByLabelText("Driver")).toHaveValue("mySql");
  expect(screen.getByLabelText("Host")).toHaveValue("db.example.com");
  expect(screen.getByLabelText("Port")).toHaveValue(3307);
  expect(screen.getByLabelText("User")).toHaveValue("root");
  expect(screen.getByLabelText("Database")).toHaveValue("shop");
  expect(screen.getByLabelText("Name")).toHaveValue("shop");
  // The URL's password is typed in the form, saved only with the connection.
  expect(screen.getByLabelText("Password")).toHaveValue("pw");
  expect(ipc.connectionSave).not.toHaveBeenCalled();
});

test("the header's back button returns to the list", async () => {
  const onClose = vi.fn();
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
  await userEvent.click(screen.getByRole("button", { name: strings.connections.back }));
  expect(onClose).toHaveBeenCalled();
});

describe("the form follows its connection's changes in the store (#88)", () => {
  const safeSelect = () => screen.getByLabelText(strings.safety.sectionLabel) as HTMLSelectElement;
  const storeSafeMode = (safeMode: ConnectionConfig["safeMode"]) =>
    act(() => useConnections.setState({ items: [{ ...saved, safeMode }] }));

  test("a clean form takes the stored settings and stays clean", () => {
    const onDirty = vi.fn();
    useConnections.setState({ items: [saved] });
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onDirtyChange={onDirty} />);
    storeSafeMode("confirmAll");
    expect(safeSelect().value).toBe("confirmAll");
    expect(onDirty).toHaveBeenLastCalledWith(false);
  });

  test("an edited form keeps its edits over the new stored settings; Save keeps both", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
    useConnections.setState({ items: [saved] });
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    await user.type(screen.getByLabelText("Name"), " 2");
    // The toolbar's safe mode menu saves the connection while the form waits behind a workspace.
    storeSafeMode("confirmAll");
    expect(safeSelect().value).toBe("confirmAll");
    expect(screen.getByLabelText("Name")).toHaveValue("Local PG 2");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ name: "Local PG 2", safeMode: "confirmAll" });
  });
});

test("a typed SSH secret alone makes the form dirty", async () => {
  const user = userEvent.setup();
  const onDirty = vi.fn();
  const withSsh: ConnectionConfig = {
    ...saved,
    ssh: { host: "bastion", port: null, user: null, auth: "password", keyFile: null, secretMode: "keyring" },
  };
  render(<ConnectionForm connection={withSsh} onConnect={vi.fn()} onDirtyChange={onDirty} />);
  expect(onDirty).toHaveBeenLastCalledWith(false);
  await user.type(screen.getByLabelText("SSH password"), "tunnel-pass");
  expect(onDirty).toHaveBeenLastCalledWith(true);
});

test("an inactive form (behind a workspace) shows none of its dialogs until it is active again", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "hostKeyUnknown", message: FP, host: "bastion:22" });
  const { rerender } = render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  await screen.findByRole("dialog", { name: strings.ssh.unknownHostTitle });
  rerender(<ConnectionForm connection={saved} onConnect={vi.fn()} active={false} />);
  expect(document.querySelector('[aria-modal="true"]')).toBeNull();
  rerender(<ConnectionForm connection={saved} onConnect={vi.fn()} active />);
  expect(screen.getByRole("dialog", { name: strings.ssh.unknownHostTitle })).toBeInTheDocument();
});

describe("Escape closes the form (#118)", () => {
  const esc = (el: Element | Document = document.activeElement ?? document.body, init: KeyboardEventInit = {}) =>
    fireEvent.keyDown(el, { key: "Escape", code: "Escape", ...init });

  test("from any field of the form, or with the focus nowhere (a click on the page)", () => {
    const onClose = vi.fn();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
    const fields = [
      screen.getByLabelText("Name"), // text
      screen.getByLabelText("Driver"), // a closed select
      screen.getByLabelText("Port"), // number
      screen.getByLabelText("Password"), // password
      screen.getByLabelText(strings.ssh.enable), // checkbox
      screen.getByRole("radio", { name: strings.form.colorLabel(2) }),
      screen.getByRole("button", { name: "Save" }),
    ];
    for (const [i, field] of fields.entries()) {
      act(() => field.focus());
      esc(field);
      expect(onClose).toHaveBeenCalledTimes(i + 1);
    }
    act(() => (document.activeElement as HTMLElement).blur());
    esc(document.body);
    expect(onClose).toHaveBeenCalledTimes(fields.length + 1);
  });

  test("the press is taken: its default is prevented", () => {
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={vi.fn()} />);
    expect(esc(screen.getByLabelText("Name"))).toBe(false);
  });

  test("not with a modifier, an auto-repeat, during an IME composition, or once handled", () => {
    const onClose = vi.fn();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
    const name = screen.getByLabelText("Name");
    esc(name, { shiftKey: true });
    esc(name, { ctrlKey: true });
    esc(name, { altKey: true });
    esc(name, { metaKey: true });
    esc(name, { repeat: true });
    esc(name, { isComposing: true });
    const handled = (e: Event) => e.preventDefault();
    name.addEventListener("keydown", handled);
    esc(name);
    name.removeEventListener("keydown", handled);
    expect(onClose).not.toHaveBeenCalled();
  });

  test("not from outside the form (another region of the window)", () => {
    const onClose = vi.fn();
    render(
      <>
        <button type="button">elsewhere</button>
        <ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />
      </>,
    );
    const elsewhere = screen.getByRole("button", { name: "elsewhere" });
    act(() => elsewhere.focus());
    esc(elsewhere);
    expect(onClose).not.toHaveBeenCalled();
  });

  test("a form kept behind a workspace (inactive) never reacts", () => {
    const onClose = vi.fn();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} active={false} />);
    esc(screen.getByLabelText("Name"));
    esc(document.body);
    expect(onClose).not.toHaveBeenCalled();
  });

  test("Escape in Import from URL… closes only that dialog; the focus goes back to its button", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
    const button = screen.getByRole("button", { name: strings.form.importUrl });
    await user.click(button);
    await user.type(screen.getByLabelText(strings.url.label), "postgres://x");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    expect(button).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  test("Escape in the Delete confirmation closes only it; the focus goes back to Delete", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
    const del = screen.getByRole("button", { name: strings.form.delete });
    await user.click(del);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    expect(ipc.connectionDelete).not.toHaveBeenCalled();
    expect(del).toHaveFocus();
  });

  test("Escape in a Test prompt (host key, passphrase) closes only the prompt; the next Escape closes the form", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    vi.mocked(ipc.connectionTest)
      .mockRejectedValueOnce({ kind: "hostKeyUnknown", message: FP, host: "bastion:22" })
      .mockRejectedValueOnce({ kind: "auth", ssh: true, message: "ssh passphrase required" });
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
    const testButton = screen.getByRole("button", { name: "Test" });
    await user.click(testButton);
    await screen.findByRole("dialog", { name: strings.ssh.unknownHostTitle });
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(onClose).not.toHaveBeenCalled();
    await user.click(testButton);
    await screen.findByRole("dialog", { name: "Key passphrase required" });
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(onClose).not.toHaveBeenCalled();
    await user.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  test("a shown tooltip takes the first Escape (#109); the next closes the form", () => {
    const onClose = vi.fn();
    render(
      <>
        <TooltipLayer />
        <ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />
      </>,
    );
    const back = screen.getByRole("button", { name: strings.connections.back });
    fireEvent.keyDown(screen.getByLabelText("Name"), { key: "Tab" });
    act(() => back.focus());
    expect(screen.getByRole("tooltip")).toBeInTheDocument();
    esc(back);
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    esc(back);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  describe("a field with suggestions (Group, SSH host): its list may be open, the first Escape is the list's", () => {
    test("after typing, ↓ / ↑ or a click; Enter, Tab or leaving the field give Escape back to the form", async () => {
      const user = userEvent.setup();
      const onClose = vi.fn();
      useConnections.setState({ items: [{ ...saved, group: "Work" }] });
      render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
      const group = screen.getByLabelText(strings.form.group);
      await user.click(group);
      await user.keyboard("{Escape}");
      expect(onClose).not.toHaveBeenCalled();
      await user.keyboard("{Escape}");
      expect(onClose).toHaveBeenCalledTimes(1);
      await user.type(group, "W");
      await user.keyboard("{Escape}");
      expect(onClose).toHaveBeenCalledTimes(1);
      await user.keyboard("{ArrowDown}{Escape}");
      expect(onClose).toHaveBeenCalledTimes(1);
      await user.keyboard("{ArrowUp}{Enter}{Escape}");
      expect(onClose).toHaveBeenCalledTimes(2);
      await user.keyboard("{ArrowDown}");
      act(() => screen.getByLabelText("Name").focus());
      act(() => group.focus());
      await user.keyboard("{Escape}");
      expect(onClose).toHaveBeenCalledTimes(3);
    });

    test("a field whose list has no suggestion closes the form at once", async () => {
      const user = userEvent.setup();
      const onClose = vi.fn();
      render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
      await user.type(screen.getByLabelText(strings.form.group), "W");
      await user.keyboard("{Escape}");
      expect(onClose).toHaveBeenCalledTimes(1);
    });

    test("the SSH host's ~/.ssh/config aliases count too", async () => {
      const user = userEvent.setup();
      const onClose = vi.fn();
      vi.mocked(ipc.sshHostsList).mockResolvedValue(["bastion"]);
      render(<ConnectionForm connection={saved} onConnect={vi.fn()} onClose={onClose} />);
      fireEvent.click(screen.getByLabelText(strings.ssh.enable));
      await waitFor(() => expect(document.querySelector("#ssh-host-aliases option")).not.toBeNull());
      await user.type(screen.getByLabelText("SSH host"), "b");
      await user.keyboard("{Escape}");
      expect(onClose).not.toHaveBeenCalled();
      await user.keyboard("{Escape}");
      expect(onClose).toHaveBeenCalledTimes(1);
    });
  });
});

describe("safe mode on a document connection (#754)", () => {
  const modeSelect = () => screen.getByLabelText(strings.safety.sectionLabel) as HTMLSelectElement;
  const savedMongo: ConnectionConfig = {
    ...saved,
    id: "m1",
    name: "Mongo local",
    kind: "mongoDb",
    port: 27017,
    database: "shop",
    ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null },
    mongo: { srv: false, extraHosts: [], authSource: "admin", authMechanism: "default", replicaSet: null, options: [] },
  };
  const confirmAllOption = () => [...modeSelect().options].find((o) => o.value === "confirmAll") as HTMLOptionElement;

  test("Confirm all queries is disabled and says why on MongoDB", () => {
    render(<ConnectionForm connection={savedMongo} onConnect={vi.fn()} />);
    expect(confirmAllOption()).toBeDisabled();
    expect(confirmAllOption().textContent).toBe(strings.safety.modeConfirmAllNotApplicable);
    const reason = document.getElementById(modeSelect().getAttribute("aria-describedby") ?? "none");
    expect(reason?.textContent).toBe(strings.safety.confirmAllNotApplicable);
    // The other choices stay offered.
    const other = [...modeSelect().options].filter((o) => o.value !== "confirmAll");
    expect(other.every((o) => !o.disabled)).toBe(true);
  });

  test("a saved Confirm all queries is shown as not applicable, and is kept as stored", async () => {
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
    render(<ConnectionForm connection={{ ...savedMongo, safeMode: "confirmAll" }} onConnect={vi.fn()} />);
    const shown = modeSelect().options[modeSelect().selectedIndex];
    expect(shown.textContent).toBe(strings.safety.modeConfirmAllNotApplicable);
    expect(shown.textContent).not.toBe(strings.safety.modeConfirmAll);
    await userEvent.type(screen.getByLabelText("Name"), " 2");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(vi.mocked(ipc.connectionSave).mock.calls[0][0].safeMode).toBe("confirmAll");
  });

  test("PostgreSQL keeps Confirm all queries, enabled and without a reason", () => {
    render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
    expect(confirmAllOption()).not.toBeDisabled();
    expect(confirmAllOption().textContent).toBe(strings.safety.modeConfirmAll);
    expect(modeSelect()).not.toHaveAttribute("aria-describedby");
  });

  test("switching the driver to MongoDB and back follows the engine", () => {
    render(<ConnectionForm connection={{ ...saved, safeMode: "confirmAll" }} onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mongoDb" } });
    expect(confirmAllOption()).toBeDisabled();
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "postgres" } });
    expect(confirmAllOption()).not.toBeDisabled();
    expect(modeSelect().value).toBe("confirmAll");
  });
});

describe("MongoDB (experimental, #70)", () => {
  const savedMongo: ConnectionConfig = {
    ...saved,
    id: "m1",
    name: "Mongo local",
    kind: "mongoDb",
    port: 27017,
    database: "shop",
    ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null },
    mongo: { srv: false, extraHosts: [], authSource: "admin", authMechanism: "default", replicaSet: null, options: [] },
  };
  const driverOptions = () =>
    [...(screen.getByLabelText("Driver") as HTMLSelectElement).options].map((o) => o.value);
  const mongoForm = () => {
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mongoDb" } });
  };
  const uri = () => screen.getByLabelText(strings.mongo.uri) as HTMLInputElement;
  const typeUri = (text: string) => fireEvent.change(uri(), { target: { value: text } });
  const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;

  test("mongo_visible_without_flag: MongoDB is offered with every experimental flag off (#76)", () => {
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "mongoDb"]);
    // Offered, not chosen: a new connection still starts on PostgreSQL.
    expect(screen.getByLabelText("Driver")).toHaveValue("postgres");
    expect(screen.queryByLabelText(strings.mongo.uri)).toBeNull();
  });

  test("a saved MongoDB connection keeps its driver; Copy URL writes its URI", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    render(<ConnectionForm connection={savedMongo} onConnect={vi.fn()} />);
    expect(screen.getByLabelText("Driver")).toHaveValue("mongoDb");
    expect(uri().value).toBe("mongodb://me@localhost:27017/shop?authSource=admin&tls=false");
    await userEvent.click(screen.getByRole("button", { name: "Copy URL" }));
    expect(writeText).toHaveBeenCalledWith("mongodb://me@localhost:27017/shop?authSource=admin&tls=false");
  });

  test("uri_and_fields_stay_in_sync: the URI fills the fields, a field rewrites the URI", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "m1" }));
    mongoForm();
    expect(uri().value).toBe("mongodb://localhost:27017/?authSource=admin&tls=false");
    const typed = "mongodb://alice@db1.example.com:27018,db2.example.com/shop?replicaSet=rs0&authSource=admin&tls=true";
    typeUri(typed);
    expect(field("Host")).toHaveValue("db1.example.com");
    expect(field("Port")).toHaveValue(27018);
    expect(field(strings.mongo.otherHosts)).toHaveValue("db2.example.com:27017");
    expect(field("User")).toHaveValue("alice");
    expect(field("Database")).toHaveValue("shop");
    expect(field(strings.mongo.replicaSet)).toHaveValue("rs0");
    expect(field(strings.mongo.authSource)).toHaveValue("admin");
    expect(sslMode()).toBe("verifyFull");
    // The URI keeps what was typed while it means what the fields hold.
    expect(uri().value).toBe(typed);
    // A field edit rewrites it.
    fireEvent.change(field("Host"), { target: { value: "db9.example.com" } });
    expect(uri().value).toBe(
      "mongodb://alice@db9.example.com:27018,db2.example.com:27017/shop?authSource=admin&replicaSet=rs0&tls=true",
    );
    // An invalid URI is reported and clears no field.
    typeUri("mongodb://");
    expect(screen.getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(field("Host")).toHaveValue("db9.example.com");
    expect(field("User")).toHaveValue("alice");
    // Fixed, it applies again; Save sends the MongoDB settings.
    typeUri("mongodb://alice@db9.example.com:27018/shop?authSource=admin&tls=true&appName=tm");
    expect(screen.queryByRole("alert")).toBeNull();
    await user.type(field("Name"), "Shop");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({
      kind: "mongoDb",
      host: "db9.example.com",
      port: 27018,
      user: "alice",
      database: "shop",
      ssl: { mode: "verifyFull" },
      mongo: {
        srv: false,
        extraHosts: [],
        authSource: "admin",
        authMechanism: "default",
        replicaSet: null,
        options: [["appName", "tm"]],
      },
    });
  });

  test("pasted_password_goes_to_password_field_not_uri", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "m1" }));
    mongoForm();
    typeUri("mongodb://alice:s3cret@db.example.com/shop");
    expect(field("Password")).toHaveValue("s3cret");
    expect(uri().value).toBe("mongodb://alice@db.example.com/shop");
    expect(field("User")).toHaveValue("alice");
    await user.type(field("Name"), "Shop");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    // The password goes to the keyring as a typed secret, never inside the saved settings.
    expect(lastSaved()[1]).toBe("s3cret");
    expect(JSON.stringify(lastSaved()[0])).not.toContain("s3cret");
  });

  test("refused_option_blocks_save_with_list", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "m1" }));
    mongoForm();
    await user.type(field("Name"), "Mongo");
    typeUri("mongodb://db.example.com/?authMechanism=MONGODB-X509&tlsAllowInvalidHostnames=true&retryWrites=true");
    const refused = strings.url.mongoRefused(["authMechanism", "tlsAllowInvalidHostnames"]);
    expect(screen.getByRole("alert")).toHaveTextContent(refused);
    expect(screen.getByText(strings.mongo.ignored(["retryWrites"]))).toBeInTheDocument();
    // Nothing of that URI is applied.
    expect(field("Host")).toHaveValue("localhost");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await user.click(screen.getByRole("button", { name: "Test" }));
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(ipc.connectionTest).not.toHaveBeenCalled();
    expect(screen.getByRole("status")).toHaveTextContent(refused);
    // Without the refused options it saves.
    typeUri("mongodb://db.example.com/?retryWrites=true");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0].mongo?.options).toEqual([]);
  });

  test("ldap_without_verified_tls_warns: every mode that does not check the certificate and host name (#760)", () => {
    mongoForm();
    const warning = () => screen.queryByText(strings.mongo.ldapUnverified);
    const mode = (value: string) => fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value } });
    expect(sslMode()).toBe("disable");
    expect(warning()).toBeNull();
    fireEvent.change(field(strings.mongo.mechanism), { target: { value: "plain" } });
    expect(warning()).toBeInTheDocument();
    // LDAP authenticates against $external.
    expect(field(strings.mongo.authSource)).toHaveAttribute("placeholder", strings.mongo.externalAuthSource);
    expect(uri().value).toContain("authSource=%24external&authMechanism=PLAIN");
    // Require encrypts but accepts any certificate: still readable by someone in the middle.
    mode("require");
    expect(warning()).toBeInTheDocument();
    mode("verifyFull");
    expect(warning()).toBeNull();
    mode("disable");
    expect(warning()).toBeInTheDocument();
    expect(warning()).toHaveAttribute("role", "note");
    expect(strings.mongo.ldapUnverified).toMatch(/read by someone between this computer and the server/);
    expect(strings.mongo.ldapUnverified).toMatch(/Verify-full/);
    expect(strings.mongo.ldapUnverified).not.toMatch(/Require/);
  });

  test("the SCRAM mechanisms send no password: no LDAP warning, whatever the mode (#760)", () => {
    mongoForm();
    for (const mechanism of ["default", "scramSha1", "scramSha256"]) {
      fireEvent.change(field(strings.mongo.mechanism), { target: { value: mechanism } });
      for (const value of ["disable", "require", "verifyFull"]) {
        fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value } });
        expect(screen.queryByText(strings.mongo.ldapUnverified)).toBeNull();
        expect(screen.queryByText(strings.mongo.ldapUnverifiedSsh)).toBeNull();
      }
    }
  });

  test("a pasted URI with PLAIN and an unverified mode shows the warning at once (#760)", () => {
    const text = strings.mongo.ldapUnverified;
    mongoForm();
    // No tls option: clear text.
    typeUri("mongodb://u@db.example.com/?authMechanism=PLAIN");
    expect(sslMode()).toBe("disable");
    expect(screen.getByText(text)).toBeInTheDocument();
    // Any certificate accepted.
    typeUri("mongodb://u@db.example.com/?authMechanism=PLAIN&tlsInsecure=true");
    expect(sslMode()).toBe("require");
    expect(screen.getByText(text)).toBeInTheDocument();
    typeUri("mongodb://u@db.example.com/?authMechanism=PLAIN&tls=true&tlsAllowInvalidCertificates=true");
    expect(sslMode()).toBe("require");
    expect(screen.getByText(text)).toBeInTheDocument();
    // tls=true verifies the certificate and the host name.
    typeUri("mongodb://u@db.example.com/?authMechanism=PLAIN&tls=true");
    expect(sslMode()).toBe("verifyFull");
    expect(screen.queryByText(text)).toBeNull();
    // A SCRAM URI without TLS is no LDAP risk.
    typeUri("mongodb://u@db.example.com/?authMechanism=SCRAM-SHA-256&tls=false");
    expect(screen.queryByText(text)).toBeNull();
  });

  test("through an SSH tunnel (no verify-full there) PLAIN warns with the tunnel's own text (#760)", () => {
    mongoForm();
    fireEvent.change(field(strings.mongo.mechanism), { target: { value: "plain" } });
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(screen.getByText(strings.mongo.ldapUnverifiedSsh)).toBeInTheDocument();
    expect(screen.queryByText(strings.mongo.ldapUnverified)).toBeNull();
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
    expect(screen.getByText(strings.mongo.ldapUnverifiedSsh)).toBeInTheDocument();
  });

  test("ssh_disables_verify_full_and_srv, and SRV leaves no tunnel to open", () => {
    mongoForm();
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(field(strings.mongo.srv)).toBeDisabled();
    expect(field(strings.mongo.otherHosts)).toBeDisabled();
    expect(field(strings.mongo.replicaSet)).toBeDisabled();
    const verifyFull = [...(screen.getByLabelText("SSL mode") as HTMLSelectElement).options].find(
      (o) => o.value === "verifyFull",
    );
    expect(verifyFull?.disabled).toBe(true);
    expect(screen.getByText(strings.mongo.sshLimits)).toBeInTheDocument();
    // The other way round: an SRV record (or other hosts, a replica set) cannot go through a tunnel.
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    fireEvent.click(field(strings.mongo.srv));
    expect(screen.getByLabelText(strings.ssh.enable)).toBeDisabled();
    expect(screen.getByText(strings.mongo.sshUnavailable)).toBeInTheDocument();
    // SRV: the port is unused, TLS is on by default.
    expect(field("Port")).toBeDisabled();
    expect(sslMode()).toBe("verifyFull");
    expect(uri().value).toBe("mongodb+srv://localhost/?authSource=admin&tls=true");
  });

  test("default_port_and_tls_by_host", () => {
    mongoForm();
    expect(field("Port")).toHaveValue(27017);
    expect(sslModes()).toEqual(["disable", "require", "verifyFull"]);
    expect(sslMode()).toBe("disable");
    fireEvent.change(field("Host"), { target: { value: "db.example.com" } });
    expect(sslMode()).toBe("verifyFull");
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("disable");
    // No client certificate for MongoDB: CA… only.
    expect(screen.getByRole("button", { name: "Browse for CA certificate" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Browse for Client certificate" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Browse for Client key" })).toBeNull();
    // Back to PostgreSQL (tunnel closed, its box has a Port too): its port, no MongoDB line.
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "postgres" } });
    expect(field("Port")).toHaveValue(5432);
    expect(screen.queryByLabelText(strings.mongo.uri)).toBeNull();
  });

  test("a URI password with a raw /, ? or #, quoted or after NAME=, goes to Password and never into a field (review of #280)", () => {
    for (const [pasted, secret] of [
      ["mongodb://alice:12/cret@db.example.com/shop", "12/cret"],
      ["mongodb://alice:pa?ss@db.example.com/shop", "pa?ss"],
      ["mongodb://alice:pa#ss@db.example.com/shop", "pa#ss"],
      ['"mongodb://alice:s3cret@db.example.com/shop"', "s3cret"],
      ["MONGO_URL=mongodb://alice:s3cret@db.example.com/shop", "s3cret"],
    ]) {
      cleanup();
      mongoForm();
      typeUri(pasted);
      expect(field("Password"), pasted).toHaveValue(secret);
      expect(uri().value, pasted).toBe("mongodb://alice@db.example.com/shop");
      expect(uri().value, pasted).not.toContain(secret);
      expect(field("Host"), pasted).toHaveValue("db.example.com");
      expect(field("Database"), pasted).toHaveValue("shop");
      expect(screen.queryByRole("alert"), pasted).toBeNull();
    }
  });

  test("a URI password with storage Ask each time: storage goes to the keyring with the password, and says so (review of #280)", () => {
    mongoForm();
    fireEvent.change(field("Password storage"), { target: { value: "ask" } });
    expect(document.getElementById("cf-password")).toBeNull();
    typeUri("mongodb://alice:s3cret@db.example.com/shop");
    expect(field("Password storage")).toHaveValue("keyring");
    expect(field("Password")).toHaveValue("s3cret");
    expect(screen.getByRole("status")).toHaveTextContent(strings.mongo.passwordToKeyring);
  });

  test("a chosen verify-full is require through SSH and comes back without it (review of #280)", () => {
    mongoForm();
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "verifyFull" } });
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("require");
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("verifyFull");
    // Another mode chosen under the tunnel stays the choice.
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "disable" } });
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("disable");
  });

  test("a URI with tls=true typed through SSH shows what the form holds: require (review of #280)", () => {
    mongoForm();
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    typeUri("mongodb://db.example.com/shop?tls=true");
    expect(sslMode()).toBe("require");
    expect(uri().value).toBe("mongodb://db.example.com:27017/shop?authSource=shop&tls=true&tlsAllowInvalidCertificates=true");
    // Without the tunnel the URI's verify-full comes back.
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("verifyFull");
  });

  test("a PostgreSQL client certificate and key are dropped when switching to MongoDB (review of #280)", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
    const withCert = { ...saved, ssl: { mode: "verifyFull" as const, caFile: "/ca.pem", certFile: "/c.pem", keyFile: "/k.pem" } };
    render(<ConnectionForm connection={withCert} onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mongoDb" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0].ssl).toMatchObject({ caFile: "/ca.pem", certFile: null, keyFile: null });
  });

  test("a : typed in the URI's user part stays, the caret too; the password typed after it leaves (review of #280)", async () => {
    const user = userEvent.setup();
    mongoForm();
    typeUri("mongodb://alice@db.example.com/shop");
    const at = "mongodb://alice".length;
    await user.type(uri(), ":", { initialSelectionStart: at, initialSelectionEnd: at });
    expect(uri().value).toBe("mongodb://alice:@db.example.com/shop");
    expect(uri().selectionStart).toBe(at + 1);
    // Typed there, the password goes to Password a character at a time; the ":" and caret stay.
    await user.keyboard("pw");
    expect(field("Password")).toHaveValue("pw");
    expect(uri().value).toBe("mongodb://alice:@db.example.com/shop");
    expect(uri().hasAttribute("value")).toBe(false);
    expect(uri().selectionStart).toBe(at + 1);
  });

  test("a password pasted with the URI reaches the Password field, not the markup (#372)", async () => {
    const user = userEvent.setup();
    mongoForm();
    await user.clear(uri());
    await user.paste("mongodb://alice:paste-s3cret@db.example.com/shop");
    const password = field("Password");
    expect(password.value).toBe("paste-s3cret");
    expect(password.hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain("paste-s3cret");
  });

  test("a password typed into the URI's user:@ slot, a character at a time, stays out of the markup (#372)", async () => {
    const user = userEvent.setup();
    mongoForm();
    typeUri("mongodb://alice@db.example.com/shop");
    const at = "mongodb://alice".length;
    await user.type(uri(), ":", { initialSelectionStart: at, initialSelectionEnd: at });
    await user.keyboard("slot-s3cret");
    const password = field("Password");
    expect(password.value).toBe("slot-s3cret");
    expect(password.hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain("slot-s3cret");
  });

  test("a URI typed a character at a time keeps its password out of the URI field's markup (#439)", async () => {
    const user = userEvent.setup();
    mongoForm();
    await user.clear(uri());
    // Before the "@" the text after "alice:" is not a port: it is masked (#651), never in an attribute.
    await user.type(uri(), "mongodb://alice:typed-s3cret");
    expect(uri().value).toBe(`mongodb://alice:${"•".repeat("typed-s3cret".length)}`);
    expect(uri().hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain("typed-s3cret");
    // The "@" makes it a password: it leaves the field for Password, the URI and the caret stay usable.
    await user.type(uri(), "@db.example.com/shop");
    expect(field("Password")).toHaveValue("typed-s3cret");
    expect(uri().value).toBe("mongodb://alice@db.example.com/shop");
    expect(uri().selectionStart).toBe(uri().value.length);
    expect(document.body.innerHTML).not.toContain("typed-s3cret");
    // A field edit still rewrites the URI, through the DOM property only.
    fireEvent.change(field("Host"), { target: { value: "db9.example.com" } });
    expect(uri().value).toMatch(/^mongodb:\/\/alice@db9\.example\.com:27017\/shop\?/);
    expect(uri().hasAttribute("value")).toBe(false);
  });

  test("every URI shape: the password goes to Password, the URI keeps the rest, nothing reaches the markup (#439)", () => {
    const cases: [string, string | null, string, Record<string, string | number>][] = [
      // Percent-encoded, with an encoded @ : / inside.
      ["mongodb://alice:s%40e%3Ac%2Fret@db.example.com/shop", "s@e:c/ret", "mongodb://alice@db.example.com/shop", { Host: "db.example.com" }],
      // A raw ":" in the password (the first ":" splits the user from it).
      ["mongodb://alice:pa:ss@db.example.com/shop", "pa:ss", "mongodb://alice@db.example.com/shop", { Host: "db.example.com" }],
      // A raw "@" in the password (the last "@" before the host ends it).
      ["mongodb://alice:pa@ss@db.example.com/shop", "pa@ss", "mongodb://alice@db.example.com/shop", { Host: "db.example.com" }],
      // A raw "/".
      ["mongodb://alice:pa/ss@db.example.com/shop", "pa/ss", "mongodb://alice@db.example.com/shop", { Host: "db.example.com" }],
      // SRV.
      ["mongodb+srv://alice:srv-s3cret@cluster0.example.net/shop", "srv-s3cret", "mongodb+srv://alice@cluster0.example.net/shop", { Host: "cluster0.example.net" }],
      // Several hosts.
      [
        "mongodb://alice:multi-s3cret@db1.example.com:27018,db2.example.com/shop?replicaSet=rs0",
        "multi-s3cret",
        "mongodb://alice@db1.example.com:27018,db2.example.com/shop?replicaSet=rs0",
        { Host: "db1.example.com", Port: 27018 },
      ],
      // No credentials at all: nothing moves, the password stays empty.
      ["mongodb://db.example.com/shop", null, "mongodb://db.example.com/shop", { Host: "db.example.com" }],
    ];
    for (const [pasted, secret, shown, fields] of cases) {
      cleanup();
      mongoForm();
      typeUri(pasted);
      expect(screen.queryByRole("alert"), pasted).toBeNull();
      expect(field("Password"), pasted).toHaveValue(secret ?? "");
      expect(uri().value, pasted).toBe(shown);
      expect(uri().hasAttribute("value"), pasted).toBe(false);
      for (const [label, value] of Object.entries(fields)) expect(field(label), `${pasted} ${label}`).toHaveValue(value);
      if (secret) {
        expect(document.body.innerHTML, pasted).not.toContain(secret);
        expect(document.body.innerHTML, pasted).not.toContain(encodeURIComponent(secret));
      }
    }
  });

  /** Types `text` one key at a time (user-event's `[` and `{` escaped), calling `each` after every key. */
  const typeEach = async (user: ReturnType<typeof userEvent.setup>, text: string, each: (typed: string) => void) => {
    let typed = "";
    for (const ch of text) {
      await user.keyboard(ch === "[" ? "[[" : ch === "{" ? "{{" : ch);
      typed += ch;
      each(typed);
    }
  };
  /** Everything a test can read of the page and the form's stores, as one text. */
  const everything = () => `${document.body.innerHTML}\n${uri().value}\n${JSON.stringify(localStorage)}\n${JSON.stringify(useConnections.getState())}`;

  test("a password typed before its @ is masked a character at a time and never reaches the DOM (#651)", async () => {
    const user = userEvent.setup({ delay: null });
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
    mongoForm();
    await user.clear(uri());
    await typeEach(user, "mongodb://user:qz", (typed) => {
      expect(everything(), typed).not.toContain("user:q");
    });
    expect(uri().value).toBe("mongodb://user:••");
    expect(uri().selectionStart).toBe(uri().value.length);
    // The rest of the password, then its "@": it moves to Password, exactly as typed.
    await typeEach(user, "9wv-ü:x%40y", (typed) => {
      expect(uri().value, typed).toBe(`mongodb://user:${"•".repeat(2 + typed.length)}`);
      expect(everything(), typed).not.toContain("user:qz");
      if (typed.length > 1) expect(everything(), typed).not.toContain(`qz${typed}`);
    });
    await user.keyboard("@db.example.com/shop");
    expect(uri().value).toBe("mongodb://user@db.example.com/shop");
    expect(field("Password")).toHaveValue("qz9wv-ü:x@y");
    expect(everything()).not.toContain("qz9wv");
    await user.type(field("Name"), "masked");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    const [config, password] = lastSaved();
    expect(password).toBe("qz9wv-ü:x@y");
    expect(JSON.stringify(config)).not.toContain("qz9wv");
  });

  test.each([
    "mongodb://host:27017",
    "mongodb://host:27017/db",
    "mongodb://h1:27017,h2:27017/db?replicaSet=rs",
    "mongodb+srv://cluster.example/db",
    "mongodb://[::1]:27017",
    "mongodb://alice@db.example.com:27018/shop",
  ])("a URI without credentials is never masked, a character at a time: %s (#651)", async (typed) => {
    const user = userEvent.setup({ delay: null });
    mongoForm();
    await user.clear(uri());
    await typeEach(user, typed, (prefix) => expect(uri().value, prefix).not.toContain("•"));
    expect(uri().value).toBe(typed);
    expect(field("Password")).toHaveValue("");
  });

  const nativeSet = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  /**
   * One edit as a browser does it: `beforeinput` (cancelable) at the selection [from, to), then,
   * unless it was cancelled, `result` written into the field and an `input` event. Returns
   * whether the field cancelled it.
   */
  const browserEdit = (
    inputType: string,
    from: number,
    to: number,
    data: string | null,
    result?: (value: string) => { value: string; caret: number },
  ): boolean => {
    const el = uri();
    el.focus();
    el.setSelectionRange(from, to);
    let cancelled = false;
    act(() => {
      cancelled = !el.dispatchEvent(new InputEvent("beforeinput", { bubbles: true, cancelable: true, inputType, data }));
      if (cancelled || !result) return;
      const out = result(el.value);
      nativeSet.call(el, out.value);
      el.setSelectionRange(out.caret, out.caret);
      el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType, data }));
    });
    return cancelled;
  };
  /** A plain text field's insertion of `data` over [from, to). */
  const plainInsert = (from: number, to: number, data: string) => (v: string) => ({
    value: v.slice(0, from) + data + v.slice(to),
    caret: from + data.length,
  });
  /** The password the field holds: an "@host" typed at the end hands it to Password. */
  const passwordAfterAt = () => {
    const end = uri().value.length;
    browserEdit("insertText", end, end, "@db.example.com", plainInsert(end, end, "@db.example.com"));
    return field("Password").value;
  };
  const at = "mongodb://alice:".length;
  const maskedForm = (password: string) => {
    mongoForm();
    typeUri(`mongodb://alice:${password}`);
  };

  test("editing inside a masked password: a key in the middle, backspace, a typed •, the ':' deleted (#651)", async () => {
    const user = userEvent.setup({ delay: null });
    mongoForm();
    await user.clear(uri());
    await user.type(uri(), "mongodb://alice:secret");
    // A key typed between two masked characters lands there, masked, the caret after it.
    await user.type(uri(), "X", { initialSelectionStart: at + 3, initialSelectionEnd: at + 3 });
    expect(uri().value).toBe(`mongodb://alice:${"•".repeat(7)}`);
    expect(uri().selectionStart).toBe(at + 4);
    // Backspace inside the mask removes the character before the caret.
    await user.keyboard("{Backspace}");
    expect(uri().selectionStart).toBe(at + 3);
    // A "•" cannot be told from the dots: refused, nothing changes.
    expect(browserEdit("insertText", at + 3, at + 3, "•")).toBe(true);
    expect(uri().value).toBe(`mongodb://alice:${"•".repeat(6)}`);
    expect(passwordAfterAt()).toBe("secret");
    // Backspace across the boundary (the ":" before a hidden password) takes the hidden text with it:
    // shown again, it would read as a host name, in clear.
    cleanup();
    mongoForm();
    await user.clear(uri());
    await user.type(uri(), "mongodb://alice:gone-s3cret");
    await user.type(uri(), "{Backspace}", { initialSelectionStart: at, initialSelectionEnd: at });
    expect(uri().value).toBe("mongodb://alice");
    expect(uri().selectionStart).toBe(at - 1);
    expect(everything()).not.toContain("gone-s3cret");
    expect(field("Host")).toHaveValue("alice");
  });

  test("an edit whose caret does not end it, undo and redo: refused while dots are shown (#651)", () => {
    maskedForm("pw");
    // A drop of "x" between the dots: the dropped text would be selected, the caret before it.
    expect(browserEdit("insertFromDrop", at + 1, at + 1, "x", plainInsert(at + 1, at + 1, "x"))).toBe(true);
    expect(browserEdit("deleteByDrag", at, at + 1, null)).toBe(true);
    expect(browserEdit("historyUndo", at + 2, at + 2, null)).toBe(true);
    expect(browserEdit("historyRedo", at + 2, at + 2, null)).toBe(true);
    expect(uri().value).toBe("mongodb://alice:••");
    expect(passwordAfterAt()).toBe("pw");
  });

  test("an unknown inputType, a replacement, and an edit with no beforeinput: refused, state unchanged (#651)", () => {
    maskedForm("pw");
    expect(browserEdit("formatBold", at, at + 2, null)).toBe(true);
    // A spell checker's or autocomplete's replacement over part of the dots (a plain field: "pXw").
    expect(browserEdit("insertReplacementText", at + 1, at + 2, "X", plainInsert(at + 1, at + 2, "X"))).toBe(true);
    // An edit that reaches the field with no cancelable beforeinput (autofill): undone at input.
    act(() => {
      nativeSet.call(uri(), "mongodb://alice:•x•");
      uri().dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertReplacementText" }));
    });
    expect(uri().value).toBe("mongodb://alice:••");
    expect(passwordAfterAt()).toBe("pw");
  });

  test("a key typed inside an emoji's two dots goes before the emoji: no broken character (#651)", () => {
    maskedForm("a🔑b");
    expect(uri().value).toBe("mongodb://alice:••••");
    browserEdit("insertText", at + 2, at + 2, "x");
    expect(uri().value).toBe("mongodb://alice:•••••");
    expect(passwordAfterAt()).toBe("ax🔑b");
  });

  test.each(["/", "?", "#"])("%s typed inside the dots stays hidden, and so does what follows it (#651)", (ch) => {
    maskedForm("secret");
    browserEdit("insertText", at + 3, at + 3, ch);
    expect(uri().value).toBe(`mongodb://alice:${"•".repeat(7)}`);
    expect(passwordAfterAt()).toBe(`sec${ch}ret`);
  });

  test("':,' is hidden; ':12,' reads as a host list and stays in clear (#651)", () => {
    maskedForm(",pw");
    expect(uri().value).toBe("mongodb://alice:•••");
    cleanup();
    maskedForm("12,pw");
    expect(uri().value).toBe("mongodb://alice:12,pw");
  });

  test("once hidden, digits typed there stay hidden: deleted back to nothing, or the one dot replaced (#651)", () => {
    maskedForm("pw");
    browserEdit("deleteContentBackward", at + 2, at + 2, null);
    browserEdit("deleteContentBackward", at + 1, at + 1, null);
    expect(uri().value).toBe("mongodb://alice:");
    browserEdit("insertText", at, at, "123");
    expect(uri().value).toBe("mongodb://alice:•••");
    expect(field("Port")).not.toHaveValue(123);
    expect(passwordAfterAt()).toBe("123");
    cleanup();
    maskedForm("p");
    browserEdit("insertText", at, at + 1, "4");
    expect(uri().value).toBe("mongodb://alice:•");
    expect(passwordAfterAt()).toBe("4");
  });

  test("Delete and Ctrl+Backspace inside the dots do what a plain field does (#651)", () => {
    // A plain field holding "se-cret": Delete after "s" gives "s-cret", Ctrl+Backspace at the end "s-".
    maskedForm("se-cret");
    browserEdit("deleteContentForward", at + 1, at + 1, null);
    expect(uri().value).toBe(`mongodb://alice:${"•".repeat(6)}`);
    const end = uri().value.length;
    browserEdit("deleteWordBackward", end, end, null);
    expect(uri().value).toBe("mongodb://alice:••");
    expect(passwordAfterAt()).toBe("s-");
  });

  test("random edits of the dots end with the same text as a plain field, never a • in it (#651)", () => {
    const alphabet = ["a", "Z", "0", "7", "-", ":", "/", "ü", "🔑", "𝔸", " ", "!", ","];
    for (const seed of [1, 7, 42]) {
      let state = seed;
      const rand = (n: number) => {
        state = (state * 1103515245 + 12345) % 2147483648;
        return state % n;
      };
      // Code-point boundaries of the model, as UTF-16 offsets.
      const bounds = (m: string) => {
        const out = [0];
        for (const ch of m) out.push(out[out.length - 1] + ch.length);
        return out;
      };
      let model = "x";
      cleanup();
      maskedForm(model);
      for (let step = 0; step < 40; step++) {
        const b = bounds(model);
        const i = b[rand(b.length)];
        const j = b.filter((k) => k >= i)[rand(b.filter((k) => k >= i).length)];
        // The edits stay inside the password: a backspace at its start would take the ":".
        let kind = rand(3);
        if ((kind === 1 && i === j && i === 0) || (kind === 2 && i === j && j === model.length)) kind = 0;
        if (kind === 0) {
          const data = alphabet[rand(alphabet.length)] + (rand(2) ? alphabet[rand(alphabet.length)] : "");
          browserEdit("insertText", at + i, at + j, data);
          model = model.slice(0, i) + data + model.slice(j);
        } else if (kind === 1) {
          browserEdit("deleteContentBackward", at + i, at + j, null);
          const from = i < j ? i : b[Math.max(0, b.indexOf(i) - 1)];
          model = model.slice(0, from) + model.slice(j);
        } else {
          browserEdit("deleteContentForward", at + i, at + j, null);
          const to = i < j ? j : b[Math.min(b.length - 1, b.indexOf(j) + 1)];
          model = model.slice(0, i) + model.slice(to);
        }
        expect(uri().value, `seed ${seed} step ${step}`).toBe(`mongodb://alice:${"•".repeat(model.length)}`);
      }
      const end = uri().value.length;
      browserEdit("insertText", end, end, "z");
      model += "z";
      const password = passwordAfterAt();
      expect(password, `seed ${seed}`).toBe(model);
      expect(password).not.toContain("•");
    }
  });

  describe("fields derived from the URI while a part of it is hidden (#721)", () => {
    const everything = () => [
      document.body.innerHTML,
      ...Array.from(document.querySelectorAll("input,textarea")).map((e) => (e as HTMLInputElement).value),
    ];

    test("the issue's sequence: deleting the '/' of 'mongodb://-/:0x1x' leaves no ':0x1x' in the Database field", () => {
      mongoForm();
      typeUri("mongodb://-/:0x1x");
      expect(field("Database").value).toBe(":0x1x");
      expect(field("Host").value).toBe("-");
      // The "/" deleted: ":0x1x" is now in a password position.
      browserEdit("deleteContentBackward", "mongodb://-/".length, "mongodb://-/".length, null, (v) => ({
        value: v.slice(0, "mongodb://-".length) + v.slice("mongodb://-/".length),
        caret: "mongodb://-".length,
      }));
      expect(uri().value).toBe("mongodb://-:••••");
      expect(field("Database").value).toBe("");
      expect(field("Host").value).toBe("");
      for (const part of everything()) expect(part).not.toContain("0x1x");
      // A URI typed again fills the fields once it is whole.
      browserEdit("insertText", 0, uri().value.length, "mongodb://h1.example.test/shop");
      expect(field("Host").value).toBe("h1.example.test");
      expect(field("Database").value).toBe("shop");
    });

    test("a field typed by hand after the applied URI is not wiped; one that follows the URI is", () => {
      mongoForm();
      typeUri("mongodb://h1.example.test/shop");
      fireEvent.change(field("Database"), { target: { value: "mine" } });
      expect(field("Database").value).toBe("mine");
      // The URI field is retyped into a state with a hidden part.
      typeUri("mongodb://h1.example.test:0x1x");
      expect(uri().value).toBe("mongodb://h1.example.test:••••");
      expect(field("Database").value).toBe("mine");
      expect(field("Host").value).toBe("");
    });
    test("a full URI with a password pasted in one go fills Host, Port, User and Database, and Password; nothing is cleared", () => {
      mongoForm();
      const secret = ["fake", "value"].join("-");
      typeUri(["mongodb://", "app", ":", secret, "@db.example.com:27017/shop"].join(""));
      expect(field("Host").value).toBe("db.example.com");
      expect(field("Port").value).toBe("27017");
      expect(field("User").value).toBe("app");
      expect(field("Database").value).toBe("shop");
      expect(field("Password").value).toBe(secret);
      expect(uri().value).not.toContain(secret);
    });

    test("a hidden part pending after an applied URI: Save and Test submit nothing and say why (as before #721)", async () => {
      const user = userEvent.setup({ delay: null });
      vi.mocked(ipc.connectionSave).mockClear();
      vi.mocked(ipc.connectionTest).mockClear();
      mongoForm();
      typeUri("mongodb://app@db.example.com:27017/shop");
      expect(field("Host").value).toBe("db.example.com");
      // One character typed after the host's ":" where a password would stand.
      const end = uri().value.indexOf(":27017") + 1;
      browserEdit("insertText", end, end, "x", plainInsert(end, end, "x"));
      expect(uri().value).toContain("•");
      expect(field("Host").value).toBe("");
      expect(screen.getByRole("alert")).toHaveTextContent(strings.url.invalid);
      await user.click(screen.getByRole("button", { name: "Save" }));
      await user.click(screen.getByRole("button", { name: "Test" }));
      expect(ipc.connectionSave).not.toHaveBeenCalled();
      expect(ipc.connectionTest).not.toHaveBeenCalled();
    });
  });

  describe("residuals of the hidden-password rule, pinned as they are (#721)", () => {
    // Before its "@", a password cannot be told from a port or a host list: `host:12345` and
    // `h1:1,h2` are valid and common. So a digits-only password of up to 5 digits, and
    // `user:<digits>,rest`, stay in clear until the "@" (or a sixth digit, or a non-digit).
    // Changing this would hide real ports as they are typed. The field's note ("The password
    // is hidden") appears only while dots are shown: it promises nothing about these.
    test.each(["1", "12345"])("a password of %s digits stays in clear until the '@', then moves to Password", (digits) => {
      maskedForm(digits);
      expect(uri().value).toBe(`mongodb://alice:${digits}`);
      expect(document.getElementById("cf-mongo-uri-hidden")).toBeNull();
      expect(passwordAfterAt()).toBe(digits);
    });

    test("a sixth digit hides it", () => {
      maskedForm("123456");
      expect(uri().value).toBe(`mongodb://alice:${"•".repeat(6)}`);
      expect(document.getElementById("cf-mongo-uri-hidden")).not.toBeNull();
    });

    test("'user:<digits>,rest' stays in clear, as a host list does", () => {
      maskedForm("12,rest");
      expect(uri().value).toBe("mongodb://alice:12,rest");
      expect(document.getElementById("cf-mongo-uri-hidden")).toBeNull();
      expect(passwordAfterAt()).toBe("12,rest");
    });
  });

  describe("seeded random edits of the whole URI field, against a plain-string model (#651)", () => {
    const P = "mongodb://".length;
    const MASK = "•";
    const alphabet = ["a", "Z", "0", "7", "-", ":", ":", "/", ",", "ü", "🔑", "𝔸", " ", "!", "•", "@", "?", "#", "1"];
    const starts = [
      "mongodb://alice:x",
      "mongodb://alice@h1:27017,h2:27018/db",
      "mongodb://h1:27017,h2:2",
      "mongodb://al:ice",
      "mongodb://h:12",
    ];
    const rng = (seed: number) => {
      let a = seed >>> 0;
      return (n: number) => {
        a = (a + 0x6d2b79f5) >>> 0;
        let t = Math.imul(a ^ (a >>> 15), 1 | a);
        t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
        return (((t ^ (t >>> 14)) >>> 0) % 4294967296) % n;
      };
    };
    const isHigh = (c: number) => c >= 0xd800 && c <= 0xdbff;
    const isLow = (c: number) => c >= 0xdc00 && c <= 0xdfff;
    const loneSurrogate = (t: string) => /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/.test(t);
    const inPair = (t: string, i: number) => i > 0 && i < t.length && isHigh(t.charCodeAt(i - 1)) && isLow(t.charCodeAt(i));
    /** What a plain field does to its text without the trailing/leading space of a bare URI. */
    const tidy = (t: string) => {
      const trimmed = t.trim();
      return trimmed !== t && !/\s/.test(trimmed) ? trimmed : t;
    };
    /** Where a password still being typed starts, by the rule of the PR (first ":" of the host part). */
    const forcedStart = (t: string): number | null => {
      const authority = /^[^/?#]*/.exec(t.slice(P))![0];
      const hostFrom = authority.lastIndexOf("@") + 1;
      const host = authority.slice(hostFrom);
      if (host.startsWith("[")) return null;
      const colon = host.indexOf(":");
      if (colon < 0 || host.slice(0, colon).includes(",")) return null;
      if (/^(?:\d{0,5}$|\d{1,5},)/.test(host.slice(colon + 1))) return null;
      return P + hostFrom + colon + 1;
    };
    const input = () => document.getElementById("cf-mongo-uri") as HTMLInputElement;
    const hiddenStart = (shown: string): number | null => {
      if (!document.getElementById("cf-mongo-uri-hidden")) return null;
      let i = shown.length;
      while (i > 0 && shown[i - 1] === MASK) i--;
      return i;
    };

    const run = (seed: number, steps: number) => {
      const rand = rng(seed);
      const tag = (step: number, what: string) => `seed ${seed} step ${step} ${what}`;
      cleanup();
      mongoForm();
      let model = starts[seed % starts.length];
      typeUri(model);
      for (let step = 0; step < steps; step++) {
        const shown0 = input().value;
        const pw0 = field("Password").value;
        const s0 = hiddenStart(shown0);
        expect(shown0.length, tag(step, "length before")).toBe(model.length);
        const bounds = [P];
        for (let i = P; i < model.length; ) {
          i += isHigh(model.charCodeAt(i)) && i + 1 < model.length ? 2 : 1;
          bounds.push(i);
        }
        const pickAny = () => {
          const marks = [s0 === null ? model.length : s0 - 1, s0 ?? model.length, model.indexOf(":", P), model.indexOf(":", P) + 1].filter((m) => m >= P && m <= model.length);
          return rand(4) === 0 ? marks[rand(marks.length)] : P + rand(model.length - P + 1);
        };
        const pickBound = () => bounds[rand(bounds.length)];
        // A hidden field takes any UTF-16 position; a plain one only code-point boundaries.
        let a = s0 === null ? pickBound() : pickAny();
        let b = rand(5) < 2 ? (s0 === null ? pickBound() : pickAny()) : a;
        if (a > b) [a, b] = [b, a];
        let kind = rand(4); // 0, 1: insert; 2: backspace; 3: delete forward
        if (kind === 2 && a === b && a <= P) kind = 0;
        if (kind === 3 && a === b && a >= model.length) kind = 0;
        const data =
          kind < 2 ? alphabet[rand(alphabet.length)] + (rand(2) ? alphabet[rand(alphabet.length)] : "") : null;
        // The range a plain field replaces; a caret inside a pair counts as the pair.
        let rs = a;
        let re = b;
        if (a === b) {
          if (kind < 2) {
            if (inPair(model, a)) rs = re = a - 1;
          } else if (kind === 2) {
            rs = inPair(model, a) ? a - 1 : a - (a >= 2 && isLow(model.charCodeAt(a - 1)) && isHigh(model.charCodeAt(a - 2)) ? 2 : 1);
            re = inPair(model, a) ? a + 1 : a;
          } else {
            rs = inPair(model, a) ? a - 1 : a;
            re = inPair(model, a) ? a + 1 : a + (isHigh(model.charCodeAt(a)) && a + 1 < model.length ? 2 : 1);
          }
        } else {
          if (inPair(model, a)) rs = a - 1;
          if (inPair(model, b)) re = b + 1;
        }
        const type = kind < 2 ? "insertText" : kind === 2 ? "deleteContentBackward" : "deleteContentForward";
        const value0 = model;
        const cancelled = browserEdit(type, a, b, data, (v) => ({
          value: v.slice(0, rs) + (data ?? "") + v.slice(re),
          caret: rs + (data ?? "").length,
        }));
        let hiddenPath = false;
        if (cancelled) {
          hiddenPath = true;
          if (data !== null && data.includes(MASK)) {
            // Refused: nothing changes, in the field or in the model.
            expect(input().value, tag(step, "refused")).toBe(shown0);
            continue;
          }
          let end = re;
          if (s0 !== null && rs < s0 && end >= s0) end = model.length; // the ":" goes, the hidden text with it
          model = model.slice(0, rs) + (data ?? "") + model.slice(end);
        } else {
          model = model.slice(0, rs) + (data ?? "") + model.slice(re);
        }
        // The password of a URI with an "@" moves to the Password field.
        const span = mongoUriPassword(model);
        const pw = span ? model.slice(span.start + 1, span.end) : "";
        if (span && pw !== "") {
          // The slot rule (#280): typed into an empty "user:@" slot, the ":" stays and the text is
          // added to the Password field; anywhere else the ":" goes with the password.
          const slot = model.slice(0, span.start + 1) + model.slice(span.end) === shown0;
          const rest = tidy(slot ? shown0 : model.slice(0, span.start) + model.slice(span.end));
          // What is left may itself end in a password waiting for its "@" (shown as dots).
          const left = forcedStart(rest) ?? rest.length;
          const tk = tag(step, `taken, was ${JSON.stringify(value0)} + ${type} ${a},${b} ${JSON.stringify(data)}`);
          expect(input().value, tk).toBe(rest.slice(0, left) + MASK.repeat(rest.length - left));
          let decoded = pw;
          try {
            decoded = decodeURIComponent(pw);
          } catch {
            // as typed
          }
          expect(field("Password").value, tag(step, "password taken")).toBe((slot ? pw0 : "") + decoded);
          expect(decoded.split(MASK).length, tag(step, "bullets in the password")).toBe(pw.split(MASK).length);
          expect(loneSurrogate(decoded), tag(step, "lone surrogate in the password")).toBe(false);
          cleanup();
          mongoForm();
          model = rest;
          typeUri(model);
          continue;
        }
        const shown = input().value;
        const s1 = hiddenStart(shown);
        const ctx = tag(step, `${JSON.stringify(value0)} + ${type} ${a},${b} ${JSON.stringify(data)} -> ${JSON.stringify(model)} shows ${JSON.stringify(shown)}`);
        // A plain edit of a field that is not hidden trims a bare URI; an edit of a hidden one does not.
        if (shown.length !== model.length) {
          expect(hiddenPath && s1 !== null, `${ctx} trimmed`).toBe(false);
          expect(shown.length, ctx).toBe(tidy(model).length);
          model = tidy(model);
        }
        expect(loneSurrogate(shown), `${ctx} lone surrogate shown`).toBe(false);
        expect(shown.length, `${ctx} length`).toBe(model.length);
        const forced = forcedStart(model);
        if (forced !== null) {
          expect(s1, `${ctx} hidden though it must be`).not.toBeNull();
          expect(s1!, `${ctx} hidden from ${s1}, must be from ${forced}`).toBeLessThanOrEqual(forced);
        }
        if (s1 === null) {
          expect(shown, ctx).toBe(model);
        } else {
          expect(model[s1 - 1], `${ctx} no ":" before the dots`).toBe(":");
          expect(shown.slice(0, s1), `${ctx} clear part`).toBe(model.slice(0, s1));
          expect(shown.slice(s1), `${ctx} dots`).toBe(MASK.repeat(model.length - s1));
          const secret = model.slice(s1 - 1);
          if (secret.length > 3) {
            const dom = [document.body.innerHTML, ...Array.from(document.querySelectorAll("input,textarea")).map((e) => (e as HTMLInputElement).value)];
            for (const part of dom) expect(part.includes(secret), `${ctx} hidden text in the DOM`).toBe(false);
          }
        }
      }
      // The real text is the model: the "@" that closes it hands over exactly the model's password.
      const shownEnd = input().value;
      const end = shownEnd.length;
      browserEdit("insertText", end, end, "@db.example.com", (v) => ({ value: `${v}@db.example.com`, caret: end + 15 }));
      const probe = `${model}@db.example.com`;
      const span = mongoUriPassword(probe);
      const pw = span ? probe.slice(span.start + 1, span.end) : "";
      if (span && pw !== "") {
        let decoded = pw;
        try {
          decoded = decodeURIComponent(pw);
        } catch {
          // as typed
        }
        expect(field("Password").value, `seed ${seed} final password`).toBe(decoded);
        expect(loneSurrogate(field("Password").value), `seed ${seed} lone surrogate`).toBe(false);
      }
    };
    // A failing seed names itself; replay one alone with `TABLEMAX_URI_SEED=<n> vitest run -t "replay"`.
    const replay = (seed: number) => {
      try {
        run(seed, 60);
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        throw new Error(`random URI edits failed on seed ${seed} (replay: TABLEMAX_URI_SEED=${seed}): ${msg}`);
      }
    };
    // 50 seeds are committed (what the suite can afford on a loaded machine); a larger run is
    // asked for with TABLEMAX_URI_SEEDS=<n> (a multiple of 10; 200 passed once locally).
    const SEEDS = Number(process.env.TABLEMAX_URI_SEEDS) || 50;
    const GROUPS = 10;
    const PER = Math.ceil(SEEDS / GROUPS);
    for (let g = 0; g < GROUPS; g++) {
      test(`seeds ${g * PER + 1} to ${(g + 1) * PER}: 60 edits each, at any position`, () => {
        for (let seed = g * PER + 1; seed <= Math.min((g + 1) * PER, SEEDS); seed++) replay(seed);
      }, 120_000);
    }
    test.runIf(process.env.TABLEMAX_URI_SEED !== undefined)("replay of the seed in TABLEMAX_URI_SEED", () => {
      replay(Number(process.env.TABLEMAX_URI_SEED));
    }, 120_000);
  });

  test.each([
    // A ":" typed in the credentials before the hidden part starts the password there.
    ["mongodb://alice:secret", [[12, 12, ":"]], `mongodb://al:${"•".repeat(10)}`],
    ["mongodb://:Z", [[10, 10, ":a"]], "mongodb://:•••"],
    ["mongodb://:secret", [[10, 10, "𝔸:"]], `mongodb://𝔸:${"•".repeat(7)}`],
    ["mongodb://iZZ0::a", [[11, 11, ":a"]], `mongodb://i:${"•".repeat(7)}`],
    ["mongodb://𝔸:x", [[12, 12, "#"], [10, 10, ":,"]], `mongodb://:${"•".repeat(6)}`],
    ["mongodb://al:-,h8db", [[12, 12, "Z:"]], `mongodb://alZ:${"•".repeat(7)}`],
    // Digits before a hidden ":" are no port: hidden too.
    ["mongodb://al:secret", [[12, 12, ":12"]], `mongodb://al:${"•".repeat(9)}`],
    // A ":" in no credentials position leaves the hidden part where it was.
    ["mongodb://alice:secret", [[12, 12, "/"], [13, 13, ":"]], `mongodb://al/:ice:${"•".repeat(6)}`],
    ["mongodb://alice:secret", [[10, 10, "["], [11, 11, ":"]], `mongodb://[:alice:${"•".repeat(6)}`],
    ["mongodb://alice:secret", [[3, 3, ":"]], `mon:godb://alice:${"•".repeat(6)}`],
  ] as [string, [number, number, string][], string][])("%s, then %j, shows %s (#651)", (start, edits, shown) => {
    mongoForm();
    typeUri(start);
    for (const [from, to, data] of edits) browserEdit("insertText", from, to, data, plainInsert(from, to, data));
    expect(uri().value).toBe(shown);
  });

  test("a masked password is not copied, cut or dragged out of the URI field (#651)", async () => {
    const user = userEvent.setup({ delay: null });
    mongoForm();
    await user.clear(uri());
    await user.type(uri(), "mongodb://alice:secret");
    uri().setSelectionRange(0, uri().value.length);
    for (const type of ["copy", "cut", "dragstart"] as const) {
      const event = new Event(type, { bubbles: true, cancelable: true });
      uri().dispatchEvent(event);
      expect(event.defaultPrevented, type).toBe(true);
    }
    // Outside the mask, the text is copied as usual.
    uri().setSelectionRange(0, "mongodb".length);
    const copy = new Event("copy", { bubbles: true, cancelable: true });
    uri().dispatchEvent(copy);
    expect(copy.defaultPrevented).toBe(false);
  });

  test("the URI field says the password is hidden; nothing announces it (#651)", async () => {
    const user = userEvent.setup({ delay: null });
    mongoForm();
    await user.clear(uri());
    expect(uri()).not.toHaveAccessibleDescription(expect.stringContaining(strings.mongo.passwordHidden));
    await user.type(uri(), "mongodb://alice:secret");
    expect(uri()).toHaveAccessibleDescription(expect.stringContaining(strings.mongo.passwordHidden));
    for (const live of document.querySelectorAll('[aria-live], [role="status"], [role="alert"], [role="log"]')) {
      expect(live.textContent ?? "").not.toContain("secret");
    }
    expect(uri().getAttribute("aria-label") ?? "").not.toContain("secret");
    expect(uri().getAttribute("title") ?? "").not.toContain("secret");
  });

  test("IME composition: the field is left alone while composing, masked at its end (#651)", () => {
    mongoForm();
    typeUri("mongodb://alice:");
    const el = uri();
    el.focus();
    el.setSelectionRange(at, at);
    fireEvent.compositionStart(el);
    act(() => {
      nativeSet.call(el, "mongodb://alice:ひ");
      el.setSelectionRange(el.value.length, el.value.length);
      el.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
    });
    expect(el.value).toBe("mongodb://alice:ひ");
    fireEvent.compositionEnd(el);
    expect(el.value).toBe("mongodb://alice:•");
    expect(el.selectionStart).toBe(el.value.length);
    expect(passwordAfterAt()).toBe("ひ");
  });

  test("blur during a composition: the field is masked again and later edits work (#651)", () => {
    maskedForm("pw");
    const el = uri();
    el.focus();
    el.setSelectionRange(at + 2, at + 2);
    fireEvent.compositionStart(el);
    act(() => {
      nativeSet.call(el, "mongodb://alice:••ひ");
      el.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
    });
    fireEvent.blur(el);
    expect(el.value).toBe("mongodb://alice:••");
    browserEdit("insertText", at + 2, at + 2, "q");
    expect(el.value).toBe("mongodb://alice:•••");
    expect(passwordAfterAt()).toBe("pwq");
  });

  test("off fields look off; the auth database defaults come from the strings", () => {
    mongoForm();
    fireEvent.click(field(strings.mongo.srv));
    expect(field("Port")).toBeDisabled();
    for (const el of [field("Port"), field(strings.mongo.otherHosts), field(strings.mongo.replicaSet)]) {
      expect(el.className).toMatch(/\bdisabled:opacity-50\b/);
    }
    expect(field(strings.mongo.authSource)).toHaveAttribute("placeholder", strings.mongo.defaultAuthSource);
  });

  test("Import from URL… takes a MongoDB URI without any flag", async () => {
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    await importUrl("mongodb://alice:pw@db.example.com:27018/shop?retryWrites=true");
    expect(screen.getByLabelText("Driver")).toHaveValue("mongoDb");
    expect(field("Host")).toHaveValue("db.example.com");
    expect(field("Password")).toHaveValue("pw");
    expect(uri().value).not.toContain("pw@");
  });
});

describe("Redis (experimental, #297)", () => {
  const savedRedis: ConnectionConfig = {
    ...saved,
    id: "r1",
    name: "Cache",
    kind: "redis",
    host: "cache.example.com",
    port: 6380,
    user: "alice",
    database: "2",
    passwordMode: "keyring",
    ssl: { mode: "verifyFull", caFile: null, certFile: null, keyFile: null },
    redis: { separator: ":" },
  };
  const SECRET = "s3cret-Pa55";
  const driverOptions = () =>
    [...(screen.getByLabelText("Driver") as HTMLSelectElement).options].map((o) => o.value);
  const redisForm = () => {
    const view = render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "redis" } });
    return view;
  };
  const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;
  const storage = () => (screen.getByLabelText("Password storage") as HTMLSelectElement).value;
  /** Pastes `text` into `el`; false when the form took the paste (nothing is inserted). */
  const paste = (el: HTMLElement, text: string) =>
    fireEvent.paste(el, { clipboardData: { getData: (type: string) => (type === "text" ? text : "") } });
  const withClipboard = async (run: (writeText: ReturnType<typeof vi.fn>) => Promise<void>) => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    try {
      await run(writeText);
    } finally {
      if (original) Object.defineProperty(navigator, "clipboard", original);
      else delete (navigator as unknown as Record<string, unknown>).clipboard;
    }
  };

  test("redis_hidden_without_flag: nothing of Redis shows without the experimental flag", async () => {
    const { unmount } = render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "mongoDb"]);
    expect(screen.queryByLabelText(strings.redisForm.separator)).toBeNull();
    expect(document.body.textContent).not.toMatch(/redis/i);
    // Its URLs are not valid ones, as before Redis existed: in Import from URL…, and pasted
    // in Host, where the shared handler takes any URL (it never enters the field).
    await importUrl("redis://localhost:6379/2");
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(document.body.textContent).not.toMatch(/redis/i);
    expect(screen.getByLabelText("Driver")).toHaveValue("postgres");
    expect(paste(screen.getByLabelText("Host"), "redis://:s3cretPW@cache.example.com:6379/2")).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent(strings.url.invalid);
    expect(screen.getByLabelText("Driver")).toHaveValue("postgres");
    expect(screen.getByLabelText("Host")).toHaveValue("localhost");
    expect(document.body.textContent).not.toMatch(/redis|s3cretPW/i);
    expect(document.body.innerHTML).not.toContain("s3cretPW");
    unmount();
    // MongoDB (in every build) does not bring Redis.
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    expect(driverOptions()).not.toContain("redis");
    cleanup();
    render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "mongoDb", "redis"]);
    // Offered, not chosen: a new connection still starts on PostgreSQL.
    expect(screen.getByLabelText("Driver")).toHaveValue("postgres");
    expect(screen.queryByLabelText(strings.redisForm.separator)).toBeNull();
  });

  test("a saved Redis connection keeps its driver without the flag, so that it can be read and deleted", () => {
    render(<ConnectionForm connection={savedRedis} onConnect={vi.fn()} />);
    expect(screen.getByLabelText("Driver")).toHaveValue("redis");
    expect(driverOptions()).toContain("redis");
    expect(field("Host")).toHaveValue("cache.example.com");
    expect(field(strings.form.database)).toHaveValue("2");
  });

  test("redis_defaults: port 6379, database 0, separator ':', no password, TLS by host", () => {
    redisForm();
    expect(field("Port")).toHaveValue(6379);
    expect(field("Database")).toHaveValue("");
    expect(field("Database")).toHaveAttribute("placeholder", "0");
    expect(field(strings.redisForm.separator)).toHaveValue(":");
    expect(field("User")).toHaveValue("");
    expect(field("User")).toHaveAttribute("placeholder", "default");
    // No password by default: no password field, and the three storages to choose from.
    expect(storage()).toBe("none");
    expect(screen.queryByLabelText("Password")).toBe(screen.getByLabelText("Password storage"));
    expect(document.querySelector("#cf-password")).toBeNull();
    expect([...(screen.getByLabelText("Password storage") as HTMLSelectElement).options].map((o) => o.value)).toEqual([
      "keyring",
      "ask",
      "none",
    ]);
    // TLS: the four Redis modes, never prefer; disable on a local host, verify-full on a
    // remote one, disable again through SSH, as long as the user picked none.
    expect(sslModes()).toEqual(["disable", "require", "verifyCa", "verifyFull"]);
    expect(sslMode()).toBe("disable");
    fireEvent.change(field("Host"), { target: { value: "cache.example.com" } });
    expect(sslMode()).toBe("verifyFull");
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("disable");
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("verifyFull");
    // A picked mode stays.
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
    fireEvent.change(field("Host"), { target: { value: "localhost" } });
    expect(sslMode()).toBe("require");
    // CA, client certificate and client key can be given.
    for (const what of ["CA certificate", "Client certificate", "Client key"]) {
      expect(screen.getByRole("button", { name: `Browse for ${what}` })).toBeInTheDocument();
    }
    // The same storages for every engine (#608); leaving Redis restores the keyring.
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "postgres" } });
    expect(storage()).toBe("keyring");
    expect([...(screen.getByLabelText("Password storage") as HTMLSelectElement).options].map((o) => o.value)).toEqual([
      "keyring",
      "ask",
      "none",
    ]);
    expect(field("User")).not.toHaveAttribute("placeholder");
  });

  test("a new Redis connection is saved with its settings and no password", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    redisForm();
    await user.type(field("Name"), "Redis local");
    await user.clear(field("Host"));
    await user.type(field("Host"), "127.0.0.1");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    const [config, password, sshSecret] = lastSaved();
    expect(config).toMatchObject({
      kind: "redis",
      name: "Redis local",
      host: "127.0.0.1",
      port: 6379,
      user: "",
      database: null,
      passwordMode: "none",
      ssl: { mode: "disable" },
      ssh: null,
      redis: { separator: ":" },
    });
    expect(config.mongo ?? null).toBeNull();
    expect(password).toBeNull();
    expect(sshSecret).toBeNull();
  });

  test("a password typed with the keyring storage is sent once, apart from the config", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    const { container } = redisForm();
    await user.type(field("Name"), "Cache");
    await user.selectOptions(screen.getByLabelText("Password storage"), "keyring");
    await user.type(field("Password"), SECRET);
    expect(container.innerHTML).not.toContain(SECRET);
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[1]).toBe(SECRET);
    expect(JSON.stringify(lastSaved()[0])).not.toContain(SECRET);
    await waitFor(() => expect(field("Password").value).toBe(""));
  });

  test("database_index_validated: a database that is not an index holds Save, Test and Connect", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    const onConnect = vi.fn();
    render(<ConnectionForm connection={null} redis onConnect={onConnect} />);
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "redis" } });
    await user.type(field("Name"), "Cache");
    for (const bad of ["abc", "-1", "1.5", "2147483648"]) {
      fireEvent.change(field("Database"), { target: { value: bad } });
      expect(screen.getByRole("alert"), bad).toHaveTextContent(strings.redisForm.databaseInvalid);
      expect(field("Database"), bad).toHaveAttribute("aria-invalid", "true");
      for (const name of ["Save", "Test", "Connect"]) {
        await user.click(screen.getByRole("button", { name }));
        expect(screen.getByRole("status"), `${bad} ${name}`).toHaveTextContent(strings.redisForm.databaseInvalid);
      }
    }
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(ipc.connectionTest).not.toHaveBeenCalled();
    expect(onConnect).not.toHaveBeenCalled();
    fireEvent.change(field("Database"), { target: { value: "3" } });
    expect(screen.queryByRole("alert")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0].database).toBe("3");
  });

  test("separator_rejects_backslash: a backslash or more than 8 characters hold Save; empty is a flat list", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    redisForm();
    await user.type(field("Name"), "Cache");
    const separator = () => field(strings.redisForm.separator);
    fireEvent.change(separator(), { target: { value: "\\" } });
    expect(screen.getByRole("alert")).toHaveTextContent(strings.redisForm.separatorBackslash);
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(screen.getByRole("status")).toHaveTextContent(strings.redisForm.separatorBackslash);
    fireEvent.change(separator(), { target: { value: "123456789" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(screen.getByRole("status")).toHaveTextContent(strings.redisForm.separatorTooLong);
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    fireEvent.change(separator(), { target: { value: "" } });
    expect(screen.queryByRole("alert")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0].redis).toEqual({ separator: "" });
    fireEvent.change(separator(), { target: { value: "/" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(2));
    expect(lastSaved()[0].redis).toEqual({ separator: "/" });
  });

  test("pasted_url_fills_fields_and_password: Import from URL… fills the fields and proposes the password", async () => {
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    const { container } = render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    await importUrl(`rediss://default:${SECRET}@h.example:6380/2`);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByLabelText("Driver")).toHaveValue("redis");
    expect(field("Host")).toHaveValue("h.example");
    expect(field("Port")).toHaveValue(6380);
    // The user "default" is the empty user.
    expect(field("User")).toHaveValue("");
    expect(field("Database")).toHaveValue("2");
    expect(field(strings.redisForm.separator)).toHaveValue(":");
    expect(field("Name")).toHaveValue("h.example");
    // rediss:// is TLS with the certificate and the host name verified, and stays so.
    expect(sslMode()).toBe("verifyFull");
    fireEvent.change(field("Host"), { target: { value: "localhost" } });
    expect(sslMode()).toBe("verifyFull");
    // The password is in the password field (a SecretInput), stored in the keyring on Save.
    expect(storage()).toBe("keyring");
    expect(field("Password").value).toBe(SECRET);
    expect(field("Password")).toHaveAttribute("type", "password");
    expect(field("Password")).toHaveAttribute("data-secret");
    // Nowhere else: no visible field, no text, no attribute.
    for (const el of container.querySelectorAll("input:not([data-secret]), select, textarea")) {
      expect((el as HTMLInputElement).value).not.toContain(SECRET);
    }
    expect(container.textContent).not.toContain(SECRET);
    expect(container.innerHTML).not.toContain(SECRET);
    // Saved apart from the config, once.
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[1]).toBe(SECRET);
    expect(JSON.stringify(lastSaved()[0])).not.toContain(SECRET);
    expect(lastSaved()[0]).toMatchObject({ kind: "redis", host: "localhost", port: 6380, database: "2", passwordMode: "keyring" });
  });

  test("a URL without a password leaves a new Redis connection without one; redis:// to a remote host shows the clear-text warning and is not blocked", async () => {
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    await importUrl("redis://cache.example.com");
    expect(screen.getByLabelText("Driver")).toHaveValue("redis");
    expect(storage()).toBe("none");
    expect(document.querySelector("#cf-password")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
    // The TLS state is on screen: the mode, and what it means for this host (the SQL forms' text).
    expect(sslMode()).toBe("disable");
    expect(screen.getByRole("note")).toHaveTextContent(strings.ssl.cleartextWarning);
    // redis:// said "no TLS": it does not turn into verify-full behind the user's back, nor the reverse.
    fireEvent.change(field("Host"), { target: { value: "other.example.com" } });
    expect(sslMode()).toBe("disable");
    // A warning, not a refusal (as PostgreSQL and MySQL with "disable").
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ kind: "redis", ssl: { mode: "disable" }, passwordMode: "none" });
    // Gone on a local host, with a verify mode or through SSH.
    fireEvent.change(field("Host"), { target: { value: "127.0.0.1" } });
    expect(screen.queryByRole("note")).toBeNull();
    fireEvent.change(field("Host"), { target: { value: "cache.example.com" } });
    expect(screen.getByRole("note")).toHaveTextContent(strings.ssl.cleartextWarning);
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
    expect(screen.getByRole("note")).toHaveTextContent(strings.ssl.unverifiedWarning);
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "verifyCa" } });
    expect(screen.queryByRole("note")).toBeNull();
  });

  test("a URL's password moves a Redis connection's storage to the keyring, and says so", async () => {
    render(<ConnectionForm connection={{ ...savedRedis, passwordMode: "ask" }} redis onConnect={vi.fn()} />);
    expect(storage()).toBe("ask");
    await importUrl(`redis://:${SECRET}@localhost`);
    expect(storage()).toBe("keyring");
    expect(field("Password").value).toBe(SECRET);
    expect(screen.getByRole("status")).toHaveTextContent(strings.url.passwordToKeyring);
    // The connection keeps who it is, and its separator.
    expect(field("Name")).toHaveValue("Cache");
    expect(field("User")).toHaveValue("");
    // A URL without a password leaves the storage as chosen.
    cleanup();
    render(<ConnectionForm connection={{ ...savedRedis, passwordMode: "ask" }} redis onConnect={vi.fn()} />);
    await importUrl("redis://localhost");
    expect(storage()).toBe("ask");
    expect(screen.queryByRole("status")).toBeNull();
  });

  test("a redis:// URL pasted in Host never enters the field: the form takes it as an import", () => {
    const { container } = redisForm();
    const host = field("Host");
    // Taken: the default (inserting the text) is prevented.
    expect(paste(host, `  rediss://alice:${SECRET}@cache.example.com:6380/4?sslmode=verify-ca  `)).toBe(false);
    expect(field("Host")).toHaveValue("cache.example.com");
    expect(field("Port")).toHaveValue(6380);
    expect(field("User")).toHaveValue("alice");
    expect(field("Database")).toHaveValue("4");
    expect(sslMode()).toBe("verifyCa");
    expect(storage()).toBe("keyring");
    expect(field("Password").value).toBe(SECRET);
    expect(screen.getByRole("status")).toHaveTextContent(strings.url.passwordToKeyring);
    for (const el of container.querySelectorAll("input:not([data-secret]), select")) {
      expect((el as HTMLInputElement).value).not.toContain(SECRET);
    }
    expect(container.innerHTML).not.toContain(SECRET);
    // A text that is not a URL is pasted as usual.
    expect(paste(host, "cache-2.example.com")).toBe(true);
    // Dropped (dragged text): the same.
    const dropped = fireEvent.drop(host, {
      dataTransfer: { getData: (type: string) => (type === "text" ? `redis://:${SECRET}-2@127.0.0.1/7` : "") },
    });
    expect(dropped).toBe(false);
    expect(field("Host")).toHaveValue("127.0.0.1");
    expect(field("Database")).toHaveValue("7");
    expect(sslMode()).toBe("disable");
    expect(field("Password").value).toBe(`${SECRET}-2`);
    expect(container.innerHTML).not.toContain(SECRET);
    expect(fireEvent.drop(host, { dataTransfer: { getData: () => "cache-3" } })).toBe(true);
  });

  test("a pasted or imported URL that is refused says why without its password, and changes nothing", async () => {
    const logs = (["log", "info", "warn", "error", "debug"] as const).map((m) => vi.spyOn(console, m).mockImplementation(() => {}));
    try {
      const { container } = redisForm();
      fireEvent.change(field("Host"), { target: { value: "kept.example.com" } });
      for (const [url, message] of [
        [`redis://alice:${SECRET}@cache.example.com/abc`, strings.url.redisDatabase],
        [`rediss://alice:${SECRET}@cache.example.com?sslmode=disable`, strings.url.redisTlsConflict],
        [`rediss://alice:${SECRET}@cache.example.com?sslmode=prefer`, strings.url.redisNoPrefer],
        [`redis://alice:${SECRET}@cache.example.com:0`, strings.url.invalid],
      ] as const) {
        expect(paste(field("Host"), url), url).toBe(false);
        expect(screen.getByRole("status"), url).toHaveTextContent(message);
        expect(field("Host"), url).toHaveValue("kept.example.com");
        expect(storage(), url).toBe("none");
        expect(document.body.textContent, url).not.toContain(SECRET);
        expect(container.innerHTML, url).not.toContain(SECRET);
      }
      await importUrl(`redis://alice:${SECRET}@cache.example.com/-1`);
      const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
      expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.url.redisDatabase);
      expect(document.body.textContent).not.toContain(SECRET);
      expect(document.body.innerHTML).not.toContain(SECRET);
      for (const spy of logs) expect(JSON.stringify(spy.mock.calls)).not.toContain(SECRET);
    } finally {
      for (const spy of logs) spy.mockRestore();
    }
  });

  test("a URL typed in Host is not a host: Save, Test, Connect and Copy URL are held, and the password is in no markup nor message (review of #479)", async () => {
    const user = userEvent.setup();
    const onConnect = vi.fn();
    await withClipboard(async (writeText) => {
      const { container } = render(<ConnectionForm connection={savedRedis} redis onConnect={onConnect} />);
      const held = async (typed: string) => {
        await user.clear(field("Host"));
        // Typed, a character at a time: no paste to intercept.
        await user.type(field("Host"), typed);
        expect(field("Host").value, typed).toBe(typed);
        // The shared host rule (`hostProblem`), with its fixed text under the field.
        const alert = screen.getByRole("alert");
        expect(alert, typed).toHaveTextContent(strings.form.hostOnly);
        expect(alert.textContent, typed).not.toContain("s3cretPW");
        expect(field("Host"), typed).toHaveAttribute("aria-invalid", "true");
        expect(field("Host").getAttribute("aria-describedby"), typed).toBe(alert.id);
        // Each button sends the focus back to the field in error instead of acting.
        for (const name of ["Save", "Test", "Connect", "Copy URL"]) {
          await user.click(screen.getByRole("button", { name }));
          expect(field("Host"), `${typed} ${name}`).toHaveFocus();
          expect(screen.queryByRole("status")?.textContent ?? "", `${typed} ${name}`).not.toContain("s3cretPW");
        }
        // The field holds what was typed in its DOM property only: nothing of it is in the markup.
        expect(field("Host"), typed).not.toHaveAttribute("value");
        expect(container.innerHTML, typed).not.toContain("s3cretPW");
        expect(container.textContent, typed).not.toContain("s3cretPW");
      };
      await held("redis://u:s3cretPW@cache.example.com");
      await held(":s3cretPW@h");
      await held("h/s3cretPW");
      await held("h s3cretPW");
      expect(ipc.connectionSave).not.toHaveBeenCalled();
      expect(ipc.connectionTest).not.toHaveBeenCalled();
      expect(onConnect).not.toHaveBeenCalled();
      expect(writeText).not.toHaveBeenCalled();
      // A host again: the message goes and Save works.
      vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
      await user.clear(field("Host"));
      await user.type(field("Host"), "cache-2.example.com");
      expect(screen.queryByRole("alert")).toBeNull();
      expect(field("Host")).not.toHaveAttribute("aria-invalid");
      await user.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
      expect(lastSaved()[0].host).toBe("cache-2.example.com");
    });
  });

  test("with the flag on, a Redis URL pasted or dropped in Host is an import on any draft, before the driver is chosen (review of #479)", () => {
    const { container } = render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    expect(screen.getByLabelText("Driver")).toHaveValue("postgres");
    expect(paste(field("Host"), `redis://:${SECRET}@cache.example.com:6380/3`)).toBe(false);
    expect(screen.getByLabelText("Driver")).toHaveValue("redis");
    expect(field("Host")).toHaveValue("cache.example.com");
    expect(field("Port")).toHaveValue(6380);
    expect(field("Database")).toHaveValue("3");
    expect(storage()).toBe("keyring");
    expect(field("Password").value).toBe(SECRET);
    expect(container.innerHTML).not.toContain(SECRET);
    for (const el of container.querySelectorAll("input:not([data-secret]), select")) {
      expect((el as HTMLInputElement).value).not.toContain(SECRET);
    }
    // From MySQL, dropped.
    cleanup();
    render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mySql" } });
    const dropped = fireEvent.drop(field("Host"), {
      dataTransfer: { getData: (type: string) => (type === "text" ? `rediss://alice:${SECRET}@h.example` : "") },
    });
    expect(dropped).toBe(false);
    expect(screen.getByLabelText("Driver")).toHaveValue("redis");
    expect(field("Host")).toHaveValue("h.example");
    expect(field("User")).toHaveValue("alice");
    expect(field("Password").value).toBe(SECRET);
    expect(document.body.innerHTML).not.toContain(SECRET);
  });

  test("the warnings of a URL pasted in Host are shown, as the import dialog shows them (review of #479)", () => {
    redisForm();
    expect(paste(field("Host"), "redis://localhost:6380/1?timeout=5&password=s3cretPW#frag")).toBe(false);
    expect(field("Port")).toHaveValue(6380);
    const status = screen.getByRole("status");
    expect(status).toHaveTextContent(strings.url.unknownParam("timeout"));
    expect(status).toHaveTextContent(strings.url.secretParamDropped("password"));
    expect(status).toHaveTextContent(strings.url.redisFragmentIgnored);
    expect(status.textContent).not.toContain("s3cretPW");
    // With a password: both are said.
    expect(paste(field("Host"), `rediss://:${SECRET}@h.example?foo=1`)).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent(strings.url.passwordToKeyring);
    expect(screen.getByRole("status")).toHaveTextContent(strings.url.unknownParam("foo"));
    // What the SSL mode line says itself is not said twice.
    expect(paste(field("Host"), "redis://cache.example.com")).toBe(false);
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.getByRole("note")).toHaveTextContent(strings.ssl.cleartextWarning);
    // A URL without warnings clears an earlier line.
    expect(paste(field("Host"), "redis://localhost?foo=1")).toBe(false);
    expect(screen.getByRole("status")).toBeInTheDocument();
    expect(paste(field("Host"), "redis://localhost")).toBe(false);
    expect(screen.queryByRole("status")).toBeNull();
  });

  test("a database index typed with leading zeros is saved in its plain form (review of #479)", async () => {
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
    render(<ConnectionForm connection={savedRedis} redis onConnect={vi.fn()} />);
    fireEvent.change(field("Database"), { target: { value: "007" } });
    expect(screen.queryByRole("alert")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0].database).toBe("7");
    await waitFor(() => expect(field("Database")).toHaveValue("7"));
  });

  test("copy_url_has_no_password: Copy URL writes the Redis URL without the typed password", async () => {
    // Before the clipboard stub: userEvent.setup() installs its own.
    const user = userEvent.setup();
    await withClipboard(async (writeText) => {
      render(<ConnectionForm connection={savedRedis} onConnect={vi.fn()} />);
      await user.type(field("Password"), SECRET);
      await user.click(screen.getByRole("button", { name: "Copy URL" }));
      expect(writeText).toHaveBeenCalledWith("rediss://alice@cache.example.com:6380/2");
      expect(writeText.mock.calls[0][0]).not.toContain(SECRET);
      expect(writeText.mock.calls[0][0]).not.toContain(":@");
      // Without TLS: redis://, and database 0 has no path.
      fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "disable" } });
      fireEvent.change(field("Database"), { target: { value: "" } });
      await user.click(screen.getByRole("button", { name: "Copy URL" }));
      expect(writeText).toHaveBeenLastCalledWith("redis://alice@cache.example.com:6380");
    });
  });

  test("a backend error on Save or Test is shown as it comes; the typed password is not added to it", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValue({ kind: "auth", message: "WRONGPASS invalid username-password pair" });
    const { container } = render(<ConnectionForm connection={savedRedis} onConnect={vi.fn()} />);
    await user.type(field("Password"), SECRET);
    await user.click(screen.getByRole("button", { name: "Test" }));
    expect(await screen.findByText("WRONGPASS invalid username-password pair")).toBeInTheDocument();
    expect(vi.mocked(ipc.connectionTest).mock.calls[0][1]).toBe(SECRET);
    expect(JSON.stringify(vi.mocked(ipc.connectionTest).mock.calls[0][0])).not.toContain(SECRET);
    expect(container.textContent).not.toContain(SECRET);
    expect(container.innerHTML).not.toContain(SECRET);
  });

  test("the Redis form without SSH is as tall as the PostgreSQL one: it fits a 900 px window", () => {
    render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    const sql = formHeight(formOf());
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "redis" } });
    expect(formHeight(formOf())).toBe(sql);
    expect(formHeight(formOf())).toBeLessThanOrEqual(900 - 52);
  });
});

describe("ClickHouse (experimental, plan ClickHouse step 1, Task 12)", () => {
  const savedCh: ConnectionConfig = {
    ...saved,
    id: "ch1",
    name: "Events",
    kind: "clickHouse",
    host: "ch.example.com",
    port: 8443,
    user: "analyst",
    database: "events",
    passwordMode: "keyring",
    ssl: { mode: "verifyFull", caFile: null, certFile: null, keyFile: null },
  };
  const SECRET = "ch-s3cret-Pw";
  const driverOptions = () =>
    [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options].map((o) => o.value);
  const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;
  /** The database's Port (the Over SSH box has a Port of its own). */
  const dbPort = () => document.getElementById("cf-port") as HTMLInputElement;
  const storage = () => (screen.getByLabelText(strings.form.passwordMode) as HTMLSelectElement).value;
  const headerTile = () => document.querySelector("form[data-connection-form] span[aria-hidden='true']");
  const sslNote = () => screen.queryByText(strings.ssl.cleartextWarning, { exact: false });
  /** A new connection's form on ClickHouse, the experimental flag on. */
  const chForm = () => {
    const view = render(<ConnectionForm connection={null} clickhouse onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "clickHouse" } });
    return view;
  };
  const paste = (el: HTMLElement, text: string) =>
    fireEvent.paste(el, { clipboardData: { getData: (type: string) => (type === "text" ? text : "") } });
  const anyCall = () =>
    vi.mocked(ipc.connectionSave).mock.calls.length + vi.mocked(ipc.connectionTest).mock.calls.length;

  test("clickhouse_hidden_without_flag: not offered, nothing names it, its URLs are not valid ones", async () => {
    // Even with every other experimental engine on.
    const { unmount } = render(<ConnectionForm connection={null} sqlserver redis onConnect={vi.fn()} />);
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "sqlServer", "mongoDb", "redis"]);
    expect(document.body.textContent).not.toMatch(/clickhouse/i);
    await importUrl("clickhouse://analyst@ch.example.com:8443/events");
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(within(dialog).getByRole("button", { name: strings.url.open })).toBeDisabled();
    expect(document.body.textContent).not.toMatch(/clickhouse/i);
    fireEvent.click(within(dialog).getByRole("button", { name: strings.url.cancel }));
    // Pasted in Host: refused like any unknown scheme, never inserted, never read as another engine.
    for (const url of [`clickhouse://analyst:${SECRET}@ch.example.com/events`, `http://analyst:${SECRET}@ch.example.com:8123`]) {
      expect(paste(field("Host"), url), url).toBe(false);
      expect(screen.getByRole("status").textContent, url).toBe(strings.url.invalid);
      expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
      expect(field("Host")).toHaveValue("localhost");
    }
    expect(document.body.textContent).not.toMatch(new RegExp(`clickhouse|${SECRET}`, "i"));
    expect(document.body.innerHTML).not.toContain(SECRET);
    unmount();
  });

  test("flags load after the form: closed until they say ClickHouse is on", () => {
    // App renders the form before `ipc.appFlags` answers: every flag is off until then.
    const { rerender } = render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    expect(driverOptions()).not.toContain("clickHouse");
    rerender(<ConnectionForm connection={null} clickhouse onConnect={vi.fn()} />);
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "clickHouse", "mongoDb"]);
    // Offered, not chosen.
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
    cleanup();
    // A saved ClickHouse connection opened before the flags arrive: shown as disabled, then usable.
    const saved = render(<ConnectionForm connection={savedCh} onConnect={vi.fn()} />);
    expect(screen.getByText(strings.clickHouseForm.flagOff)).toBeInTheDocument();
    saved.rerender(<ConnectionForm connection={savedCh} clickhouse onConnect={vi.fn()} />);
    expect(screen.queryByText(strings.clickHouseForm.flagOff)).toBeNull();
    expect(screen.getByLabelText(strings.form.driver)).not.toHaveAttribute("aria-describedby");
  });

  test("a saved ClickHouse connection without the flag: shown, said to be off, never tested, saved or opened", async () => {
    const user = userEvent.setup();
    const onConnect = vi.fn();
    render(<ConnectionForm connection={savedCh} onConnect={onConnect} />);
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("clickHouse");
    expect(driverOptions()).toContain("clickHouse");
    expect(field("Host")).toHaveValue("ch.example.com");
    const note = screen.getByText(strings.clickHouseForm.flagOff);
    expect(note).toHaveAttribute("role", "note");
    expect(screen.getByLabelText(strings.form.driver)).toHaveAttribute("aria-describedby", note.id);
    for (const name of [strings.form.test, strings.form.save, strings.form.connect]) {
      await user.click(screen.getByRole("button", { name }));
      expect(screen.getByRole("status")).toHaveTextContent(strings.clickHouseForm.flagOff);
    }
    expect(anyCall()).toBe(0);
    expect(onConnect).not.toHaveBeenCalled();
    // Copy URL still works: it holds no password, and nothing is sent anywhere.
    const writeText = vi.fn().mockResolvedValue(undefined);
    const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    try {
      await user.click(screen.getByRole("button", { name: strings.form.copyUrl }));
      expect(writeText).toHaveBeenCalledWith("clickhouse://analyst@ch.example.com:8443/events?sslmode=verify-full");
    } finally {
      if (original) Object.defineProperty(navigator, "clipboard", original);
      else delete (navigator as unknown as Record<string, unknown>).clipboard;
    }
    // Switched to another engine by the user, it can be saved as that engine; the switch can be undone.
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "postgres" } });
    expect(screen.queryByText(strings.clickHouseForm.flagOff)).toBeNull();
    expect(driverOptions()).toContain("clickHouse");
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "clickHouse" } });
    expect(screen.getByText(strings.clickHouseForm.flagOff)).toBeInTheDocument();
  });

  test("clickhouse_shown_with_flag: after the other SQL engines; its fields, storages, modes and tile", () => {
    render(<ConnectionForm connection={null} sqlserver clickhouse redis onConnect={vi.fn()} />);
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "sqlServer", "clickHouse", "mongoDb", "redis"]);
    const option = [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options].find((o) => o.value === "clickHouse");
    expect(option?.textContent).toBe(strings.driver.clickHouse);
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "clickHouse" } });
    expect(headerTile()).toHaveTextContent("CH");
    expect(field("Host")).toHaveValue("localhost");
    expect(dbPort().value).toBe("8123");
    // The user's hint is a placeholder: the field stays empty and is sent empty.
    expect(field(strings.form.user)).toHaveValue("");
    expect(field(strings.form.user)).toHaveAttribute("placeholder", strings.clickHouseForm.userPlaceholder);
    expect(field(strings.form.database)).toHaveValue("");
    expect(field(strings.form.database)).toHaveAttribute("placeholder", strings.clickHouseForm.databasePlaceholder);
    expect(storage()).toBe("keyring");
    expect([...(screen.getByLabelText(strings.form.passwordMode) as HTMLSelectElement).options].map((o) => o.value)).toEqual([
      "keyring",
      "ask",
      "none",
    ]);
    expect(sslModes()).toEqual(["disable", "require", "verifyCa", "verifyFull"]);
    expect(sslMode()).toBe("disable");
    // CA, client certificate and key: ClickHouse's TLS is the shared one (tls.rs).
    for (const what of [strings.ssl.caFile, strings.ssl.certFile, strings.ssl.keyFile]) {
      expect(screen.getByRole("button", { name: strings.ssl.browseFor(what) })).toBeInTheDocument();
    }
    // Leaving ClickHouse: the other engine's port, the same storages (#608), no hints.
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "mySql" } });
    expect(dbPort().value).toBe("3306");
    expect(field(strings.form.user)).not.toHaveAttribute("placeholder");
    expect([...(screen.getByLabelText(strings.form.passwordMode) as HTMLSelectElement).options].map((o) => o.value)).toEqual([
      "keyring",
      "ask",
      "none",
    ]);
  });

  test("default_port_follows_tls_until_edited (in the form)", () => {
    chForm();
    const port = () => dbPort().value;
    expect([sslMode(), port()]).toEqual(["disable", "8123"]);
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "verifyFull" } });
    expect(port()).toBe("8443");
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "disable" } });
    expect(port()).toBe("8123");
    cleanup();
    chForm();
    // The default following the host and the tunnel moves it too.
    fireEvent.change(field("Host"), { target: { value: "ch.example.com" } });
    expect([sslMode(), port()]).toEqual(["verifyFull", "8443"]);
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect([sslMode(), port()]).toEqual(["disable", "8123"]);
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect([sslMode(), port()]).toEqual(["verifyFull", "8443"]);
    // A typed port is the user's: TLS changes never move it, and it never moves TLS.
    fireEvent.change(dbPort(), { target: { value: "18443" } });
    expect(sslMode()).toBe("verifyFull");
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "disable" } });
    expect(port()).toBe("18443");
    fireEvent.change(field("Host"), { target: { value: "localhost" } });
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
    expect(port()).toBe("18443");
  });

  test("native_port_warns: 9000 and 9440 are said under Port, without holding Save", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    chForm();
    expect(screen.queryByText(strings.clickHouseForm.nativePort)).toBeNull();
    for (const p of ["9000", "9440"]) {
      fireEvent.change(dbPort(), { target: { value: p } });
      const note = screen.getByText(strings.clickHouseForm.nativePort);
      expect(note).toHaveAttribute("role", "note");
      expect(dbPort()).toHaveAttribute("aria-describedby", note.id);
    }
    await user.type(field(strings.form.name), "native");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ kind: "clickHouse", port: 9440 });
    fireEvent.change(dbPort(), { target: { value: "8123" } });
    expect(screen.queryByText(strings.clickHouseForm.nativePort)).toBeNull();
    expect(dbPort()).not.toHaveAttribute("aria-describedby");
    // Another engine on 9000 is not ClickHouse's to warn about.
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "postgres" } });
    fireEvent.change(dbPort(), { target: { value: "9000" } });
    expect(screen.queryByText(strings.clickHouseForm.nativePort)).toBeNull();
  });

  test("tls_risk_warning_for_remote_http: HTTP to a remote host warns that the password travels in clear", () => {
    chForm();
    fireEvent.change(field("Host"), { target: { value: "ch.example.com" } });
    expect(sslNote()).toBeNull();
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "disable" } });
    const note = sslNote();
    expect(note).toHaveAttribute("role", "note");
    expect(note?.textContent).toBe(`${strings.ssl.cleartextWarning} ${strings.clickHouseForm.passwordInClear}`);
    // Through SSH the tunnel encrypts the way: no warning.
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslNote()).toBeNull();
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    // A local host: none either; require on a remote host: the unverified one.
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
    expect(screen.getByText(strings.ssl.unverifiedWarning)).toBeInTheDocument();
    fireEvent.change(field("Host"), { target: { value: "localhost" } });
    expect(screen.queryByText(strings.ssl.unverifiedWarning)).toBeNull();
    // The other engines' clear-text warning is unchanged.
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "postgres" } });
    fireEvent.change(field("Host"), { target: { value: "db.example.com" } });
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "prefer" } });
    expect(sslNote()?.textContent).toBe(strings.ssl.cleartextWarning);
  });

  test("prefer_becomes_disable: a stored prefer loads as disable, warned about on a remote host; its port is kept", () => {
    const onDirtyChange = vi.fn();
    render(
      <ConnectionForm
        connection={{ ...savedCh, ssl: { ...savedCh.ssl, mode: "prefer" } }}
        clickhouse
        onDirtyChange={onDirtyChange}
        onConnect={vi.fn()}
      />,
    );
    expect(sslMode()).toBe("disable");
    expect(sslModes()).not.toContain("prefer");
    expect(dbPort().value).toBe("8443");
    expect(sslNote()?.textContent).toContain(strings.clickHouseForm.passwordInClear);
    // It is the form's choice now: another edit does not move it, nor dirties the TLS line.
    fireEvent.change(field(strings.form.name), { target: { value: "Events 2" } });
    expect(sslMode()).toBe("disable");
    expect(dbPort().value).toBe("8443");
    cleanup();
    // A local one: disable, nothing to warn about.
    render(<ConnectionForm connection={{ ...savedCh, host: "localhost", ssl: { ...savedCh.ssl, mode: "prefer" } }} clickhouse onConnect={vi.fn()} />);
    expect(sslMode()).toBe("disable");
    expect(sslNote()).toBeNull();
  });

  test("a prefer carried over from another driver is the ClickHouse default for the host, never plain HTTP (review of #558)", () => {
    const pg: ConnectionConfig = { ...saved, host: "ch.example.com", ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null } };
    render(<ConnectionForm connection={pg} clickhouse onConnect={vi.fn()} />);
    expect(sslMode()).toBe("prefer");
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "clickHouse" } });
    expect([sslMode(), dbPort().value]).toEqual(["verifyFull", "8443"]);
    expect(sslNote()).toBeNull();
    // The choice outlives the switch: back on PostgreSQL it is prefer again.
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: "postgres" } });
    expect(sslMode()).toBe("prefer");
  });

  test("through SSH: the shared tunnel lines, disable by default, verify-full still offered and the host kept", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    chForm();
    fireEvent.change(field("Host"), { target: { value: "ch.internal" } });
    fireEvent.click(screen.getByLabelText(strings.ssh.enable));
    expect(sslMode()).toBe("disable");
    const verifyFull = [...(screen.getByLabelText("SSL mode") as HTMLSelectElement).options].find((o) => o.value === "verifyFull");
    expect(verifyFull?.disabled).toBe(false);
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "verifyFull" } });
    expect(dbPort().value).toBe("8443");
    fireEvent.change(screen.getByLabelText(strings.ssh.host), { target: { value: "bastion.example.com" } });
    await user.type(field(strings.form.name), "tunnelled");
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({
      kind: "clickHouse",
      host: "ch.internal",
      port: 8443,
      ssl: { mode: "verifyFull" },
      ssh: { host: "bastion.example.com" },
    });
  });

  test("the password is a SecretInput, sent once to the keyring call; Ask and No password send none", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    chForm();
    await user.type(field(strings.form.name), "ch");
    const password = field(strings.form.password);
    expect(password).toHaveAttribute("data-secret");
    await user.type(password, SECRET);
    expect(password.hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain(SECRET);
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    expect(lastSaved()[0]).toMatchObject({ kind: "clickHouse", user: "", passwordMode: "keyring", database: null });
    expect(JSON.stringify(lastSaved()[0])).not.toContain(SECRET);
    expect(lastSaved()[1]).toBe(SECRET);
    await waitFor(() => expect(password.value).toBe(""));
    for (const mode of ["ask", "none"] as const) {
      fireEvent.change(screen.getByLabelText(strings.form.passwordMode), { target: { value: mode } });
      expect(document.querySelector("#cf-password")).toBeNull();
      await user.click(screen.getByRole("button", { name: strings.form.save }));
      await waitFor(() => expect(lastSaved()[0].passwordMode).toBe(mode));
      expect(lastSaved()[1]).toBeNull();
    }
  });

  test("a failed Test shows the backend's message and nothing of the typed password", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionTest).mockRejectedValue({ kind: "auth", message: "Authentication failed" });
    chForm();
    await user.type(field(strings.form.password), SECRET);
    await user.click(screen.getByRole("button", { name: strings.form.test }));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.cancel }));
    expect(await screen.findByRole("status")).toHaveTextContent("Authentication failed");
    expect(document.body.textContent).not.toContain(SECRET);
    expect(document.body.innerHTML).not.toContain(SECRET);
    expect(vi.mocked(ipc.connectionTest).mock.calls[0][1]).toBe(SECRET);
    expect(JSON.stringify(vi.mocked(ipc.connectionTest).mock.calls[0][0])).not.toContain(SECRET);
  });

  test("Import from URL… with the flag: the fields to save shown, the password masked in its field only", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    render(<ConnectionForm connection={null} clickhouse onConnect={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    await user.click(within(dialog).getByLabelText(strings.url.label));
    await user.paste(`clickhouse://analyst:${SECRET}@ch.example.com/events?readonly=0&max_threads=64`);
    // The dialog names what it drops (no value), says the password will be pre-filled, shows none of it.
    expect(within(dialog).getByText(strings.url.unknownParam("readonly"))).toBeInTheDocument();
    expect(within(dialog).getByText(strings.url.unknownParam("max_threads"))).toBeInTheDocument();
    expect(within(dialog).getByText(strings.url.passwordNote)).toBeInTheDocument();
    expect(document.body.innerHTML).not.toContain(SECRET);
    await user.click(within(dialog).getByRole("button", { name: strings.url.open }));
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("clickHouse");
    expect(field("Host")).toHaveValue("ch.example.com");
    expect(dbPort().value).toBe("8443");
    expect(field(strings.form.user)).toHaveValue("analyst");
    expect(field(strings.form.database)).toHaveValue("events");
    expect(sslMode()).toBe("verifyFull");
    expect(field(strings.form.name)).toHaveValue("events");
    const password = field(strings.form.password);
    expect(password.value).toBe(SECRET);
    expect(password.hasAttribute("value")).toBe(false);
    expect(document.body.innerHTML).not.toContain(SECRET);
    const others = [...document.querySelectorAll("input, select, textarea")].filter((el) => el !== password);
    for (const el of others) expect((el as HTMLInputElement).value).not.toContain(SECRET);
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    const [config, sent] = lastSaved();
    expect(JSON.stringify(config)).not.toMatch(new RegExp(`${SECRET}|readonly|max_threads`));
    expect(sent).toBe(SECRET);
  });

  test("a ClickHouse URL pasted in Host is an import; one typed there holds Save, Test, Connect and Copy URL", async () => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={savedCh} clickhouse onConnect={vi.fn()} />);
    // Pasted (on any driver): taken as an import, never inserted.
    expect(paste(field("Host"), `clickhouse://reader:${SECRET}@ch2.example.com:8123/logs?sslmode=disable`)).toBe(false);
    expect(field("Host")).toHaveValue("ch2.example.com");
    expect(dbPort().value).toBe("8123");
    expect(sslMode()).toBe("disable");
    expect(field(strings.form.password).value).toBe(SECRET);
    // The clear-text warning is under the SSL line; the paste's notice does not repeat it.
    expect(sslNote()).not.toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
    expect(document.body.innerHTML).not.toContain(SECRET);
    // Typed (not pasted): not a host. Held, with the fixed text under Host.
    fireEvent.change(field("Host"), { target: { value: `reader:${SECRET}@ch2.example.com` } });
    expect(screen.getByRole("alert")).toHaveTextContent(strings.form.hostOnly);
    expect(field("Host")).toHaveAttribute("aria-invalid", "true");
    for (const name of [strings.form.test, strings.form.save, strings.form.connect, strings.form.copyUrl]) {
      await user.click(screen.getByRole("button", { name }));
      expect(field("Host")).toHaveFocus();
    }
    expect(anyCall()).toBe(0);
    expect(document.body.innerHTML).not.toContain(SECRET);
  });

  test("copy_url_has_no_password: Copy URL writes clickhouse:// without the typed password", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    try {
      render(<ConnectionForm connection={savedCh} clickhouse onConnect={vi.fn()} />);
      await user.type(field(strings.form.password), SECRET);
      await user.click(screen.getByRole("button", { name: strings.form.copyUrl }));
      expect(writeText).toHaveBeenCalledWith("clickhouse://analyst@ch.example.com:8443/events?sslmode=verify-full");
    } finally {
      if (original) Object.defineProperty(navigator, "clipboard", original);
      else delete (navigator as unknown as Record<string, unknown>).clipboard;
    }
  });

  test("a TLS refusal lowered to Disable moves the port only while it is the previous mode's default (#991)", async () => {
    const NO_TLS = "The server, or something on the network path, refused an encrypted connection (TLS).";
    for (const [port, expected] of [
      [8443, 8123],
      [9443, 9443],
    ] as const) {
      const user = userEvent.setup();
      vi.mocked(ipc.connectionTest).mockReset();
      vi.mocked(ipc.connectionTest)
        .mockRejectedValueOnce({ kind: "tlsUnavailable", message: NO_TLS })
        .mockResolvedValueOnce("24.3");
      const view = render(<ConnectionForm connection={{ ...savedCh, port }} clickhouse onConnect={vi.fn()} />);
      await user.click(screen.getByRole("button", { name: "Test" }));
      const dialog = await screen.findByRole("dialog", { name: strings.tls.unavailableTitle });
      await user.click(within(dialog).getByRole("button", { name: strings.tls.connectUnencrypted }));
      expect(await screen.findByText(/24\.3/)).toBeInTheDocument();
      expect(sslMode()).toBe("disable");
      expect(dbPort().value, String(port)).toBe(String(expected));
      const calls = vi.mocked(ipc.connectionTest).mock.calls;
      expect(calls[1][0].port, String(port)).toBe(expected);
      view.unmount();
    }
  });
});

describe("a URL's password never reaches what is saved, whatever the engine (#483)", () => {
  const PW = "fixture@pass/x";
  const ENC = encodeURIComponent(PW);
  const urls: [string, string][] = [
    ["postgres", `postgresql://app:${ENC}@db.example.com:5433/shop`],
    ["mySql", `mysql://app:${ENC}@db.example.com/shop`],
    ["mariaDb", `mariadb://app:${ENC}@db.example.com/shop`],
    ["sqlServer", `sqlserver://app:${ENC}@db.example.com,1444/shop`],
    ["clickHouse", `clickhouse://app:${ENC}@db.example.com/shop`],
    ["mongoDb", `mongodb+srv://app:${ENC}@db.example.com/shop`],
    ["redis", `rediss://app:${ENC}@db.example.com/2`],
  ];
  const leaks = (text: string) => text.includes(PW) || text.includes(ENC) || text.includes("fixture");
  const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;

  test.each(urls)("%s: pasted in Host, then saved: the password goes apart, once", async (kind, url) => {
    vi.mocked(ipc.connectionSave).mockImplementation(async (c) => ({ ...c, id: "new" }));
    const { container } = render(<ConnectionForm connection={null} sqlserver redis clickhouse onConnect={vi.fn()} />);
    fireEvent.paste(field("Host"), { clipboardData: { getData: (t: string) => (t === "text" ? url : "") } });
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue(kind);
    expect(field("Host")).toHaveValue("db.example.com");
    expect(field(strings.form.password).value).toBe(PW);
    expect(screen.queryByRole("alert")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: strings.form.save }));
    await waitFor(() => expect(ipc.connectionSave).toHaveBeenCalledTimes(1));
    const [config, password] = lastSaved();
    expect(password).toBe(PW);
    expect(leaks(JSON.stringify(config)), JSON.stringify(config)).toBe(false);
    expect(leaks(JSON.stringify(useConnections.getState().items))).toBe(false);
    expect(leaks(container.innerHTML)).toBe(false);
    expect(leaks(JSON.stringify({ ...localStorage }))).toBe(false);
  });

  test.each(urls)("%s: Import from URL… keeps no copy of the pasted text", async (_kind, url) => {
    render(<ConnectionForm connection={null} sqlserver redis clickhouse onConnect={vi.fn()} />);
    await importUrl(url);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(field(strings.form.password).value).toBe(PW);
    // Opened again, the dialog starts empty: the URL lived only in the closed one.
    await userEvent.click(screen.getByRole("button", { name: strings.form.importUrl }));
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    expect((within(dialog).getByLabelText(strings.url.label) as HTMLInputElement).value).toBe("");
    expect(leaks(JSON.stringify({ ...localStorage }))).toBe(false);
  });

  test.each([
    ["postgres", "postgres://app:fixture-pass@db.example.com/shop"],
    ["mySql", "app:fixture-pass@db.example.com"],
    ["mariaDb", "db.example.com;password=fixture-pass"],
    ["mongoDb", "mongodb://app:fixture-pass@db.example.com"],
  ] as const)("%s: a URL typed in Host is held, never saved nor tested", async (kind, typed) => {
    const user = userEvent.setup();
    render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText(strings.form.driver), { target: { value: kind } });
    await user.type(field(strings.form.name), "typed");
    await user.clear(field("Host"));
    await user.type(field("Host"), typed);
    expect(screen.getByRole("alert").textContent).toBe(strings.form.hostOnly);
    for (const name of [strings.form.test, strings.form.save, strings.form.connect]) {
      await user.click(screen.getByRole("button", { name }));
    }
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(ipc.connectionTest).not.toHaveBeenCalled();
    expect(document.body.innerHTML).not.toContain("fixture-pass");
  });
});
