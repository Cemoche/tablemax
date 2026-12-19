import { expect, test } from "vitest";
import fixture from "../lib/capabilities.json";
import type { Capabilities, DriverKind } from "../lib/types";
import { documentCapabilities, keyValueCapabilities, sqlCapabilities } from "./workspaces";

// `src/lib/capabilities.json` is `driver::capabilities(kind)` on the wire for every kind;
// driver/mod.rs `capabilities_match_the_shared_fixture` checks it against the Rust side.
// Adding or removing a capability on either side fails one of the two tests until the other
// follows (the Rust test asks for the file, this one for the mirror).

/** The frontend mirror of each kind. */
const mirror: Record<DriverKind, Capabilities> = {
  postgres: sqlCapabilities("postgres"),
  mySql: sqlCapabilities("mySql"),
  // MariaDB shares the MySQL dialect.
  mariaDb: sqlCapabilities("mySql"),
  sqlite: sqlCapabilities("sqlite"),
  sqlServer: sqlCapabilities("sqlServer"),
  clickHouse: sqlCapabilities("clickHouse"),
  mongoDb: documentCapabilities,
  redis: keyValueCapabilities,
};

/** What the mirror leaves off until the connection reports it (the experimental flag is read by the backend). */
const REPORTED_BY_CONNECTION: (keyof Capabilities)[] = ["diagrams"];

test("capabilities_mirror_the_fixture_for_every_kind", () => {
  expect(Object.keys(fixture).sort()).toEqual(Object.keys(mirror).sort());
  for (const [kind, expected] of Object.entries(fixture)) {
    const ours: Capabilities = mirror[kind as DriverKind];
    // Same keys first: a capability on one side only is named in the failure.
    expect(Object.keys(ours).sort(), kind).toEqual(Object.keys(expected).sort());
    const comparable: Partial<Capabilities> = { ...expected };
    for (const key of REPORTED_BY_CONNECTION) {
      // The backend may turn it on; the mirror starts it off, and only so.
      expect(ours[key], `${kind}.${key}`).toBe(false);
      delete comparable[key];
    }
    const mine: Partial<Capabilities> = { ...ours };
    for (const key of REPORTED_BY_CONNECTION) delete mine[key];
    expect(mine, kind).toEqual(comparable);
  }
});
