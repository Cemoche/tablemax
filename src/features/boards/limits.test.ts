import { expect, test } from "vitest";
import fixture from "../../lib/board-limits.json";
import * as limits from "./limits";

/** `maxSqlBytes` → `MAX_SQL_BYTES`. */
const constantName = (key: string) => key.replace(/[A-Z]/g, (c) => `_${c}`).toUpperCase();

// boards.rs `limits_match_the_shared_fixture` checks the Rust constants against the same file.
test("limits_mirror_the_fixture", () => {
  const fromFixture = Object.fromEntries(Object.entries(fixture).map(([k, v]) => [constantName(k), v]));
  expect({ ...limits }).toEqual(fromFixture);
  // The values of the plan (Global Constraints): a change here is a decision, not a typo.
  expect(fixture).toEqual({
    boardVersion: 1,
    refreshChoices: [1, 2, 5, 10, 30, 60, 300, 900, 1800],
    gridColumns: 12,
    minW: 2,
    minH: 2,
    maxH: 12,
    maxY: 1000,
    maxWidgets: 50,
    maxSqlBytes: 65536,
    maxNameChars: 120,
    maxValueColumns: 6,
    maxColumnChars: 256,
    maxWidgetRows: 1000,
    maxBars: 100,
    maxSamples: 500,
    maxSampleColumns: 32,
    widgetTimeoutSecs: 30,
  });
});
