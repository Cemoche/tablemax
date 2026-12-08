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

// What the Users and Privileges dialog shows of the server's answers. Everything here is the
// server's data (account names, hosts, attribute keys and values, error messages): it is
// read field by field into new objects (a key the wire types do not name is never kept, so
// it can be neither drawn nor copied), bounded, and shown as inert text. An identity is its
// two parts as the wire gives them (`name`, `host`); a label is display only and is never
// parsed back.

const S = strings.users;

/** Accounts kept of one answer (the backend does not cap the list); a note says when there were more. */
export const MAX_ACCOUNTS = 10_000;
/** Rows drawn at most; the filter reaches the others, and a note says how many are left out. */
export const MAX_SHOWN_ACCOUNTS = 500;
/** Attributes kept of one account (a backend sends about ten). */
export const MAX_ATTRIBUTES = 100;
/** The backend's own cap on privilege rows (`MAX_PRIVILEGE_ROWS`), applied again to what is kept. */
export const MAX_PRIVILEGE_ROWS = 5000;
/** Role memberships kept in each direction. */
export const MAX_ROLE_GRANTS = 5000;
/** Limitation notes kept of one answer. */
const MAX_LIMITATIONS = 16;
/** A name, a host or an attribute key longer than this (UTF-16 units) is shown cut. */
export const LABEL_MAX = 256;
/** The same for an attribute value. */
export const VALUE_MAX = 1024;
/** The same for an error message. */
export const MESSAGE_MAX = 1000;

// Code points nobody can see, that reorder the text around them or that cannot be told from a
// plain space: controls, format characters (zero-width, bidirectional overrides and isolates,
// soft hyphen, BOM, tags), line and paragraph separators, private use, unassigned, lone
// surrogates, everything a font ignores by default, and every space but U+0020.
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Co}\p{Cn}\p{Cs}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/gu;
/** Spaces at the ends cannot be seen either. */
const EDGE_SPACES = /^ +| +$/g;

const escaped = (char: string) => `\\u{${(char.codePointAt(0) ?? 0).toString(16).toUpperCase()}}`;

/**
 * `text` with every character that cannot be seen or told apart written `\u{HEX}`, so that a
 * name reads as what it is (no reordering, no hidden part). Display only.
 *
 * A local helper: `src/lib` has none yet (the Redis key sidebar brings a `keyLabel` of its
 * own, tied to the escaped form of Redis keys).
 */
export function shownText(text: string): string {
  return text.replace(HIDDEN, escaped).replace(EDGE_SPACES, (run) => escaped(" ").repeat(run.length));
}

/** The first `max` units of `text` at most, never half of a surrogate pair. */
function head(text: string, max: number): string {
  if (text.length <= max) return text;
  const last = text.charCodeAt(max - 1);
  return text.slice(0, last >= 0xd800 && last <= 0xdbff ? max - 1 : max);
}

/** `shownText` of at most `max` units of `text`; a longer one is its start and its length. */
export function cutText(text: string, max: number): string {
  return text.length <= max ? shownText(text) : S.cut(shownText(head(text, max)), text.length);
}

/** An error message as one line of inert text, bounded. */
export function shownMessage(message: string): string {
  const line = head(message, MESSAGE_MAX * 4).replace(/\s+/g, " ").trim();
  if (line.length <= MESSAGE_MAX && message.length <= MESSAGE_MAX * 4) return shownText(line);
  return S.cut(shownText(head(line, MESSAGE_MAX)), message.length);
}

/** The name part of an identity as shown; an empty name (MySQL's anonymous account) says so. */
export function shownName(a: AccountRef): string {
  return a.name === "" ? S.anonymous : cutText(a.name, LABEL_MAX);
}

/** The host part as shown; null when the identity has none. */
export function shownHost(a: AccountRef): string | null {
  return a.host === null ? null : cutText(a.host, LABEL_MAX);
}

/** `name@host`, or `name` for an identity without a host. A label: never parsed back. */
export function accountLabel(a: AccountRef): string {
  const host = shownHost(a);
  return host === null ? shownName(a) : shownName(a) + S.atHost(host);
}

