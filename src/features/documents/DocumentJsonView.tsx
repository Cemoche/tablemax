import { Copy } from "lucide-react";
import { type UIEvent, useLayoutEffect, useMemo, useRef, useState } from "react";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useSettings } from "../../stores/settings";
import { DOCUMENT_RENDER_MAX } from "../grid/RowDetailPanel";
import { FALLBACK_VIEWPORT } from "../sidebar/virtualTree";
import { formatSize } from "../transfer/format";
import { ReadOnlyJson } from "./CollectionStructure";
import type { DocEntry } from "./useLoadedDocs";
import type { MenuRequest } from "./ValueMenu";

const S = strings.documents;

/** Lines a block shows before it scrolls inside itself. */
export const JSON_BLOCK_LINES = 16;
/** The block's title bar, and the note of a cut or deferred document. */
const HEAD = 30;
const NOTE = 22;
const GAP = 8;
/** Pixels drawn above and below the visible ones. */
const OVERSCAN_PX = 600;

/** Lines of `text` up to `max` (stops counting there: a 16 MiB text costs what is shown). */
function linesUpTo(text: string, max: number): number {
  let n = 1;
  for (let i = text.indexOf("\n"); i >= 0 && n < max; i = text.indexOf("\n", i + 1)) n++;
  return n;
}

/** `text` cut to `max` UTF-16 units, never inside a surrogate pair. */
function head(text: string, max: number): string {
  if (text.length <= max) return text;
  const c = text.charCodeAt(max - 1);
  return text.slice(0, c >= 0xd800 && c <= 0xdbff ? max - 1 : max);
}

interface Props {
  docs: DocEntry[];
  /** The page's first document number, minus one. */
  offset: number;
  onLoad: (id: string) => void;
  onMenu: (req: MenuRequest) => void;
}

/**
 * The JSON view of a page (spec §3 "JSON"): each document's relaxed Extended JSON, indented,
 * coloured and read only, in a CodeMirror block of its own (the Structure's `ReadOnlyJson`:
 * text nodes, control and bidi characters drawn as marks). Blocks have a fixed height (up to
 * JSON_BLOCK_LINES lines, then they scroll) so only those in view are mounted; a document is
 * drawn up to DOCUMENT_RENDER_MAX characters (Copy gives it whole). A deferred document shows
 * "Load document".
 */
export function DocumentJsonView({ docs, offset, onLoad, onMenu }: Props) {
  const fontSize = useSettings((s) => s.settings.dataFontSize);
  const lineHeight = Math.ceil(fontSize * 1.4);
  const scroller = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewport, setViewport] = useState(FALLBACK_VIEWPORT);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const measure = () => setViewport(el.clientHeight || FALLBACK_VIEWPORT);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const layout = useMemo(() => {
    let top = 0;
    return docs.map((d) => {
      const body =
        d.text === null
          ? NOTE * 2
          : linesUpTo(d.text, JSON_BLOCK_LINES) * lineHeight + 10 + (d.text.length > DOCUMENT_RENDER_MAX ? NOTE : 0);
      const box = { top, body, height: HEAD + body };
      top += box.height + GAP;
      return box;
    });
  }, [docs, lineHeight]);
  const total = layout.length ? layout[layout.length - 1].top + layout[layout.length - 1].height : 0;
  const from = scrollTop - OVERSCAN_PX;
  const to = scrollTop + viewport + OVERSCAN_PX;
  const shown: number[] = [];
  for (let i = 0; i < layout.length; i++) {
    const b = layout[i];
    if (b.top + b.height >= from && b.top <= to) shown.push(i);
    else if (b.top > to) break;
  }

  return (
    <div
      ref={scroller}
      role="region"
      aria-label={S.json.label}
      onScroll={(e: UIEvent<HTMLDivElement>) => setScrollTop(e.currentTarget.scrollTop)}
      className="relative min-h-0 flex-1 overflow-auto px-3 py-2"
    >
      <div style={{ height: total }} className="relative">
        {shown.map((i) => (
          <JsonBlock
            key={i}
            doc={docs[i]}
            n={offset + i + 1}
            box={layout[i]}
            onLoad={onLoad}
            onMenu={(x, y) => onMenu({ x, y, doc: { id: docs[i].id, text: docs[i].text }, target: null })}
          />
        ))}
      </div>
    </div>
  );
}

interface BlockProps {
  doc: DocEntry;
  n: number;
  box: { top: number; body: number; height: number };
  onLoad: (id: string) => void;
  onMenu: (x: number, y: number) => void;
}

const smallButton =
  "flex h-6 shrink-0 items-center gap-1 rounded-md px-2 text-xs text-text outline-none hover:bg-seg-sel focus-visible:focus-ring";

function JsonBlock({ doc, n, box, onLoad, onMenu }: BlockProps) {
  const title = S.json.document(n);
  const cut = doc.text !== null && doc.text.length > DOCUMENT_RENDER_MAX;
  return (
    <section
      aria-label={title}
      data-testid="json-block"
      style={{ top: box.top, height: box.height }}
      className="absolute inset-x-0 flex flex-col"
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(e.clientX, e.clientY);
      }}
    >
      <div style={{ height: HEAD }} className="flex shrink-0 items-center gap-2">
        <span className="min-w-0 flex-1 truncate text-sm font-semibold text-text">{title}</span>
        <button
          type="button"
          aria-haspopup="menu"
          {...tip(S.json.copyMenuHint)}
          className={smallButton}
          onClick={(e) => {
            const r = e.currentTarget.getBoundingClientRect();
            onMenu(r.x, r.y + r.height);
          }}
        >
          <Copy aria-hidden size={13} strokeWidth={1.6} />
          <span>{S.json.copyMenu}</span>
        </button>
      </div>
      {doc.text !== null ? (
        <>
          {cut && (
            <p style={{ height: NOTE }} className="truncate text-xs text-muted">
              {S.detail.cut(DOCUMENT_RENDER_MAX, doc.text.length)}
            </p>
          )}
          <ReadOnlyJson text={head(doc.text, DOCUMENT_RENDER_MAX)} label={title} height={box.body - (cut ? NOTE : 0)} />
        </>
      ) : (
        <div style={{ height: box.body }} className="flex items-center gap-3 rounded-md border border-sep px-3 text-sm">
          {doc.load?.s === "loading" ? (
            <span className="text-muted">{S.docLoading}</span>
          ) : doc.load?.s === "failed" ? (
            <>
              <span role="alert" className="min-w-0 flex-1 truncate text-danger-text">
                {S.docLoadFailed(doc.load.message)}
              </span>
              <button type="button" className={`${smallButton} border border-border`} onClick={() => onLoad(doc.id)}>
                {strings.grid.retry}
              </button>
            </>
          ) : doc.id === "" ? (
            <span className="text-muted">{S.detail.noId}</span>
          ) : (
            <>
              <span className="min-w-0 flex-1 truncate text-text-2">{S.json.deferred(formatSize(doc.size))}</span>
              <button type="button" className={`${smallButton} border border-border`} onClick={() => onLoad(doc.id)}>
                {S.load}
              </button>
            </>
          )}
        </div>
      )}
    </section>
  );
}
