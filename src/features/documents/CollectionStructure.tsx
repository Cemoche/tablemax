import { selectAll } from "@codemirror/commands";
import { StreamLanguage } from "@codemirror/language";
import { EditorView, highlightSpecialChars, keymap } from "@codemirror/view";
import CodeMirror from "@uiw/react-codemirror";
import { type ReactNode, useEffect, useMemo, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { useResolvedDark } from "../../lib/theme";
import { tipIfCut } from "../../lib/tooltip";
import type { AppError, CollectionInfo, IndexInfoDoc, InfoPart, ObjectRef, Unavailable } from "../../lib/types";
import { useSettings } from "../../stores/settings";
import { buildEditorTheme, editorFontStyle, highlight } from "../editor/SqlEditor";
import { formatSize } from "../transfer/format";
import { visibleName } from "./fieldNames";

const S = strings.collectionStructure;
const nf = new Intl.NumberFormat("en-US");

/**
 * JSON colours only (strings, numbers, true / false / null); keys stay plain text. Read
 * line by line: a text cut in the middle of a string still draws.
 */
const jsonLanguage = StreamLanguage.define<null>({
  startState: () => null,
  token(stream) {
    if (stream.eatSpace()) return null;
    if (stream.peek() === '"') {
      stream.next();
      for (let c = stream.next(); c !== undefined && c !== '"'; c = stream.next()) if (c === "\\") stream.next();
      return stream.match(/^\s*:/, false) ? "propertyName" : "string";
    }
    if (stream.match(/^-?\d+(\.\d+)?([eE][+-]?\d+)?/)) return "number";
    if (stream.match(/^(true|false)\b/)) return "bool";
    if (stream.match(/^null\b/)) return "null";
    stream.next();
    return null;
  },
});

/**
 * Read-only JSON from the server (a validator, options, a pipeline), highlighted: CodeMirror
 * writes it as text nodes and draws only the lines on screen. A tab stop, with Mod+A and the
 * native copy; never editable. Also the collection tab's JSON view (one per document).
 */
export function ReadOnlyJson({ text, label, height }: { text: string; label: string; height?: number }) {
  const dark = useResolvedDark();
  const fontFamily = useSettings((s) => s.settings.editorFontFamily);
  const fontSize = useSettings((s) => s.settings.dataFontSize);
  const extensions = useMemo(
    () => [
      buildEditorTheme(dark),
      jsonLanguage,
      highlight,
      // Control and invisible characters (NUL, bidi overrides) show as marks: the default set
      // plus the bidi embeddings and the first-strong isolate it leaves out.
      highlightSpecialChars({ addSpecialChars: /[\u202a-\u202c\u2068]/ }),
      EditorView.lineWrapping,
      EditorView.contentAttributes.of({ tabindex: "0", "aria-label": label, "aria-readonly": "true" }),
      keymap.of([{ key: "Mod-a", run: selectAll }]),
    ],
    [dark, label],
  );
  return (
    <div className="overflow-hidden rounded-md border border-sep has-[:focus-visible]:focus-ring-inset">
      <CodeMirror
        value={text}
        // A fixed height (the JSON view's virtualised blocks), else up to 20rem.
        {...(height === undefined ? { maxHeight: "20rem" } : { height: `${height}px` })}
        style={{ ...editorFontStyle(fontFamily, fontSize), height: height === undefined ? "auto" : `${height}px` }}
        theme="none"
        editable={false}
        readOnly
        indentWithTab={false}
        basicSetup={false}
        extensions={extensions}
      />
    </div>
  );
}

/** Why a part is missing: refused to this account, or the server's reason. */
function whyText(u: Unavailable): string {
  return u.refused ? S.refused : S.failed(visibleName(u.message));
}

/**
 * A server text as it can be read (bidi overrides, zero-width… written as escapes), cut by
 * CSS with its whole (escaped) text in the tooltip.
 */
function ServerText({ text, className }: { text: string; className: string }) {
  const shown = visibleName(text);
  return (
    <span className={className} {...tipIfCut(shown)}>
      {shown}
    </span>
  );
}

function Note({ children, refused = false }: { children: ReactNode; refused?: boolean }) {
  return (
    <p role="note" data-refused={refused ? "" : undefined} className="text-text-2">
      {children}
    </p>
  );
}

function CutNote({ cut }: { cut: boolean }) {
  return cut ? <p className="mt-1 text-xs text-text-2">{S.cut}</p> : null;
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="mb-6">
      <h3 className="mb-2 text-xs font-semibold tracking-wide text-text-2 uppercase">{title}</h3>
      {children}
    </section>
  );
}

const count = (n: number | null) => (n === null ? S.unknown : nf.format(n));
const size = (n: number | null) => (n === null ? S.unknown : formatSize(n));

/** `2026-12-09 10:04 UTC` from the server's ISO time. */
function sinceText(iso: string | null): string | null {
  if (!iso) return null;
  return S.indexes.utc(iso.slice(0, 16).replace("T", " "));
}

