import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
import { INTERFACE_SCALE_PERCENTS } from "../settings/bounds";
import { TRAFFIC_LIGHTS_INSET } from "./toolbarStyles";

/** Tailwind's spacing unit, in px (`--spacing`, 0.25rem). */
const SPACING = 4;
/** AppKit: three buttons 14 pt wide, 20 pt apart, so 54 pt from the first one's left edge. */
const LIGHTS_WIDTH = 14 + 2 * 20;
/** The least room between the lights and the toolbar's first button, in points. */
const CLEARANCE = 8;

test("the room kept for the traffic lights clears them at every interface size", () => {
  // The macOS window config says where the lights start; the interface size zooms our px,
  // not the lights, so the smallest size is the tight one.
  const conf = JSON.parse(readFileSync("src-tauri/tauri.macos.conf.json", "utf8"));
  const { x } = conf.app.windows[0].trafficLightPosition as { x: number; y: number };
  const left = /(?:^| )pl-(\d+(?:\.\d+)?)(?: |$)/.exec(TRAFFIC_LIGHTS_INSET);
  expect(left, TRAFFIC_LIGHTS_INSET).not.toBeNull();
  const inset = Number(left?.[1]) * SPACING;
  const smallest = Math.min(...INTERFACE_SCALE_PERCENTS) / 100;
  expect(inset * smallest).toBeGreaterThanOrEqual(x + LIGHTS_WIDTH + CLEARANCE);
  // One side each, never `px-*` with it: two utilities for one side would leave the winner
  // to Tailwind's ordering.
  expect(TRAFFIC_LIGHTS_INSET.split(" ").sort()).toEqual([`pl-${left?.[1]}`, "pr-2.5"].sort());
});
