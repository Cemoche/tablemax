import type { AppError } from "./types";
import { strings } from "./strings";

/** Normalises whatever a rejected invoke() carried into an AppError. */
export function toAppError(e: unknown): AppError {
  if (e && typeof e === "object" && "kind" in e && "message" in e) {
    return e as AppError;
  }
  const message = typeof e === "string" ? e : e instanceof Error ? e.message : strings.unknownError;
  return { kind: "io", message };
}

/**
 * The error comes from the SSH side of the connection (#608): marked by the backend
 * (`AppError::from_ssh`), never read from the text, which a database server could word as it
 * likes.
 */
export function isFromSsh(e: AppError): boolean {
  return e.ssh === true;
}

export function isPasswordRequired(e: AppError): boolean {
  return e.kind === "auth" && !isFromSsh(e) && e.message === "password required";
}

export function isSshPasswordRequired(e: AppError): boolean {
  return e.kind === "auth" && isFromSsh(e) && e.message === "ssh password required";
}

export function isSshPassphraseRequired(e: AppError): boolean {
  return e.kind === "auth" && isFromSsh(e) && e.message === "ssh passphrase required";
}

/** The SSH server refused the credentials (password, key or agent identities). */
export function isSshAuthFailed(e: AppError): boolean {
  return e.kind === "auth" && isFromSsh(e) && e.message === "ssh authentication failed";
}

/**
 * The database server refused the login (#597): an `auth` error that is neither the password
 * the backend asks for ("password required") nor from the SSH side (`isFromSsh`, #608). Its
 * message is the server's own words ("password authentication failed for user …", "Access
 * denied for user …"). A login method TableMax does not answer is `authUnsupported`, not this:
 * no password can help there (#608).
 */
export function isDbLoginRefused(e: AppError): boolean {
  return e.kind === "auth" && !isFromSsh(e) && !isPasswordRequired(e);
}

/** Message = the server key's "SHA256:…" fingerprint; `host` = the server checked. */
export function isHostKeyUnknown(e: AppError): boolean {
  return e.kind === "hostKeyUnknown";
}

/** Message = the received key's fingerprint, `host` = the server; the connection is blocked. */
export function isHostKeyChanged(e: AppError): boolean {
  return e.kind === "hostKeyChanged";
}

/** The server's TLS certificate failed verification (#588); message = why, in fixed words. */
export function isCertificateUntrusted(e: AppError): boolean {
  return e.kind === "certificateUntrusted";
}

/** The SSL mode asks for TLS and the server offers none (#588). */
export function isTlsUnavailable(e: AppError): boolean {
  return e.kind === "tlsUnavailable";
}

/** A TablePlus export read with the wrong password (or a damaged file). */
export function isWrongExportPassword(e: AppError): boolean {
  return e.kind === "invalid" && e.message === "wrong password or corrupted file";
}

/** A previewed import that timed out or was already used. */
export function isImportExpired(e: AppError): boolean {
  return e.kind === "notFound" && e.message === "import expired";
}

/**
 * `board_save` refused the board because of the widget titled `title` (boards.rs `validate`
 * names the widget at fault: `widget "Sales": …`). False for a refusal about another widget,
 * two widgets that overlap, or the board itself.
 */
export function isRefusalOfWidget(e: AppError, title: string): boolean {
  return e.kind === "invalid" && e.message.startsWith(`widget "${title}": `);
}

/**
 * A protected connection refused an unconfirmed batch or grid commit: nothing ran. Message = the
 * comma-separated indices of the statements that need confirmation ("1" or "0,1,2").
 */
export function isConfirmationRequired(e: AppError): boolean {
  return e.kind === "confirmationRequired";
}

/**
 * A structure commit refused because the preview the backend plans now (statements, notes,
 * all or nothing) is not the one that was approved: the table changed since and nothing
 * ran. Preview again.
 * (Message: `STRUCTURE_CHANGED` in src-tauri/src/manager.rs.)
 */
export function isStructureChanged(e: AppError): boolean {
  return (
    e.kind === "invalid" && e.message === "the table changed since this commit was reviewed: review the changes again"
  );
}

/**
 * A row commit refused inside its transaction, nothing written: the table is not the one the
 * tab read (dropped and created again under the same name, or changed) (#791).
 * (Message: `TABLE_REPLACED` in src-tauri/src/driver/dml.rs.)
 */
export function isTableReplaced(e: AppError): boolean {
  return (
    e.kind === "invalid" &&
    e.message === "the table was dropped and created again, or changed, since this tab read it: nothing was written"
  );
}

/**
 * SQLite's `isTableReplaced`: its table identity is the schema version of the whole database
 * file, so any table, index or view created, changed or dropped since the tab read the table
 * refuses the commit, nothing written (#791).
 * (Message: `DATABASE_STRUCTURE_CHANGED` in src-tauri/src/driver/dml.rs.)
 */
export function isDatabaseStructureChanged(e: AppError): boolean {
  return (
    e.kind === "invalid" &&
    e.message ===
      "the database's structure changed since this tab read the table (a table, index or view was created, changed or dropped): nothing was written"
  );
}

/**
 * A row commit refused before any change, nothing written: the connection now reaches
 * another server (or another SQLite file at the same path) than the one the tab read the
 * table on (#790). (Message: `SERVER_CHANGED` in src-tauri/src/driver/dml.rs.)
 */
export function isServerChanged(e: AppError): boolean {
  return (
    e.kind === "invalid" &&
    e.message ===
      "the connection reaches another server, or another database file, than the one this tab read the table on: nothing was written"
  );
}

/**
 * `isServerChanged` where the server identity changes with a restart too (PostgreSQL when the
 * role may not read `pg_control_system()`): the server restarted, or the connection reaches
 * another one; nothing written (#790). (Message: `SERVER_RESTARTED` in
 * src-tauri/src/driver/dml.rs.)
 */
export function isServerRestarted(e: AppError): boolean {
  return (
    e.kind === "invalid" &&
    e.message ===
      "the server restarted, or the connection reaches another server, since this tab read the table: nothing was written"
  );
}

/**
 * A row commit that named no table identity on an engine that has them: nothing was built or
 * run (#791). (Message: `TABLE_NOT_IDENTIFIED` in src-tauri/src/manager.rs.)
 */
export function isTableNotIdentified(e: AppError): boolean {
  return (
    e.kind === "invalid" &&
    e.message === "this tab did not record which table it read: reload the table and make the changes again"
  );
}

/**
 * The statement indices a `confirmationRequired` message names. Tolerant: an
 * unparsable message (or an out-of-range index) means every statement needs it.
 */
export function parseConfirmationIndices(message: string, count: number): number[] {
  const all = Array.from({ length: count }, (_, i) => i);
  const parts = message.split(",").map((p) => p.trim());
  if (parts.length === 0 || parts.some((p) => !/^\d+$/.test(p))) return all;
  const idx = [...new Set(parts.map(Number))].filter((i) => i < count).sort((a, b) => a - b);
  return idx.length > 0 ? idx : all;
}

/** cell_value refused a value over its size limit (MAX_EDIT_BYTES) before loading it. */
export function isValueTooLarge(e: AppError): boolean {
  return e.kind === "invalid" && e.message.startsWith("value too large to edit");
}
