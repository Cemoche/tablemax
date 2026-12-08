import { readFileSync, readdirSync } from "node:fs";
import { join, sep } from "node:path";
import { expect, test } from "vitest";

// Secret fields (#372): React copies a controlled input's value into its `value` attribute,
// so a typed password, SSH password or key passphrase would sit in the markup (innerHTML,
// the inspector). Every password field is a <SecretInput> (src/features/connections/
// SecretInput.tsx), which never hands its value to React: the rule lives in one place, and
// this scan refuses a password input written anywhere else. Read as text, like
// focusRing.test.ts. Lenient on purpose: a type held in a variable (`type={kind}`) is not seen.

const SECRET_INPUT = join("src", "features", "connections", "SecretInput.tsx");

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const path = join(dir, e.name);
    if (e.isDirectory()) return sources(path);
    return /\.(ts|tsx)$/.test(e.name) && !/\.test\.(ts|tsx)$/.test(e.name) ? [path] : [];
  });
}

/**
 * The password inputs a source text writes: `type="password"` (JSX, or `el.type = …` by
 * code), a `type={…}` expression naming "password", a `type: "password"` prop object, or
 * `setAttribute("type", "password")`. Comments are blanked first.
 */
function passwordInputs(source: string): string[] {
  const text = source.replace(/\/\*[\s\S]*?\*\/|(^|[^:"'`\w])\/\/[^\n]*/g, (c) => c.replace(/[^\n]/g, " "));
  const patterns = [
    /\btype\s*=\s*(["'`])password\1/g,
    /\btype\s*=\s*\{[^{}]*(["'`])password\1[^{}]*\}/g,
    /\btype\s*:\s*(["'`])password\1/g,
    /setAttribute\(\s*(["'`])type\1\s*,\s*(["'`])password\2/g,
  ];
  return patterns.flatMap((p) =>
    [...text.matchAll(p)].map((m) => `line ${text.slice(0, m.index).split("\n").length}: ${m[0]}`),
  );
}

test("passwordInputs finds every way to write a password input, not other uses of the word", () => {
  expect(passwordInputs('<input type="password" value={pw} />')).toHaveLength(1);
  expect(passwordInputs("<input type='password' />")).toHaveLength(1);
  expect(passwordInputs('<input type={shown ? "text" : "password"} />')).toHaveLength(1);
  expect(passwordInputs('createElement("input", { type: "password" })')).toHaveLength(1);
  expect(passwordInputs('field.type = "password";')).toHaveLength(1);
  expect(passwordInputs('el.setAttribute("type", "password");')).toHaveLength(1);
  // A secret's kind, a step, an auth mode, a comparison, a comment: no input.
  expect(passwordInputs('export type SecretPromptKind = "password" | "sshPassword";')).toEqual([]);
  expect(passwordInputs('setState({ step: "password" }); const auth: SshAuth = "password";')).toEqual([]);
  expect(passwordInputs('if (field.type === "password") return;')).toEqual([]);
  expect(passwordInputs('// was <input type="password">\n/* type="password" */')).toEqual([]);
});

test("secret_input_only: every password field is a SecretInput (#372)", () => {
  const files = sources("src");
  // The scan must see the app, not an empty or wrong directory.
  expect(files.length).toBeGreaterThan(100);
  expect(files).toContain(SECRET_INPUT);
  // src/test/ is test support, not the app: secretLeaks.ts names password inputs in its selectors.
  const bad = files
    .filter((f) => f !== SECRET_INPUT && !f.startsWith(join("src", "test") + sep))
    .flatMap((f) => passwordInputs(readFileSync(f, "utf8")).map((m) => `${f}: ${m}`));
  expect(bad).toEqual([]);
  // The component is the one place that draws a password field.
  expect(passwordInputs(readFileSync(SECRET_INPUT, "utf8"))).toHaveLength(1);
});

test("secret_input_uncontrolled: SecretInput hands no value to React, autofill and spell checking off (#372)", () => {
  const text = readFileSync(SECRET_INPUT, "utf8");
  const start = text.indexOf("<input");
  expect(start).toBeGreaterThanOrEqual(0);
  expect(text.indexOf("<input", start + 1)).toBe(-1);
  const tag = text.slice(start, text.indexOf("/>", start));
  expect(tag).not.toMatch(/\s(?:value|defaultValue)=/);
  expect(tag).toMatch(/\sautoComplete="off"/);
  expect(tag).toMatch(/\sspellCheck=\{false\}/);
  // Marked for the runtime check of src/test/setup.ts (secretLeaks.ts), revealed or not.
  expect(tag).toMatch(/\sdata-secret=""/);
  // Nor by code: the value property is the only thing it writes (no default value, no attribute).
  expect(text).not.toContain(".defaultValue");
  expect(text).not.toContain("setAttribute(");
});
