import type { Dialect } from "../../lib/types";

/** The SQL dialects the backend exports (`exportable_dialect` in transfer/export.rs). */
const EXPORTABLE: readonly Dialect[] = ["postgres", "mySql", "sqlite"];

/** Can a connection of this dialect (null: documents, keys) be exported? */
export const exportSupported = (dialect: Dialect | null): boolean => dialect !== null && EXPORTABLE.includes(dialect);
