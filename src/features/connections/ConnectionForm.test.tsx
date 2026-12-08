import { beforeEach, describe, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as ipc from "../../lib/ipc";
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

test("identity edit without password shows inline re-enter message", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionSave).mockRejectedValue({ kind: "auth", message: "password required" });
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.clear(screen.getByLabelText("Host"));
  await user.type(screen.getByLabelText("Host"), "127.0.0.1");
  await user.click(screen.getByRole("button", { name: "Save" }));
  expect(await screen.findByText("Re-enter the password to apply this change")).toBeInTheDocument();
  expect(screen.queryByRole("dialog")).toBeNull();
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

test("Save asking for the SSH password again shows an inline message", async () => {
  const user = userEvent.setup();
  const withSsh: ConnectionConfig = {
    ...saved,
    ssh: { host: "bastion", port: null, user: null, auth: "password", keyFile: null, secretMode: "keyring" },
  };
  vi.mocked(ipc.connectionSave).mockRejectedValue({ kind: "auth", message: "ssh password required" });
  render(<ConnectionForm connection={withSsh} onConnect={vi.fn()} />);
  await user.type(screen.getByLabelText("SSH host"), "2");
  await user.click(screen.getByRole("button", { name: "Save" }));
  expect(await screen.findByText(strings.form.sshPasswordRequired)).toBeInTheDocument();
  expect(screen.queryByRole("dialog")).toBeNull();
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
    .mockRejectedValueOnce({ kind: "auth", message: "ssh passphrase required" })
    .mockResolvedValueOnce("16.4");
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  const dialog = await screen.findByRole("dialog", { name: "Key passphrase required" });
  await user.type(within(dialog).getByLabelText("Passphrase"), "pp{Enter}");
  expect(await screen.findByText(/16\.4/)).toBeInTheDocument();
  expect(vi.mocked(ipc.connectionTest).mock.calls[1].slice(1)).toEqual([null, "pp", null]);
});

test("Test shows the changed host key explanation", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.connectionTest).mockRejectedValueOnce({ kind: "hostKeyChanged", message: FP });
  render(<ConnectionForm connection={saved} onConnect={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: "Test" }));
  expect(await screen.findByText(strings.ssh.hostKeyChanged(FP))).toBeInTheDocument();
  expect(screen.queryByRole("dialog")).toBeNull();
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

