/**
 * Set by Rust before any script of the page runs (`commands::title_bar_script`, an
 * initialization script of each window): true when it built this window with the system
 * title bar, false when frameless. The name is pinned on both sides
 * (`title_bar_global_matches_the_frontend` in commands.rs).
 */
export const SYSTEM_TITLE_BAR_GLOBAL = "__TABLEMAX_SYSTEM_TITLE_BAR__";

/**
 * Whether this window has the system title bar, as Rust built it (#153): known from the
 * first frame, whatever the settings load does, and fixed until the next start. Unknown (no
 * script: a browser preview) counts as frameless, so our own title bar is drawn: two title
 * bars beat none.
 */
export function hasSystemTitleBar(): boolean {
  return (window as unknown as Record<string, unknown>)[SYSTEM_TITLE_BAR_GLOBAL] === true;
}
