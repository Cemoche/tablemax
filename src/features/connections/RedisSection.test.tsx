import { useState } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { strings } from "../../lib/strings";
import type { ConnectionConfig } from "../../lib/types";
import { blankConnection, driverPatch, normalize } from "./connectionDraft";
import { RedisSection } from "./RedisSection";

beforeEach(() => cleanup());

const start = (over: Partial<ConnectionConfig> = {}): ConnectionConfig =>
  normalize({ ...blankConnection(), ...driverPatch(blankConnection(), "redis"), ...over });

/** The section over a draft of its own; `seen` gets each new draft. */
function Harness({ initial, seen }: { initial: ConnectionConfig; seen: (c: ConnectionConfig) => void }) {
  const [cfg, setCfg] = useState(initial);
  return (
    <RedisSection
      cfg={cfg}
      onPatch={(p) =>
        setCfg((c) => {
          const next = { ...c, ...p };
          seen(next);
          return next;
        })
      }
    />
  );
}

const database = () => screen.getByLabelText(strings.form.database) as HTMLInputElement;
const separator = () => screen.getByLabelText(strings.redisForm.separator) as HTMLInputElement;

test("the database index and the key separator share one line, with their defaults", () => {
  render(<Harness initial={start()} seen={vi.fn()} />);
  // Database 0 is the empty field: its placeholder says so.
  expect(database()).toHaveValue("");
  expect(database()).toHaveAttribute("placeholder", "0");
  expect(database()).toHaveAttribute("inputmode", "numeric");
  expect(separator()).toHaveValue(":");
  expect(separator()).toHaveAttribute("placeholder", strings.redisForm.separatorPlaceholder);
  expect(separator()).toHaveAttribute("data-tooltip", strings.redisForm.separatorHint);
  expect(database().closest("[data-form-row]")).toBe(separator().closest("[data-form-row]"));
  expect(screen.queryByRole("alert")).toBeNull();
  for (const el of [database(), separator()]) {
    expect(el).not.toHaveAttribute("aria-invalid");
    expect(el.className).toContain("focus-visible:focus-ring");
  }
});

test("typing patches the draft: the database as text (empty = none), the separator in the Redis settings", () => {
  const seen = vi.fn();
  render(<Harness initial={start({ redis: { separator: ":" } })} seen={seen} />);
  fireEvent.change(database(), { target: { value: "3" } });
  expect(seen).toHaveBeenLastCalledWith(expect.objectContaining({ database: "3" }));
  fireEvent.change(database(), { target: { value: "" } });
  expect(seen).toHaveBeenLastCalledWith(expect.objectContaining({ database: null }));
  fireEvent.change(separator(), { target: { value: "/" } });
  expect(seen).toHaveBeenLastCalledWith(expect.objectContaining({ redis: { separator: "/" } }));
  // Empty is allowed: a flat list of keys.
  fireEvent.change(separator(), { target: { value: "" } });
  expect(seen).toHaveBeenLastCalledWith(expect.objectContaining({ redis: { separator: "" } }));
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a database that is not an index is said under the line, and tied to its field", () => {
  render(<Harness initial={start()} seen={vi.fn()} />);
  for (const bad of ["abc", "-1", "1.5", "2147483648"]) {
    fireEvent.change(database(), { target: { value: bad } });
    const alert = screen.getByRole("alert");
    expect(alert, bad).toHaveTextContent(strings.redisForm.databaseInvalid);
    expect(database(), bad).toHaveAttribute("aria-invalid", "true");
    expect(database().getAttribute("aria-describedby"), bad).toBe(alert.id);
  }
  fireEvent.change(database(), { target: { value: "15" } });
  expect(screen.queryByRole("alert")).toBeNull();
  expect(database()).not.toHaveAttribute("aria-invalid");
  expect(database()).not.toHaveAttribute("aria-describedby");
});

test("a separator with a backslash, or longer than 8 characters, is said and tied to its field", () => {
  render(<Harness initial={start()} seen={vi.fn()} />);
  fireEvent.change(separator(), { target: { value: "\\" } });
  let alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(strings.redisForm.separatorBackslash);
  expect(separator()).toHaveAttribute("aria-invalid", "true");
  expect(separator().getAttribute("aria-describedby")).toBe(alert.id);
  fireEvent.change(separator(), { target: { value: "123456789" } });
  alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(strings.redisForm.separatorTooLong);
  fireEvent.change(separator(), { target: { value: "12345678" } });
  expect(screen.queryByRole("alert")).toBeNull();
  // Both wrong: both said, each tied to its own field.
  fireEvent.change(database(), { target: { value: "x" } });
  fireEvent.change(separator(), { target: { value: "\\" } });
  expect(screen.getAllByRole("alert")).toHaveLength(2);
  expect(database().getAttribute("aria-describedby")).not.toBe(separator().getAttribute("aria-describedby"));
});

test("a stored connection without Redis settings shows the default separator", () => {
  render(<Harness initial={{ ...start(), redis: null }} seen={vi.fn()} />);
  expect(separator()).toHaveValue(":");
});
