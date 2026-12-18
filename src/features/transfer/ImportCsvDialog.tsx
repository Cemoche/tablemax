import { useEffect, useId, useMemo, useRef, useState } from "react";
import { isConfirmationRequired, toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type {
  CsvPick,
  CsvPreview,
  CsvReadOptions,
  Dialect,
  ImportRequest,
  ImportTarget,
  ObjectRef,
  TransferEvent,
} from "../../lib/types";
import { isTopModal, useModalFocus } from "../../lib/useModalFocus";
import { useChrome } from "../../stores/chrome";
import { type ImportDialogRequest, transferListener, useTransfers } from "../../stores/transfers";
import { useWorkspaces } from "../../stores/workspaces";
import { StatusText } from "../chrome/StatusText";
import { fieldBaseClass } from "../connections/formStyles";
import { cutText, visibleName } from "../documents/fieldNames";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { refreshSidebar } from "../sidebar/SidebarFooter";
import { type LiveEnvSource, useLiveEnv } from "../workspace/useLiveEnv";
import { type FieldMapping, type MatchColumn, matchByName, matchByPosition } from "./columnMatch";
import { formatSize } from "./format";
import { TransferProgress } from "./TransferProgress";

const S = strings.transfer.import;
const T = strings.transfer;

/** The live environment of a workspace closed meanwhile: nothing to look up. */
const NO_WORKSPACE: LiveEnvSource = { connectionId: "", envTag: "local", safeMode: null };

const button =
  "rounded-md border border-pill-border bg-btn px-2.5 py-1 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-icon-dim aria-disabled:hover:bg-btn";
const primary =
  "rounded-md px-2.5 py-1 bg-accent-strong text-accent-contrast outline-none focus-visible:focus-ring aria-disabled:opacity-40";
const check = "accent-accent-control outline-none focus-visible:focus-ring";
const select = `${fieldBaseClass} w-44 shrink-0`;
const wideSelect = `${fieldBaseClass} w-64 min-w-0`;
const short = `${fieldBaseClass} w-16 shrink-0`;
const text = `${fieldBaseClass} w-44 shrink-0`;
const cellSelect = `${fieldBaseClass} w-full min-w-0`;

const OTHER = "other";
const DELIMITERS: [string, string][] = [
  [",", S.delimiters.comma],
  [";", S.delimiters.semicolon],
  ["\t", S.delimiters.tab],
  ["|", S.delimiters.pipe],
];
const QUOTES: [string, string][] = [
  ['"', S.quotes.double],
  ["'", S.quotes.single],
];
/** Characters of a preview cell shown (the backend already cuts them at 1,000). */
const CELL_CHARS = 200;

type MatchMode = "name" | "position";
type TypeMode = "detect" | "text";

/** The target list's value of "New table…" (a table key is a JSON array: never equal). */
const NEW_TABLE = "new";

/** The text type of each dialect (All text; the backend's `infer::text_type`). */
const TEXT_TYPE: Partial<Record<Dialect, string>> = { postgres: "text", mySql: "LONGTEXT", sqlite: "TEXT" };
/** Types offered while typing one (any type of the dialect's vocabulary is accepted by the backend). */
const TYPE_SUGGESTIONS: Partial<Record<Dialect, string[]>> = {
  postgres: ["text", "integer", "bigint", "numeric", "date", "timestamp", "boolean", "varchar(255)", "double precision", "jsonb", "uuid"],
  mySql: ["LONGTEXT", "INT", "BIGINT", "DECIMAL(10,2)", "DATE", "DATETIME", "DATETIME(6)", "VARCHAR(255)", "DOUBLE", "JSON"],
  sqlite: ["TEXT", "INTEGER", "NUMERIC", "REAL", "BLOB"],
};

/** A field of the file as a column of the new table. */
interface NewField {
  include: boolean;
  name: string;
  type: string;
}

/** The file name without its extension: the new table's proposed name. */
const tableNameOf = (fileName: string) => {
  const dot = fileName.lastIndexOf(".");
  return dot > 0 ? fileName.slice(0, dot) : fileName;
};

interface Props {
  request: ImportDialogRequest;
  onClose: () => void;
}

/**
 * The CSV import window (import / export plan, Task 12). The backend opens the native open
 * dialog first (`importCsvPick`; cancelled: no window); then the file's preview with the
 * detected options, the table it goes into, the column each field goes to (or Do not import),
 * and Import (`importCsvStart`). On a connection whose safe mode confirms writes the backend
 * answers ConfirmationRequired: the import's SQL (`importCsvSqlPreview`) is shown in the
 * confirmation, then the import is sent confirmed. Its progress shows here (Run in Background,
 * Cancel), then in the transfer center; on success the tabs open on the table reload. The
 * picked file is forgotten (`importCsvDiscard`) when the window closes without a running or
 * finished import. File names, headers and cells are data: text only.
 */
export function ImportCsvDialog({ request, onClose }: Props) {
  const [picked, setPicked] = useState<CsvPick | null>(null);
  const [pickError, setPickError] = useState<string | null>(null);
  /** The import id while the window owns the pick (a running or finished import owns it then). */
  const owned = useRef<{ workspaceId: string; importId: string } | null>(null);
  const live = useRef(true);
  const asked = useRef(false);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    live.current = true;
    if (!asked.current) {
      asked.current = true;
      const workspaceId = request.workspaceId;
      ipc.importCsvPick(workspaceId).then(
        (pick) => {
          if (!pick) {
            if (live.current) onCloseRef.current();
            return;
          }
          // The window closed while the dialog was open: nothing will use the file.
          if (!live.current) {
            void ipc.importCsvDiscard(workspaceId, pick.importId).catch(() => {});
            return;
          }
          owned.current = { workspaceId, importId: pick.importId };
          setPicked(pick);
        },
        (e: unknown) => {
          if (live.current) setPickError(toAppError(e).message);
        },
      );
    }
    return () => {
      live.current = false;
      // A closed window forgets its file, unless an import holds it. (React's development
      // double mount runs this before the pick answered: nothing is owned yet.)
      const own = owned.current;
      owned.current = null;
      if (own) void ipc.importCsvDiscard(own.workspaceId, own.importId).catch(() => {});
    };
  }, [request.workspaceId]);

  if (pickError !== null) return <PickFailed message={pickError} onClose={onClose} />;
  if (!picked) return null;
  return (
    <ImportWindow
      request={request}
      pick={picked}
      onClose={onClose}
      onHandOff={(handed) => {
        owned.current = handed ? null : { workspaceId: request.workspaceId, importId: picked.importId };
      }}
    />
  );
}

