import { readFileSync } from "node:fs";
import { join } from "node:path";

// The stacking scale of src/index.css (#425), read from the file itself so a test follows the
// real scale and never carries a second copy of the numbers.
const css = readFileSync(join(__dirname, "..", "index.css"), "utf8");
const SCALE = new Map<string, number>(
  [...css.matchAll(/--z-([\w-]+):\s*(\d+);/g)].map((m) => [m[1], Number(m[2])] as [string, number]),
);

/** The number of an element's named layer (`z-modal`, `z-confirm`...). Throws on none or a raw one. */
export function zLayer(el: Element): number {
  const classes = (el.getAttribute("class") ?? "").split(/\s+/);
  const named = classes
    .map((c) => /^z-([a-z][\w-]*)$/.exec(c)?.[1])
    .filter((n): n is string => n !== undefined && SCALE.has(n));
  if (named.length === 1) return SCALE.get(named[0]) as number;
  const raw = classes.filter((c) => /^-?z-(\d|\[|\(|auto)/.test(c));
  if (raw.length > 0) throw new Error(`raw z class (${raw.join(", ")}), not a named layer of the scale`);
  throw new Error(
    named.length > 1
      ? `several named layers (${named.join(", ")}) on one element`
      : `no named z layer on the element (class="${classes.join(" ")}"); known: ${[...SCALE.keys()].join(", ")}`,
  );
}
