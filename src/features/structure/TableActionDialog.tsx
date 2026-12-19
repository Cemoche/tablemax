// Truncate… and Drop… of a table, from the sidebar (plan 2026-12-08 structure editing, Task 16;
// spec §3 "Table : renommer, vider, supprimer", decision D11). The dialog IS the confirmation:
// it shows what happens in words, the exact SQL the backend planned (`tableActionPreview`,
// asked again at each option), the connection and its tag; Run sends that very preview as the
// approved one, with the table identity read when the dialog opened (#791) and the place
// (database + target) the workspace had then (#725, #768). Drop also asks for the table's name.
// On a connection whose safe mode confirms writes the backend answers confirmationRequired
// first (nothing ran): the dialog says so and the next Run is the confirmed one.
import { TriangleAlert } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import {
  isConfirmationRequired,
  isDatabaseStructureChanged,
  isServerChanged,
  isServerRestarted,
  isStructureChanged,
  isTableNotIdentified,
  isTableReplaced,
  toAppError,
} from "../../lib/errors";
import { hasHidden } from "../../lib/hiddenChars";
import * as ipc from "../../lib/ipc";
import { safeModeBannerText } from "../../lib/safeMode";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import type { AppError, Dialect, ObjectRef, StructurePreview, TableAction } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useWorkspaces } from "../../stores/workspaces";
import { StatusText } from "../chrome/StatusText";
import { tagDotClass } from "../chrome/swatch";
import { InertSql } from "../safety/InertSql";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { tableActionNoteText } from "./notes";
import { shownMessage, shownName } from "./shownText";

const S = strings.tableActions;

export type TableActionKind = "truncate" | "drop";

interface Props {
  workspaceId: string;
  object: ObjectRef;
  kind: TableActionKind;
  dialect: Dialect;
  onClose: () => void;
}

/** The options an engine has for an action (spec §4 "Vider et supprimer"). */
export function actionOptions(dialect: Dialect, kind: TableActionKind): ("cascade" | "restartIdentity")[] {
  if (dialect === "postgres") return kind === "truncate" ? ["cascade", "restartIdentity"] : ["cascade"];
  // SQLite: "Reset AUTOINCREMENT" (restartIdentity on the wire), truncate only.
  if (dialect === "sqlite") return kind === "truncate" ? ["restartIdentity"] : [];
  return [];
}

const UNKNOWN_OUTCOME = new Set(["connectionLost", "connection", "io"]);

/** A refusal of the apply in words; null when it is not one of the known ones. */
function refusalText(e: AppError): string | null {
  if (isStructureChanged(e)) return S.tableChanged;
  if (isTableReplaced(e)) return S.tableReplaced;
  if (isDatabaseStructureChanged(e)) return S.databaseStructureChanged;
  if (isServerChanged(e)) return S.serverChanged;
  if (isServerRestarted(e)) return S.serverRestarted;
  if (isTableNotIdentified(e)) return S.tableNotIdentified;
  if (e.kind === "cancelled") return S.cancelled;
  return null;
}

const btnBase =
  "rounded-md border border-pill-border px-3 py-1 outline-none focus-visible:focus-ring aria-disabled:opacity-40";
const btn = `${btnBase} bg-btn text-text hover:bg-seg-sel`;
const dangerBtn = "rounded-md px-3 py-1 bg-danger-strong text-danger-contrast outline-none focus-visible:focus-ring aria-disabled:opacity-40";

