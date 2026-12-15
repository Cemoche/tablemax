import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import viteConfig from "../vite.config.ts";

// #95: parallel worktrees live inside the repository; their builds must not reload the dev server.
describe("vite.config.ts dev server watch", () => {
  const config = viteConfig({ command: "serve", mode: "development" });
  const ignored = config.server?.watch?.ignored;

  it.each(["**/src-tauri/**", "**/.worktrees/**", "**/.claude/worktrees/**"])("ignores %s", (glob) => {
    expect(ignored).toContain(glob);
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
