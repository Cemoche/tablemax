import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import viteConfig from "../vite.config.ts";

// #95: parallel worktrees live inside the repository; their builds must not reload the dev server.
// #608: only those nested in the checkout the server runs from (`scripts/vite-watch.test.mjs`).
describe("vite.config.ts dev server watch", () => {
  const config = viteConfig({ command: "serve", mode: "development" });
  const ignored = /** @type {unknown[]} */ (config.server?.watch?.ignored ?? []);
  const root = join(import.meta.dirname, "..");
  const nested = /** @type {(file: string) => boolean} */ (ignored.find((m) => typeof m === "function"));

  it("ignores **/src-tauri/**", () => {
    expect(ignored).toContain("**/src-tauri/**");
  });

  it.each([[".worktrees", "issue-1"], [".claude", "worktrees", "x"]])("ignores %s/… under its own checkout", (...dirs) => {
    expect(nested(join(root, ...dirs, "dist", "index.html"))).toBe(true);
  });

  it("watches its own files, wherever the checkout lives", () => {
    expect(nested(join(root, "src", "App.tsx"))).toBe(false);
    expect(ignored.some((m) => typeof m === "string" && m.includes("worktrees"))).toBe(false);
  });
});

// #157: WebKitGTK reads woff2 everywhere, so the woff fallbacks of the fontsource CSS are dead weight.
describe("vite.config.ts woff2-only fonts", () => {
  const config = viteConfig({ command: "build", mode: "production" });
  /** @type {any} the plugin under test: Vite's PluginOption union has no common shape. */
  const plugin = (config.plugins ?? []).flat().find((p) => p && "name" in p && p.name === "tablemax-woff2-only");
  const fontsourceCss = "node_modules/@fontsource/jetbrains-mono/latin-400.css";
  const css = readFileSync(join(import.meta.dirname, "..", fontsourceCss), "utf8");

  it("is registered", () => {
    expect(plugin).toBeDefined();
  });

  it("removes only the woff entries of the real fontsource stylesheet", () => {
    const out = plugin.transform(css, `/app/${fontsourceCss}`).code;
    const srcs = (/** @type {string} */ text) => [...text.matchAll(/url\(([^)]*)\)\s*format\((['"])(\w+)\2\)/g)].map((m) => m[3]);
    expect(srcs(css)).toContain("woff");
    expect(srcs(out)).toEqual(srcs(css).filter((format) => format !== "woff"));
    expect(srcs(out)).toContain("woff2");
    expect(out.replace(/\s+/g, "")).toContain("font-family:'JetBrainsMono'");
  });

  it("leaves other stylesheets alone", () => {
    expect(plugin.transform(css, "/app/src/index.css")).toBeNull();
  });
});

// #376: the data font is bundled from @fontsource/jetbrains-mono; every imported face must exist
// with its file, and the italic faces (NULL / DEFAULT placeholders in the grid) must be real ones.
describe("bundled JetBrains Mono faces (src/main.tsx)", () => {
  const root = join(import.meta.dirname, "..");
  const pkg = join(root, "node_modules/@fontsource/jetbrains-mono");
  const main = readFileSync(join(root, "src/main.tsx"), "utf8");
  const imports = [...main.matchAll(/^import "@fontsource\/jetbrains-mono\/([\w-]+\.css)";/gm)].map((m) => m[1]);

  const faces = imports.flatMap((file) => {
    const css = readFileSync(join(pkg, file), "utf8");
    return [...css.matchAll(/@font-face\s*{([^}]*)}/g)].map((m) => ({
      file,
      style: /font-style:\s*(\w+)/.exec(m[1])?.[1],
      weight: /font-weight:\s*(\d+)/.exec(m[1])?.[1],
      display: /font-display:\s*(\w+)/.exec(m[1])?.[1],
      urls: [...m[1].matchAll(/url\(([^)]*)\)/g)].map((u) => u[1]),
    }));
  });

  it.each([
    ["normal", "400"],
    ["normal", "500"],
    ["italic", "400"],
  ])("declares the %s %s face for latin and latin-ext", (style, weight) => {
    const files = faces.filter((f) => f.style === style && f.weight === weight).map((f) => f.file);
    expect(files.sort()).toEqual([`latin-${weight}${style === "italic" ? "-italic" : ""}.css`, `latin-ext-${weight}${style === "italic" ? "-italic" : ""}.css`].sort());
  });

  it("gives every face a font-display and a woff2 file that exists", () => {
    expect(faces.length).toBeGreaterThan(0);
    for (const f of faces) {
      expect(f.display).toBe("swap");
      const woff2 = f.urls.find((u) => u.endsWith(".woff2"));
      if (woff2 === undefined) throw new Error(`${f.file}: no woff2 url in the face`);
      expect(existsSync(join(pkg, woff2)), `${f.file}: ${woff2}`).toBe(true);
      expect(f.urls.every((u) => u.startsWith("./files/")), "no remote font URL").toBe(true);
    }
  });
});