test("SQL Server is not offered yet: not in the driver list, and its URL is refused (plan SQL Server, Task 7 adds it)", async () => {
  const user = userEvent.setup();
  // Even with the other experimental engine on.
  render(<ConnectionForm connection={null} mongodb onConnect={vi.fn()} />);
  const drivers = [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options];
  expect(drivers.map((o) => o.value)).not.toContain("sqlServer");
  expect(drivers.map((o) => o.textContent)).not.toContain(strings.driver.sqlServer);
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  await user.type(within(dialog).getByLabelText(strings.url.label), "sqlserver://sa@db.example.com/shop");
  expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.url.invalid);
  expect(within(dialog).getByRole("button", { name: strings.url.open })).toBeDisabled();
  expect(screen.getByLabelText(strings.form.driver)).toHaveValue("postgres");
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
      .mockRejectedValueOnce({ kind: "auth", message: "ssh passphrase required" });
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
    render(<ConnectionForm connection={null} mongodb onConnect={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "mongoDb" } });
  };
  const uri = () => screen.getByLabelText(strings.mongo.uri) as HTMLInputElement;
  const typeUri = (text: string) => fireEvent.change(uri(), { target: { value: text } });
  const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;

  test("mongo_hidden_without_flag: MongoDB is offered only with the experimental flag", () => {
    const { unmount } = render(<ConnectionForm connection={null} onConnect={vi.fn()} />);
    expect(driverOptions()).not.toContain("mongoDb");
    expect(screen.queryByLabelText(strings.mongo.uri)).toBeNull();
    unmount();
    render(<ConnectionForm connection={null} mongodb onConnect={vi.fn()} />);
    expect(driverOptions()).toContain("mongoDb");
  });

  test("a saved MongoDB connection keeps its driver without the flag; Copy URL writes its URI", async () => {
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

  test("ldap_without_tls_warns", () => {
    mongoForm();
    expect(sslMode()).toBe("disable");
    expect(screen.queryByText(strings.mongo.ldapCleartext)).toBeNull();
    fireEvent.change(field(strings.mongo.mechanism), { target: { value: "plain" } });
    expect(screen.getByText(strings.mongo.ldapCleartext)).toBeInTheDocument();
    // LDAP authenticates against $external.
    expect(field(strings.mongo.authSource)).toHaveAttribute("placeholder", strings.mongo.externalAuthSource);
    expect(uri().value).toContain("authSource=%24external&authMechanism=PLAIN");
    fireEvent.change(screen.getByLabelText("SSL mode"), { target: { value: "require" } });
    expect(screen.queryByText(strings.mongo.ldapCleartext)).toBeNull();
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
      expect(uri().getAttribute("value"), pasted).toBe("mongodb://alice@db.example.com/shop");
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
    render(<ConnectionForm connection={withCert} mongodb onConnect={vi.fn()} />);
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
    expect(uri().getAttribute("value")).toBe("mongodb://alice:@db.example.com/shop");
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

  test("off fields look off; the auth database defaults come from the strings", () => {
    mongoForm();
    fireEvent.click(field(strings.mongo.srv));
    expect(field("Port")).toBeDisabled();
    for (const el of [field("Port"), field(strings.mongo.otherHosts), field(strings.mongo.replicaSet)]) {
      expect(el.className).toMatch(/\bdisabled:opacity-50\b/);
    }
    expect(field(strings.mongo.authSource)).toHaveAttribute("placeholder", strings.mongo.defaultAuthSource);
  });

  test("Import from URL… takes a MongoDB URI with the flag", async () => {
    render(<ConnectionForm connection={null} mongodb onConnect={vi.fn()} />);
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
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite"]);
    expect(screen.queryByLabelText(strings.redisForm.separator)).toBeNull();
    expect(document.body.textContent).not.toMatch(/redis/i);
    // Its URLs are not valid ones, as before Redis existed, and a URL pasted in Host is
    // left to the field as any text.
    await importUrl("redis://localhost:6379/2");
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(document.body.textContent).not.toMatch(/redis/i);
    expect(screen.getByLabelText("Driver")).toHaveValue("postgres");
    expect(paste(screen.getByLabelText("Host"), "redis://localhost:6379/2")).toBe(true);
    expect(screen.getByLabelText("Driver")).toHaveValue("postgres");
    unmount();
    // MongoDB's flag does not bring Redis.
    render(<ConnectionForm connection={null} mongodb onConnect={vi.fn()} />);
    expect(driverOptions()).not.toContain("redis");
    cleanup();
    render(<ConnectionForm connection={null} redis onConnect={vi.fn()} />);
    expect(driverOptions()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "redis"]);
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
    // The other drivers keep two storages; leaving Redis restores the keyring.
    fireEvent.change(screen.getByLabelText("Driver"), { target: { value: "postgres" } });
    expect(storage()).toBe("keyring");
    expect([...(screen.getByLabelText("Password storage") as HTMLSelectElement).options].map((o) => o.value)).toEqual([
      "keyring",
      "ask",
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
    expect(screen.getByRole("status")).toHaveTextContent(strings.redisForm.passwordToKeyring);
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
    expect(screen.getByRole("status")).toHaveTextContent(strings.redisForm.passwordToKeyring);
    for (const el of container.querySelectorAll("input:not([data-secret]), select")) {
      expect((el as HTMLInputElement).value).not.toContain(SECRET);
    }
    expect(container.innerHTML).not.toContain(SECRET);
    // Anything else is pasted as usual.
    expect(paste(host, "cache-2.example.com")).toBe(true);
    expect(paste(host, "postgresql://u:pw@h/db")).toBe(true);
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
        const alert = screen.getByRole("alert");
        expect(alert, typed).toHaveTextContent(strings.redisForm.hostInvalid);
        expect(field("Host"), typed).toHaveAttribute("aria-invalid", "true");
        expect(field("Host").getAttribute("aria-describedby"), typed).toBe(alert.id);
        for (const name of ["Save", "Test", "Connect", "Copy URL"]) {
          await user.click(screen.getByRole("button", { name }));
          expect(screen.getByRole("status"), `${typed} ${name}`).toHaveTextContent(strings.redisForm.hostInvalid);
          expect(screen.getByRole("status").textContent, `${typed} ${name}`).not.toContain("s3cretPW");
        }
        // The field holds what was typed in its DOM property only: nothing of it is in the markup.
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

  test("the Host field never mirrors its text into the markup, for any driver; a programmatic change still shows", async () => {
    const { container } = render(<ConnectionForm connection={saved} redis onConnect={vi.fn()} />);
    expect(field("Host")).toHaveValue("localhost");
    expect(field("Host")).not.toHaveAttribute("value");
    fireEvent.change(field("Host"), { target: { value: "typed.example.com" } });
    expect(field("Host")).toHaveValue("typed.example.com");
    expect(field("Host")).not.toHaveAttribute("value");
    expect(container.innerHTML).not.toContain("typed.example.com");
    // The draft has it: it follows into what the form computes from the host.
    expect(sslMode()).toBe("verifyFull");
    await importUrl("postgresql://me@imported.example.com/app");
    expect(field("Host")).toHaveValue("imported.example.com");
    expect(field("Host")).not.toHaveAttribute("value");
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
    expect(status).toHaveTextContent(strings.url.unknownParam("password"));
    expect(status).toHaveTextContent(strings.url.redisFragmentIgnored);
    expect(status.textContent).not.toContain("s3cretPW");
    // With a password: both are said.
    expect(paste(field("Host"), `rediss://:${SECRET}@h.example?foo=1`)).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent(strings.redisForm.passwordToKeyring);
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
