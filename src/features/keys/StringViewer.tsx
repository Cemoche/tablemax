import { selectAll } from "@codemirror/commands";
import { EditorView, highlightSpecialChars, keymap, lineNumbers } from "@codemirror/view";
import CodeMirror from "@uiw/react-codemirror";
import { type KeyboardEvent, useEffect, useId, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { useResolvedDark } from "../../lib/theme";
import { tip } from "../../lib/tooltip";
import type { ObjectRef, StringValue } from "../../lib/types";
import { useSettings } from "../../stores/settings";
import { buildEditorTheme, editorFontStyle } from "../editor/SqlEditor";
import { cellContent } from "../grid/cellContent";
import {
  HEX_PREVIEW_BYTES,
  HEX_VIEW_BYTES,
  JSON_VIEW_BYTES,
  PREVIEW_BYTES,
  type StringFormat,
  WHOLE_BYTES,
  asJson,
  completeUtf8,
  decodeBase64,
  escapeBytes,
  hexDump,
  hexOf,
  utf8Text,
} from "./stringFormat";
import { useSyncRef } from "../../lib/useSyncRef";

const v = strings.keyTab.viewer;
const FORMATS: readonly StringFormat[] = ["text", "json", "hex"];

/** What is held of a value: never more bytes than the load asked for. */
interface Loaded {
  bytes: Uint8Array;
  /** Bytes of the whole value on the server. */
  len: number;
  /** `bytes` is only the start of the value. */
  truncated: boolean;
  /** Loaded with `full` (up to WHOLE_BYTES). */
  whole: boolean;
  /** The request that brought it: each loaded value gets an editor of its own. */
  stamp: number;
}

/**
 * The bytes of a reply, cut to what was asked (the first MiB, or 16 MiB with `full`)
 * whatever the reply holds: nothing beyond that limit is decoded, kept or drawn.
 */
function loaded(reply: StringValue, full: boolean, stamp: number): Loaded {
  const cap = full ? WHOLE_BYTES : PREVIEW_BYTES;
  const bytes = decodeBase64(reply.base64, cap);
  const cut = reply.base64.length > Math.ceil(cap / 3) * 4;
  const len = Math.max(Number.isFinite(reply.len) ? reply.len : 0, bytes.length);
  return { bytes, len, truncated: reply.truncated || cut || len > bytes.length, whole: full, stamp };
}

/**
 * How a value reads: as UTF-8 text (null: it is not), as an indented JSON object or array
 * (null: it is not, or `large`: it is over JSON_VIEW_BYTES and was not parsed at all).
 */
function analyse(value: Loaded): { text: string | null; json: string | null; large: boolean; auto: StringFormat } {
  // The first part of a longer value may end inside a character: that is not binary.
  const text = utf8Text(value.truncated ? completeUtf8(value.bytes) : value.bytes);
  // Parsing and indenting megabytes would freeze the window: over the limit a value is text.
  const large = value.bytes.length > JSON_VIEW_BYTES;
  const json = text === null || value.truncated || large ? null : asJson(text);
  return { text, json, large, auto: json !== null ? "json" : text !== null ? "text" : "hex" };
}

/** Does the text start like a JSON object or array? Its first characters only: nothing is parsed. */
function looksLikeJson(text: string | null): boolean {
  const start = text?.slice(0, 64).trimStart()[0];
  return start === "{" || start === "[";
}

type State =
  | { key: string; s: "loading" }
  | { key: string; s: "ready"; value: Loaded }
  | { key: string; s: "failed"; message: string };

/**
 * Read-only CodeMirror for the Text and JSON views: it draws only the lines on screen, so a
 * value of megabytes stays light. The document is plain text (no language, no link or
 * markup recognition): CodeMirror writes it as text nodes. Not editable, so the app's keys
 * (Reload…) still act with the focus in it; a tab stop, with Mod+A and the native copy.
 */
function ReadOnlyText({ text, label }: { text: string; label: string }) {
  const dark = useResolvedDark();
  const fontFamily = useSettings((s) => s.settings.editorFontFamily);
  const fontSize = useSettings((s) => s.settings.dataFontSize);
  const extensions = useMemo(
    () => [
      buildEditorTheme(dark),
      lineNumbers(),
      // Control and invisible characters (NUL, escape, bidi overrides) show as marks.
      highlightSpecialChars(),
      EditorView.lineWrapping,
      EditorView.contentAttributes.of({ tabindex: "0", "aria-label": label, "aria-readonly": "true" }),
      keymap.of([{ key: "Mod-a", run: selectAll }]),
    ],
    [dark, label],
  );
  return (
    <div className="h-full min-h-0 has-[:focus-visible]:focus-ring-inset">
      <CodeMirror
        value={text}
        height="100%"
        style={editorFontStyle(fontFamily, fontSize)}
        theme="none"
        editable={false}
        readOnly
        // Tab leaves the viewer (the wrapper's default would keep it as an indent key).
        indentWithTab={false}
        basicSetup={false}
        extensions={extensions}
      />
    </div>
  );
}

interface Props {
  workspaceId: string;
  /** The key: `{ schema: "db3", name: <escaped key> }`. */
  object: ObjectRef;
  /**
   * Bumped by the tab's Refresh and `tab.reload` only: the value is read again (as much of
   * it as was shown). The reload at the end of a TTL does not bump it.
   */
  version: number;
}

/**
 * The value of a string key (spec R8): its first MiB, as Text, JSON or Hex (chosen from the
 * bytes, then by the user); "Load whole value" reads up to 16 MiB. The bytes are arbitrary:
 * they are only ever shown as text (CodeMirror's text nodes, a `<pre>` for the hex dump).
 */
export function StringViewer({ workspaceId, object, version }: Props) {
  const key = JSON.stringify([workspaceId, object.schema, object.name]);
  const [state, setState] = useState<State>({ key, s: "loading" });
  const [busy, setBusy] = useState<"first" | "whole" | null>("first");
  const [wholeError, setWholeError] = useState<string | null>(null);
  const [chosen, setChosen] = useState<{ key: string; format: StringFormat } | null>(null);
  /** Request ids: only the last request's answer is used (a refresh, another key, unmount). */
  const seq = useRef(0);
  /** The key whose whole value was loaded: its Refresh reads the whole value again. */
  const wholeOf = useRef<string | null>(null);
  const target = useRef({ workspaceId, object });
  useSyncRef(target, { workspaceId, object });
  const tabsId = useId();

  const load = (full: boolean) => {
    const mine = ++seq.current;
    const at = target.current;
    setBusy(full ? "whole" : "first");
    setWholeError(null);
    ipc.keyStringValue(at.workspaceId, at.object, full).then(
      (reply) => {
        if (mine !== seq.current) return;
        setBusy(null);
        try {
          const value = loaded(reply, full, mine);
          if (full) wholeOf.current = key;
          setState({ key, s: "ready", value });
        } catch {
          setState({ key, s: "failed", message: v.undecodable });
        }
      },
      (e: unknown) => {
        if (mine !== seq.current) return;
        const message = toAppError(e).message;
        setBusy(null);
        // The whole value failed to load: the part already shown stays.
        if (full) setWholeError(message);
        setState((prev) => (full && prev.key === key && prev.s === "ready" ? prev : { key, s: "failed", message }));
      },
    );
  };
  const loadRef = useRef(load);
  useSyncRef(loadRef, load);
  useEffect(() => {
    loadRef.current(wholeOf.current === key);
    // Closed, refreshed or on another key: a late answer is dropped.
    return () => {
      seq.current++;
    };
  }, [key, version]);

  // Another key's value is never shown under this one, even for a frame.
  const current: State = state.key === key ? state : { key, s: "loading" };
  const value = current.s === "ready" ? current.value : null;
  const view = useMemo(() => (value ? analyse(value) : null), [value]);
  const format: StringFormat = (chosen?.key === key ? chosen.format : null) ?? view?.auto ?? "text";
  const body = useMemo(() => {
    if (!value || !view) return "";
    if (format === "hex") return hexDump(value.bytes.subarray(0, HEX_VIEW_BYTES)).join("\n");
    if (format === "json" && view.json !== null) return view.json;
    return view.text ?? escapeBytes(value.bytes);
  }, [value, view, format]);

  if (current.s === "loading") {
    return (
      <p role="status" className="p-3 text-text-2">
        {v.loading}
      </p>
    );
  }
  if (current.s === "failed" || !value || !view) {
    return (
      <div className="flex flex-col items-start gap-2 p-3">
        <p role="alert" className="text-danger-text">
          {v.loadFailed(current.s === "failed" ? current.message : "")}
        </p>
        <button
          type="button"
          {...tip(busy ? v.loading : null)}
          {...softDisabled(busy !== null, () => load(false))}
          className="rounded-sm border border-border px-2 py-0.5 text-sm hover:bg-surface-2 outline-none focus-visible:focus-ring aria-disabled:opacity-40 aria-disabled:hover:bg-transparent"
        >
          {v.retry}
        </button>
      </div>
    );
  }

  const size = strings.keyTab.bytes;
  const binary = view.text === null;
  const notes: string[] = [];
  if (value.truncated) notes.push(v.partial(size(value.bytes.length), size(value.len)));
  if (value.truncated && (value.whole || value.len > WHOLE_BYTES)) notes.push(v.tooLarge(size(WHOLE_BYTES)));
  // Bytes that are not text: the grid's own wording for a binary value, then how it is shown.
  if (binary) {
    const preview = hexOf(value.bytes.subarray(0, HEX_PREVIEW_BYTES));
    notes.push(cellContent({ t: "bytes", v: { len: value.len, hexPreview: preview } }).display);
  }
  if (binary && format !== "hex") notes.push(v.notUtf8);
  // Over the JSON limit: said on the JSON view, and on the Text view such a value opens in
  // when it starts like JSON (nothing was parsed to know more).
  const jsonSkipped = view.large && !binary && !value.truncated;
  if (jsonSkipped && (format === "json" || (format === "text" && looksLikeJson(view.text)))) {
    notes.push(v.jsonTooLarge(size(JSON_VIEW_BYTES)));
  } else if (format === "json" && view.json === null && !binary) notes.push(v.notJson);
  if (format === "hex" && value.bytes.length > HEX_VIEW_BYTES) notes.push(v.hexPartial(size(HEX_VIEW_BYTES)));
  const canLoadWhole = value.truncated && !value.whole && value.len <= WHOLE_BYTES;

  const onTabKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    const step = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
    if (step === 0) return;
    e.preventDefault();
    const next = FORMATS[(FORMATS.indexOf(format) + step + FORMATS.length) % FORMATS.length];
    setChosen({ key, format: next });
    document.getElementById(`${tabsId}-${next}`)?.focus();
  };

  return (
    <div className="flex h-full min-h-0 flex-col" aria-busy={busy !== null}>
      <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-sep px-3 py-1.5 text-sm">
        <div role="tablist" aria-label={v.formats} className="flex h-6.5 shrink-0 rounded-md border border-pill-border bg-btn p-px">
          {FORMATS.map((f) => (
            <button
              key={f}
              id={`${tabsId}-${f}`}
              type="button"
              role="tab"
              aria-selected={format === f}
              aria-controls={`${tabsId}-panel`}
              tabIndex={format === f ? 0 : -1}
              onClick={() => setChosen({ key, format: f })}
              onKeyDown={onTabKey}
              className="rounded-[5px] px-2.5 text-text outline-none aria-selected:bg-accent-strong aria-selected:text-accent-contrast focus-visible:focus-ring-inset"
            >
              {v.format[f]}
            </button>
          ))}
        </div>
        <p role="status" className="min-w-0 flex-1 text-text-2">
          {busy === "whole" ? v.loadingWhole : notes.join(" ")}
        </p>
        {canLoadWhole && (
          <button
            type="button"
            {...tip(busy === "whole" ? v.loadingWhole : null)}
            {...softDisabled(busy !== null, () => load(true))}
            className="shrink-0 rounded-sm border border-border px-2 py-0.5 hover:bg-surface-2 outline-none focus-visible:focus-ring aria-disabled:opacity-40 aria-disabled:hover:bg-transparent"
          >
            {v.loadWhole}
          </button>
        )}
      </div>
      {wholeError !== null && (
        <p role="alert" className="shrink-0 px-3 py-1 text-sm text-danger-text">
          {v.loadFailed(wholeError)}
        </p>
      )}
      <div id={`${tabsId}-panel`} role="tabpanel" aria-labelledby={`${tabsId}-${format}`} className="min-h-0 flex-1 overflow-hidden">
        {value.bytes.length === 0 ? (
          <p className="p-3 text-placeholder">{v.empty}</p>
        ) : format === "hex" ? (
          <pre
            tabIndex={0}
            aria-label={v.value}
            className="h-full overflow-auto p-3 font-mono text-sm whitespace-pre outline-none focus-visible:focus-ring-inset"
          >
            {body}
          </pre>
        ) : (
          // A new editor for each value and view, rather than megabytes replaced in a live one.
          <ReadOnlyText key={`${value.stamp}:${format}`} text={body} label={v.value} />
        )}
      </div>
    </div>
  );
}