export function TableActionDialog({ workspaceId, object, kind, dialect, onClose }: Props) {
  const workspace = useWorkspaces((s) => s.workspaces.find((w) => w.id === workspaceId));
  const env = useLiveEnv(
    workspace ?? { connectionId: "", envTag: "local", safeMode: null },
  );
  // The place the table was read in: the workspace's database and target when the dialog
  // opened, sent with the preview and the apply (a switch meanwhile is refused by the backend).
  const [place] = useState(() => ({ database: workspace?.database ?? null, target: workspace?.target ?? null }));
  const tabIds = (workspace?.tabs ?? [])
    .filter((t) => t.kind === "table" && t.object.schema === object.schema && t.object.name === object.name)
    .map((t) => t.id);
  const tabKey = tabIds.join(",");
  const pending = usePendingChanges((s) => tabIds.some((id) => s.count(id) > 0));

  const options = actionOptions(dialect, kind);
  const [cascade, setCascade] = useState(false);
  const [restartIdentity, setRestartIdentity] = useState(false);
  const action: TableAction =
    kind === "truncate"
      ? { kind, ...(cascade ? { cascade } : {}), ...(restartIdentity ? { restartIdentity } : {}) }
      : { kind, ...(cascade ? { cascade } : {}) };

  const [identity, setIdentity] = useState<string | null | undefined>(undefined);
  const [readError, setReadError] = useState<string | null>(null);
  const [preview, setPreview] = useState<StructurePreview | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  /** Bumped to plan again (an option, or a preview that is no longer the one the backend plans). */
  const [planRound, setPlanRound] = useState(0);
  const [typed, setTyped] = useState("");
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** The backend asked for the safe-mode confirmation: the next Run is confirmed. */
  const [confirming, setConfirming] = useState(false);
  const alive = useRef(true);
  useEffect(
    () => () => {
      alive.current = false;
    },
    [],
  );

  // The table's identity, read now (#791): the apply is refused if the table is replaced meanwhile.
  useEffect(() => {
    ipc
      .tableInfo(workspaceId, object, true)
      .then((info) => alive.current && setIdentity(info.identity ?? null))
      .catch((e: unknown) => alive.current && setReadError(S.tableUnread(shownMessage(toAppError(e).message))));
    // The object of an open dialog never changes.
  }, []);

  // The exact SQL, planned again at each option; a late answer of an older request is dropped.
  const actionKey = JSON.stringify(action);
  useEffect(() => {
    let stale = false;
    setPreview(null);
    setPreviewError(null);
    ipc
      .tableActionPreview(workspaceId, place.database, place.target, object, JSON.parse(actionKey) as TableAction)
      .then((p) => !stale && setPreview(p))
      .catch((e: unknown) => !stale && setPreviewError(S.previewFailed(shownMessage(toAppError(e).message))));
    return () => {
      stale = true;
    };
  }, [actionKey, planRound]);

  const nameOk = kind !== "drop" || typed === object.name;
  const ready = preview !== null && identity !== undefined && readError === null && !pending && nameOk && !running;

  const afterSuccess = () => {
    const chrome = useChrome.getState();
    if (kind === "drop") useWorkspaces.getState().closeTableTabs(workspaceId, object);
    else for (const id of tabKey ? tabKey.split(",") : []) chrome.requestReload(id);
    chrome.requestReload(workspaceId);
    void useCatalog.getState().refreshCatalog(workspaceId, object.schema ?? workspace?.currentSchema ?? null);
  };

  const run = () => {
    if (!ready || preview === null) return;
    setRunning(true);
    setError(null);
    ipc
      .tableActionApply(workspaceId, place.database, place.target, object, action, confirming, identity ?? null, preview)
      .then((outcome) => {
        if (!alive.current) return;
        setRunning(false);
        if (outcome.applied) {
          afterSuccess();
          onClose();
          return;
        }
        setError(S.failed(shownMessage(outcome.error?.message ?? S.unknownError)));
      })
      .catch((raw: unknown) => {
        if (!alive.current) return;
        setRunning(false);
        const e = toAppError(raw);
        if (isConfirmationRequired(e)) {
          setConfirming(true);
          return;
        }
        if (isStructureChanged(e)) setPlanRound((n) => n + 1);
        if (UNKNOWN_OUTCOME.has(e.kind)) {
          // The table may or may not have changed: what shows it is read again.
          useChrome.getState().requestReload(workspaceId);
          for (const id of tabKey ? tabKey.split(",") : []) useChrome.getState().requestReload(id);
          setError(S.outcomeUnknown(shownMessage(e.message)));
          return;
        }
        setError(refusalText(e) ?? shownMessage(e.message));
      });
  };

  const stop = () => void ipc.changesCancel(workspaceId).catch(() => undefined);

  const dialogRef = useRef<HTMLDivElement>(null);
  // Escape closes, except while the statement runs (Stop is the way out then).
  useModalFocus(dialogRef, undefined, () => {
    if (!running) onClose();
  });
  const cancelRef = useRef<HTMLButtonElement>(null);
  const nameRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    (kind === "drop" ? nameRef.current : cancelRef.current)?.focus();
  }, []);

  const titleId = useId();
  const introId = useId();
  const tag = env.envTag.toUpperCase();
  const table = shownName(object.schema ? `${object.schema}.${object.name}` : object.name);
  const statements = preview?.statements ?? [];
  const optionLabel = (o: "cascade" | "restartIdentity") =>
    o === "cascade" ? S.options.cascade : dialect === "sqlite" ? S.options.resetAutoincrement : S.options.restartIdentity;

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={introId}
        data-table-action={kind}
        onKeyDown={(e) => {
          if (e.repeat && (e.key === "Enter" || e.key === " ")) e.preventDefault();
        }}
        className="flex max-h-[80vh] w-[40rem] max-w-[90vw] flex-col gap-3 overflow-auto rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 id={titleId} className="font-semibold">
          {S.title[kind]}
        </h2>
        <p id={introId} className="break-words">
          {S.intro[kind](table)}
        </p>
        <p className="flex items-center gap-2 break-words text-muted">
          <span aria-hidden className={`size-2 shrink-0 rounded-full ${tagDotClass(env.envTag)}`} />
          {S.connection(shownName(workspace?.name ?? ""), tag)}
          {" · "}
          {strings.safety.bannerMode(safeModeBannerText(env.mode))}
        </p>
        {options.length > 0 && (
          <fieldset className="flex flex-wrap gap-4">
            <legend className="sr-only">{S.optionsLabel}</legend>
            {options.map((o) => (
              <label key={o} className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  className="accent-accent-control outline-none focus-visible:focus-ring"
                  checked={o === "cascade" ? cascade : restartIdentity}
                  disabled={running}
                  onChange={(e) => {
                    setConfirming(false);
                    setError(null);
                    (o === "cascade" ? setCascade : setRestartIdentity)(e.target.checked);
                  }}
                />
                {optionLabel(o)}
              </label>
            ))}
          </fieldset>
        )}
        <section aria-label={S.sqlLabel} className="flex flex-col gap-1">
          <StatusText text={preview === null && previewError === null ? S.previewLoading : null} className="text-text-2" />
          {statements.some(hasHidden) && (
            <p data-hidden-chars-note className="text-warning">
              {strings.safety.hiddenCharsShown}
            </p>
          )}
          {statements.map((sql, i) => (
            <pre
              key={i}
              data-statement
              className="whitespace-pre-wrap break-words rounded-sm border border-border bg-bg px-2 py-1 font-mono text-sm"
            >
              <InertSql sql={sql} />
            </pre>
          ))}
          {previewError && <p className="break-words text-danger-text">{previewError}</p>}
        </section>
        {preview && preview.notes.length > 0 && (
          <ul aria-label={S.notesLabel} className="flex flex-col gap-1">
            {preview.notes.map((n, i) => (
              <li key={i} className="flex items-start gap-1 text-warning">
                <TriangleAlert aria-hidden size={14} className="mt-0.5 shrink-0" />
                <span className="break-words">{tableActionNoteText(n, kind)}</span>
              </li>
            ))}
          </ul>
        )}
        {kind === "drop" && (
          <label className="flex flex-col gap-1">
            <span className="break-words">{S.typeName(shownName(object.name))}</span>
            <input
              ref={nameRef}
              aria-label={S.typeNameLabel}
              value={typed}
              disabled={running}
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => {
                setTyped(e.target.value);
                setConfirming(false);
              }}
              className="rounded-sm border border-border bg-bg px-2 py-1 font-mono outline-none focus-visible:focus-ring-inset"
            />
          </label>
        )}
        {readError && (
          <p role="alert" className="break-words text-danger-text">
            {readError}
          </p>
        )}
        {pending && (
          <p role="alert" className="break-words text-danger-text">
            {S.pendingChanges}
          </p>
        )}
        {confirming && (
          <p role="alert" data-safe-mode-question className="break-words text-warning">
            {S.safeModeQuestion(tag, safeModeBannerText(env.mode))}
          </p>
        )}
        {error && (
          <p role="alert" className="break-words text-danger-text">
            {error}
          </p>
        )}
        <StatusText text={running ? S.running : null} className="text-text-2" />
        <div className="flex justify-end gap-2">
          <button ref={cancelRef} type="button" className={btn} onClick={running ? stop : onClose}>
            {running ? S.stop : S.cancel}
          </button>
          <button
            type="button"
            className={dangerBtn}
            {...softDisabled(!ready, run)}
          >
            {confirming ? S.runOn(tag) : S.run[kind]}
          </button>
        </div>
      </div>
    </div>
  );
}
