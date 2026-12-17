import { beforeEach, expect, test, vi } from "vitest";
import { DIAGRAM_EXPORT_NAME_MAX_CHARS, diagramExportSave } from "./ipc";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke, Channel: class {} }));

beforeEach(() => {
  invoke.mockReset();
  invoke.mockResolvedValue(null);
});

// transfer/image.rs: raw body, FORMAT_HEADER and NAME_HEADER (percent-encoded UTF-8).
test("diagramExportSave sends the bytes as the raw body and the name percent-encoded", async () => {
  const bytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
  await expect(diagramExportSave("png", "café/../日本 x", bytes)).resolves.toBeNull();
  expect(invoke).toHaveBeenCalledTimes(1);
  const [cmd, body, options] = invoke.mock.calls[0];
  expect(cmd).toBe("diagram_export_save");
  expect(body).toBe(bytes);
  expect(options).toEqual({
    headers: {
      "x-tablemax-format": "png",
      "x-tablemax-name": "caf%C3%A9%2F..%2F%E6%97%A5%E6%9C%AC%20x",
    },
  });
  // Header values must be visible ASCII.
  for (const value of Object.values(options.headers as Record<string, string>)) {
    expect(value).toMatch(/^[\x21-\x7e]*$/);
  }
});

test("diagramExportSave cuts the name to what the backend keeps, by characters", async () => {
  const name = "😀".repeat(DIAGRAM_EXPORT_NAME_MAX_CHARS + 30);
  await diagramExportSave("svg", name, new Uint8Array([0x3c]));
  const header: string = invoke.mock.calls[0][2].headers["x-tablemax-name"];
  expect(decodeURIComponent(header)).toBe("😀".repeat(DIAGRAM_EXPORT_NAME_MAX_CHARS));
  // Within the backend's MAX_NAME_HEADER_BYTES (2048).
  expect(header.length).toBeLessThanOrEqual(2048);
  expect(invoke.mock.calls[0][2].headers["x-tablemax-format"]).toBe("svg");
});

test("diagramExportSave rejects, and sends nothing, for a name with a lone surrogate", async () => {
  const call = diagramExportSave("png", "a\uD800b", new Uint8Array([1]));
  expect(call).toBeInstanceOf(Promise);
  await expect(call).rejects.toMatchObject({ kind: "invalid" });
  expect(invoke).not.toHaveBeenCalled();
});
