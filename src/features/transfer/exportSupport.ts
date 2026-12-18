import type { Capabilities, Dialect } from "../../lib/types";

/** The SQL dialects the backend exports (`exportable_dialect` in transfer/export.rs). */
const EXPORTABLE: readonly Dialect[] = ["postgres", "mySql", "sqlite"];

/** Can a connection of this dialect (null: documents, keys) be exported? */
export const exportSupported = (dialect: Dialect | null): boolean => dialect !== null && EXPORTABLE.includes(dialect);

/** The SQL dialects the backend imports CSV into (`importable_dialect` in transfer/import.rs). */
const IMPORTABLE: readonly Dialect[] = ["postgres", "mySql", "sqlite"];

/**
 * Can a CSV file be imported over this connection: a dialect the backend imports, and a
 * connection whose grid edits (the plan's gate: `capabilities.gridEditing`), never documents.
 */
export const importSupported = (dialect: Dialect | null, caps: Capabilities): boolean =>
  dialect !== null && IMPORTABLE.includes(dialect) && caps.gridEditing && !caps.documents;
