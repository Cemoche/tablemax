import { expect, test, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import { UrlImportDialog } from "./UrlImportDialog";
import { expectModalFocus } from "../../test/modalFocus";

test("shows warnings and returns the config and password", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  render(<UrlImportDialog onResult={onResult} onCancel={vi.fn()} />);
  expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
  await user.type(screen.getByLabelText("Connection URL"), "mysql://root:pw@127.0.0.1/app?foo=1");
  expect(screen.getByText('unknown parameter "foo"')).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledWith(expect.objectContaining({ kind: "mySql", port: 3306 }), "pw", false);
});

test("an invalid URL shows an error and cannot be opened", async () => {
  const user = userEvent.setup();
  render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText("Connection URL"), "redis://x");
  expect(screen.getByRole("alert")).toHaveTextContent("Not a valid connection URL");
  expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
});

test("a SQL Server URL is refused while the experimental flag is off, and taken with it", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  const off = render(<UrlImportDialog onResult={onResult} onCancel={vi.fn()} />);
  for (const url of ["sqlserver://sa@db.example.com/shop", "  MSSQL://sa:pw@db.example.com:1433/shop"]) {
    await user.clear(screen.getByLabelText(strings.url.label));
    await user.type(screen.getByLabelText(strings.url.label), url);
    // The same answer as any unknown scheme: nothing names the engine.
    expect(screen.getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(screen.getByRole("alert")).not.toHaveTextContent(/sql server/i);
    expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
  }
  expect(onResult).not.toHaveBeenCalled();
  off.unmount();
  render(<UrlImportDialog sqlserver onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText(strings.url.label), "mssql://sa:pw@db.example.com/shop");
  expect(screen.queryByRole("alert")).toBeNull();
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledWith(
    expect.objectContaining({ kind: "sqlServer", host: "db.example.com", port: 1433, database: "shop" }),
    "pw",
    false,
  );
});

test("a ClickHouse URL is not a valid URL while ClickHouse is experimental and off (nothing names it), taken when on", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  // Off: also with every other experimental engine on.
  const off = render(<UrlImportDialog mongodb sqlserver redis onResult={onResult} onCancel={vi.fn()} />);
  for (const url of ["clickhouse://analyst:ch-s3cret@ch.example.com/events", "  CLICKHOUSE://ch.example.com"]) {
    await user.clear(screen.getByLabelText(strings.url.label));
    await user.type(screen.getByLabelText(strings.url.label), url);
    expect(screen.getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(document.body.textContent).not.toMatch(/clickhouse|ch-s3cret/i);
    expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
  }
  expect(onResult).not.toHaveBeenCalled();
  off.unmount();
  render(<UrlImportDialog clickhouse onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText(strings.url.label), "clickhouse://analyst:ch-s3cret@ch.example.com/events?sslmode=require");
  expect(screen.queryByRole("alert")).toBeNull();
  // What the URL risks is said before it is opened; the password, never.
  expect(screen.getByText(strings.ssl.unverifiedWarning)).toBeInTheDocument();
  expect(document.body.innerHTML).not.toContain("ch-s3cret");
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledWith(
    expect.objectContaining({ kind: "clickHouse", host: "ch.example.com", port: 8443, database: "events", ssl: expect.objectContaining({ mode: "require" }) }),
    "ch-s3cret",
    true,
  );
});

test("Escape cancels and takes the press (the connection form behind ignores it, #118)", () => {
  const onCancel = vi.fn();
  render(<UrlImportDialog onResult={vi.fn()} onCancel={onCancel} />);
  expect(fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" })).toBe(false);
  expect(onCancel).toHaveBeenCalledTimes(1);
});

test("the URL field masks the password until Show is pressed (#28)", async () => {
  const user = userEvent.setup();
  const { container } = render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  const field = screen.getByLabelText(strings.url.label) as HTMLInputElement;
  await user.type(field, "postgresql://me:s3cret@localhost/app");
  // The control is masked (the webview draws bullets), and the URL is in no text or attribute.
  expect(field.type).toBe("password");
  expect(container.innerHTML).not.toContain("s3cret");
  const toggle = screen.getByRole("button", { name: strings.url.show });
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(toggle).toHaveAttribute("data-tooltip", strings.url.show);
  await user.click(toggle);
  expect(field.type).toBe("text");
  expect(field.value).toBe("postgresql://me:s3cret@localhost/app");
  // A toggle keeps its name; only aria-pressed changes.
  expect(screen.getByRole("button", { name: strings.url.show })).toHaveAttribute("aria-pressed", "true");
  await user.click(toggle);
  expect(field.type).toBe("password");
  expect(toggle).toHaveAttribute("aria-pressed", "false");
});

test("the password never appears in the warnings or the note (#28)", async () => {
  const user = userEvent.setup();
  const { container } = render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText(strings.url.label), "mysql://root:s3cret@127.0.0.1/app?foo=1&sslmode=allow");
  expect(screen.getByText(strings.url.passwordNote)).toBeInTheDocument();
  expect(screen.getByText('unknown parameter "foo"')).toBeInTheDocument();
  expect(container.innerHTML).not.toContain("s3cret");
});

