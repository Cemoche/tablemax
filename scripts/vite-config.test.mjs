import { describe, expect, it } from "vitest";
import viteConfig from "../vite.config.ts";

// #95: parallel worktrees live inside the repository; their builds must not reload the dev server.
describe("vite.config.ts dev server watch", () => {
  const config = viteConfig({ command: "serve", mode: "development" });
  const ignored = config.server.watch.ignored;

  it.each(["**/src-tauri/**", "**/.worktrees/**", "**/.claude/worktrees/**"])("ignores %s", (glob) => {
    expect(ignored).toContain(glob);
  });
});

// #157: WebKitGTK reads woff2 everywhere, so the woff fallbacks of the fontsource CSS are dead weight.
describe("vite.config.ts woff2-only fonts", () => {
  const config = viteConfig({ command: "build", mode: "production" });
  const plugin = config.plugins.flat().find((p) => p?.name === "tablemax-woff2-only");
  const css = `@font-face {
  font-family: 'JetBrains Mono';
  src: url(./files/jetbrains-mono-latin-400-normal.woff2) format('woff2'), url(./files/jetbrains-mono-latin-400-normal.woff) format('woff');
}`;

  it("is registered", () => {
    expect(plugin).toBeDefined();
  });

  it("drops the woff source of a fontsource stylesheet and keeps woff2", () => {
    const out = plugin.transform(css, "/app/node_modules/@fontsource/jetbrains-mono/latin-400.css");
    expect(out.code).toContain("latin-400-normal.woff2) format('woff2')");
    expect(out.code).not.toMatch(/\.woff\)/);
    expect(out.code).not.toContain("format('woff')");
  });

  it("leaves other stylesheets alone", () => {
    expect(plugin.transform(css, "/app/src/index.css")).toBeNull();
  });
});
