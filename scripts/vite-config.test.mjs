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
