import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { DiagramTheme } from "./diagramTheme";
import { ExportMenu, exportFileName } from "./ExportMenu";
import { recordingContext } from "./recordingContext";
import { buildScene, type Scene } from "./scene";
import type { DiagramModel, DiagramNode, Point } from "./types";

vi.mock("../../lib/ipc");

const E = strings.diagram.export;
const PNG_BYTES = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

const THEME: DiagramTheme = {
  bg: "#FFFFFF",
  headerBg: "#F5F5F5",
  bodyBg: "#FFFFFF",
  text: "#1E1E1E",
  text2: "#6B6B6B",
  line: "#595959",
  lineActive: "#0A60FF",
  match: "#FFE08A",
  focus: "#0A60FF",
  focusInner: "#FFFFFF",
  fontName: "600 13px system-ui, sans-serif",
  fontRow: "12px system-ui, sans-serif",
};

function sceneOf(n: number, spread = 200): Scene {
  const nodes: DiagramNode[] = Array.from({ length: n }, (_, i) => ({
    id: `t${i}`,
    kind: "table",
    schema: "public",
    name: `t${i}`,
    rows: [{ name: "id", type: "int4", pk: true, fk: false, nullable: false }],
    moreRows: 0,
  }));
  const model: DiagramModel = { schema: "public", nodes, edges: [] };
  const positions: Record<string, Point> = {};
  nodes.forEach((node, i) => (positions[node.id] = { x: (i % 20) * spread, y: Math.floor(i / 20) * 80 }));
  return buildScene(model, new Map(), positions);
}

beforeEach(() => {
  vi.resetAllMocks();
  // jsdom has no canvas: a recording context, and `toBlob` gives PNG bytes.
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(
    () => recordingContext() as unknown as CanvasRenderingContext2D,
  );
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation(function (done: BlobCallback) {
    done(new Blob([new Uint8Array(PNG_BYTES)]));
  });
});

afterEach(() => {
  vi.restoreAllMocks();
});

const setup = (scene: Scene = sceneOf(3), fileName = "public-diagram") =>
  render(<ExportMenu scene={scene} theme={THEME} fileName={fileName} title="Diagram: public" />);

async function choose(item: string) {
  await userEvent.click(screen.getByRole("button", { name: E.button }));
  await userEvent.click(screen.getByRole("menuitem", { name: item }));
}

/** The export's polite live region. */
const liveStatus = () => document.querySelector<HTMLElement>("[data-export-status]") as HTMLElement;

const sentText = () => new TextDecoder().decode(vi.mocked(ipc.diagramExportSave).mock.calls[0][2]);

test("exports_what_is_shown_not_the_viewport", async () => {
  vi.mocked(ipc.diagramExportSave).mockResolvedValue(null);
  // Tables 10,000 units apart: no view shows them all; the image has every one.
  setup(sceneOf(25, 10_000));
  await choose(E.svg);
  await waitFor(() => expect(ipc.diagramExportSave).toHaveBeenCalledOnce());
  const svg = sentText();
  for (let i = 0; i < 25; i++) expect(svg).toContain(`>t${i}<`);
  // The neutral state: no selection, search or focus colours.
  expect(svg).not.toContain(THEME.lineActive);
  expect(svg).not.toContain(THEME.match);
});

test("sends_bytes_with_format_and_name", async () => {
  vi.mocked(ipc.diagramExportSave).mockResolvedValue({ fileName: "public-diagram.png", bytes: 8 });
  setup();
  await choose(E.png);
  await waitFor(() => expect(ipc.diagramExportSave).toHaveBeenCalledOnce());
  const [format, name, bytes] = vi.mocked(ipc.diagramExportSave).mock.calls[0];
  expect(format).toBe("png");
  expect(name).toBe("public-diagram");
  expect(Array.from(bytes)).toEqual(PNG_BYTES);

  vi.mocked(ipc.diagramExportSave).mockClear();
  await waitFor(() => expect(liveStatus()).toHaveTextContent(E.saved("public-diagram.png")));
  await choose(E.svg);
  await waitFor(() => expect(ipc.diagramExportSave).toHaveBeenCalledOnce());
  expect(vi.mocked(ipc.diagramExportSave).mock.calls[0][0]).toBe("svg");
  expect(sentText().startsWith(`<?xml version="1.0" encoding="UTF-8"?>\n<svg `)).toBe(true);
});

