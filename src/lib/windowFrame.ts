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

/**
 * Set to true by Rust (`commands::traffic_lights_script`) on a window it built with the
 * native macOS traffic lights over the toolbar (#158); no other window has it. The name is
 * pinned on both sides (`traffic_lights_global_matches_the_frontend` in commands.rs).
 */
export const TRAFFIC_LIGHTS_GLOBAL = "__TABLEMAX_TRAFFIC_LIGHTS__";

/**
 * Whether this window has the native traffic lights over our toolbar, as Rust built it:
 * macOS without the system title bar. The toolbar is still the title bar (it moves and zooms
 * the window), but the window buttons and the resize borders are the system's: we draw
 * neither, and the toolbar leaves the lights their room. Read from what Rust built, not from
 * the browser's platform: a macOS window with the system title bar has no lights to make
 * room for, and a browser preview on a Mac has none at all.
 */
export function hasTrafficLights(): boolean {
  return (window as unknown as Record<string, unknown>)[TRAFFIC_LIGHTS_GLOBAL] === true;
}