/** The same identity: both parts equal, exactly (case, spaces and all). */
export function sameAccount(a: AccountRef | null, b: AccountRef | null): boolean {
  return a !== null && b !== null && a.name === b.name && a.host === b.host;
}

/** Own keys only: a key such as `constructor` or `__proto__` never reads an inherited property. */
function own<T extends object>(table: T, key: string): T[keyof T] | undefined {
  return Object.prototype.hasOwnProperty.call(table, key) ? table[key as keyof T] : undefined;
}

/** "User" / "Role"; a kind this version does not know is shown as it came. */
export function kindLabel(kind: string): string {
  return own(S.kind, kind) ?? cutText(kind, LABEL_MAX);
}

/** The note of a limitation; one this version does not know is named by its key. */
export function limitationNote(limitation: string): string {
  return own(S.limitation, limitation) ?? S.limitationOther(cutText(limitation, LABEL_MAX));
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
 * server's text, bounded.
 */
export function attributeRows(attrs: readonly AccountAttribute[]): { label: string; value: string }[] {
  return attrs.map(({ key, value }) => {
    const label = own(S.attribute, key) ?? (key === "" ? S.none : cutText(key, LABEL_MAX));
    if (value === null || value === "") return { label, value: S.none };
    if (BOOLEAN_ATTRIBUTES.has(key) && (value === "true" || value === "false")) {
      return { label, value: value === "true" ? S.yes : S.no };
    }
    return { label, value: cutText(value, VALUE_MAX) };
  });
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

// ---- Reading the answers ----

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null;
const textOrNull = (v: unknown): string | null => (typeof v === "string" ? v : null);

/** The two parts of an identity, as given; null when `v` is not one. */
export function readAccountRef(v: unknown): AccountRef | null {
  if (!isObject(v) || typeof v.name !== "string") return null;
  if (v.host !== null && v.host !== undefined && typeof v.host !== "string") return null;
  return { name: v.name, host: textOrNull(v.host) };
}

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
      kind: (typeof entry.kind === "string" ? entry.kind : "user") as AccountKind,
      system: entry.system === true,
      locked: entry.locked === true,
    });
  }
  return { accounts, limitations: readLimitations(raw.limitations), cut };
}

function readGrants(v: unknown): RoleGrant[] {
  const out: RoleGrant[] = [];
  if (!Array.isArray(v)) return out;
  for (const entry of v as unknown[]) {
    const role = isObject(entry) ? readAccountRef(entry.role) : null;
    if (!isObject(entry) || !role) continue;
    if (out.length >= MAX_ROLE_GRANTS) break;
    out.push({ role, admin: entry.admin === true });
  }
  return out;
}

/** An account's detail as the dialog holds it. */
export interface AccountDetailRead extends AccountDetail {
  /** The answer held more than `MAX_ATTRIBUTES` attributes: only the first ones are kept. */
  attributesCut: boolean;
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

  const privileges: PrivilegeRow[] = [];
  let privilegesCut = false;
  for (const entry of Array.isArray(raw.privileges) ? (raw.privileges as unknown[]) : []) {
    if (!isObject(entry) || typeof entry.scope !== "string" || typeof entry.privilege !== "string") continue;
    if (privileges.length >= MAX_PRIVILEGE_ROWS) {
      privilegesCut = true;
      break;
    }
    privileges.push({
      scope: entry.scope as PrivilegeScope,
      object: textOrNull(entry.object),
      column: textOrNull(entry.column),
      privilege: entry.privilege,
      grantable: entry.grantable === true,
      via: textOrNull(entry.via) as Via | null,
    });
  }

  return {
    account,
    kind: (typeof raw.kind === "string" ? raw.kind : "user") as AccountKind,
    attributes,
    attributesCut,
    memberOf: readGrants(raw.memberOf),
    members: readGrants(raw.members),
    privileges,
    truncated: raw.truncated === true || privilegesCut,
    database: textOrNull(raw.database),
    limitations: readLimitations(raw.limitations),
  };
}
