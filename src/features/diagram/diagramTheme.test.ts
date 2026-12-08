import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, test } from "vitest";
import { buildDiagramTheme, useDiagramTheme } from "./diagramTheme";

afterEach(() => {
  document.documentElement.removeAttribute("data-theme");
});

const TOKENS: Record<string, string> = {
  "--content": "#FFFFFF",
  "--grid-head": "#F5F5F5",
  "--row-a": "#FEFEFE",
  "--text": "#1E1E1E",
  "--text-2": "#6B6B6B",
  "--diagram-line": "#595959",
  "--accent-control": "#0062CC",
  "--diagram-match": "#FFE08A",
  "--accent": "#007AFF",
  "--focus-ring-inner": "#000000",
  "--font-ui": "Inter, sans-serif",
  "--text-md": "13px",
  "--text-sm": "12px",
};

test("reads_tokens_with_fallbacks", () => {
  const asked: string[] = [];
  const theme = buildDiagramTheme((name) => {
    asked.push(name);
    return TOKENS[name] ?? "";
  });
  expect(theme).toEqual({
    bg: "#FFFFFF",
    headerBg: "#F5F5F5",
    bodyBg: "#FEFEFE",
    text: "#1E1E1E",
    text2: "#6B6B6B",
    line: "#595959",
    lineActive: "#0062CC",
    match: "#FFE08A",
    focus: "#007AFF",
    focusInner: "#000000",
    fontName: "600 13px Inter, sans-serif",
    fontRow: "12px Inter, sans-serif",
  });
  // Tokens only: every name asked is a custom property of tokens.css.
  expect(new Set(asked)).toEqual(new Set(Object.keys(TOKENS)));

  // No token at all (a stylesheet that failed to load): system colours, never a palette.
  expect(buildDiagramTheme(() => "")).toEqual({
    bg: "Canvas",
    headerBg: "Canvas",
    bodyBg: "Canvas",
    text: "CanvasText",
    text2: "CanvasText",
    line: "CanvasText",
    lineActive: "CanvasText",
    match: "Canvas",
    focus: "CanvasText",
    focusInner: "Canvas",
    fontName: "600 13px system-ui, sans-serif",
    fontRow: "12px system-ui, sans-serif",
  });

  // One token missing: the nearest one stands in.
  const partial = buildDiagramTheme((name) => (name === "--diagram-line" || name === "--row-a" ? "" : (TOKENS[name] ?? "")));
  expect(partial.line).toBe("#1E1E1E");
  expect(partial.bodyBg).toBe("#FFFFFF");
});

test("theme_is_reread_when_the_theme_changes", async () => {
  let line = "#595959";
  const readVar = (name: string) => (name === "--diagram-line" ? line : (TOKENS[name] ?? ""));
  const { result, rerender, unmount } = renderHook(() => useDiagramTheme(readVar));
  const first = result.current;
  expect(first.line).toBe("#595959");
  // The same object while nothing changes: no redraw.
  rerender();
  expect(result.current).toBe(first);
  line = "#A6A6A6";
  await act(async () => {
    document.documentElement.setAttribute("data-theme", "dark");
    await Promise.resolve();
  });
  expect(result.current.line).toBe("#A6A6A6");
  expect(result.current).not.toBe(first);
  unmount();
});
