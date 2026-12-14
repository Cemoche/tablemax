import { Download, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { ImageFormat } from "../../lib/types";
import { MenuButton } from "../grid/MenuButton";
import type { DiagramTheme } from "./diagramTheme";
import { safeLabel } from "./draw";
import { PngTooLargeError, renderPng } from "./png";
import type { Scene } from "./scene";
import { toSvg } from "./svg";
import { boundedMessage } from "./useSchemaGraph";

const E = strings.diagram.export;

/** Largest image the backend takes (`MAX_IMAGE_BYTES`, src-tauri/src/transfer/image.rs). */
export const MAX_EXPORT_BYTES = 256 * 1024 * 1024;
/** Characters of a suggested file name kept from a schema or table name. */
const NAME_CHARS = 100;

/** The suggested file name: `<schema>-diagram`, or `<table>-neighbours` for a table's neighbours. */
export function exportFileName(schema: string, neighboursOf: string | null = null): string {
  return neighboursOf === null
    ? E.fileName(safeLabel(schema, NAME_CHARS))
    : E.neighboursFileName(safeLabel(neighboursOf, NAME_CHARS));
}

// The toolbar's button style (DiagramToolbar).
const btn =
  "flex h-6 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel aria-expanded:bg-seg-sel focus-visible:focus-ring";
const ICON = { size: 15, strokeWidth: 1.7, "aria-hidden": true } as const;

export interface ExportMenuProps {
  /** The diagram as it is shown (its mode, Keys only, its positions): exported whole. */
  scene: Scene;
  theme: DiagramTheme;
  /** The suggested file name, without extension (`exportFileName`). */
  fileName: string;
  /** The SVG image's title. */
  title: string;
}

const isAppError = (e: unknown) => !!e && typeof e === "object" && "kind" in e && "message" in e;

/**
 * The diagram's Export button (plan Task 14): a menu of "PNG Image…" and "SVG Image…". The
 * image is the whole diagram as shown (not the part in the view), at the most detailed level,
 * without selection, hover, search or focus marks. A PNG is drawn by chunks with its progress
 * and a Cancel button; the backend then checks the image and asks where to save it. A
 * cancelled dialog says nothing; a saved file is announced by its name (a polite live region), an
 * error in `role="alert"`; a PNG too large is refused before the backend is called.
 */
export function ExportMenu({ scene, theme, fileName, title }: ExportMenuProps) {
  const [busy, setBusy] = useState(false);
  /** The visible count of a PNG being drawn (not announced at every chunk). */
  const [progress, setProgress] = useState("");
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const job = useRef<AbortController | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const cancelButton = useRef<HTMLButtonElement>(null);
  const alive = useRef(true);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      job.current?.abort();
    };
  }, []);

  const focusMenuButton = () => root.current?.querySelector<HTMLElement>("button[aria-haspopup]")?.focus();

  const run = async (format: ImageFormat) => {
    if (job.current) return;
    const controller = new AbortController();
    job.current = controller;
    setBusy(true);
    setError("");
    setProgress("");
    setStatus(E.rendering);
    const fail = (message: string) => {
      setStatus("");
      setError(message);
    };
    try {
      let bytes: Uint8Array;
      if (format === "svg") {
        bytes = new TextEncoder().encode(toSvg(scene, theme, title));
        if (bytes.length > MAX_EXPORT_BYTES) return fail(E.tooLargeForSvg(MAX_EXPORT_BYTES / (1024 * 1024)));
      } else {
        try {
          bytes = await renderPng(scene, theme, {
            signal: controller.signal,
            onProgress: (done, total) => {
              if (alive.current) setProgress(E.progress(done, total));
            },
          });
        } catch (e) {
          if (e instanceof PngTooLargeError) return fail(E.tooLargeForPng);
          throw e;
        }
      }
      if (!alive.current) return;
      if (controller.signal.aborted) throw new DOMException("cancelled", "AbortError");
      // The Cancel button goes: its focus goes back to the menu button.
      if (document.activeElement === cancelButton.current) focusMenuButton();
      setProgress("");
      setStatus(E.saving);
      const saved = await ipc.diagramExportSave(format, fileName, bytes);
      if (!alive.current) return;
      // A cancelled dialog: nothing to say.
      setStatus(saved ? E.saved(safeLabel(saved.fileName)) : "");
    } catch (e) {
      if (!alive.current) return;
      // A DOMException is not an `Error` in every engine: its name says it.
      if ((e as { name?: unknown } | null)?.name === "AbortError") setStatus(E.cancelled);
      // A backend refusal is said as it is (bounded); anything else in fixed words.
      else fail(isAppError(e) ? boundedMessage(toAppError(e).message) : E.failed);
    } finally {
      if (job.current === controller) job.current = null;
      if (alive.current) {
        if (document.activeElement === cancelButton.current) focusMenuButton();
        setBusy(false);
        setProgress("");
      }
    }
  };

  const cancel = () => {
    job.current?.abort();
    focusMenuButton();
  };

  const off = busy ? E.busy : null;
  return (
    <div ref={root} className="flex min-w-0 items-center gap-1.5">
      <MenuButton
        label={E.button}
        title={E.hint}
        menuLabel={E.menu}
        className={btn}
        align="end"
        items={[
          { label: E.png, off, onSelect: () => void run("png") },
          { label: E.svg, off, onSelect: () => void run("svg") },
        ]}
      >
        <Download {...ICON} />
        {E.button}
      </MenuButton>
      {busy && progress !== "" && (
        <>
          <span aria-hidden="true" className="shrink-0 text-sm text-text-2 tabular-nums">
            {progress}
          </span>
          <button ref={cancelButton} type="button" className={btn} onClick={cancel} {...tip(E.cancelHint)}>
            <X {...ICON} />
            {E.cancel}
          </button>
        </>
      )}
      {/*
        Always there, so a change of its text is announced (a live region without the status
        role: the tab's own status line is its toolbar's only one). A file name is a text node.
      */}
      <span
        aria-live="polite"
        aria-atomic="true"
        data-export-status=""
        // While the count shows, "Rendering…" is only heard.
        className={progress !== "" ? "sr-only" : "min-w-0 max-w-64 truncate text-sm text-text-2"}
        {...tipIfCut(status)}
      >
        {status}
      </span>
      {/* An alert is announced as it appears. */}
      {error !== "" && (
        <span role="alert" className="min-w-0 max-w-80 truncate text-sm text-danger-text" {...tipIfCut(error)}>
          {error}
        </span>
      )}
    </div>
  );
}
