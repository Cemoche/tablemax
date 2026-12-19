import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { DocFormat, ObjectRef } from "../../lib/types";
import { GridContextMenu, type MenuItem } from "../grid/GridContextMenu";
import { copyText } from "../sidebar/sqlActions";
import { copyValue, fieldPath, memberOf, pathFilterOff, rootSpan, type Span, valueInfo } from "./ejsonTree";
import { cutText, visibleName } from "./fieldNames";

const S = strings.documents.valueMenu;

/** A value the menu acts on: where it is in its document, and its text if the page has it. */
export interface ValueTarget {
  /** Names from the document's root (array indexes as their digits). */
  path: string[];
  /** `inArray[i]`: `path[i]` is an array index. */
  inArray: boolean[];
  /** The document's relaxed JSON and the value's place in it; null when there is no value to read. */
  value: { src: string; span: Span } | null;
  /** Why `value` is null (absent field, document not loaded). */
  missing?: string;
}

/** The document the menu belongs to. */
export interface DocTarget {
  /** `_id` in canonical Extended JSON; "" when the result has none. */
  id: string;
  /** Relaxed JSON the page (or a load) gave; null when deferred and not loaded. */
  text: string | null;
}

/** A menu to open: where, for which document, on which value (null: the document's menu). */
export interface MenuRequest {
  x: number;
  y: number;
  doc: DocTarget;
  target: ValueTarget | null;
}

/**
 * Copies a document in `format`: the page's relaxed text when it has it, else the whole
 * document from the server (`documentGet`, by its typed `_id`). Plain text only.
 */
export async function copyDocument(
  workspaceId: string,
  object: ObjectRef,
  doc: DocTarget,
  format: DocFormat,
): Promise<void> {
  const text =
    format === "relaxedJson" && doc.text !== null ? doc.text : await ipc.documentGet(workspaceId, object, doc.id, format);
  await copyText(text);
}

/** Why "Filter by this value" is off for `t`, or null. */
export function filterOff(t: ValueTarget): string | null {
  if (!t.value) return t.missing ?? S.noValue;
  return pathFilterOff(t.path, t.inArray) ?? valueInfo(t.value.src, t.value.span).filterOff;
}

interface Props extends MenuRequest {
  workspaceId: string;
  object: ObjectRef;
  /**
   * "Filter by this value": the value's Extended JSON, as the document's text holds it (an
   * Int64 keeps its digits), for `documentsFilterWith`.
   */
  onFilter: (path: string[], valueEjson: string) => void;
  /** A short status line (copied, or why a copy failed). */
  onNotice: (text: string) => void;
  onClose: () => void;
}

/**
 * The menu of a value (a table cell, a tree row) and of its document: Filter by this value,
 * Copy value, Copy field path, then the document in three formats. Opened by a right click,
 * the ContextMenu key or Shift+F10 (the grid's and the tree's own handlers). Entries that
 * cannot act stay reachable and say why. Copies are plain text: the raw value, never the
 * escaped text the rows show.
 */
export function ValueMenu({ x, y, doc, target, workspaceId, object, onFilter, onNotice, onClose }: Props) {
  const copy = (make: () => string | Promise<void>, notice: string = S.copied) => () => {
    Promise.resolve()
      .then(async () => {
        const out = make();
        if (typeof out === "string") await copyText(out);
        else await out;
      })
      .then(
        () => onNotice(notice),
        (e) => onNotice(S.copyFailed(toAppError(e).message)),
      );
  };
  const docOff = doc.id === "" ? S.noId : null;
  const items: MenuItem[] = [];
  const path = target && target.path.length > 0 ? fieldPath(target.path, target.inArray) : null;
  if (target) {
    const off = filterOff(target);
    const v = target.value;
    items.push(
      {
        label: off ? S.filterOff(off) : S.filter,
        disabled: off !== null,
        reachable: true,
        onSelect: () => v && onFilter(target.path, v.src.slice(v.span.start, v.span.end)),
      },
      {
        label: v ? S.copyValue : `${S.copyValue} (${target.missing ?? S.noValue})`,
        disabled: !v,
        reachable: true,
        onSelect: copy(() => (v ? copyValue(v.src, v.span) : "")),
      },
      {
        label: S.copyPath,
        disabled: !path,
        // The notice says which form went to the clipboard: dot notation, or a JSON array.
        onSelect: copy(() => path?.text ?? "", path?.dotted ? S.copiedDotted : S.copiedSegments),
      },
      "separator",
    );
  }
  const docEntry = (label: string, format: DocFormat): MenuItem => {
    const off = format === "relaxedJson" && doc.text !== null ? null : docOff;
    return {
      label: off ? `${label} (${off})` : label,
      disabled: off !== null,
      reachable: true,
      onSelect: copy(() => copyDocument(workspaceId, object, doc, format)),
    };
  };
  items.push(
    docEntry(S.copyRelaxed, "relaxedJson"),
    docEntry(S.copyCanonical, "canonicalJson"),
    docEntry(S.copyShell, "shell"),
  );
  const name = path ? visibleName(cutText(path.text, 80)) : null;
  return (
    <GridContextMenu x={x} y={y} label={name ? S.label(name) : S.documentLabel} items={items} onClose={onClose} />
  );
}

/**
 * The value of a table cell: the top-level field `column` of document `row`, read from the
 * document's text (absent, or the document not loaded: no value, and why).
 */
export function cellTarget(text: string | null, column: string): ValueTarget {
  const at = { path: [column], inArray: [false] };
  if (text === null) return { ...at, value: null, missing: S.notLoaded };
  const root = rootSpan(text);
  const span = root && memberOf(text, root, column);
  return span ? { ...at, value: { src: text, span } } : { ...at, value: null, missing: S.noValue };
}