function StatsSection({ info, missing }: { info: CollectionInfo; missing: Unavailable | undefined }) {
  const st = S.stats;
  const s = info.stats;
  if (!s) return <Note refused={missing?.refused}>{missing ? whyText(missing) : S.unknown}</Note>;
  const rows: [string, string][] = [
    [st.documents, count(s.count)],
    [st.dataSize, size(s.size)],
    [st.avgSize, size(s.avgObjSize)],
    [st.storageSize, size(s.storageSize)],
    [st.indexes, count(s.nindexes)],
    [st.indexSize, size(s.totalIndexSize)],
    [st.capped, s.capped ? st.yes : st.no],
  ];
  return (
    <dl className="grid grid-cols-[max-content_1fr] gap-x-6 gap-y-1">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <dt className="text-text-2">{k}</dt>
          <dd className="tabular-nums">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

function Properties({ index }: { index: IndexInfoDoc }) {
  const ix = S.indexes;
  const flags = [
    index.idIndex && ix.idIndex,
    index.unique && ix.unique,
    index.sparse && ix.sparse,
    index.hidden && ix.hidden,
    index.ttlSeconds !== null && ix.ttl(index.ttlSeconds),
  ].filter((f): f is string => typeof f === "string");
  const json = (label: string, text: string | null) =>
    text !== null && (
      <div className="flex min-w-0 gap-1">
        <span className="shrink-0 text-text-2">{label}</span>
        <ServerText text={text} className="min-w-0 truncate font-mono" />
      </div>
    );
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      {flags.length > 0 && <span>{flags.join(", ")}</span>}
      {json(ix.partial, index.partialFilterEjson)}
      {json(ix.collation, index.collationEjson)}
      {index.cut && <span className="text-xs text-text-2">{S.cut}</span>}
    </div>
  );
}

function IndexesSection({ info, part }: { info: CollectionInfo; part: (p: InfoPart) => Unavailable | undefined }) {
  const ix = S.indexes;
  const listed = part("indexes");
  if (listed) return <Note refused={listed.refused}>{whyText(listed)}</Note>;
  const sizes = part("stats");
  const usage = part("indexUsage");
  const notes: [string, boolean][] = [];
  if (sizes) notes.push([sizes.refused ? ix.sizesRefused : ix.sizesFailed(sizes.message), sizes.refused]);
  if (usage) notes.push([usage.refused ? ix.usageRefused : ix.usageFailed(usage.message), usage.refused]);
  if (info.indexes.length === 0) return <Note>{ix.none}</Note>;
  const cell = "border-b border-sep px-2 py-1 align-top";
  return (
    <>
      {notes.map(([text, refused]) => (
        <Note key={text} refused={refused}>
          {text}
        </Note>
      ))}
      {info.indexesCapped && <Note>{ix.capped(info.indexes.length)}</Note>}
      <table aria-label={ix.table} className="mt-1 w-full table-fixed border-collapse text-left">
        <thead>
          <tr className="text-text-2">
            <th className={`${cell} w-[18%] font-normal`}>{ix.name}</th>
            <th className={`${cell} w-[24%] font-normal`}>{ix.keys}</th>
            <th className={`${cell} w-[14%] font-normal`}>{ix.kind}</th>
            <th className={`${cell} font-normal`}>{ix.properties}</th>
            {!sizes && <th className={`${cell} w-[10%] font-normal`}>{ix.size}</th>}
            {!usage && <th className={`${cell} w-[16%] font-normal`}>{ix.usage}</th>}
          </tr>
        </thead>
        <tbody>
          {info.indexes.map((i, at) => (
            // Index names are unique per collection, but a cut one may meet another.
            <tr key={`${at}:${i.name}`}>
              <td className={cell}>
                <ServerText text={i.name} className="block truncate font-mono" />
              </td>
              <td className={cell}>
                <ServerText text={i.keysEjson} className="block truncate font-mono" />
              </td>
              <td className={cell}>
                <ServerText text={i.kind} className="block truncate" />
              </td>
              <td className={cell}>
                <Properties index={i} />
              </td>
              {!sizes && <td className={`${cell} tabular-nums`}>{size(i.sizeBytes)}</td>}
              {!usage && (
                <td className={`${cell} tabular-nums`}>
                  {i.ops === null ? S.unknown : ix.ops(i.ops, sinceText(i.since))}
                </td>
              )}
            </tr>
          ))}
        </tbody>
      </table>
    </>
  );
}

function ValidationSection({ info, missing }: { info: CollectionInfo; missing: Unavailable | undefined }) {
  const v = S.validation;
  if (missing) return <Note refused={missing.refused}>{whyText(missing)}</Note>;
  if (info.validatorEjson === null && info.validationLevel === null && info.validationAction === null) {
    return <Note>{v.none}</Note>;
  }
  return (
    <>
      <dl className="mb-2 grid grid-cols-[max-content_1fr] gap-x-6 gap-y-1">
        {info.validationLevel !== null && (
          <>
            <dt className="text-text-2">{v.level}</dt>
            <dd className="min-w-0">
              <ServerText text={info.validationLevel} className="block truncate" />
            </dd>
          </>
        )}
        {info.validationAction !== null && (
          <>
            <dt className="text-text-2">{v.action}</dt>
            <dd className="min-w-0">
              <ServerText text={info.validationAction} className="block truncate" />
            </dd>
          </>
        )}
      </dl>
      {info.validatorEjson !== null && (
        <>
          <ReadOnlyJson text={info.validatorEjson} label={v.rules} />
          <CutNote cut={info.validatorCut} />
        </>
      )}
    </>
  );
}

function OptionsSection({ info, missing }: { info: CollectionInfo; missing: Unavailable | undefined }) {
  if (missing) return <Note refused={missing.refused}>{whyText(missing)}</Note>;
  if (info.optionsEjson === "{}") return <Note>{S.options.none}</Note>;
  return (
    <>
      <ReadOnlyJson text={info.optionsEjson} label={S.options.json} />
      <CutNote cut={info.optionsCut} />
    </>
  );
}

function ViewSection({ info, missing }: { info: CollectionInfo; missing: Unavailable | undefined }) {
  if (missing) return <Note refused={missing.refused}>{whyText(missing)}</Note>;
  return (
    <>
      {info.viewOn !== null && (
        <dl className="mb-2 grid grid-cols-[max-content_1fr] gap-x-6">
          <dt className="text-text-2">{S.view.on}</dt>
          <dd className="min-w-0">
            <ServerText text={info.viewOn} className="block truncate font-mono" />
          </dd>
        </dl>
      )}
      {info.pipelineEjson !== null && (
        <>
          <ReadOnlyJson text={info.pipelineEjson} label={S.view.pipeline} />
          <CutNote cut={info.pipelineCut} />
        </>
      )}
    </>
  );
}

type Load = { key: string; s: "loading" } | { key: string; s: "ready"; info: CollectionInfo } | { key: string; s: "failed"; error: AppError };

interface Props {
  workspaceId: string;
  object: ObjectRef;
  /** Bumped by the tab's Reload: the structure is read again. */
  version?: number;
}

/**
 * The Structure view of a document collection or view (read only): its statistics, its
 * indexes with their size and usage, its validation rules, its options or, for a view,
 * what it reads and its pipeline. A part the server refuses to the account says "not
 * available with this account" (never 0, never "none"). Every server text is a text node
 * (names cut with `tipIfCut`, JSON in a read-only CodeMirror).
 *
 * The read is one of the collection's (`collectionInfo`): closing the tab, or the
 * workspace, cancels it on the server. Leaving the view only drops the answer: a cancel
 * would also stop the tab's page in flight, and the read ends at its time limit.
 */
export function CollectionStructure({ workspaceId, object, version = 0 }: Props) {
  const key = JSON.stringify([workspaceId, object.schema, object.name, version]);
  const [load, setLoad] = useState<Load>({ key, s: "loading" });
  const [retry, setRetry] = useState(0);

  useEffect(() => {
    let stale = false;
    setLoad({ key, s: "loading" });
    ipc.collectionInfo(workspaceId, object).then(
      (info) => {
        if (!stale) setLoad({ key, s: "ready", info });
      },
      (e: unknown) => {
        if (!stale) setLoad({ key, s: "failed", error: toAppError(e) });
      },
    );
    return () => {
      stale = true;
    };
    // `key` names the object and the version.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, retry]);

  const shown: Load = load.key === key ? load : { key, s: "loading" };
  let body: ReactNode;
  if (shown.s === "loading") {
    body = (
      <p role="status" className="text-text-2">
        {S.loading}
      </p>
    );
  } else if (shown.s === "failed") {
    body = (
      <div role="alert" className="flex items-start gap-3 text-danger-text">
        <div className="min-w-0 flex-1">
          <p className="font-semibold">{S.loadFailed}</p>
          <p className="break-words whitespace-pre-wrap">{shown.error.message}</p>
        </div>
        <button
          type="button"
          className="rounded-sm border border-border px-2 py-0.5 text-sm text-fg hover:bg-surface-2 outline-none focus-visible:focus-ring"
          onClick={() => setRetry((n) => n + 1)}
        >
          {strings.grid.retry}
        </button>
      </div>
    );
  } else {
    const { info } = shown;
    const part = (p: InfoPart) => info.unavailable.find((u) => u.part === p);
    body =
      info.kind === "view" ? (
        <Section title={S.sections.view}>
          <ViewSection info={info} missing={part("options")} />
        </Section>
      ) : (
        <>
          <Section title={S.sections.stats}>
            <StatsSection info={info} missing={part("stats")} />
          </Section>
          <Section title={S.sections.indexes}>
            <IndexesSection info={info} part={part} />
          </Section>
          <Section title={S.sections.validation}>
            <ValidationSection info={info} missing={part("options")} />
          </Section>
          <Section title={S.sections.options}>
            <OptionsSection info={info} missing={part("options")} />
          </Section>
        </>
      );
  }
  return (
    <div role="region" aria-label={S.label} aria-busy={shown.s === "loading"} className="h-full min-h-0 overflow-auto p-4 text-sm text-text">
      {body}
    </div>
  );
}
