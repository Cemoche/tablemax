import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { inNestedCheckout } from "./vite-watch.mjs";

// #608: the dev server ignores the checkouts nested in the one it runs from (#95), and only
// those: run from a worktree, whose own path holds `.worktrees/`, it still sees its files.
describe("inNestedCheckout", () => {
  const main = join("/home/demo/tablemax");
  const worktree = join(main, ".worktrees", "issue-1");

  it("ignores the worktrees nested in the main checkout", () => {
    expect(inNestedCheckout(main, join(main, ".worktrees", "issue-1", "dist", "index.html"))).toBe(true);
    expect(inNestedCheckout(main, join(main, ".claude", "worktrees", "x", "src", "App.tsx"))).toBe(true);
    expect(inNestedCheckout(main, join(main, ".worktrees"))).toBe(true);
  });

  it("watches the main checkout's own files", () => {
    expect(inNestedCheckout(main, join(main, "src", "App.tsx"))).toBe(false);
    expect(inNestedCheckout(main, join(main, ".claude", "settings.json"))).toBe(false);
    expect(inNestedCheckout(main, main)).toBe(false);
  });

  it("watches a worktree's own files when the server runs from it", () => {
    expect(inNestedCheckout(worktree, join(worktree, "src", "App.tsx"))).toBe(false);
    expect(inNestedCheckout(worktree, join(worktree, "index.html"))).toBe(false);
    // Files outside its root are not its business.
    expect(inNestedCheckout(worktree, join(main, "src", "App.tsx"))).toBe(false);
  });

  it("ignores checkouts nested in a worktree too", () => {
    expect(inNestedCheckout(worktree, join(worktree, ".worktrees", "issue-2", "src", "a.ts"))).toBe(true);
  });
});