/** The file could not be picked (the connection cannot import, the file cannot be read). */
function PickFailed({ message, onClose }: { message: string; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  useEscape(onClose, () => false, ref);
  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="flex w-[28rem] max-w-[90vw] flex-col gap-3 rounded-md border border-border bg-surface p-4 text-sm text-text shadow-lg"
      >
        <h2 id={titleId} className="text-lg font-semibold">
          {S.title}
        </h2>
        <p role="alert" className="break-words whitespace-pre-wrap text-danger-text">
          {S.previewFailed(message)}
        </p>
        <div className="flex justify-end">
          <button type="button" className={button} autoFocus onClick={onClose}>
            {S.cancel}
          </button>
        </div>
      </div>
    </div>
  );
}

/** Escape closes, unless `held()` (a start in flight, a question on top that answers it). */
function useEscape(close: () => void, held: () => boolean, root: React.RefObject<Element | null>) {
  const closeRef = useRef(close);
  closeRef.current = close;
  const heldRef = useRef(held);
  heldRef.current = held;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // A dialog above this one answers Escape first.
      if (!isTopModal(root.current)) return;
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat && !heldRef.current()) closeRef.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);
}

/** The tabs open on `object` in the workspace (the ones an import into it must reload). */
function reloadTabsOf(workspaceId: string, object: ObjectRef, database: string | null) {
  const w = useWorkspaces.getState().workspaces.find((x) => x.id === workspaceId);
  if (!w) return;
  for (const t of w.tabs) {
    if (t.kind !== "table" || t.object.name !== object.name || (t.object.schema ?? null) !== (object.schema ?? null))
      continue;
    if (t.database !== undefined && t.database !== database) continue;
    useChrome.getState().requestReload(t.id);
  }
}

/** The option value of a table: schema and name, so same-named tables of two schemas stay apart. */
const tableKey = (o: ObjectRef) => JSON.stringify([o.schema ?? null, o.name]);

const headersKey = (p: CsvPreview) => JSON.stringify(p.headers);

interface WindowProps extends Props {
  pick: CsvPick;
  /** True: an import holds the picked file (the window must not discard it); false: the window does. */
  onHandOff: (handed: boolean) => void;
}

