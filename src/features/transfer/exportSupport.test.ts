import { describe, expect, it } from "vitest";

import { exportSupported, resultExportSupported } from "./exportSupport";

describe("exportSupport", () => {
  it("exports tables of every streamed dialect, ClickHouse included", () => {
    for (const d of ["postgres", "mySql", "sqlite", "clickHouse"] as const) expect(exportSupported(d)).toBe(true);
    expect(exportSupported("sqlServer")).toBe(false);
    expect(exportSupported(null)).toBe(false);
  });

  it("exports a SQL result everywhere a table exports, except ClickHouse", () => {
    for (const d of ["postgres", "mySql", "sqlite"] as const) expect(resultExportSupported(d)).toBe(true);
    expect(resultExportSupported("clickHouse")).toBe(false);
    expect(resultExportSupported("sqlServer")).toBe(false);
    expect(resultExportSupported(null)).toBe(false);
  });
});
