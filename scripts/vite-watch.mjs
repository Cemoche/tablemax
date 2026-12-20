import { relative, isAbsolute, sep } from "node:path";

/**
 * Whether `file` lies in a checkout nested in `root`, the directory the dev server runs from:
 * `.worktrees/` or `.claude/worktrees/` right under it (CLAUDE.md, one worktree per issue).
 * Their builds write `dist/` and must not reload this dev server (#95). Anchored on `root`, so
 * a server run FROM a worktree (whose own path holds `.worktrees/`) still watches its files
 * and hot-reloads (#608).
 * @param {string} root absolute
 * @param {string} file absolute, as the watcher reports it
 * @returns {boolean}
 */
export function inNestedCheckout(root, file) {
  const rel = relative(root, file);
  if (rel === "" || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) return false;
  const [first, second] = rel.split(/[\\/]/);
  return first === ".worktrees" || (first === ".claude" && second === "worktrees");
}