function ImportWindow({ request, pick, onClose, onHandOff }: WindowProps) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  const id = useId();
  const workspaceId = request.workspaceId;
  const importId = pick.importId;
  const workspace = useWorkspaces((s) => s.workspaces.find((w) => w.id === workspaceId));
  const env = useLiveEnv(workspace ?? NO_WORKSPACE);
  // The table asked for decides the schema listed (a tab on audit.orders while public is current).
  const schema = request.object ? request.object.schema : (workspace?.currentSchema ?? null);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);

  // ---- The file: options and preview ----
  const detected = pick.preview.options;
  const [options, setOptions] = useState<CsvReadOptions>(detected);
  const [delimiterChoice, setDelimiterChoice] = useState(
    DELIMITERS.some(([d]) => d === detected.delimiter) ? detected.delimiter : OTHER,
  );
  const [otherDelimiter, setOtherDelimiter] = useState(delimiterChoice === OTHER ? detected.delimiter : "");
  const [preview, setPreview] = useState<CsvPreview>(pick.preview);
  const [reading, setReading] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const previewSeq = useRef(0);

  const reread = (next: CsvReadOptions) => {
    setOptions(next);
    const seq = ++previewSeq.current;
    setReading(true);
    setPreviewError(null);
    ipc.importCsvPreview(workspaceId, importId, next).then(
      (p) => {
        if (seq !== previewSeq.current || !live.current) return;
        setReading(false);
        setPreview(p);
      },
      (e: unknown) => {
        if (seq !== previewSeq.current || !live.current) return;
        setReading(false);
        setPreviewError(S.previewFailed(toAppError(e).message));
      },
    );
  };
  const setOption = (patch: Partial<CsvReadOptions>) => reread({ ...options, ...patch });
  const chooseDelimiter = (choice: string) => {
    setDelimiterChoice(choice);
    if (choice !== OTHER) setOption({ delimiter: choice });
    else if ([...otherDelimiter].length === 1) setOption({ delimiter: otherDelimiter });
  };
  const typeDelimiter = (value: string) => {
    setOtherDelimiter(value);
    if ([...value].length === 1) setOption({ delimiter: value });
  };

  // ---- The target table and its columns ----
  const [tables, setTables] = useState<ObjectRef[] | null>(null);
  const [tablesError, setTablesError] = useState<string | null>(null);
  const [target, setTarget] = useState<ObjectRef | null>(request.object ?? null);
  const [newTable, setNewTable] = useState(false);
  const [columns, setColumns] = useState<MatchColumn[] | null>(null);
  const [columnsError, setColumnsError] = useState<string | null>(null);

  useEffect(() => {
    let stale = false;
    ipc.objectsList(workspaceId, schema).then(
      (list) => {
        if (stale) return;
        const found = list.filter((o) => o.kind === "table").map((o) => ({ schema: o.schema, name: o.name }));
        // The table asked for stays offered even when it is not in the listed schema.
        const asked = request.object;
        if (asked && !found.some((t) => tableKey(t) === tableKey(asked))) found.unshift(asked);
        setTables(found);
      },
      (e: unknown) => {
        if (stale) return;
        setTables(request.object ? [request.object] : []);
        setTablesError(S.tablesFailed(toAppError(e).message));
      },
    );
    return () => {
      stale = true;
    };
  }, [workspaceId, schema, request.object]);

  useEffect(() => {
    setColumns(null);
    setColumnsError(null);
    if (!target) return;
    let stale = false;
    ipc.tableInfo(workspaceId, target, false).then(
      (info) => {
        if (!stale) setColumns(info.columns.map((c) => ({
              name: c.name,
              generated: c.generated,
              required: !c.generated && c.nullable === false && c.default === null && !c.autoIncrement,
            })));
      },
      (e: unknown) => {
        if (!stale) setColumnsError(S.columnsFailed(toAppError(e).message));
      },
    );
    return () => {
      stale = true;
    };
  }, [workspaceId, target]);

  // ---- The mapping: matched again when the fields, the table or the match mode change ----
  const [matchMode, setMatchMode] = useState<MatchMode>(detected.header ? "name" : "position");
  const autoKey = JSON.stringify([headersKey(preview), columns?.map((c) => c.name) ?? null, matchMode]);
  const auto = useMemo<FieldMapping>(() => {
    if (!columns) return preview.headers.map(() => null);
    return matchMode === "name" ? matchByName(preview.headers, columns) : matchByPosition(preview.headers, columns);
  }, [preview.headers, columns, matchMode]);
  const [manual, setManual] = useState<{ key: string; mapping: FieldMapping } | null>(null);
  const mapping = manual?.key === autoKey ? manual.mapping : auto;
  const mapField = (field: number, column: string | null) => {
    // A column receives one field: choosing it for this one takes it from another.
    const next = mapping.map((c, i) => (i === field ? column : c === column ? null : c));
    setManual({ key: autoKey, mapping: next });
  };
  const targets = (columns ?? []).filter((c) => !c.generated);

  // ---- A new table: a column per field, named after the header, typed as detected ----
  const dialect = workspace?.dialect ?? null;
  const textType = (dialect && TEXT_TYPE[dialect]) ?? "text";
  const [newName, setNewName] = useState(() => tableNameOf(pick.fileName));
  const [idColumn, setIdColumn] = useState(false);
  const [typeMode, setTypeMode] = useState<TypeMode>("detect");
  const fieldsKey = headersKey(preview);
  const typesKey = JSON.stringify([fieldsKey, typeMode, preview.inferred ?? []]);
  const [edits, setEdits] = useState<{ key: string; list: Partial<NewField>[] } | null>(null);
  const [typeEdits, setTypeEdits] = useState<{ key: string; list: (string | undefined)[] } | null>(null);
  const newFields: NewField[] = preview.headers.map((h, i) => {
    const edit = edits?.key === fieldsKey ? edits.list[i] : undefined;
    const typed = typeEdits?.key === typesKey ? typeEdits.list[i] : undefined;
    const proposed = typeMode === "detect" ? (preview.inferred?.[i] ?? textType) : textType;
    return { include: edit?.include ?? true, name: edit?.name ?? h, type: typed ?? proposed };
  });
  const editField = (field: number, patch: Partial<NewField>) => {
    const list = edits?.key === fieldsKey ? [...edits.list] : [];
    list[field] = { ...list[field], ...patch };
    setEdits({ key: fieldsKey, list });
  };
  const editType = (field: number, type: string) => {
    const list = typeEdits?.key === typesKey ? [...typeEdits.list] : [];
    list[field] = type;
    setTypeEdits({ key: typesKey, list });
  };
  const included = newFields.flatMap((f, field) => (f.include ? [{ ...f, field }] : []));

  const mappedCount = newTable ? included.length : mapping.filter((c) => c !== null).length;

  // ---- Import ----
  const [nullText, setNullText] = useState("");
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [jobId, setJobId] = useState<string | null>(null);
  /** The import's SQL safe mode asks about. */
  const [confirming, setConfirming] = useState<string[] | null>(null);
  const transfer = useTransfers((s) => (jobId ? s.transfers.find((t) => t.jobId === jobId) : undefined));
  const ended = transfer && (transfer.status === "failed" || transfer.status === "cancelled") ? transfer : null;
  const showProgress = transfer !== undefined && ended === null;

  // A running or finished import holds the file; a failed or cancelled one leaves it to the window.
  const holds = transfer !== undefined && (transfer.status === "running" || transfer.status === "finished");
  const handOff = useRef(onHandOff);
  handOff.current = onHandOff;
  useEffect(() => handOff.current(holds), [holds]);

  const busy = useRef(false);
  const confirmingRef = useRef(false);
  confirmingRef.current = confirming !== null;
  useEscape(onClose, () => busy.current || confirmingRef.current, ref);

  // Import unmounts when the job starts: focus goes to the progress section; back on the form
  // after a failure, to Import.
  const progressRef = useRef<HTMLDivElement>(null);
  const importRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (showProgress) progressRef.current?.querySelector("button")?.focus();
    else if (ended) importRef.current?.focus();
  }, [showProgress, ended !== null]);

  /** Why Import is off, said under the preview (a read error is said where it happened). */
  const mappedColumns = new Set(mapping);
  const missing = (columns ?? []).filter((c) => c.required && !mappedColumns.has(c.name)).map((c) => visibleName(c.name));
  const reason = newTable
    ? newName.trim() === ""
      ? S.noTableName
      : included.length === 0
        ? S.noColumns
        : included.some((f) => f.name.trim() === "")
          ? S.emptyColumnName
          : null
    : target === null
      ? S.noTarget
      : mappedCount === 0 && columns !== null
        ? S.noColumns
        : missing.length > 0
          ? S.requiredUnmapped(missing)
          : null;
  const ready = newTable
    ? reason === null && !previewError && !reading
    : reason === null && columns !== null && !columnsError && !previewError && !reading;
  /** The table the import goes into: the chosen one, or the new one (in the listed schema). */
  const destination: ObjectRef | null = newTable ? { schema, name: newName } : target;

  const buildRequest = (object: ObjectRef): ImportRequest => {
    if (!newTable) {
      return {
        options,
        nullText,
        target: { kind: "existing", object },
        mapping: mapping.flatMap((column, field) => (column === null ? [] : [{ column, field }])),
      };
    }
    const created: ImportTarget = {
      kind: "new",
      object,
      columns: included.map((f) => ({ name: f.name, typeSql: f.type })),
      idColumn,
    };
    return { options, nullText, target: created, mapping: included.map((f) => ({ column: f.name, field: f.field })) };
  };

  const start = (confirmed = false) => {
    if (busy.current || !ready || destination === null) return;
    busy.current = true;
    setStarting(true);
    setError(null);
    const object = destination;
    const creates = newTable;
    // The database the import runs on: a switch while it runs must not change the tabs reloaded.
    const database = useWorkspaces.getState().workspaces.find((x) => x.id === workspaceId)?.database ?? null;
    const req = buildRequest(object);
    const name = cutText(visibleName(object.name), 120);
    const listener = transferListener();
    const onEvent = (e: TransferEvent) => {
      listener.onEvent(e);
      // The rows are in: the tabs on the table show them (even with the window closed); a new
      // table appears in the sidebar and the catalog.
      if (e.event !== "finished") return;
      if (!creates) {
        reloadTabsOf(workspaceId, object, database);
        return;
      }
      const ws = useWorkspaces.getState().workspaces.find((x) => x.id === workspaceId);
      if (ws?.status === "connected") refreshSidebar(ws);
    };
    ipc.importCsvStart(workspaceId, importId, req, onEvent, confirmed).then(
      (started) => {
        busy.current = false;
        useTransfers.getState().started({ workspaceId, kind: "import", title: S.transferTitle(name) }, started);
        listener.bind(started.jobId);
        if (!live.current) return;
        setStarting(false);
        setJobId(started.jobId);
      },
      (e: unknown) => {
        const err = toAppError(e);
        if (!isConfirmationRequired(err)) {
          busy.current = false;
          if (!live.current) return;
          setStarting(false);
          setError(err.message);
          return;
        }
        // Safe mode asks before the import writes: its SQL, then Import again, confirmed.
        ipc.importCsvSqlPreview(workspaceId, importId, req).then(
          (sql) => {
            busy.current = false;
            if (!live.current) return;
            setStarting(false);
            setConfirming(sql);
          },
          (e2: unknown) => {
            busy.current = false;
            if (!live.current) return;
            setStarting(false);
            setError(toAppError(e2).message);
          },
        );
      },
    );
  };

  /** The column field `i` goes to (null: not imported). */
  const columnOf = (i: number): string | null =>
    newTable ? (newFields[i]?.include ? newFields[i].name : null) : (mapping[i] ?? null);
  const previewHeading = (i: number, h: string) => {
    const column = columnOf(i);
    return column === null ? visibleName(h) : S.mappedHeader(visibleName(h), visibleName(column));
  };
  /** The statements of the confirmation that run (its comments do not). */
  const flagged = (confirming ?? []).flatMap((sql, i) => (sql.startsWith("--") ? [] : [i]));

  const uncertain = !pick.encodingCertain && options.encoding === detected.encoding;
  const fileName = pick.fileName;

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-busy={starting}
        className="flex max-h-[88vh] w-[52rem] max-w-[92vw] flex-col gap-3 overflow-auto rounded-md border border-border bg-surface p-4 text-sm text-text shadow-lg"
      >
        <h2 id={titleId} className="text-lg font-semibold">
          {S.title}
        </h2>
        {showProgress && transfer ? (
          <div ref={progressRef}>
            <TransferProgress transfer={transfer} onBackground={onClose} onClose={onClose} />
          </div>
        ) : (
          <>
            <div className="flex min-w-0 flex-wrap items-center gap-x-6 gap-y-2">
              <p className="flex min-w-0 items-baseline gap-2">
                <span className="shrink-0 text-text-2">{S.file}</span>
                <span className="min-w-0 truncate font-mono" {...tipIfCut(fileName)}>
                  {fileName}
                </span>
                <span className="shrink-0 text-text-2 tabular-nums">{formatSize(preview.sizeBytes)}</span>
              </p>
              <div className="flex min-w-0 items-center gap-2">
                <label htmlFor={`${id}-target`} className="shrink-0 text-text-2">
                  {S.target}
                </label>
                <select
                  id={`${id}-target`}
                  className={wideSelect}
                  autoFocus
                  value={newTable ? NEW_TABLE : target ? tableKey(target) : ""}
                  onChange={(e) => {
                    const choice = e.target.value;
                    setNewTable(choice === NEW_TABLE);
                    setTarget(tables?.find((t) => tableKey(t) === choice) ?? null);
                  }}
                >
                  <option value="">{tables === null ? S.loadingTables : S.chooseTable}</option>
                  {(tables ?? []).map((t) => (
                    <option key={tableKey(t)} value={tableKey(t)}>
                      {visibleName(t.name)}
                    </option>
                  ))}
                  <option value={NEW_TABLE}>{S.newTable}</option>
                </select>
                {newTable && (
                  <input
                    aria-label={S.newTableName}
                    className={text}
                    value={newName}
                    onChange={(e) => setNewName(e.target.value)}
                  />
                )}
              </div>
            </div>
            {newTable && (
              <div className="flex flex-wrap items-center gap-x-6 gap-y-2">
                <div role="radiogroup" aria-labelledby={`${id}-types`} className="flex items-center gap-3">
                  <span id={`${id}-types`} className="font-medium">
                    {S.types}
                  </span>
                  {(["detect", "text"] as const).map((m) => (
                    <label key={m} className="flex items-center gap-1.5">
                      <input
                        type="radio"
                        name={`${id}-types`}
                        className={check}
                        checked={typeMode === m}
                        onChange={() => setTypeMode(m)}
                      />
                      {m === "detect" ? S.detectTypes : S.allText}
                    </label>
                  ))}
                </div>
                <label className="flex items-center gap-2" {...tip(S.idColumnHint)}>
                  <input
                    type="checkbox"
                    className={check}
                    checked={idColumn}
                    aria-describedby={idColumn ? undefined : `${id}-idnote`}
                    onChange={(e) => setIdColumn(e.target.checked)}
                  />
                  {S.idColumn}
                </label>
                {!idColumn && (
                  <p id={`${id}-idnote`} className="text-text-2">
                    {S.idColumnNote}
                  </p>
                )}
              </div>
            )}
            {tablesError && <p className="text-danger-text">{tablesError}</p>}
            {tables !== null && tables.length === 0 && !tablesError && <p className="text-text-2">{S.noTables}</p>}

            <fieldset className="flex min-w-0 flex-col gap-2">
              <legend className="mb-1 font-medium">{S.options}</legend>
              <div className="flex flex-wrap items-center gap-x-6 gap-y-2">
                <div className="flex items-center gap-2">
                  <label htmlFor={`${id}-delim`} className="text-text-2">
                    {S.delimiter}
                  </label>
                  <select
                    id={`${id}-delim`}
                    className={select}
                    value={delimiterChoice}
                    onChange={(e) => chooseDelimiter(e.target.value)}
                  >
                    {DELIMITERS.map(([d, label]) => (
                      <option key={label} value={d}>
                        {label}
                      </option>
                    ))}
                    <option value={OTHER}>{S.delimiters.other}</option>
                  </select>
                  {delimiterChoice === OTHER && (
                    <input
                      aria-label={S.otherDelimiter}
                      className={short}
                      maxLength={1}
                      value={otherDelimiter}
                      onChange={(e) => typeDelimiter(e.target.value)}
                    />
                  )}
                </div>
                <div className="flex items-center gap-2">
                  <label htmlFor={`${id}-quote`} className="text-text-2">
                    {S.quote}
                  </label>
                  <select
                    id={`${id}-quote`}
                    className={select}
                    value={options.quote}
                    onChange={(e) => setOption({ quote: e.target.value })}
                  >
                    {QUOTES.map(([q, label]) => (
                      <option key={q} value={q}>
                        {label}
                      </option>
                    ))}
                  </select>
                </div>
                <div className="flex items-center gap-2">
                  <label htmlFor={`${id}-enc`} className="text-text-2">
                    {S.encoding}
                  </label>
                  <select
                    id={`${id}-enc`}
                    className={select}
                    value={options.encoding}
                    onChange={(e) => setOption({ encoding: e.target.value as CsvReadOptions["encoding"] })}
                  >
                    <option value="utf8">{S.encodings.utf8}</option>
                    <option value="windows1252">{S.encodings.windows1252}</option>
                  </select>
                </div>
                <label className="flex items-center gap-2">
                  <input
                    type="checkbox"
                    className={check}
                    checked={options.header}
                    onChange={(e) => {
                      // Without a header the fields are column_1…n: only the position can match them.
                      if (!e.target.checked) setMatchMode("position");
                      setOption({ header: e.target.checked });
                    }}
                  />
                  {S.header}
                </label>
                <div className="flex items-center gap-2">
                  <label htmlFor={`${id}-null`} className="text-text-2">
                    {S.nullText}
                  </label>
                  <input
                    id={`${id}-null`}
                    className={text}
                    maxLength={64}
                    placeholder={S.nullTextHint}
                    value={nullText}
                    onChange={(e) => setNullText(e.target.value)}
                  />
                </div>
              </div>
              {uncertain && <p className="text-warning">{S.encodingUncertain}</p>}
            </fieldset>

            <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
              {!newTable && (
              <div role="radiogroup" aria-labelledby={`${id}-match`} className="flex items-center gap-3">
                <span id={`${id}-match`} className="font-medium">
                  {S.match}
                </span>
                {(["name", "position"] as const).map((m) => (
                  <label key={m} className="flex items-center gap-1.5">
                    <input
                      type="radio"
                      name={`${id}-match`}
                      className={check}
                      checked={matchMode === m}
                      onChange={() => setMatchMode(m)}
                    />
                    {m === "name" ? S.matchByName : S.matchByPosition}
                  </label>
                ))}
              </div>
              )}
              <p className="text-text-2">{S.fieldsMapped(mappedCount, preview.headers.length)}</p>
            </div>

            <section className="flex min-w-0 flex-col gap-1">
              <h3 className="font-medium">{S.columns}</h3>
              <div className="max-h-56 overflow-y-auto rounded-md border border-border">
                <table aria-label={S.columns} className="w-full table-fixed border-collapse text-xs">
                  <thead>
                    <tr className="text-left text-text-2">
                      <th scope="col" className="w-[35%] border-b border-sep px-2 py-1 font-normal">
                        {S.fieldColumn}
                      </th>
                      <th scope="col" className="w-[30%] border-b border-sep px-2 py-1 font-normal">
                        {S.sampleColumn}
                      </th>
                      {newTable ? (
                        <>
                          <th scope="col" className="w-8 border-b border-sep px-2 py-1 font-normal">
                            <span className="sr-only">{S.import}</span>
                          </th>
                          <th scope="col" className="border-b border-sep px-2 py-1 font-normal">
                            {S.nameColumn}
                          </th>
                          <th scope="col" className="w-[20%] border-b border-sep px-2 py-1 font-normal">
                            {S.typeColumn}
                          </th>
                        </>
                      ) : (
                        <th scope="col" className="border-b border-sep px-2 py-1 font-normal">
                          {S.targetColumn}
                        </th>
                      )}
                    </tr>
                  </thead>
                  <tbody>
                    {preview.headers.map((h, i) => {
                      const name = visibleName(h);
                      const sample = cutText(preview.rows[0]?.[i] ?? "", CELL_CHARS);
                      return (
                        <tr key={i} className="odd:bg-content">
                          <th scope="row" className="truncate px-2 py-0.5 text-left font-mono font-semibold" {...tipIfCut(name)}>
                            {name}
                          </th>
                          <td className="truncate px-2 py-0.5 font-mono text-text-2" {...tipIfCut(sample)}>
                            {sample}
                          </td>
                          {newTable ? (
                            <>
                              <td className="px-2 py-0.5">
                                <input
                                  type="checkbox"
                                  aria-label={S.importField(h)}
                                  className={check}
                                  checked={newFields[i].include}
                                  onChange={(e) => editField(i, { include: e.target.checked })}
                                />
                              </td>
                              <td className="px-2 py-0.5">
                                <input
                                  aria-label={S.newColumnName(h)}
                                  className={cellSelect}
                                  value={newFields[i].name}
                                  onChange={(e) => editField(i, { name: e.target.value })}
                                />
                              </td>
                              <td className="px-2 py-0.5">
                                <input
                                  aria-label={S.newColumnType(h)}
                                  className={cellSelect}
                                  list={`${id}-typelist`}
                                  spellCheck={false}
                                  value={newFields[i].type}
                                  {...tip(S.typeHint)}
                                  onChange={(e) => editType(i, e.target.value)}
                                />
                              </td>
                            </>
                          ) : (
                          <td className="px-2 py-0.5">
                            <select
                              aria-label={S.fieldTarget(h)}
                              className={cellSelect}
                              value={mapping[i] ?? ""}
                              onChange={(e) => mapField(i, e.target.value === "" ? null : e.target.value)}
                            >
                              <option value="">{S.doNotImport}</option>
                              {targets.map((c) => (
                                <option key={c.name} value={c.name}>
                                  {visibleName(c.name)}
                                </option>
                              ))}
                            </select>
                          </td>
                          )}
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
                {newTable && (
                  <datalist id={`${id}-typelist`}>
                    {((dialect && TYPE_SUGGESTIONS[dialect]) ?? []).map((t) => (
                      <option key={t} value={t} />
                    ))}
                  </datalist>
                )}
              </div>
            </section>

            <section className="flex min-w-0 flex-col gap-1">
              <h3 className="font-medium">{S.preview}</h3>
              <div className="max-h-56 min-h-16 overflow-auto rounded-md border border-border">
                <table aria-label={S.previewLabel(preview.rows.length)} className="border-collapse text-xs">
                  <thead>
                    <tr>
                      {preview.headers.map((h, i) => (
                        <th
                          key={i}
                          scope="col"
                          className="max-w-48 truncate border-b border-sep px-1.5 py-1 text-left font-mono font-semibold"
                          {...tipIfCut(previewHeading(i, h))}
                        >
                          {previewHeading(i, h)}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {preview.rows.map((row, r) => (
                      <tr key={r} className="odd:bg-content">
                        {preview.headers.map((_, c) => {
                          const cell = cutText(row[c] ?? "", CELL_CHARS);
                          return (
                            <td
                              key={c}
                              className={`max-w-48 truncate px-1.5 py-0.5 font-mono ${columnOf(c) === null ? "text-text-2" : ""}`}
                              {...tipIfCut(cell)}
                            >
                              {cell}
                            </td>
                          );
                        })}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {preview.headerIssues.map((h) => (
                <p key={h.field} className="text-text-2">
                  {S.headerIssue(h.field + 1, h.name)}
                </p>
              ))}
              {preview.truncated && <p className="text-text-2">{S.previewTruncated}</p>}
              {preview.problem && (
                <div className="text-warning">
                  <p className="font-medium">
                    {S.problem}
                    {preview.problem.line !== null ? ` · ${T.line(preview.problem.line)}` : ""}
                  </p>
                  <p className="break-words">{preview.problem.message}</p>
                </div>
              )}
              {previewError && <p className="text-danger-text">{previewError}</p>}
              {columnsError && <p className="text-danger-text">{columnsError}</p>}
            </section>

            <StatusText text={starting ? S.starting : reading ? S.reading : ""} className="text-text-2" />
            {reason !== null && tables !== null && <p className="text-text-2">{reason}</p>}
            {ended && ended.status === "failed" && ended.error && (
              <div role="alert" className="text-danger-text">
                <p className="font-semibold">
                  {S.lastFailed}
                  {ended.line !== null ? ` · ${T.line(ended.line)}` : ""}
                </p>
                <p className="break-words whitespace-pre-wrap">{ended.error.message}</p>
              </div>
            )}
            {error !== null && (
              <div role="alert" className="text-danger-text">
                <p className="font-semibold">{S.failed}</p>
                <p className="break-words whitespace-pre-wrap">{error}</p>
              </div>
            )}
            <div className="flex justify-end gap-2">
              <button type="button" className={button} {...softDisabled(starting, onClose)}>
                {S.cancel}
              </button>
              <button
                ref={importRef}
                type="button"
                className={primary}
                {...tip(reason ?? previewError ?? columnsError ?? S.importHint)}
                {...softDisabled(starting || !ready, () => start())}
              >
                {S.import}
              </button>
            </div>
          </>
        )}
      </div>
      {confirming !== null && (
        <ConfirmRunDialog
          connectionName={workspace?.name ?? ""}
          envTag={env.envTag}
          safeMode={env.mode}
          statements={confirming}
          flagged={flagged}
          onCancel={() => setConfirming(null)}
          onRun={() => {
            setConfirming(null);
            start(true);
          }}
        />
      )}
    </div>
  );
}
