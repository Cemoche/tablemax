import { readFileSync } from "node:fs";
import { expect, test } from "vitest";

// The Content Security Policy of the app (#757): `default-src 'self'` does not cover
// `form-action` or `base-uri`, and `frame-src` / `object-src` only implicitly, so each is set
// on its own. Tauri adds its nonces and hashes to `script-src` / `style-src` at build time and
// touches nothing else. Read as text from src-tauri/tauri.conf.json, like zIndex.test.ts.

const conf = JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8")) as {
  app: { security: { csp: string } };
};

function parse(csp: string): Map<string, string[]> {
  const out = new Map<string, string[]>();
  for (const part of csp.split(";")) {
    const [name, ...values] = part.trim().split(/\s+/);
    if (!name) continue;
    expect(out.has(name), `directive ${name} is repeated`).toBe(false);
    out.set(name, values);
  }
  return out;
}

const policy = parse(conf.app.security.csp);

/** Directives with no source at all: anything wider (`'self'`, a host, `*`) fails. */
const NONE = ["form-action", "base-uri", "object-src", "frame-src", "frame-ancestors"] as const;

/** The only non-self origins the app talks to: the IPC of Tauri (macOS / Linux, Windows). */
const IPC = ["ipc:", "http://ipc.localhost"];

test.each(NONE)("%s is 'none'", (name) => {
  expect(policy.get(name), `${name} is missing or wider than 'none'`).toEqual(["'none'"]);
});

test("default-src is 'self'", () => {
  expect(policy.get("default-src")).toEqual(["'self'"]);
});

test("no remote origin in any directive", () => {
  for (const [name, values] of policy) {
    for (const v of values) {
      if (v.startsWith("'") || IPC.includes(v) || v === "data:") continue;
      expect.fail(`${name} allows ${v}`);
    }
  }
  // data: only for images (inline icons), never for scripts, frames or connections.
  for (const [name, values] of policy) {
    if (name !== "img-src") expect(values, name).not.toContain("data:");
  }
});
