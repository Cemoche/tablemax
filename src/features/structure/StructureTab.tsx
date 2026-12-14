import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { sql } from "@codemirror/lang-sql";
import CodeMirror from "@uiw/react-codemirror";
import { type KeyboardEvent, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { AppError, Dialect, ForeignKeyInfo, ObjectRef, TableInfo } from "../../lib/types";
import { useResolvedDark } from "../../lib/theme";
import { usePendingChanges, useTableRevision } from "../../stores/pendingChanges";
import { useSettings } from "../../stores/settings";
import { capabilitiesOf, useWorkspaces } from "../../stores/workspaces";
import { DIALECTS, buildEditorTheme, editorFontStyle, highlight } from "../editor/SqlEditor";
import { ColumnsEditor, type OpenRequest, useStructureLock } from "./ColumnsEditor";
import { nameProblem, readOnlyReason } from "./columnChecks";
import { renameTable } from "./draft";
import { shownName } from "./shownText";
import { Empty, badge, td, th } from "./tableStyles";

const s = strings.structure;
const c = strings.structureEdit.columns;

// The indexes have their own view in the table tab (IndexView, #103), as in the reference.
type Section = "columns" | "foreignKeys" | "ddl";
const SECTIONS: Section[] = ["columns", "foreignKeys", "ddl"];

type Loaded<T> = { data: T | null; error: AppError | null };

const refName = (fk: ForeignKeyInfo) => (fk.refSchema ? `${fk.refSchema}.${fk.refTable}` : fk.refTable);

function ColumnsTable({ info }: { info: TableInfo }) {
  if (info.columns.length === 0) return <Empty text={s.noColumns} />;
  const pk = new Set(info.primaryKey);
  const fk = new Set(info.foreignKeys.flatMap((f) => f.columns));
  return (
    <table aria-label={s.tabs.columns} className="w-full border-collapse">
      <thead>
        <tr>
          {(["name", "type", "nullable", "default", "extra", "comment"] as const).map((k) => (
            <th key={k} scope="col" className={th}>
              {s.columnHeaders[k]}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {info.columns.map((c) => (
          <tr key={c.name}>
            <td className={td}>
              <span className="flex items-center gap-1">
                {c.name}
                {pk.has(c.name) && (
                  <span role="img" aria-label={s.primaryKeyLabel} className={badge}>
                    {s.primaryKey}
                  </span>
                )}
                {fk.has(c.name) && (
                  <span role="img" aria-label={s.foreignKeyLabel} className={badge}>
                    {s.foreignKey}
                  </span>
                )}
              </span>
            </td>
            <td className={`${td} font-mono`}>{c.typeName}</td>
            <td className={td}>{c.nullable ? s.yes : s.no}</td>
            <td className={`${td} font-mono`}>{c.default ?? ""}</td>
            <td className={td}>
              <span className="flex gap-1">
                {c.autoIncrement && <span className={badge}>{s.autoIncrement}</span>}
                {c.generated && <span className={badge}>{s.generated}</span>}
              </span>
            </td>
            <td className={td}>{c.comment ?? ""}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function ForeignKeysTable({ info, workspaceId }: { info: TableInfo; workspaceId: string }) {
  const openTableTab = useWorkspaces((st) => st.openTableTab);
  if (info.foreignKeys.length === 0) return <Empty text={s.noForeignKeys} />;
  return (
    <table aria-label={s.tabs.foreignKeys} className="w-full border-collapse">
      <thead>
        <tr>
          {(["name", "columns", "references", "onUpdate", "onDelete"] as const).map((k) => (
            <th key={k} scope="col" className={th}>
              {s.fkHeaders[k]}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {info.foreignKeys.map((fk, n) => {
          const target: ObjectRef = { schema: fk.refSchema, name: fk.refTable };
          return (
            <tr key={`${fk.name}#${n}`}>
              <td className={td}>{fk.name}</td>
              <td className={td}>{fk.columns.join(", ")}</td>
              <td className={td}>
                <button
                  type="button"
                  aria-label={s.openReferenced(refName(fk))}
                  onClick={() => openTableTab(workspaceId, target)}
                  className="text-accent-text underline outline-none focus-visible:focus-ring"
                >
                  {refName(fk)}
                </button>
                {` (${fk.refColumns.join(", ")})`}
              </td>
              <td className={td}>{fk.onUpdate}</td>
              <td className={td}>{fk.onDelete}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

function DdlView({ ddl, dialect }: { ddl: string; dialect: Dialect }) {
  const dark = useResolvedDark();
  const fontFamily = useSettings((s) => s.settings.editorFontFamily);
  const fontSize = useSettings((s) => s.settings.editorFontSize);
  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => setCopyState("idle"), [ddl]);
  const extensions = useMemo(
    () => [
      sql({ dialect: DIALECTS[dialect] }),
      buildEditorTheme(dark),
      highlight,
      EditorView.lineWrapping,
      EditorState.readOnly.of(true),
      EditorView.editable.of(false),
    ],
    [dialect, dark],
  );
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(ddl);
      setCopyState("copied");
    } catch {
      setCopyState("failed");
    }
  };
  return (
    <div className="flex h-full flex-col">
      <div className="flex items-center gap-2 border-b border-border p-2">
        <button type="button" onClick={copy} className="rounded-sm border border-border px-2 py-1 outline-none focus-visible:focus-ring">
          {s.copy}
        </button>
        <span role="status" className="text-muted">
          {copyState === "copied" ? s.copied : copyState === "failed" ? s.copyFailed : ""}
        </span>
      </div>
      <div className="min-h-0 flex-1">
        <CodeMirror
          value={ddl}
          height="100%"
          style={editorFontStyle(fontFamily, fontSize)}
          aria-label={s.ddlLabel}
          theme="none"
          extensions={extensions}
          basicSetup={{ lineNumbers: true, foldGutter: false, highlightActiveLine: false }}
        />
      </div>
    </div>
  );
}

/** The field's look; its fill is `bg-search`, or the edited fill while a rename is pending. */
const nameField =
  "w-64 min-w-0 rounded-sm border border-border px-1.5 py-0.5 text-fg outline-none focus-visible:focus-ring-inset aria-[disabled=true]:opacity-60";

/**
 * The table's name, editable (spec §3): Enter or leaving the field records the rename in the
 * tab's structure draft (nothing is renamed before the commit: the tabs and the sidebar
 * follow the applied commit, Task 13), Escape puts the table's own name back. What is
 * being typed is shown here only; the draft holds what was recorded.
 */
function TableNameField({
  tabId,
  object,
  info,
  dialect,
  lockReason,
}: {
  tabId: string;
  object: ObjectRef;
  info: TableInfo;
  dialect: Dialect;
  lockReason: string | null;
}) {
  const rename = usePendingChanges((st) => st.structureDraft(tabId).rename);
  const recorded = rename ?? info.object.name;
  const [typed, setTyped] = useState<string | null>(null);
  // Fresh metadata or a recorded change from elsewhere (the panel's Undo): the field follows.
  const [seen, setSeen] = useState({ info, recorded });
  if (seen.info !== info || seen.recorded !== recorded) {
    setSeen({ info, recorded });
    setTyped(null);
  }
  const value = typed ?? recorded;
  const id = useId();
  const problemId = `${id}-problem`;
  // The table's own name is never flagged (it exists, whatever it holds).
  const problem = value === info.object.name ? null : nameProblem(dialect, value);
  const dirty = typed !== null && typed !== recorded;
  useEffect(() => {
    if (!dirty) return;
    usePendingChanges.getState().setEditorOpen(tabId, true);
    return () => usePendingChanges.getState().setEditorOpen(tabId, false);
  }, [dirty, tabId]);
  const record = (name: string) => {
    setTyped(null);
    if (lockReason !== null) return;
    usePendingChanges.getState().editStructure(tabId, object, ["renameTable"], (d) => renameTable(d, info, name));
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter" && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
      e.preventDefault();
      if (typed !== null && typed !== recorded) record(typed);
      else setTyped(null);
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      if (rename !== null) record(info.object.name);
      else setTyped(null);
    }
  };
  return (
    <div className="flex flex-wrap items-center gap-2 border-b border-border px-2 py-1">
      <label htmlFor={id} className="text-muted">
        {c.tableName}
      </label>
      <input
        id={id}
        type="text"
        value={value}
        readOnly={lockReason !== null}
        aria-disabled={lockReason !== null ? true : undefined}
        aria-invalid={problem ? true : undefined}
        aria-describedby={problem ? problemId : undefined}
        {...tip(lockReason)}
        spellCheck={false}
        autoComplete="off"
        onChange={(e) => {
          if (lockReason === null) setTyped(e.target.value);
        }}
        onKeyDown={onKeyDown}
        onBlur={() => {
          if (typed !== null && typed !== recorded) record(typed);
          else setTyped(null);
        }}
        className={`${nameField} ${rename !== null ? "bg-pending-edit" : "bg-search"}`}
      />
      {rename !== null && <span className="text-muted">{c.tableRenamed(shownName(info.object.name))}</span>}
      {problem && (
        <span id={problemId} className="text-danger-text">
          {problem}
        </span>
      )}
    </div>
  );
}

/** Read-only structure of a table: columns, foreign keys and DDL (indexes: IndexView). */
export function StructureTab({
  workspaceId,
  tabId,
  object,
  dialect,
}: {
  workspaceId: string;
  /** The table tab showing it: its structure draft is edited here (absent: read-only). */
  tabId?: string;
  object: ObjectRef;
  dialect: Dialect;
}) {
  const [section, setSection] = useState<Section>("columns");
  const [info, setInfo] = useState<Loaded<TableInfo>>({ data: null, error: null });
  const [ddl, setDdl] = useState<Loaded<string>>({ data: null, error: null });
  const [pending, setPending] = useState(true);
  /** The table's metadata is being read (the DDL may come later: it does not hold edits up). */
  const [infoPending, setInfoPending] = useState(true);
  const run = useRef(0);
  const uid = useId();
  const sectionTabId = (k: Section) => `${uid}-tab-${k}`;
  const panelId = `${uid}-panel`;

  const load = useCallback(
    (refresh: boolean) => {
      const id = ++run.current;
      setPending(true);
      setInfoPending(true);
      const live = () => id === run.current;
      const infoP = ipc.tableInfo(workspaceId, object, refresh)
        .then(
          (data) => live() && setInfo({ data, error: null }),
          (e) => live() && setInfo({ data: null, error: toAppError(e) }),
        )
        .then(() => live() && setInfoPending(false));
      const ddlP = ipc.tableDdl(workspaceId, object).then(
        (data) => live() && setDdl({ data, error: null }),
        (e) => live() && setDdl({ data: null, error: toAppError(e) }),
      );
      void Promise.all([infoP, ddlP]).then(() => live() && setPending(false));
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [workspaceId, object.schema, object.name],
  );

  // The table's structure changed (a structure commit of any tab or pane, an unknown
  // outcome): read again, never from a cache, keeping what is shown until it arrives (the
  // focus stays where it is). Another table starts afresh.
  const revision = useTableRevision(workspaceId, object);
  const seenRevision = useRef(revision);
  useEffect(() => {
    setInfo({ data: null, error: null });
    setDdl({ data: null, error: null });
    seenRevision.current = revision;
    load(revision > 0);
    return () => {
      run.current++;
    };
    // The revision of the table shown when it starts; later ones below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load]);
  useEffect(() => {
    if (revision === seenRevision.current) return;
    seenRevision.current = revision;
    load(true);
  }, [revision, load]);

  // Structure editing: a table of a connection that can alter it (spec §3), shown in a tab.
  const structureEditing = useWorkspaces((st) => {
    const w = st.workspaces.find((x) => x.id === workspaceId);
    return w ? capabilitiesOf(w).structureEditing : false;
  });
  const readOnly = info.data ? readOnlyReason(info.data, dialect) : null;
  const editing = tabId !== undefined && structureEditing && info.data !== null && readOnly === null;
  const lockReason = useStructureLock(tabId ?? "", !infoPending);
  // A column added while this view is open (+ Column, Ctrl+I, the grid's New column): the
  // Columns section shows it with its name open for editing.
  const added = usePendingChanges((st) => (tabId === undefined ? undefined : st.tabs[tabId]?.structure?.addedColumns));
  const knownAdded = useRef<Set<string> | null>(null);
  const [openRequest, setOpenRequest] = useState<OpenRequest | null>(null);
  useEffect(() => {
    const ids = (added ?? []).map((a) => a.tempId);
    const known = knownAdded.current;
    knownAdded.current = new Set(ids);
    if (known === null) return;
    const fresh = ids.filter((x) => !known.has(x));
    if (fresh.length === 0) return;
    setSection("columns");
    setOpenRequest((req) => ({ tempId: fresh[fresh.length - 1], seq: (req?.seq ?? 0) + 1 }));
  }, [added]);

  const onTabKey = (e: React.KeyboardEvent, i: number) => {
    const d = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
    if (!d) return;
    e.preventDefault();
    const next = SECTIONS[(i + d + SECTIONS.length) % SECTIONS.length];
    setSection(next);
    document.getElementById(sectionTabId(next))?.focus();
  };

  const infoLoading = !info.data && !info.error;
  const panel = () => {
    if (section === "ddl") {
      if (ddl.error) return <p role="alert" className="p-3 text-danger-text">{s.ddlFailed(ddl.error.message)}</p>;
      if (ddl.data === null) return <Empty text={s.ddlLoading} />;
      return <DdlView ddl={ddl.data} dialect={dialect} />;
    }
    if (info.error) return <p role="alert" className="p-3 text-danger-text">{s.loadFailed(info.error.message)}</p>;
    if (!info.data) return null;
    if (section === "columns") {
      if (editing && tabId !== undefined) {
        return (
          <ColumnsEditor
            workspaceId={workspaceId}
            tabId={tabId}
            object={object}
            info={info.data}
            dialect={dialect}
            editable={!infoPending}
            openRequest={openRequest}
          />
        );
      }
      return (
        <>
          {/* The connection can alter tables, not this one: said, not left to guess. */}
          {structureEditing && tabId !== undefined && readOnly !== null && (
            <p role="note" className="border-b border-border px-3 py-1 text-sm text-muted">
              {c.readOnly[readOnly]}
            </p>
          )}
          <ColumnsTable info={info.data} />
        </>
      );
    }
    return <ForeignKeysTable info={info.data} workspaceId={workspaceId} />;
  };

  return (
    <div className="flex h-full flex-col bg-bg text-fg">
      {editing && tabId !== undefined && info.data && (
        <TableNameField tabId={tabId} object={object} info={info.data} dialect={dialect} lockReason={lockReason} />
      )}
      <div className="flex items-center justify-between border-b border-border px-2">
        <div role="tablist" aria-label={s.tabsLabel} className="flex">
          {SECTIONS.map((k, i) => (
            <button
              key={k}
              id={sectionTabId(k)}
              type="button"
              role="tab"
              aria-selected={section === k}
              aria-controls={panelId}
              tabIndex={section === k ? 0 : -1}
              onClick={() => setSection(k)}
              onKeyDown={(e) => onTabKey(e, i)}
              className={`border-b-2 px-3 py-2 outline-none focus-visible:focus-ring-inset ${
                section === k ? "border-accent text-fg" : "border-transparent text-muted"
              }`}
            >
              {s.tabs[k]}
            </button>
          ))}
        </div>
        <button
          type="button"
          disabled={pending}
          aria-busy={pending}
          onClick={() => load(true)}
          className="rounded-sm border border-border px-2 py-1 outline-none focus-visible:focus-ring disabled:opacity-50"
        >
          {s.refresh}
        </button>
      </div>
      <div
        id={panelId}
        role="tabpanel"
        aria-labelledby={sectionTabId(section)}
        className="min-h-0 flex-1 overflow-auto"
      >
        {infoLoading && section !== "ddl" ? <Empty text={s.loading} /> : panel()}
      </div>
    </div>
  );
}
