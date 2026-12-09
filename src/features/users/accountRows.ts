import { strings } from "../../lib/strings";
import type {
  AccountAttribute,
  AccountDetail,
  AccountKind,
  AccountList,
  AccountRef,
  AccountSummary,
  Limitation,
  PrivilegeRow,
  PrivilegeScope,
  RoleGrant,
  Via,
} from "../../lib/types";
import { keyLabel, visibleText } from "../keys/keyLabel";

// What the Users and Privileges dialog shows of the server's answers. Everything here is the
// server's data (account names, hosts, attribute keys and values, error messages): it is
// read field by field into new objects (a key the wire types do not name is never kept, so
// it can be neither drawn nor copied), bounded, and shown as inert text through the shared
// label helper for untrusted names (`keyLabel` / `visibleText` of features/keys: characters
// nobody can see or that reorder the text are written `\xHH`, a text over 256 units is its
// start, its length and a fingerprint). `keyLabel` expects a text whose own backslashes are
// already written `\\` (Redis keys come so); the server's texts here do not, so `label`
// doubles them first: a name that literally contains `\x20` never reads like a name that
// ends with a space. An identity is its two parts as the wire gives them (`name`, `host`),
// shown and said as two parts; a label is display only and is never parsed back.

const S = strings.users;

/**
 * Accounts kept of one answer: what the backends return at most (PostgreSQL up to 100,000
 * roles, MySQL and MariaDB up to 10,000; past that they answer with an error, not a cut
 * list), so the filter runs over every account the server listed. A longer answer is cut
 * here as a defence, and a note says so.
 */
export const MAX_ACCOUNTS = 100_000;
/** Rows drawn at a time; the filter, the keys and type-ahead reach the others, and a note says which are drawn. */
export const MAX_SHOWN_ACCOUNTS = 500;
/** Attributes kept of one account (a backend sends about ten). */
export const MAX_ATTRIBUTES = 100;
/** The backend's own cap on privilege rows (`MAX_PRIVILEGE_ROWS`), applied again to what is kept. */
export const MAX_PRIVILEGE_ROWS = 5000;
/** Role memberships kept in each direction. */
export const MAX_ROLE_GRANTS = 5000;
/** Privilege rows drawn at a time; the filter works on every row kept, Previous / Next reach the others. */
export const MAX_SHOWN_PRIVILEGES = 500;
/** Memberships drawn at a time, in each direction. */
export const MAX_SHOWN_ROLE_GRANTS = 500;
/** Limitation notes kept of one answer. */
const MAX_LIMITATIONS = 16;
/** An error message longer than this (UTF-16 units) is shown cut. */
export const MESSAGE_MAX = 1000;

/** The first `max` units of `text` at most, never half of a surrogate pair. */
function head(text: string, max: number): string {
  if (text.length <= max) return text;
  const last = text.charCodeAt(max - 1);
  return text.slice(0, last >= 0xd800 && last <= 0xdbff ? max - 1 : max);
}

/**
 * An error message as one line of inert text, bounded: the shared `visibleText` of the key
 * sidebar (hidden and reordering characters written out), cut at `MESSAGE_MAX`.
 */
export function shownMessage(message: string): string {
  const line = head(message, MESSAGE_MAX * 4).replace(/\s+/g, " ").trim();
  if (line.length <= MESSAGE_MAX && message.length <= MESSAGE_MAX * 4) return visibleText(line);
  return S.cut(visibleText(head(line, MESSAGE_MAX)), message.length);
}

/**
 * A text of the server (a name, a host, an attribute key or value) as a label: its
 * backslashes doubled, then `keyLabel` (hidden characters written `\xHH`, cut at its
 * `LABEL_MAX` after the doubling). Two different texts never get the same label; the length
 * a cut label gives is the label's own.
 */
export function label(text: string): string {
  return keyLabel(text.replace(/\\/g, "\\\\"));
}

/** The name part of an identity as shown; an empty name (MySQL's anonymous account) says so. */
export function shownName(a: AccountRef): string {
  return a.name === "" ? S.anonymous : label(a.name);
}

/** The host part as shown; null when the identity has none. */
export function shownHost(a: AccountRef): string | null {
  return a.host === null ? null : label(a.host);
}

