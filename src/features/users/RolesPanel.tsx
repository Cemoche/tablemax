import { useId, useMemo } from "react";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import type { AccountRef, AccountSummary } from "../../lib/types";
import {
  type AccountDetailRead,
  MAX_ROLE_GRANTS,
  MAX_SHOWN_ROLE_GRANTS,
  type RoleGrantRead,
  accountIndex,
  accountSaid,
  flagLabel,
  kindLabel,
  limitationNote,
  limitationsOf,
  shownHost,
  shownName,
  unknownLimitations,
} from "./accountRows";
import { RowWindowNav, note, useRowWindow } from "./RowWindow";

const S = strings.users;

const focusRingInset = "outline-none focus-visible:focus-ring-inset";
const headCell = "h-7 border-b border-grid-sep bg-grid-head px-2 text-left font-medium whitespace-nowrap text-head-text";
const cell = "h-[26px] border-b border-sep px-2 align-middle";
/** A role is a button that selects it: underlined so it reads as one, whatever the colour. */
const pickButton = `block max-w-full truncate rounded-sm text-left text-text underline decoration-dotted underline-offset-2 hover:decoration-solid ${focusRingInset}`;
const badge = "shrink-0 rounded-sm border border-current px-1 text-xs";

interface Props {
  detail: AccountDetailRead;
  /** The accounts listed: what each role or member is (user, role…) is what the list says. */
  accounts: readonly AccountSummary[];
  /** Selects an account of the list (the dialog brings it into view). */
  onPick: (account: AccountRef) => void;
}

/** The identity, name then host, as two parts with a rule between them (as in the list). */
function Identity({ account }: { account: AccountRef }) {
  const host = shownHost(account);
  return (
    <>
      <span className={account.name === "" ? "italic" : undefined}>{shownName(account)}</span>
      {host !== null && (
        <>
          {" "}
          <span data-host-rule="" className="mx-1 inline-block h-3.5 border-l border-current align-middle" />{" "}
          <span>{S.atHost(host)}</span>
        </>
      )}
    </>
  );
}

interface GrantsProps {
  title: string;
  column: string;
  grants: RoleGrantRead[];
  cut: boolean;
  /** Entries the server sent in a form this version cannot read: counted and said. */
  unreadable: number;
  /** `rolesHidden`: an empty list says "could not be read", never "none". */
  hidden: boolean;
  empty: string;
  find: (a: AccountRef) => AccountSummary | undefined;
  onPick: (account: AccountRef) => void;
}

/** One direction of the memberships: a heading, a table (role or member, its type, the admin option in words). */
function Grants({ title, column, grants, cut, unreadable, hidden, empty, find, onPick }: GrantsProps) {
  const headingId = useId();
  const w = useRowWindow(grants, MAX_SHOWN_ROLE_GRANTS);
  const rows = grants.slice(w.start, w.end);
  return (
    <section aria-labelledby={headingId} className="flex flex-col gap-1">
      <h4 id={headingId} className="font-semibold">
        {title}
      </h4>
      {cut && <p className={note}>{S.grantsCut(MAX_ROLE_GRANTS)}</p>}
      {unreadable > 0 && <p className={note}>{S.rowsUnreadable(unreadable)}</p>}
      {grants.length === 0 ? (
        <p className={note}>{hidden || unreadable > 0 ? S.rolesNotRead : empty}</p>
      ) : (
        <table aria-labelledby={headingId} className="w-full table-fixed border-collapse text-sm">
          <colgroup>
            <col />
            <col className="w-48" />
            <col className="w-28" />
          </colgroup>
          <thead>
            <tr>
              <th scope="col" className={headCell}>
                {column}
              </th>
              <th scope="col" className={headCell}>
                {S.typeColumn}
              </th>
              <th scope="col" className={headCell}>
                {S.adminColumn}
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((g, i) => {
              const listed = find(g.role);
              const said = accountSaid(g.role);
              return (
                <tr key={w.start + i}>
                  <td className={cell}>
                    {listed ? (
                      <button type="button" aria-label={said} className={pickButton} onClick={() => onPick(g.role)} {...tipIfCut(said)}>
                        <Identity account={g.role} />
                      </button>
                    ) : (
                      <span className="block truncate" {...tipIfCut(said)}>
                        <Identity account={g.role} />
                      </span>
                    )}
                  </td>
                  <td className={cell}>
                    <span className="flex min-w-0 items-center gap-1.5">
                      <span className="truncate">{listed ? kindLabel(listed.kind) : S.notListed}</span>
                      {listed?.locked && <span className={badge}>{S.locked}</span>}
                      {listed?.system && <span className={badge}>{S.system}</span>}
                    </span>
                  </td>
                  <td className={cell}>{flagLabel(g.admin)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      <RowWindowNav window={w} />
    </section>
  );
}

/**
 * The Roles tab: the roles the account is a member of, and the accounts that are members of
 * it, each with the admin option in words. What a role or member is (user, role, locked,
 * system) is what the account list says of that exact identity (name and host), never
 * guessed from its name; one the list does not hold is "Not in the account list" and is not
 * a button. A listed one is a button that selects it in the list.
 *
 * Inheritance is not claimed: inherited privileges are not expanded (spec U4), and
 * PostgreSQL 16's per-membership inherit / set options are not in the answer, so the tab
 * says so instead of presenting membership as inheritance. `rolesHidden` is said at the top
 * and empties are "could not be read"; lists the dialog cut (`memberOfCut` / `membersCut`) say so.
 */
export function RolesPanel({ detail, accounts, onPick }: Props) {
  const find = useMemo(() => accountIndex(accounts), [accounts]);
  const notes = limitationsOf("roles", detail.limitations);
  // An empty list is "none" only when nothing says that memberships could not be read (a
  // limitation this version does not know may be such a reason).
  const hidden = notes.length > 0 || unknownLimitations(detail.limitations).length > 0;
  return (
    <div className="flex flex-col gap-3">
      <ul className={`flex flex-col gap-1 ${note}`}>
        {notes.map((l) => (
          <li key={l}>{limitationNote(l)}</li>
        ))}
        <li>{S.inheritedNote}</li>
      </ul>
      <Grants
        title={S.memberOf}
        column={S.roleColumn}
        grants={detail.memberOf}
        cut={detail.memberOfCut}
        unreadable={detail.memberOfUnreadable}
        hidden={hidden}
        empty={S.noMemberOf}
        find={find}
        onPick={onPick}
      />
      <Grants
        title={S.members}
        column={S.memberColumn}
        grants={detail.members}
        cut={detail.membersCut}
        unreadable={detail.membersUnreadable}
        hidden={hidden}
        empty={S.noMembers}
        find={find}
        onPick={onPick}
      />
    </div>
  );
}
