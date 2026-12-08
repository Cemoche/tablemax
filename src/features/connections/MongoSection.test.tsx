import { useState } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MONGO_ALLOWED_OPTIONS } from "../../lib/mongoUri";
import { strings } from "../../lib/strings";
import type { ConnectionConfig, MongoSettings } from "../../lib/types";
import { blankConnection, blankMongo, driverPatch, normalize } from "./connectionDraft";
import { MongoHostsRow, MongoSection } from "./MongoSection";

beforeEach(() => cleanup());

const start = (mongo: Partial<MongoSettings> = {}, over: Partial<ConnectionConfig> = {}): ConnectionConfig => {
  const c = normalize({ ...blankConnection(), ...driverPatch(blankConnection(), "mongoDb"), ...over });
  return { ...c, mongo: { ...blankMongo(), ...mongo } };
};

/** The rows over a draft of their own; `seen` gets each new draft. */
function Harness({ initial, seen }: { initial: ConnectionConfig; seen: (c: ConnectionConfig) => void }) {
  const [cfg, setCfg] = useState(initial);
  const onPatch = (p: Partial<ConnectionConfig>) =>
    setCfg((c) => {
      const next = { ...c, ...p };
      seen(next);
      return next;
    });
  return (
    <>
      <MongoHostsRow cfg={cfg} onPatch={onPatch} />
      <MongoSection cfg={cfg} onPatch={onPatch} />
    </>
  );
}

const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;

test("advanced options: only the allowed ones, added, edited and removed", async () => {
  const user = userEvent.setup();
  const seen = vi.fn();
  render(<Harness initial={start()} seen={seen} />);
  const last = () => (seen.mock.calls[seen.mock.calls.length - 1][0] as ConnectionConfig).mongo?.options;
  await user.click(screen.getByRole("button", { name: strings.mongo.addOption }));
  const name = field(strings.mongo.optionName(1)) as unknown as HTMLSelectElement;
  expect([...name.options].map((o) => o.value)).toEqual([...MONGO_ALLOWED_OPTIONS]);
  expect(name.value).toBe(MONGO_ALLOWED_OPTIONS[0]);
  await user.selectOptions(name, "appName");
  await user.type(field(strings.mongo.optionValue(1)), "tm");
  expect(last()).toEqual([["appName", "tm"]]);
  // A second one takes the first name not used yet.
  await user.click(screen.getByRole("button", { name: strings.mongo.addOption }));
  expect(field(strings.mongo.optionName(2))).toHaveValue("readPreference");
  await user.click(screen.getByRole("button", { name: strings.mongo.removeOption("appName") }));
  expect(last()).toEqual([["readPreference", ""]]);
  expect(screen.queryByLabelText(strings.mongo.optionName(2))).toBeNull();
});

test("an option name is used once (readPreferenceTags, a list, may repeat) (review of #280)", async () => {
  const user = userEvent.setup();
  render(<Harness initial={start({ options: [["appName", "tm"]] })} seen={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: strings.mongo.addOption }));
  const second = field(strings.mongo.optionName(2)) as unknown as HTMLSelectElement;
  const off = [...second.options].filter((o) => o.disabled).map((o) => o.value);
  expect(off).toEqual(["appName"]);
  const first = field(strings.mongo.optionName(1)) as unknown as HTMLSelectElement;
  expect([...first.options].filter((o) => o.disabled).map((o) => o.value)).toEqual([second.value]);
  // Every other name taken: the next one is readPreferenceTags, again and again.
  const all = MONGO_ALLOWED_OPTIONS.map((k): [string, string] => [k, "1"]);
  cleanup();
  render(<Harness initial={start({ options: all })} seen={vi.fn()} />);
  await user.click(screen.getByRole("button", { name: strings.mongo.addOption }));
  const added = field(strings.mongo.optionName(all.length + 1)) as unknown as HTMLSelectElement;
  expect(added.value).toBe("readPreferenceTags");
  expect([...added.options].filter((o) => o.disabled).map((o) => o.value)).not.toContain("readPreferenceTags");
});

test("the mechanism picks its auth database: $external for LDAP, else the database or admin", () => {
  const seen = vi.fn();
  render(<Harness initial={start({ authSource: "admin" }, { database: "shop" })} seen={seen} />);
  const mechanism = field(strings.mongo.mechanism) as unknown as HTMLSelectElement;
  expect([...mechanism.options].map((o) => o.textContent)).toEqual([
    strings.mongo.mechanisms.default,
    strings.mongo.mechanisms.scramSha1,
    strings.mongo.mechanisms.scramSha256,
    strings.mongo.mechanisms.plain,
  ]);
  expect(field(strings.mongo.authSource)).toHaveValue("admin");
  fireEvent.change(mechanism, { target: { value: "plain" } });
  expect(field(strings.mongo.authSource)).toHaveValue("");
  expect(field(strings.mongo.authSource)).toHaveAttribute("placeholder", strings.mongo.externalAuthSource);
  fireEvent.change(mechanism, { target: { value: "scramSha256" } });
  expect(field(strings.mongo.authSource)).toHaveAttribute("placeholder", "shop");
  fireEvent.change(field(strings.mongo.authSource), { target: { value: "users" } });
  expect(seen).toHaveBeenLastCalledWith(
    expect.objectContaining({ mongo: expect.objectContaining({ authSource: "users", authMechanism: "scramSha256" }) }),
  );
});

test("other hosts: typed as a list, kept as typed while it means the same hosts", async () => {
  const user = userEvent.setup();
  const seen = vi.fn();
  render(<Harness initial={start()} seen={seen} />);
  await user.type(field(strings.mongo.otherHosts), "h2, h3:27018");
  expect(field(strings.mongo.otherHosts)).toHaveValue("h2, h3:27018");
  expect(seen).toHaveBeenLastCalledWith(
    expect.objectContaining({ mongo: expect.objectContaining({ extraHosts: ["h2:27017", "h3:27018"] }) }),
  );
  // SRV: one DNS name, no other host.
  await user.click(field(strings.mongo.srv));
  expect(seen).toHaveBeenLastCalledWith(
    expect.objectContaining({ mongo: expect.objectContaining({ srv: true, extraHosts: [] }) }),
  );
  expect(field(strings.mongo.otherHosts)).toHaveValue("");
  expect(field(strings.mongo.otherHosts)).toBeDisabled();
});

test("each row keeps the form's label column", () => {
  render(<Harness initial={start()} seen={vi.fn()} />);
  for (const label of [strings.mongo.otherHosts, strings.mongo.authSource, strings.mongo.replicaSet]) {
    const row = field(label).closest("[data-form-row]") as HTMLElement;
    expect(row.className, label).toContain("grid-cols-[104px_minmax(0,1fr)]");
    expect(within(row).getByText(label)).toBeInTheDocument();
  }
});
