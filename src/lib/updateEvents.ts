/**
 * The backend's automatic update check found a newer version (event `update-available`,
 * payload `UpdateInfo`, `updates.rs`). The page listens on its own window, like the other
 * events of the app; this wrapper exists so tests can mock the event API. Outside Tauri
 * (`pnpm web`, tests) it does nothing.
 */
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import type { InstallMode, UpdateInfo } from "./types";

export const UPDATE_AVAILABLE_EVENT = "update-available";

const isString = (v: unknown): v is string => typeof v === "string";

function installModeOf(v: unknown): InstallMode | null {
  if (typeof v !== "object" || v === null) return null;
  const m = v as Record<string, unknown>;
  if (m.kind === "inPlace") return { kind: "inPlace" };
  if (m.kind === "downloadPage" && isString(m.url)) return { kind: "downloadPage", url: m.url };
  if (m.kind === "unsupported" && isString(m.reason)) return { kind: "unsupported", reason: m.reason };
  return null;
}

/** The update a payload announces; null for anything but a well-formed `UpdateInfo`. */
export function updateInfoOf(payload: unknown): UpdateInfo | null {
  if (typeof payload !== "object" || payload === null) return null;
  const p = payload as Record<string, unknown>;
  const install = installModeOf(p.install);
  if (!isString(p.version) || !isString(p.currentVersion) || !isString(p.notes) || !install) return null;
  const date = isString(p.date) ? p.date : null;
  return { version: p.version, currentVersion: p.currentVersion, date, notes: p.notes, install };
}

/** Calls `handler` with each update the backend announces; resolves to the unlisten function. */
export async function onUpdateAvailable(handler: (info: UpdateInfo) => void): Promise<() => void> {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return () => {};
  try {
    return await getCurrentWebviewWindow().listen<unknown>(UPDATE_AVAILABLE_EVENT, (event) => {
      const info = updateInfoOf(event.payload);
      if (info) handler(info);
    });
  } catch {
    return () => {};
  }
}
