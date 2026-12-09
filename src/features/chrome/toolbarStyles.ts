/** Shared looks of the toolbar (spec §5.2: toolbar 52 px, pill groups 34 px, buttons 28–32 px). */

/**
 * The toolbar's sides under the macOS traffic lights (`hasTrafficLights`): its usual 10 px on
 * the right, and on the left 92 px kept free for the lights, the one place that sets this
 * room. Rust puts the close button 20 pt from the window's edge (`TRAFFIC_LIGHTS_X` in
 * commands.rs, repeated by tauri.macos.conf.json) and AppKit lays the three 14 pt buttons
 * 20 pt apart, so they end 74 pt in. Those are points of the screen, which the interface size
 * does not zoom, while it does zoom these 92 px: at the smallest size (90 %) they are still
 * 82 pt, 8 pt clear of the lights (`toolbarStyles.test.ts` checks it against that file).
 */
export const TRAFFIC_LIGHTS_INSET = "pr-2.5 pl-23";

/** Thin monochrome icons (lucide), the size of the mockup's. */
export const ICON = { size: 17, strokeWidth: 1.6 } as const;

/** A rounded group of buttons. */
export const pillGroup =
  "flex h-8.5 shrink-0 items-center rounded-full border border-pill-border bg-pill px-0.75";

/**
 * An icon button inside a pill group without its colour, for a coloured variant
 * (`text-danger-text`): Tailwind orders `.text-icon` after `.text-danger-text` (#129).
 */
export const iconButtonBase =
  "flex h-7 w-8 items-center justify-center rounded-full outline-none hover:bg-seg-sel aria-pressed:bg-seg-sel aria-expanded:bg-seg-sel disabled:text-icon-dim disabled:hover:bg-transparent aria-disabled:text-icon-dim aria-disabled:hover:bg-transparent focus-visible:focus-ring-inset";

/** An icon button inside a pill group: 32 × 28, dimmed when disabled (or aria-disabled), visible focus ring. */
export const iconButton = `${iconButtonBase} text-icon`;