/**
 * `name@host`, or `name` for an identity without a host: the short form, for what is matched
 * against typed text. It does not say where the name ends (`a@b` on `c` and `a` on `b@c`
 * read alike): what is shown or said uses the two parts (`shownName`, `shownHost`,
 * `accountSaid`).
 */
export function accountLabel(a: AccountRef): string {
  const host = shownHost(a);
  return host === null ? shownName(a) : shownName(a) + S.atHost(host);
}

/** The identity in words, the host named as its own part: "a@b, host c". For accessible names and tooltips. */
export function accountSaid(a: AccountRef): string {
  const host = shownHost(a);
  return host === null ? shownName(a) : S.said(shownName(a), host);
}

/** The same identity: both parts equal, exactly (case, spaces and all). */
export function sameAccount(a: AccountRef | null, b: AccountRef | null): boolean {
  return a !== null && b !== null && a.name === b.name && a.host === b.host;
}

/** Own keys only: a key such as `constructor` or `__proto__` never reads an inherited property. */
function own<T extends object>(table: T, key: string): T[keyof T] | undefined {
  return Object.prototype.hasOwnProperty.call(table, key) ? table[key as keyof T] : undefined;
}

/** "User" / "Role"; a kind this version does not know is shown as it came, a missing one as unknown. */
export function kindLabel(kind: string): string {
  return kind === "" ? S.unknownKind : (own(S.kind, kind) ?? label(kind));
}

/** The note of a limitation; one this version does not know is named by its key. */
export function limitationNote(limitation: string): string {
  return own(S.limitation, limitation) ?? S.limitationOther(label(limitation));
}

/**
 * The accounts to list: system accounts only when asked, and those whose name, host or
 * `name@host` contains `text` (case ignored, surrounding spaces dropped).
 */
export function filterAccounts(list: readonly AccountSummary[], text: string, showSystem: boolean): AccountSummary[] {
  const wanted = text.trim().toLowerCase();
  return list.filter((a) => {
    if (a.system && !showSystem) return false;
    if (wanted === "") return true;
    const name = a.account.name.toLowerCase();
    if (name.includes(wanted)) return true;
    if (a.account.host === null) return false;
    const host = a.account.host.toLowerCase();
    return host.includes(wanted) || `${name}@${host}`.includes(wanted);
  });
}

/** The attribute keys whose value is "true" / "false". */
const BOOLEAN_ATTRIBUTES: ReadonlySet<string> = new Set([
  "superuser",
  "inherit",
  "createRole",
  "createDb",
  "canLogin",
  "replication",
  "bypassRls",
  "locked",
  "passwordExpired",
]);

/**
 * The General tab's rows. The label of a known key comes from `strings.users.attribute`; an
 * unknown key is shown as it came (never dropped, never looked up in inherited properties).
 * A known boolean reads "Yes" / "No"; a value left out reads "—"; anything else is the
 * server's text, as a label (`label`).
 */
export function attributeRows(attrs: readonly AccountAttribute[]): { label: string; value: string }[] {
  return attrs.map(({ key, value }) => {
    const name = own(S.attribute, key) ?? (key === "" ? S.none : label(key));
    if (value === null || value === "") return { label: name, value: S.none };
    if (BOOLEAN_ATTRIBUTES.has(key) && (value === "true" || value === "false")) {
      return { label: name, value: value === "true" ? S.yes : S.no };
    }
    return { label: name, value: label(value) };
  });
}

/** What type-ahead matches a row by: `name@host` as the server gave them, in lower case. */
export function typeAheadText(a: AccountRef): string {
  return (a.host === null ? a.name : `${a.name}@${a.host}`).toLowerCase();
}

/**
 * Type-ahead of the list: the index of the row the typed text goes to, or -1. One character
 * looks after the current row (typing it again goes to the next match); a longer text keeps
 * the current row while it still starts with it. Case is ignored; the search wraps.
 */
