import { AlertTriangle, RefreshCw, X } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import { hiddenParts } from "../../lib/hiddenChars";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { cancelReads, pendingCancels } from "../../stores/documentTabs";
import { tip } from "../../lib/tooltip";
import type { AppError, DocumentQuery, ExplainResult, ObjectRef } from "../../lib/types";
import { formatSize } from "../transfer/format";
import { visibleName } from "./fieldNames";
import { useSyncRef } from "../../lib/useSyncRef";

const S = strings.documents.explain;
const nf = new Intl.NumberFormat("en-US");

const button =
  "flex h-6.5 items-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel focus-visible:focus-ring";
const ICON = { size: 14, strokeWidth: 1.6, "aria-hidden": true } as const;

interface Props {
  workspaceId: string;
  object: ObjectRef;
  /** The query of the page shown, with the page's offset and size: what is explained. */
  query: DocumentQuery;
  offset: number;
  limit: number;
  onClose: () => void;
}

type State =
  | { status: "running" }
  | { status: "done"; result: ExplainResult }
  | { status: "failed"; error: AppError }
  | { status: "cancelled" };

const count = (n: number | null) => (n === null ? S.unknown : nf.format(n));

/**
 * The server's text as it can be read: the characters that show nothing or reorder the text
 * around them written as their escapes (marked), line breaks and tabs kept for the layout.
 */
function visibleText(text: string): ReactNode[] {
  return hiddenParts(text).map((part, i) =>
    typeof part === "string" ? (
      part
    ) : (
      <span key={i} className="text-muted">
        {part.escape}
      </span>
    ),
  );
}

/**
 * The explain of the page a collection tab shows (`documentsExplain`): what running it cost
 * (returned, documents and keys examined, time), the index used, a full collection scan and
 * an in-memory sort said in words (with an icon, never by colour alone), the winning plan's
 * stages and the server's reply. Names and the reply are server data: React text, hidden
 * characters written as escapes. Asked when it opens and on "Explain again"; Cancel stops
 * it like the collection's other reads (`documentsCancel`).
 */
export function ExplainPanel({ workspaceId, object, query, offset, limit, onClose }: Props) {
  const titleId = useId();
  const [state, setState] = useState<State>({ status: "running" });
  const request = useRef(0);
  const args = useRef({ workspaceId, object, query, offset, limit });
  useSyncRef(args, { workspaceId, object, query, offset, limit });

  const run = useCallback(() => {
    const id = ++request.current;
    setState({ status: "running" });
    const a = args.current;
    // Sent once a cancel of the collection asked before it is answered: it would stop this too.
    const explain = () => ipc.documentsExplain(a.workspaceId, a.object, a.query, a.offset, a.limit);
    const wait = pendingCancels(a.workspaceId, a.object);
    (wait ? wait.then(() => (request.current === id ? explain() : null)) : explain()).then(
      (result) => {
        if (result && request.current === id) setState({ status: "done", result });
      },
      (e: unknown) => {
        if (request.current !== id) return;
        const error = toAppError(e);
        setState(error.kind === "cancelled" ? { status: "cancelled" } : { status: "failed", error });
      },
    );
  }, []);

  useEffect(() => {
    run();
    return () => {
      // Closed or unmounted: a late answer is dropped.
      request.current++;
    };
  }, [run]);

  const cancel = () => {
    void cancelReads(workspaceId, object).catch(() => {});
  };

  return (
    <section
      aria-labelledby={titleId}
      aria-busy={state.status === "running"}
      className="flex max-h-[45%] min-h-0 shrink-0 flex-col border-b border-border bg-surface text-sm text-text"
    >
      <div className="flex items-center gap-2 border-b border-sep px-3 py-1.5">
        <h2 id={titleId} className="flex-1 font-semibold">
          {S.title}
        </h2>
        {state.status === "running" ? (
          <button type="button" className={button} onClick={cancel}>
            {S.cancel}
          </button>
        ) : (
          <button type="button" className={button} onClick={run}>
            <RefreshCw {...ICON} />
            <span>{S.refresh}</span>
          </button>
        )}
        <button type="button" aria-label={S.closeHint} {...tip(S.closeHint)} className={`${button} px-1.5`} onClick={onClose}>
          <X {...ICON} />
        </button>
      </div>
      <div className="min-h-0 overflow-auto px-3 py-2">
        <p role="status" className="text-muted">
          {state.status === "running" ? S.running : state.status === "cancelled" ? S.cancelled : ""}
        </p>
        {state.status === "failed" && (
          <div role="alert" className="text-danger-text">
            <p className="font-semibold">{S.failed}</p>
            <p className="break-words whitespace-pre-wrap">{state.error.message}</p>
          </div>
        )}
        {state.status === "done" && <Result result={state.result} />}
      </div>
    </section>
  );
}

function Flag({ children }: { children: ReactNode }) {
  return (
    <p className="flex items-start gap-1.5 rounded-sm border-l-4 border-warning bg-warning/15 px-2 py-1">
      <AlertTriangle {...ICON} className="mt-0.5 shrink-0" />
      <span>{children}</span>
    </p>
  );
}

function Result({ result }: { result: ExplainResult }) {
  const { summary } = result;
  const rows: [string, string][] = [
    [S.returned, count(summary.returned)],
    [S.docsExamined, count(summary.docsExamined)],
    [S.keysExamined, count(summary.keysExamined)],
    [S.time, summary.millis === null ? S.unknown : S.millis(nf.format(summary.millis))],
    [
      summary.indexes.length > 1 ? S.indexesUsed : S.indexUsed,
      !summary.summarised ? S.unknown : summary.indexes.length === 0 ? S.noIndex : summary.indexes.map(visibleName).join(", "),
    ],
  ];
  return (
    <div className="flex flex-col gap-2">
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-0.5">
        {rows.map(([label, value]) => (
          <div key={label} className="contents">
            <dt className="text-text-2">{label}</dt>
            <dd className="break-words tabular-nums">{value}</dd>
          </div>
        ))}
      </dl>
      {!summary.summarised && <Flag>{S.notSummarised}</Flag>}
      {result.stopped !== null && <Flag>{S.stopped(result.stopped)}</Flag>}
      {summary.collectionScan && <Flag>{S.collectionScan}</Flag>}
      {summary.inMemorySort && <Flag>{S.inMemorySort}</Flag>}
      {result.plan.length > 0 && (
        <div>
          <h3 className="font-semibold">{S.plan}</h3>
          <ol className="font-mono">
            {result.plan.map((st, i) => (
              <li key={i} style={{ paddingLeft: `${Math.min(st.depth, 40) * 1.25}rem` }}>
                {st.index === null ? visibleName(st.stage) : S.stageIndex(visibleName(st.stage), visibleName(st.index))}
              </li>
            ))}
          </ol>
          {result.planCut && <p className="text-muted">{S.planCut}</p>}
          {result.textsCut && <p className="text-muted">{S.textsCut}</p>}
        </div>
      )}
      <div>
        <h3 className="font-semibold">{S.raw}</h3>
        {result.rawEjson === null ? (
          <p className="text-muted">{S.rawTooLarge(formatSize(result.replyBytes))}</p>
        ) : (
          <>
            <pre
              tabIndex={0}
              aria-label={S.raw}
              className="max-h-64 overflow-auto rounded-sm bg-bg px-2 py-1 font-mono text-xs break-all whitespace-pre-wrap outline-none focus-visible:focus-ring-inset"
            >
              {visibleText(result.rawEjson)}
            </pre>
            {result.rawCut && <p className="text-muted">{S.rawCut}</p>}
          </>
        )}
      </div>
    </div>
  );
}