test("cancelled_dialog_shows_nothing", async () => {
  vi.mocked(ipc.diagramExportSave).mockResolvedValue(null);
  setup();
  await choose(E.svg);
  await waitFor(() => expect(ipc.diagramExportSave).toHaveBeenCalledOnce());
  await waitFor(() => expect(liveStatus()).toHaveTextContent(""));
  expect(liveStatus().textContent).toBe("");
  expect(screen.queryByRole("alert")).toBeNull();
});

test("saved_shows_the_name", async () => {
  // A file name is data: shown as text, cleaned like a table name.
  vi.mocked(ipc.diagramExportSave).mockResolvedValue({ fileName: "<b>x</b>\u202E.svg", bytes: 10 });
  setup();
  await choose(E.svg);
  await waitFor(() => expect(liveStatus()).toHaveTextContent(E.saved("<b>x</b>\uFFFD.svg")));
  expect(liveStatus().querySelector("b")).toBeNull();
  // The focus is back on the menu button, which still works.
  expect(screen.getByRole("button", { name: E.button })).toHaveFocus();
});

test("error_is_announced", async () => {
  vi.mocked(ipc.diagramExportSave).mockRejectedValue({
    kind: "invalid",
    message: "a save dialog is already open in this window",
  });
  setup();
  await choose(E.svg);
  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent("a save dialog is already open in this window"),
  );
  expect(liveStatus().textContent).toBe("");
});

test("a_canvas_that_fails_is_announced_in_fixed_words", async () => {
  vi.mocked(HTMLCanvasElement.prototype.toBlob).mockImplementation(function (done: BlobCallback) {
    done(null);
  });
  setup();
  await choose(E.png);
  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(E.failed));
  expect(ipc.diagramExportSave).not.toHaveBeenCalled();
});

test("png_too_large_is_refused_without_the_backend", async () => {
  // Two tables 100,000 units apart: no readable PNG.
  const scene = sceneOf(2, 100_000);
  setup(scene);
  await choose(E.png);
  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(E.tooLargeForPng));
  expect(ipc.diagramExportSave).not.toHaveBeenCalled();
  expect(HTMLCanvasElement.prototype.getContext).not.toHaveBeenCalled();
});

test("png_shows_progress_and_can_be_cancelled", async () => {
  // Frames never come by themselves: the 50 ms fallback runs on fake timers.
  vi.useFakeTimers({ shouldAdvanceTime: true });
  vi.stubGlobal("requestAnimationFrame", () => 0);
  try {
    setup(sceneOf(350));
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    await user.click(screen.getByRole("button", { name: E.button }));
    await user.click(screen.getByRole("menuitem", { name: E.png }));
    expect(await screen.findByText(E.progress(100, 350))).toBeInTheDocument();
    expect(liveStatus()).toHaveTextContent(E.rendering);
    const cancel = screen.getByRole("button", { name: E.cancel });
    await user.click(cancel);
    await waitFor(() => expect(liveStatus()).toHaveTextContent(E.cancelled));
    expect(screen.queryByRole("button", { name: E.cancel })).toBeNull();
    expect(screen.getByRole("button", { name: E.button })).toHaveFocus();
    expect(ipc.diagramExportSave).not.toHaveBeenCalled();
  } finally {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

test("menu_is_reachable_by_keyboard", async () => {
  vi.mocked(ipc.diagramExportSave).mockResolvedValue(null);
  setup();
  const button = screen.getByRole("button", { name: E.button });
  expect(button).toHaveAttribute("aria-haspopup", "menu");
  button.focus();
  await userEvent.keyboard("{Enter}");
  expect(screen.getByRole("menu", { name: E.menu })).toBeInTheDocument();
  expect(screen.getByRole("menuitem", { name: E.png })).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}{Enter}");
  await waitFor(() => expect(ipc.diagramExportSave).toHaveBeenCalledOnce());
  expect(vi.mocked(ipc.diagramExportSave).mock.calls[0][0]).toBe("svg");
});

test("neighbours_export_is_named_after_the_table", () => {
  expect(exportFileName("public")).toBe("public-diagram");
  expect(exportFileName("public", "orders")).toBe("orders-neighbours");
  // A name of any length is cut; control and bidi characters do not reach the dialog.
  expect(Array.from(exportFileName("x".repeat(500))).length).toBeLessThanOrEqual(120);
  expect(exportFileName("a\u202Eb\u0001")).toBe("a\uFFFDb\uFFFD-diagram");
});