export function typeAheadIndex(labels: readonly string[], current: number, typed: string): number {
  const chars = [...typed.toLowerCase()];
  if (chars.length === 0 || labels.length === 0) return -1;
  // The same character typed again and again steps through the rows that start with it.
  const stepping = chars.every((c) => c === chars[0]);
  const wanted = stepping ? chars[0] : chars.join("");
  const start = stepping ? current + 1 : Math.max(current, 0);
  for (let step = 0; step < labels.length; step++) {
    const i = (start + step + labels.length) % labels.length;
    if (labels[i].toLowerCase().startsWith(wanted)) return i;
  }
  return -1;
}

// ---- The tabs: Privileges and Roles ----

/** The tabs of an account, in their order. */
export const DETAIL_TABS = ["general", "privileges", "roles"] as const;
export type DetailTab = (typeof DETAIL_TABS)[number];

/** The tabs each known limitation empties or makes incomplete: its note is shown there. */
const LIMITATION_TABS: ReadonlyMap<string, readonly DetailTab[]> = new Map([
  // MySQL / MariaDB: the account catalog is closed. The attributes are empty; another
  // account's privileges are not readable either (#506). PostgreSQL: `pg_roles` is closed (#498).
  ["ownAccountOnly", ["general", "privileges"]],
  ["rolesHidden", ["roles"]],
  ["routinesHidden", ["privileges"]],
  ["globalPrivilegesHidden", ["privileges"]],
]);

/** The limitations of `limitations` whose note belongs to `tab`. */
export function limitationsOf(tab: DetailTab, limitations: readonly string[]): string[] {
  return limitations.filter((l) => LIMITATION_TABS.get(l)?.includes(tab) === true);
}

/** The limitations this version does not know: said by their key wherever the account is shown, never dropped. */
export function unknownLimitations(limitations: readonly string[]): string[] {
  return limitations.filter((l) => !LIMITATION_TABS.has(l));
}

/** The scope whose section a limitation's note heads (it says what that section cannot list). */
const SECTION_LIMITATIONS: ReadonlyMap<string, string> = new Map([
  ["globalPrivilegesHidden", "global"],
  ["routinesHidden", "routine"],
]);

/** The scopes in the order the Privileges tab groups them (the backends' own order). */
const SCOPE_ORDER: readonly string[] = ["global", "database", "schema", "table", "column", "routine", "sequence"];

/** "Table", "Column"…; a scope this version does not know is shown as it came. */
export function scopeLabel(scope: string): string {
  return own(S.scope, scope) ?? (scope === "" ? S.unknownScope : label(scope));
}

/** Why the account has the privilege, in words: "Owner", "PUBLIC", or "Direct grant" (null); an unknown one as it came. */
export function viaLabel(via: string | null): string {
  if (via === null) return S.directGrant;
  return own(S.via, via) ?? label(via);
}

/** The text a privilege row is found by: its object (both forms), column and privilege, apart, in lower case. */
function privilegeText(row: PrivilegeRowRead): string {
  // NUL between the fields: a typed text never matches across two of them.
  return [row.object, row.schema, row.name, row.column, row.privilege]
    .filter((v): v is string => v !== null)
    .join("\u0000")
    .toLowerCase();
}

/**
 * The rows of `scope` (every scope when null) whose object, column or privilege contains
 * `text` (case ignored, surrounding spaces dropped), in their order. Runs over every row it
 * is given: what is drawn is cut afterwards.
 */
export function filterPrivileges<R extends PrivilegeRowRead>(rows: readonly R[], scope: string | null, text: string): R[] {
  const wanted = text.trim().toLowerCase();
  return rows.filter((r) => (scope === null || r.scope === scope) && (wanted === "" || privilegeText(r).includes(wanted)));
}

/** One scope's group of rows in the Privileges tab, with the notes that head it. */
export interface PrivilegeSection<R> {
  scope: string;
  rows: R[];
  /** Limitations that say what this section cannot list (shown at its top, even when it is empty). */
  notes: string[];
}

/**
 * The rows grouped by scope, in `SCOPE_ORDER` (a scope this version does not know after,
 * in the order it came; the rows of a scope in the order they came). A scope a limitation
 * speaks of has its section even when no row is left: its note says why. `only`: the scope
 * chosen in the filter (null: all).
 */
