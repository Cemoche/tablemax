import { useId } from "react";
import { strings } from "../../lib/strings";
import type { LineBreak } from "../../lib/types";
import { fieldBaseClass } from "../connections/formStyles";
import { type CsvPrefs, type ExportFormatKind, MAX_ROWS_PER_STATEMENT, type SqlPrefs } from "./exportPrefs";

const S = strings.transfer.export;

const check = "accent-accent-control outline-none focus-visible:focus-ring disabled:opacity-50";
const select = `${fieldBaseClass} w-44 shrink-0`;
const number = `${fieldBaseClass} w-24 shrink-0`;
const text = `${fieldBaseClass} w-56 shrink-0`;

const DELIMITER_LABELS: [string, string][] = [
  [",", S.delimiters.comma],
  [";", S.delimiters.semicolon],
  ["\t", S.delimiters.tab],
  ["|", S.delimiters.pipe],
];
const NULL_LABELS: [string, string][] = [
  ["", S.nullTexts.empty],
  ["NULL", S.nullTexts.null],
  ["\\N", S.nullTexts.backslashN],
];
const LINE_BREAK_LABELS: [LineBreak, string][] = [
  ["lf", S.lineBreaks.lf],
  ["crlf", S.lineBreaks.crlf],
];

interface Props {
  format: ExportFormatKind;
  csv: CsvPrefs;
  onCsv: (csv: CsvPrefs) => void;
  sql: SqlPrefs;
  /** Rows per INSERT as typed (checked by the window). */
  rowsText: string;
  onRowsText: (text: string) => void;
  onSql: (sql: SqlPrefs) => void;
  /** A table: DROP / CREATE are offered. Not a table (a view): the INSERTs' table is named. */
  tableSource: boolean;
  targetTable: string;
  onTargetTable: (name: string) => void;
}

/** The options of the chosen export format (CSV, JSON or SQL). */
export function ExportOptions(p: Props) {
  const id = useId();
  const row = "flex items-center gap-2";
  const label = "w-40 shrink-0 text-text-2";

  if (p.format === "json") return <p className="text-text-2">{S.jsonHint}</p>;

  if (p.format === "csv") {
    const set = (patch: Partial<CsvPrefs>) => p.onCsv({ ...p.csv, ...patch });
    return (
      <div className="flex flex-col gap-2">
        <div className={row}>
          <label htmlFor={`${id}-delim`} className={label}>
            {S.delimiter}
          </label>
          <select id={`${id}-delim`} className={select} value={p.csv.delimiter} onChange={(e) => set({ delimiter: e.target.value })}>
            {DELIMITER_LABELS.map(([v, l]) => (
              <option key={l} value={v}>
                {l}
              </option>
            ))}
          </select>
        </div>
        <div className={row}>
          <label htmlFor={`${id}-null`} className={label}>
            {S.nullText}
          </label>
          <select id={`${id}-null`} className={select} value={p.csv.nullText} onChange={(e) => set({ nullText: e.target.value })}>
            {NULL_LABELS.map(([v, l]) => (
              <option key={l} value={v}>
                {l}
              </option>
            ))}
          </select>
        </div>
        <div className={row}>
          <label htmlFor={`${id}-eol`} className={label}>
            {S.lineBreak}
          </label>
          <select
            id={`${id}-eol`}
            className={select}
            value={p.csv.lineBreak}
            onChange={(e) => set({ lineBreak: e.target.value as LineBreak })}
          >
            {LINE_BREAK_LABELS.map(([v, l]) => (
              <option key={v} value={v}>
                {l}
              </option>
            ))}
          </select>
        </div>
        <label className={row}>
          <input type="checkbox" className={check} checked={p.csv.header} onChange={(e) => set({ header: e.target.checked })} />
          {S.header}
        </label>
        <label className={row}>
          <input type="checkbox" className={check} checked={p.csv.bom} onChange={(e) => set({ bom: e.target.checked })} />
          {S.bom}
        </label>
        <p className="text-text-2">{S.csvRule}</p>
      </div>
    );
  }

  const set = (patch: Partial<SqlPrefs>) => p.onSql({ ...p.sql, ...patch });
  return (
    <div className="flex flex-col gap-2">
      <div className={row}>
        <label htmlFor={`${id}-rows`} className={label}>
          {S.rowsPerStatement}
        </label>
        <input
          id={`${id}-rows`}
          type="number"
          min={1}
          max={MAX_ROWS_PER_STATEMENT}
          step={1}
          inputMode="numeric"
          className={number}
          aria-describedby={`${id}-rows-hint`}
          value={p.rowsText}
          onChange={(e) => p.onRowsText(e.target.value)}
        />
        <span id={`${id}-rows-hint`} className="text-text-2">
          {S.rowsPerStatementHint}
        </span>
      </div>
      {p.tableSource ? (
        <>
          <label className={row}>
            <input
              type="checkbox"
              className={check}
              checked={p.sql.createTable}
              // DROP goes only with CREATE.
              onChange={(e) => set({ createTable: e.target.checked, dropTable: e.target.checked && p.sql.dropTable })}
            />
            {S.createTable}
          </label>
          <div className={row}>
            <label className={row}>
              <input
                type="checkbox"
                className={check}
                disabled={!p.sql.createTable}
                aria-describedby={p.sql.createTable ? undefined : `${id}-drop-hint`}
                checked={p.sql.dropTable}
                onChange={(e) => set({ dropTable: e.target.checked })}
              />
              {S.dropTable}
            </label>
            {!p.sql.createTable && (
              <span id={`${id}-drop-hint`} className="text-text-2">
                {S.dropNeedsCreate}
              </span>
            )}
          </div>
        </>
      ) : (
        <div className="flex flex-col gap-1">
          <div className={row}>
            <label htmlFor={`${id}-target`} className={label}>
              {S.targetTable}
            </label>
            <input
              id={`${id}-target`}
              type="text"
              spellCheck={false}
              autoComplete="off"
              className={text}
              aria-describedby={`${id}-target-hint`}
              value={p.targetTable}
              onChange={(e) => p.onTargetTable(e.target.value)}
            />
          </div>
          <p id={`${id}-target-hint`} className="text-text-2">
            {S.targetTableHint}
          </p>
        </div>
      )}
    </div>
  );
}