test("a MongoDB URI is refused while MongoDB is experimental and off, taken when on (#70)", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  const { unmount } = render(<UrlImportDialog onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText("Connection URL"), "mongodb://db.example.com/shop");
  expect(screen.getByRole("alert")).toHaveTextContent(strings.url.invalid);
  expect(screen.getByRole("alert").textContent).not.toMatch(/MongoDB|EXPERIMENTAL/i);
  expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
  unmount();
  render(<UrlImportDialog mongodb onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText("Connection URL"), "mongodb://db.example.com/shop");
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledWith(expect.objectContaining({ kind: "mongoDb", host: "db.example.com" }), null, true);
});

test("a Redis URL is not a valid URL while Redis is experimental and off (nothing names it), taken when on (#297)", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  const { unmount, container } = render(<UrlImportDialog onResult={onResult} onCancel={vi.fn()} />);
  // unix: too: without the flag every message is the one from before Redis existed (review of #479).
  for (const url of [
    "redis://cache.example.com/2",
    "rediss://alice:s3cret@cache.example.com:6380/2",
    " REDIS://h",
    "unix:///run/redis.sock",
    "redis+unix://:s3cret@/run/redis.sock",
    "rediss+unix:///run/redis.sock",
  ]) {
    await user.clear(screen.getByLabelText("Connection URL"));
    await user.type(screen.getByLabelText("Connection URL"), url);
    expect(screen.getByRole("alert"), url).toHaveTextContent(strings.url.invalid);
    expect(document.body.textContent, url).not.toMatch(/redis|unix/i);
    expect(screen.getByRole("button", { name: strings.url.open }), url).toBeDisabled();
    // Nothing of a refused URL is offered: no password note.
    expect(screen.queryByText(strings.url.passwordNote), url).toBeNull();
    expect(container.innerHTML, url).not.toContain("s3cret");
  }
  await user.type(screen.getByLabelText("Connection URL"), "{Enter}");
  expect(onResult).not.toHaveBeenCalled();
  unmount();

  render(<UrlImportDialog redis onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText("Connection URL"), "rediss://alice:s3cret@cache.example.com:6380/2");
  expect(screen.getByText(strings.url.passwordNote)).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledTimes(1);
  const [config, password, sslExplicit] = onResult.mock.calls[0];
  expect(config).toMatchObject({ kind: "redis", host: "cache.example.com", port: 6380, user: "alice", database: "2" });
  expect(config.ssl.mode).toBe("verifyFull");
  expect(password).toBe("s3cret");
  expect(sslExplicit).toBe(true);
  // The password travels apart: it is not in the fields that get saved.
  expect(JSON.stringify(config)).not.toContain("s3cret");
});

test("a Redis URL that is refused shows why, never its password: not on screen, not in the markup, not in a log (#297)", async () => {
  const user = userEvent.setup();
  const secret = "s3cret-Pa55";
  const logs = (["log", "info", "warn", "error", "debug"] as const).map((m) => vi.spyOn(console, m).mockImplementation(() => {}));
  try {
    const { container } = render(<UrlImportDialog redis onResult={vi.fn()} onCancel={vi.fn()} />);
    const field = screen.getByLabelText("Connection URL");
    for (const [url, message] of [
      [`redis://alice:${secret}@cache.example.com/abc`, strings.url.redisDatabase],
      [`redis://alice:${secret}@cache.example.com/-1`, strings.url.redisDatabase],
      [`redis://alice:${secret}@cache.example.com/2147483648`, strings.url.redisDatabase],
      [`rediss://alice:${secret}@cache.example.com?sslmode=disable`, strings.url.redisTlsConflict],
      [`rediss://alice:${secret}@cache.example.com?sslmode=prefer`, strings.url.redisNoPrefer],
      [`redis://alice:${secret}@cache.example.com:99999`, strings.url.invalid],
      [`redis://alice:${secret}@`, strings.url.invalid],
      [`unix://alice:${secret}@/run/redis.sock`, strings.url.unixRefused],
    ] as const) {
      await user.clear(field);
      // Pasted in one go, as a URL is.
      await user.click(field);
      await user.paste(url);
      expect(screen.getByRole("alert"), url).toHaveTextContent(message);
      expect(screen.getByRole("button", { name: strings.url.open }), url).toBeDisabled();
      expect(document.body.textContent, url).not.toContain(secret);
      expect(container.innerHTML, url).not.toContain(secret);
    }
    // A URL to a remote host without TLS is taken, and the warning says what it means.
    await user.clear(field);
    await user.click(field);
    await user.paste(`redis://alice:${secret}@cache.example.com?password=${secret}`);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByText(strings.ssl.cleartextWarning)).toBeInTheDocument();
    expect(screen.getByText(strings.url.secretParamDropped("password"))).toBeInTheDocument();
    expect(document.body.textContent).not.toContain(secret);
    expect(container.innerHTML).not.toContain(secret);
    for (const spy of logs) {
      expect(JSON.stringify(spy.mock.calls)).not.toContain(secret);
    }
  } finally {
    for (const spy of logs) spy.mockRestore();
  }
});

test("focus: Tab and Shift+Tab stay inside, even from the body, and closing gives the focus back to the opener (#42)", async () => {
  await expectModalFocus(
    <UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />,
  );
});

test("a remote URL without sslmode says the SSL mode it gets (#588)", async () => {
  const user = userEvent.setup();
  render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText(strings.url.label), "postgresql://u@db.example.test/app");
  expect(screen.getByText(strings.url.sslModeDefault(strings.ssl.modes.verifyFull))).toBeInTheDocument();
});