export function privilegeSections<R extends PrivilegeRowRead>(
  rows: readonly R[],
  limitations: readonly string[],
  only: string | null = null,
): PrivilegeSection<R>[] {
  const byScope = new Map<string, PrivilegeSection<R>>();
  const section = (scope: string) => {
    let s = byScope.get(scope);
    if (!s) {
      s = { scope, rows: [], notes: [] };
      byScope.set(scope, s);
    }
    return s;
  };
  for (const l of limitations) {
    const scope = SECTION_LIMITATIONS.get(l);
    if (scope !== undefined && (only === null || only === scope)) section(scope).notes.push(l);
  }
  for (const r of rows) section(r.scope).rows.push(r);
  const rank = (scope: string) => {
    const i = SCOPE_ORDER.indexOf(scope);
    return i < 0 ? SCOPE_ORDER.length : i;
  };
  // A stable sort: unknown scopes keep the order they came in.
  return [...byScope.values()].sort((a, b) => rank(a.scope) - rank(b.scope));
}

/**
 * Finds an account of the list by its two parts, exactly (the first one when the server
 * listed it twice). Built once per list: the Roles tab looks up hundreds of memberships in
 * lists of up to 100,000 accounts.
 */
export function accountIndex(accounts: readonly AccountSummary[]): (a: AccountRef) => AccountSummary | undefined {
  const byName = new Map<string, Map<string | null, AccountSummary>>();
  for (const s of accounts) {
    let hosts = byName.get(s.account.name);
    if (!hosts) {
      hosts = new Map();
      byName.set(s.account.name, hosts);
    }
    if (!hosts.has(s.account.host)) hosts.set(s.account.host, s);
  }
  return (a) => byName.get(a.name)?.get(a.host);
}

/** The scopes the filter offers: those with rows or with a note, in the tab's order, with their count. */
export function scopeChoices(rows: readonly PrivilegeRowRead[], limitations: readonly string[]): { scope: string; count: number }[] {
  return privilegeSections(rows, limitations).map((s) => ({ scope: s.scope, count: s.rows.length }));
}

// ---- Reading the answers ----

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null;
const textOrNull = (v: unknown): string | null => (typeof v === "string" ? v : null);
/** A field the object holds itself (never an inherited one such as `constructor`), when it is a text. */
const ownText = (o: Record<string, unknown>, key: string): string | null =>
  Object.prototype.hasOwnProperty.call(o, key) ? textOrNull(o[key]) : null;

/** The two parts of an identity, as given; null when `v` is not one. */
export function readAccountRef(v: unknown): AccountRef | null {
  if (!isObject(v) || typeof v.name !== "string") return null;
  if (v.host !== null && v.host !== undefined && typeof v.host !== "string") return null;
  return { name: v.name, host: textOrNull(v.host) };
}

/** The kind as it came; one that is not a text is unknown (""), never taken for a user. */
const readKind = (v: unknown): AccountKind => (typeof v === "string" ? v : "") as AccountKind;

function readLimitations(v: unknown): Limitation[] {
  if (!Array.isArray(v)) return [];
  const seen = new Set<string>();
  for (const item of v) {
    if (typeof item === "string") seen.add(item);
    if (seen.size >= MAX_LIMITATIONS) break;
  }
  return [...seen] as Limitation[];
}

/** An account list as the dialog holds it. */
export interface AccountListRead extends AccountList {
  /** The answer held more than `MAX_ACCOUNTS` accounts: only the first ones are kept. */
  cut: boolean;
}

/**
 * The known fields of a `users_list` answer, in new objects; null when it is not an account
 * list. Entries that are not accounts are skipped; at most `MAX_ACCOUNTS` are kept.
 */
export function readAccountList(raw: unknown): AccountListRead | null {
  if (!isObject(raw) || !Array.isArray(raw.accounts)) return null;
  const accounts: AccountSummary[] = [];
  let cut = false;
  for (const entry of raw.accounts as unknown[]) {
    const account = isObject(entry) ? readAccountRef(entry.account) : null;
    if (!isObject(entry) || !account) continue;
    if (accounts.length >= MAX_ACCOUNTS) {
      cut = true;
      break;
    }
    accounts.push({
      account,
      kind: readKind(entry.kind),
      system: entry.system === true,
      locked: entry.locked === true,
    });
  }
  return { accounts, limitations: readLimitations(raw.limitations), cut };
}

