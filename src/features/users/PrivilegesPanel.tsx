import { useDeferredValue, useMemo } from "react";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import {
  type AccountDetailRead,
  MAX_SHOWN_PRIVILEGES,
  type PrivilegeRowRead,
  type ServerFlavor,
  bypassNotes,
  filterPrivileges,
  flagLabel,
  label,
  limitationNote,
  limitationsOf,
  privilegeSections,
  scopeChoices,
  scopeLabel,
  unknownLimitations,
  viaLabel,
} from "./accountRows";
import { RowWindowNav, note, useRowWindow } from "./RowWindow";

const S = strings.users;

const focusRingInset = "outline-none focus-visible:focus-ring-inset";
const field = `h-7 rounded-md border border-pill-border bg-search px-2 text-text placeholder:text-text-2 ${focusRingInset}`;
const headCell = "sticky top-0 z-[1] h-7 border-b border-grid-sep bg-grid-head px-2 text-left font-medium whitespace-nowrap text-head-text";
const groupHead = "h-7 border-b border-sep bg-win px-2 text-left font-semibold text-text";
const cell = "h-[26px] border-b border-sep px-2 align-middle";
/** Value of the "All scopes" choice; a scope's value is `s:` + its key, so no key can be taken for it. */
const ALL = "all";

interface Props {
  detail: AccountDetailRead;
  /** The server family (for what its reader leaves out); null when the workspace does not say. */
  flavor: ServerFlavor | null;
  /** The scope chosen (null: all) and the filter text: kept while the dialog is open, across accounts. */
  scope: string | null;
  onScope: (scope: string | null) => void;
  text: string;
  onText: (text: string) => void;
}

/** One cell: the server's text as a bounded label (`label`), cut by the column, whole in its tooltip. */
function TextCell({ text }: { text: string }) {
  return (
    <td className={`${cell} truncate`} {...tipIfCut(text)}>
      {text}
    </td>
  );
}

/**
 * The Privileges tab: the privileges granted to the account as the backend read them,
 * grouped by scope (Global, Database, Schema, Table, Column, Routine, Sequence), filtered by
 * scope and by text.
 *
 * It never understates what the account can do. At the top: what makes the list moot (a
 * PostgreSQL superuser, `BYPASSRLS`, `REPLICATION`), a limitation that makes it incomplete,
 * and one fixed line saying what the server's reader does not include (privileges held
 * through roles, and per server family what is not read). A limitation that empties a scope
 * (MariaDB role's global privileges, routines that may not be read) heads that scope's
 * section, drawn even with no row. A list the backend cut says so with its count; rows the
 * server sent in a form this version cannot read are counted. An empty list says "No
 * privilege is listed" only when nothing else may grant one: it points to the Roles tab for
 * a member of roles, says memberships are unknown under `rolesHidden`, and "could not be
 * read" under any limitation.
 *
 * Bounded: the filter works on every row received (up to 5,000), on the raw text and the
 * label shown, with search texts built once per account and the typed text deferred;
 * `MAX_SHOWN_PRIVILEGES` rows are drawn at a time, with "Showing X to Y of N" and Previous /
 * Next. Every name is the server's text, drawn as a bounded label (`label`: backslashes
 * doubled, hidden characters written out) with the whole label in its tooltip; `object` is
 * the backend's joined display form, never split.
 */
