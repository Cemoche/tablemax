import type { Capabilities, Dialect } from "../../lib/types";

/** The SQL dialects the backend exports (`exportable_dialect` in transfer/export.rs). */
const EXPORTABLE: readonly Dialect[] = ["postgres", "mySql", "sqlite", "clickHouse"];

/** Can a connection of this dialect (null: documents, keys) be exported? */
export const exportSupported = (dialect: Dialect | null): boolean => dialect !== null && EXPORTABLE.includes(dialect);

/**
 * Can a SQL tab's result be exported (its statement run again on the export's own
 * connection)? Not on ClickHouse yet, whose tab runs in a server session (`ResultPlan` in
 * transfer/export.rs).
 */
export const resultExportSupported = (dialect: Dialect | null): boolean =>
  exportSupported(dialect) && dialect !== "clickHouse";

/** The SQL dialects the backend imports CSV into (`importable_dialect` in transfer/import.rs). */
const IMPORTABLE: readonly Dialect[] = ["postgres", "mySql", "sqlite"];

/**
 * Can a CSV file be imported over this connection: a dialect the backend imports, and a
 * connection whose grid edits (the plan's gate: `capabilities.gridEditing`), never documents.
 */
export const importSupported = (dialect: Dialect | null, caps: Capabilities): boolean =>
  dialect !== null && IMPORTABLE.includes(dialect) && caps.gridEditing && !caps.documents;