/** At most `MAX_ROLE_GRANTS` memberships; `cut` when there were more. */
function readGrants(v: unknown): { grants: RoleGrant[]; cut: boolean } {
  const grants: RoleGrant[] = [];
  if (!Array.isArray(v)) return { grants, cut: false };
  for (const entry of v as unknown[]) {
    const role = isObject(entry) ? readAccountRef(entry.role) : null;
    if (!isObject(entry) || !role) continue;
    if (grants.length >= MAX_ROLE_GRANTS) return { grants, cut: true };
    grants.push({ role, admin: entry.admin === true });
  }
  return { grants, cut: false };
}

/**
 * A privilege row as the dialog holds it: the wire fields, plus the object's two parts when
 * the backend sends them apart (`schema`, `name`). With parts, the object is shown from them
 * and never re-joined (`"a.b".c` and `a."b.c"` stay two different rows); without, `object`
 * is the backend's joined display form, shown as it came and never split.
 */
export interface PrivilegeRowRead extends PrivilegeRow {
  /** The schema (or database) of the object, when sent apart from its name. */
  schema: string | null;
  /** The object's own name, when sent apart. */
  name: string | null;
  /** True when `schema` or `name` came as a text: the object is shown from its parts. */
  parts: boolean;
}

/** An account's detail as the dialog holds it. */
export interface AccountDetailRead extends AccountDetail {
  privileges: PrivilegeRowRead[];
  /** The answer held more than `MAX_ATTRIBUTES` attributes: only the first ones are kept. */
  attributesCut: boolean;
  /** `memberOf` / `members` held more than `MAX_ROLE_GRANTS` entries: only the first ones are kept. */
  memberOfCut: boolean;
  membersCut: boolean;
}

/**
 * The known fields of a `user_detail` answer, in new objects; null when it is not the detail
 * of `asked` (another account's detail is never shown under this one's name). `scope` and
 * `via` of a privilege row are kept as they came: a value this version does not know is for
 * the Privileges tab to show as text.
 */
export function readAccountDetail(raw: unknown, asked: AccountRef): AccountDetailRead | null {
  if (!isObject(raw)) return null;
  const account = readAccountRef(raw.account);
  if (!account || !sameAccount(account, asked)) return null;

  const attributes: AccountAttribute[] = [];
  let attributesCut = false;
  for (const entry of Array.isArray(raw.attributes) ? (raw.attributes as unknown[]) : []) {
    if (!isObject(entry) || typeof entry.key !== "string") continue;
    if (attributes.length >= MAX_ATTRIBUTES) {
      attributesCut = true;
      break;
    }
    const v = entry.value;
    const value = typeof v === "string" ? v : typeof v === "number" || typeof v === "boolean" ? String(v) : null;
    attributes.push({ key: entry.key, value });
  }

  const privileges: PrivilegeRowRead[] = [];
  let privilegesCut = false;
  for (const entry of Array.isArray(raw.privileges) ? (raw.privileges as unknown[]) : []) {
    if (!isObject(entry) || typeof entry.scope !== "string" || typeof entry.privilege !== "string") continue;
    if (privileges.length >= MAX_PRIVILEGE_ROWS) {
      privilegesCut = true;
      break;
    }
    const schema = ownText(entry, "schema");
    const name = ownText(entry, "name");
    privileges.push({
      scope: entry.scope as PrivilegeScope,
      object: textOrNull(entry.object),
      schema,
      name,
      parts: schema !== null || name !== null,
      column: textOrNull(entry.column),
      privilege: entry.privilege,
      grantable: entry.grantable === true,
      via: textOrNull(entry.via) as Via | null,
    });
  }

  const memberOf = readGrants(raw.memberOf);
  const members = readGrants(raw.members);
  return {
    account,
    kind: readKind(raw.kind),
    attributes,
    attributesCut,
    memberOf: memberOf.grants,
    memberOfCut: memberOf.cut,
    members: members.grants,
    membersCut: members.cut,
    privileges,
    truncated: raw.truncated === true || privilegesCut,
    database: textOrNull(raw.database),
    limitations: readLimitations(raw.limitations),
  };
}