export function PrivilegesPanel({ detail, flavor, scope, onScope, text, onText }: Props) {
  const all = detail.privileges;
  const limitations = detail.limitations;
  // The field shows each key at once; the list follows when the browser has time.
  const wanted = useDeferredValue(text);
  const choices = useMemo(() => {
    const found = scopeChoices(all, limitations);
    // A scope chosen for another account stays offered, so the choice shown is the one applied.
    return scope !== null && !found.some((c) => c.scope === scope) ? [...found, { scope, count: 0 }] : found;
  }, [all, limitations, scope]);
  const filtered = useMemo(() => filterPrivileges(all, scope, wanted), [all, scope, wanted]);
  const sections = useMemo(() => privilegeSections(filtered, limitations, scope), [filtered, limitations, scope]);
  const ordered = useMemo(() => sections.flatMap((s) => s.rows), [sections]);
  const w = useRowWindow(ordered, MAX_SHOWN_PRIVILEGES);

  const whole = limitationsOf("privileges", limitations);
  const unknown = unknownLimitations(limitations);
  const bypass = bypassNotes(detail.attributes);
  const topNotes = [
    ...bypass,
    ...whole.filter((l) => l === "ownAccountOnly").map(() => S.privilegesMayBeMissing),
    ...(detail.truncated ? [S.privilegesTruncated(all.length)] : []),
    ...(detail.privilegesUnreadable > 0 ? [S.rowsUnreadable(detail.privilegesUnreadable)] : []),
    S.notIncluded[flavor ?? "unknown"],
  ];
  const columns = [S.column.scope, S.column.object, S.column.column, S.column.privilege, S.column.grantable, S.column.via];
  const empty =
    filtered.length > 0
      ? null
      : all.length > 0
        ? S.noPrivilegesMatch
        : // A limitation of this tab, or one this version does not know (it may be the reason).
          whole.length > 0 || unknown.length > 0 || detail.privilegesUnreadable > 0
          ? S.noPrivilegesRead
          : limitations.includes("rolesHidden")
            ? S.noDirectPrivilegesRolesUnknown
            : detail.memberOf.length > 0 || detail.memberOfUnreadable > 0
              ? S.noDirectPrivileges
              : detail.attributes.some((a) => a.key === "superuser" && a.value === "true")
                ? S.noDirectPrivilegesSuperuser
                : S.noPrivileges;

  const row = (r: PrivilegeRowRead, key: number) => (
    <tr key={key}>
      <TextCell text={scopeLabel(r.scope)} />
      <TextCell text={r.object === null ? S.none : label(r.object)} />
      <TextCell text={r.column === null ? "" : label(r.column)} />
      <TextCell text={label(r.privilege)} />
      <TextCell text={flagLabel(r.grantable)} />
      <TextCell text={viaLabel(r.via)} />
    </tr>
  );

  // The sections met by the rows drawn; a section with a note and no row is drawn where it falls.
  const drawn: { scope: string; rows: PrivilegeRowRead[]; notes: string[]; count: number; first: number }[] = [];
  let offset = 0;
  for (const s of sections) {
    const from = Math.max(0, w.start - offset);
    const to = Math.max(0, w.end - offset);
    const rows = s.rows.slice(from, to);
    const noteOnly = s.rows.length === 0 && s.notes.length > 0 && offset >= w.start && offset <= w.end;
    if (rows.length > 0 || noteOnly) drawn.push({ scope: s.scope, rows, notes: s.notes, count: s.rows.length, first: offset + from });
    offset += s.rows.length;
  }

  return (
    <div className="flex flex-col gap-2">
      {detail.database !== null && <p className="break-words">{S.databaseHeader(label(detail.database))}</p>}
      <ul className="flex flex-col gap-1 text-sm">
        {topNotes.map((line, i) => (
          // What makes the list moot is read first, in the base text colour; the rest are notes.
          <li key={i} className={i < bypass.length ? "font-semibold text-text" : "text-text-2"}>
            {line}
          </li>
        ))}
      </ul>
      <div className="flex flex-wrap items-center gap-2">
        <select
          aria-label={S.scopeFilter}
          value={scope === null ? ALL : `s:${scope}`}
          onChange={(e) => onScope(e.target.value === ALL ? null : e.target.value.slice(2))}
          className={field}
        >
          <option value={ALL}>{S.allScopes(all.length)}</option>
          {choices.map((c) => (
            <option key={`s:${c.scope}`} value={`s:${c.scope}`}>
              {S.scopeOption(scopeLabel(c.scope), c.count)}
            </option>
          ))}
        </select>
        <input
          type="text"
          spellCheck={false}
          autoComplete="off"
          aria-label={S.privilegeFilter}
          placeholder={S.privilegeFilter}
          value={text}
          onChange={(e) => onText(e.target.value)}
          className={`min-w-0 flex-1 ${field}`}
        />
        <p role="status" className={`shrink-0 ${note}`}>
          {S.privilegeCount(filtered.length, all.length)}
        </p>
      </div>
      {empty !== null && <p className={note}>{empty}</p>}
      {drawn.length > 0 && (
        <table aria-label={S.privilegesLabel} className="w-full table-fixed border-collapse text-sm">
          <colgroup>
            <col className="w-24" />
            <col />
            <col className="w-32" />
            <col className="w-36" />
            <col className="w-20" />
            <col className="w-28" />
          </colgroup>
          <thead>
            <tr>
              {columns.map((c) => (
                <th key={c} scope="col" className={headCell}>
                  {c}
                </th>
              ))}
            </tr>
          </thead>
          {drawn.map((s) => (
            <tbody key={`${s.scope}\u0000${s.first}`}>
              <tr>
                <th scope="rowgroup" colSpan={columns.length} className={groupHead}>
                  <span className="block truncate">{S.scopeSection(scopeLabel(s.scope), s.count)}</span>
                </th>
              </tr>
              {s.notes.map((l) => (
                <tr key={l}>
                  <td colSpan={columns.length} className={`${cell} ${note}`}>
                    {limitationNote(l)}
                  </td>
                </tr>
              ))}
              {s.rows.map((r, i) => row(r, s.first + i))}
            </tbody>
          ))}
        </table>
      )}
      <RowWindowNav window={w} />
    </div>
  );
}
