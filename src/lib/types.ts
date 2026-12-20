// TypeScript mirrors of the Rust serde types (all camelCase on the wire).
// Sources: src-tauri/src/{value,error,store,manager,commands}.rs,
// driver/{mod,tls,meta,query,dml,keyvalue}.rs and import/{mod,tableplus}.rs.
// Pinned by types.shape.test.ts.

export type DriverKind = "postgres" | "mySql" | "mariaDb" | "sqlite" | "sqlServer" | "clickHouse" | "mongoDb" | "redis";
export type Dialect = "postgres" | "mySql" | "sqlite" | "sqlServer" | "clickHouse";
export type EnvTag = "local" | "dev" | "staging" | "prod";
export type PasswordMode = "keyring" | "ask" | "none";
/**
 * Safe mode of a connection (store.rs SafeMode): which statements are confirmed before
 * a batch runs. A connection's `null` (Default, by environment) is confirmWrites on prod
 * and off otherwise, decided by the backend.
 */
export type SafeMode = "off" | "confirmAll" | "confirmWrites";

export type ErrorKind =
  | "connection"
  | "auth"
  | "query"
  | "cancelled"
  | "connectionLost"
  | "notFound"
  | "secret"
  | "io"
  | "invalid"
  /** SSH server key not in any known_hosts; message = its "SHA256:…" fingerprint. */
  | "hostKeyUnknown"
  /** SSH server key differs from known_hosts; message = the received fingerprint. */
  | "hostKeyChanged"
  /**
   * The connection (workspace_open), or the workspace, SQL session or transfer a command
   * names, is open in another window. The message is a fixed text.
   */
  | "openInOtherWindow"
  /**
   * Safe mode: nothing of the batch ran; message = the indices of the statements to
   * confirm, comma-separated ("1", "0,2"). Re-run it with `confirmed`.
   */
  | "confirmationRequired"
  /**
   * The server's TLS certificate failed verification; message = a fixed text per cause
   * (`CERT_*` in src-tauri/src/driver/tls.rs), never a host name (#588).
   */
  | "certificateUntrusted"
  /** The SSL mode asks for TLS and the server offers none; message = a fixed text (#588). */
  | "tlsUnavailable"
  /**
   * The server asks for a login method TableMax does not answer (MySQL / MariaDB); message =
   * TableMax's own text. Not `auth`: no password prompt can help (#608).
   */
  | "authUnsupported";

export interface AppError {
  kind: ErrorKind;
  message: string;
  /**
   * hostKeyUnknown / hostKeyChanged only: the SSH server ("host:port", after
   * ~/.ssh/config) whose key was checked. Absent on every other error.
   */
  host?: string;
  /**
   * hostKeyChanged only: the known_hosts entry holding the conflicting key, "<file>:<line>"
   * (OpenSSH's "Offending key in …"). Absent on every other error.
   */
  offending?: string;
  /**
   * An `invalid` board save (`boardSave`) only: the id of the widget the message is
   * about (for two widgets that overlap, the later one). Absent on every other error.
   */
  widgetId?: string;
  /**
   * Only `true`, and only on an error of the SSH side of the connection (tunnel, SSH server,
   * agent, a missing SSH secret), set by the backend whatever the text (#608). Absent on every
   * other error, a database server's refusal included.
   */
  ssh?: true;
}

export type CellValue =
  | { t: "null" }
  /** A document field that does not exist (MongoDB): blank, not NULL. */
  | { t: "absent" }
  | { t: "bool"; v: boolean }
  | { t: "int"; v: number }
  | { t: "bigInt"; v: string }
  | { t: "float"; v: number }
  | { t: "decimal"; v: string }
  | { t: "text"; v: string }
  | { t: "longText"; v: { preview: string; len: number } }
  | { t: "bytes"; v: { len: number; hexPreview: string } }
  | { t: "json"; v: string }
  | { t: "temporal"; v: string };

/**
 * libpq-style TLS modes (driver/tls.rs). MySQL/MariaDB do not support verifyCa yet;
 * MongoDB offers disable, require and verifyFull only; Redis everything but prefer.
 */
export type SslMode = "disable" | "prefer" | "require" | "verifyCa" | "verifyFull";

export interface SslConfig {
  mode: SslMode;
  caFile: string | null;
  certFile: string | null;
  keyFile: string | null;
}

export type SshAuth = "password" | "key" | "agent";

/** SSH tunnel settings (store.rs SshSettings); no secret fields. */
export interface SshSettings {
  /** A ~/.ssh/config alias or a host name. */
  host: string;
  /** Overrides the config's Port (default 22). */
  port: number | null;
  /** Overrides the config's User. */
  user: string | null;
  auth: SshAuth;
  /** Private key for key auth; else the config's IdentityFile or ~/.ssh/id_*. */
  keyFile: string | null;
  /** Where the SSH password / key passphrase lives; always "none" for the agent. */
  secretMode: PasswordMode;
}

/** What file_pick picks a file for (commands.rs FilePurpose). */
export type FilePurpose = "caCert" | "clientCert" | "clientKey" | "sshKey" | "tableplusExport" | "sqlite";

export type MongoAuth = "default" | "scramSha1" | "scramSha256" | "plain";

/** MongoDB-only connection settings (store.rs MongoSettings); no secret fields. */
export interface MongoSettings {
  /** `mongodb+srv://`: `host` is the SRV name and `port` is unused. */
  srv: boolean;
  /** Hosts after the first one, as "host:port". */
  extraHosts: string[];
  /** Authentication database; null: the connection's database, else admin. */
  authSource: string | null;
  authMechanism: MongoAuth;
  replicaSet: string | null;
  /** Allowed advanced URI options, in the order they were given. */
  options: [string, string][];
}

/** How a whole MongoDB document is written out (driver/mongo/bson_value.rs DocFormat). */
export type DocFormat = "relaxedJson" | "canonicalJson" | "shell";

/**
 * What the query bar of a collection holds, as typed (driver/mongo/query.rs
 * DocumentQuery): each text is JSON5 read as Extended JSON (`hint`: that, or an index
 * name), "" for none. The backend parses it as data; it is never run as code. Every field
 * may be left out; an unknown one is refused.
 */
export interface DocumentQuery {
  filter: string;
  project: string;
  sort: string;
  collation: string;
  hint: string;
  /** Applies to the query; pages are cut inside the result. */
  skip: number | null;
  /** Applies to the query; null or 0: none. */
  limit: number | null;
  /** Server-side time limit, 1 to 3600000 ms; null: 60000. */
  maxTimeMs: number | null;
}

/** One document of a page (driver/mongo/query.rs PageDoc). */
export interface PageDoc {
  /**
   * Relaxed Extended JSON, indented; null when the document is deferred (above 512 KiB,
   * or the page already carries 4 MiB): load it with `documentGet`. Do not `JSON.parse`
   * it to read numbers: integers above 2^53 would be rounded.
   */
  ejson: string | null;
  /** BSON size in bytes. */
  size: number;
}

/** One page of documents (driver/mongo/query.rs DocumentPage); same order in every list. */
export interface DocumentPage {
  /** Top-level field names: the known columns, then this page's new fields. */
  columns: string[];
  /** One row per document, one cell per column; `absent` where it has no such field. */
  rows: CellValue[][];
  docs: PageDoc[];
  /** Each document's `_id` in canonical Extended JSON, for `documentGet`; "" without one. */
  ids: string[];
  /** The page stopped at 16 MiB before `limit` documents: go on at `offset + rows.length`. */
  truncated: boolean;
  /** More than 1000 distinct fields: the ones past it have no column. */
  columnsCapped: boolean;
}

/**
 * One index of a collection (driver/mongo/info.rs IndexInfoDoc). Texts come from the
 * server: show them as text, cut ones flagged by `cut`.
 */
export interface IndexInfoDoc {
  name: string;
  /** The key document on one line, keys in their order. */
  keysEjson: string;
  /** "regular", "text", "2dsphere", "2d", "hashed", "wildcard", another server word, or
   * "compound (<kinds>)". */
  kind: string;
  unique: boolean;
  sparse: boolean;
  hidden: boolean;
  /** TTL index: `expireAfterSeconds`. */
  ttlSeconds: number | null;
  partialFilterEjson: string | null;
  collationEjson: string | null;
  /** Bytes on disk; null without statistics (see `CollectionInfo.unavailable`). */
  sizeBytes: number | null;
  /** Accesses since `since`; null without usage statistics (never read it as 0). */
  ops: number | null;
  /** ISO 8601 (UTC). */
  since: string | null;
  /** The `_id_` index. */
  idIndex: boolean;
  /** A text of it (name, keys, filter, collation) was cut. */
  cut: boolean;
}

/** Statistics of a collection (driver/mongo/info.rs CollStats); null: not given. */
export interface CollStats {
  count: number | null;
  /** Bytes of uncompressed data. */
  size: number | null;
  avgObjSize: number | null;
  /** Bytes on disk. */
  storageSize: number | null;
  nindexes: number | null;
  totalIndexSize: number | null;
  capped: boolean;
}

/** A part of `CollectionInfo` that can be missing (driver/mongo/info.rs InfoPart). */
export type InfoPart = "options" | "indexes" | "stats" | "indexUsage";

/** Why a part is missing: refused to this account, or failed / not on this server. */
export interface Unavailable {
  part: InfoPart;
  refused: boolean;
  /** The server's reason, short. */
  message: string;
}

/** The structure of a collection or view (driver/mongo/info.rs CollectionInfo). */
export interface CollectionInfo {
  kind: ObjectKind;
  /** null for a view, or when missing (`unavailable`). */
  stats: CollStats | null;
  /** In the server's order; empty for a view. */
  indexes: IndexInfoDoc[];
  /** The server listed more than 64 indexes: the rest are not here. */
  indexesCapped: boolean;
  /** Indented JSON; null without a validator. */
  validatorEjson: string | null;
  validatorCut: boolean;
  validationLevel: string | null;
  validationAction: string | null;
  /** The other options, indented JSON; "{}" without any, "" when the options are missing. */
  optionsEjson: string;
  optionsCut: boolean;
  /** A view: what it reads. */
  viewOn: string | null;
  /** A view: its pipeline, indented JSON. */
  pipelineEjson: string | null;
  pipelineCut: boolean;
  unavailable: Unavailable[];
}

/**
 * What running a page's find cost (driver/mongo/explain.rs ExplainSummary); each count is
 * null when the server gave none that is plausible.
 */
export interface ExplainSummary {
  returned: number | null;
  docsExamined: number | null;
  keysExamined: number | null;
  millis: number | null;
  /** The indexes the winning plan reads, in plan order; empty: none. */
  indexes: string[];
  /** A stage reads the whole collection (COLLSCAN). */
  collectionScan: boolean;
  /** A stage sorts in memory (SORT): no index gives the order. */
  inMemorySort: boolean;
  /** A winning plan was read; false: the indexes and flags above say nothing. */
  summarised: boolean;
}

/** One stage of the winning plan, in plan order; `depth`: stages above it. */
export interface PlanStage {
  depth: number;
  stage: string;
  index: string | null;
}

/** The explain of a page (`documentsExplain`). Server texts: shown as text only. */
export interface ExplainResult {
  summary: ExplainSummary;
  plan: PlanStage[];
  /** The plan has more than what is listed. */
  planCut: boolean;
  /** A stage or index name was cut. */
  textsCut: boolean;
  /** The server's reply, indented relaxed Extended JSON; null when too large. */
  rawEjson: string | null;
  rawCut: boolean;
  replyBytes: number;
  /** The server stopped the run (its time limit…): why. The counts are partial. */
  stopped: string | null;
}

/** driver/mongo/export.rs ExportScope: every document of the query, or the page shown. */
export type DocExportScope = { kind: "all" } | { kind: "page"; offset: number; limit: number };

/**
 * driver/mongo/export.rs DocExportFormat. CSV: the columns, top-level field names in file
 * order (a sub-document or array is written as JSON in its cell).
 */
export type DocExportFormat = { kind: "jsonRelaxed" } | { kind: "jsonCanonical" } | { kind: "csv"; fields: string[] };

/** transfer/documents.rs DocExportRequest (`documentsExport`). No path: Rust opens the save dialog. */
export interface DocExportRequest {
  object: ObjectRef;
  query: DocumentQuery;
  scope: DocExportScope;
  format: DocExportFormat;
}

/** Statistics of a database (driver/mongo/info.rs DbStats); null: not given. */
export interface DbStats {
  collections: number | null;
  dataSize: number | null;
  storageSize: number | null;
  indexes: number | null;
}

/**
 * A recent or favorite query of a collection (mongo_queries.rs SavedMongoQuery), kept in
 * the local app.db per connection + database + collection.
 */
export interface SavedMongoQuery {
  id: number;
  /** The query bar as the user typed it; run as typed text (the backend checks it again). */
  query: DocumentQuery;
  /** null: a recent query. */
  favoriteName: string | null;
  /** Milliseconds since the Unix epoch of its last run; the last one run is the highest. */
  usedAt: number;
}

/** Redis-only connection settings (store.rs RedisSettings); no secret fields. */
export interface RedisSettings {
  /** Splits key names into the sidebar's namespace tree; "" = a flat list. Default ":". */
  separator: string;
}

/** Feature flags of the running app (flags.rs AppFlags). */
export interface AppFlags {
  sqlserver: boolean;
  redis: boolean;
  clickhouse: boolean;
}

/**
 * Persisted connection settings (no secret fields).
 * `color` stores a swatch id "swatch-1".."swatch-6" (see SWATCHES), which maps to the
 * CSS variable `--swatch-N` in styles/tokens.css. `id` is "" for a not-yet-saved connection.
 */
/**
 * The one-time notice of the start-up repair of saved connections that held a password in a
 * saved field (#483, `store::RepairNotice`): connection names only, never a value.
 */
export interface RepairNotice {
  /** A password stored in clear in their settings was moved to the keyring or removed. */
  repaired: string[];
  /** Their settings may hold part of a password: to check by hand. */
  check: string[];
  /**
   * Host, user and database rebuilt from an earlier cut-short import (also in `repaired`):
   * not opened until saved again from their form.
   */
  rebuilt: { name: string; host: string }[];
}

/**
 * Why the app's data folder could not be written at start (#593, `store::StoreProblem`):
 * the app runs without saving anything this session.
 */
export type StoreProblem = "readOnly" | "diskFull" | "locked" | "unreadable" | "damaged";

/** The one-time notice of that problem (`store::DataFolderNotice`), with the folder it is about. */
export interface DataFolderNotice {
  problem: StoreProblem;
  folder: string;
}

export interface ConnectionConfig {
  id: string;
  name: string;
  color: string;
  envTag: EnvTag;
  kind: DriverKind;
  host: string;
  port: number;
  user: string;
  database: string | null;
  sqlitePath: string | null;
  passwordMode: PasswordMode;
  group: string | null;
  ssl: SslConfig;
  /** Database reached through this SSH server (host/port as seen from it). */
  ssh: SshSettings | null;
  /** null or absent: Default (by tag). */
  safeMode?: SafeMode | null;
  /** MongoDB settings; null or absent for the other drivers. */
  mongo?: MongoSettings | null;
  /** Redis settings; null or absent for the other drivers (defaults apply). */
  redis?: RedisSettings | null;
}

/** Something an import could not carry over as is (import/tableplus.rs ImportWarning). */
export interface ImportWarning {
  /** Name of the connection (or group) concerned. */
  entry: string;
  message: string;
}

/** One connection of a previewed import (import/mod.rs); never carries a secret. */
export interface ImportItem {
  /** Position in the pending import: what importTablePlusCommit takes. */
  index: number;
  /** `id` is "". */
  config: ConnectionConfig;
  hasPassword: boolean;
  hasSshSecret: boolean;
  /** Id of an existing connection with the same identity or the same name. */
  duplicateOf: string | null;
}

export interface ImportPreview {
  importId: string;
  items: ImportItem[];
  warnings: ImportWarning[];
}

export interface ImportResult {
  saved: ConnectionConfig[];
  /** E.g. secrets kept out of an unavailable keyring (saved in Ask mode). */
  warnings: ImportWarning[];
}

export const SWATCHES = [
  "swatch-1",
  "swatch-2",
  "swatch-3",
  "swatch-4",
  "swatch-5",
  "swatch-6",
] as const;

export interface ObjectRef {
  schema: string | null;
  name: string;
}

export type ObjectKind = "table" | "view";

export interface DbObject {
  schema: string | null;
  name: string;
  kind: ObjectKind;
}

export interface ColumnMeta {
  name: string;
  typeName: string;
}

/** Rows a SQL-tab statement returns at most (MAX_RESULT_ROWS in value.rs), all its result sets together. */
export const MAX_RESULT_ROWS = 10_000;
/** Result sets one statement returns at most (MAX_RESULT_SETS in value.rs). */
export const MAX_RESULT_SETS = 100;

export interface ResultSet {
  columns: ColumnMeta[];
  rows: CellValue[][];
  /** The statement produced more than MAX_RESULT_ROWS rows; only the first ones are here. */
  truncated: boolean;
  /** Table pages only (`table_page`), when some rows may need it: see RowIds. */
  rowIds?: RowIds;
  /**
   * Table pages only (`table_page`): the table's identity read just before the rows (#791),
   * which a table tab binds to the changes made on this page and sends with their commit.
   * Absent on engines without one.
   */
  tableIdentity?: string;
}

/**
 * The rowid of each row of a table page, apart from its columns: a SQLite table whose row
 * key may hold NULL (a primary key that is not an INTEGER PRIMARY KEY can). A row with a
 * NULL key value is found by it: its RowKey ends with `[column, value]`.
 */
export interface RowIds {
  column: string;
  values: CellValue[];
}

export interface StatementOutcome {
  result: ResultSet | null;
  /** A command's row count: set when `result` is null, and also next to rows a command returned (a PostgreSQL rule's SELECT, a MySQL CALL whose procedure ended with a write). */
  rowsAffected: number | null;
  elapsedMs: number;
  /**
   * The result sets the same statement sent after `result`, in order (a MySQL / MariaDB CALL sends
   * one per SELECT its procedure runs, #36; a SQL Server batch one per SELECT in it). Absent when the statement returned one set or none.
   */
  more?: ResultSet[];
  /** Result sets read past MAX_RESULT_SETS and not kept. Absent when none. */
  setsDropped?: number;
}

export type SortDir = "asc" | "desc";

/** driver/query.rs FilterOp. */
export type FilterOp =
  | "eq"
  | "neq"
  | "lt"
  | "gt"
  | "lte"
  | "gte"
  | "in"
  | "notIn"
  | "between"
  | "notBetween"
  | "like"
  | "notLike"
  /** PostgreSQL only (LIKE elsewhere). */
  | "ilike"
  | "contains"
  | "notContains"
  | "isNull"
  | "isNotNull"
  /** `values[0]` is the user's own SQL, written as is between parentheses. */
  | "raw";

export interface Filter {
  /** null = any column (eq, contains, notContains, like only). */
  column: string | null;
  op: FilterOp;
  values: string[];
}

/** driver/query.rs FilterCombine: how the filters of a page are joined. */
export type FilterCombine = "and" | "or";

/**
 * driver/query.rs WherePreview (filters_preview_sql): the page's WHERE clause with its
 * placeholders (`sql`), and the same clause with the values written as literals of the
 * dialect (`display`), for reading and copying only: never sent to the database.
 */
export interface WherePreview {
  sql: string;
  display: string;
}

export interface PageRequest {
  object: ObjectRef;
  limit: number;
  offset: number;
  sort: [string, SortDir] | null;
  filters: Filter[];
  /** How `filters` are joined (the backend reads an absent value as "and"). */
  combine: FilterCombine;
}

/** driver/meta.rs ColumnInfo. */
export interface ColumnInfo {
  name: string;
  /**
   * PostgreSQL: format_type; MySQL/MariaDB: COLUMN_TYPE in MySQL 8's form on both (no integer
   * display width but `tinyint(1)` and ZEROFILL ones); SQLite: the declared type.
   */
  typeName: string;
  /** The type without its modifier (what values are cast to). */
  baseType: string;
  nullable: boolean;
  /** The default as an SQL expression; null without a default or with DEFAULT NULL. */
  default: string | null;
  /** serial / identity / AUTO_INCREMENT / SQLite INTEGER PRIMARY KEY. */
  autoIncrement: boolean;
  /** Generated (computed) column: never editable. */
  generated: boolean;
  /** Holds bytes (bytea and domains over it, binary/varbinary/blob/bit/geometry, SQLite BLOB): read-only in v1. */
  binary: boolean;
  comment: string | null;
}

export interface IndexInfo {
  name: string;
  columns: string[];
  unique: boolean;
  primary: boolean;
  /**
   * `CREATE INDEX …`; null without one. MySQL/MariaDB: written from the catalog (`ALTER TABLE …
   * ADD PRIMARY KEY` for the primary key), INVISIBLE / IGNORED kept, COMMENT and WITH PARSER left out.
   */
  definition: string | null;
  /**
   * What needs the index, so that `DROP INDEX` alone is refused (driver/meta.rs IndexOwner);
   * null: nothing does, or the engine does not say. PostgreSQL: what the catalog says; MySQL /
   * MariaDB and SQLite: `foreignKey` only, on the one index of the table a foreign key can use (#668).
   */
  owner: IndexOwner | null;
}

/**
 * Why the server refuses `DROP INDEX` of an index: its own PRIMARY KEY, UNIQUE or EXCLUDE
 * constraint; a foreign key (of any table) that references it; or, on a partition, the
 * index of the partitioned table it is attached to (`parentIndex`).
 */
export type IndexOwnerKind = "primaryKey" | "unique" | "exclusion" | "foreignKey" | "parentIndex";

export interface IndexOwner {
  kind: IndexOwnerKind;
  /** The constraint's name, or the parent index's. */
  name: string;
  /** The table of the foreign key or of the parent index; null: the index's own table. */
  table: ObjectRef | null;
}

export interface ForeignKeyInfo {
  name: string;
  columns: string[];
  refSchema: string | null;
  refTable: string;
  refColumns: string[];
  /** NO ACTION, RESTRICT, CASCADE, SET NULL or SET DEFAULT (MySQL/MariaDB: RESTRICT reads NO ACTION, but on NDB tables). */
  onUpdate: string;
  onDelete: string;
}

export interface TableInfo {
  object: ObjectRef;
  kind: ObjectKind;
  columns: ColumnInfo[];
  primaryKey: string[];
  indexes: IndexInfo[];
  foreignKeys: ForeignKeyInfo[];
  /** Columns identifying one row (primary key, else a unique NOT NULL index, never a partial or expression one); null = read-only. */
  rowKey: string[] | null;
  hasRowid: boolean;
  /**
   * What tells this table from another one created later under the same name (#791), as read
   * with this metadata. A table tab binds the one of its page (`ResultSet.tableIdentity`). Null
   * on engines without commits; always sent by the backend (optional only for older test
   * fixtures).
   */
  identity?: string | null;
}

/** driver/dml.rs EditValue: `default` is the column's default (left out of an INSERT, DEFAULT in an UPDATE). */
export type EditValue = { t: "null" } | { t: "default" } | { t: "text"; v: string };

/** The loaded values of the row key columns, as [column, value] pairs. */
export type RowKey = [string, CellValue][];

export type RowChange =
  | { kind: "update"; key: RowKey; set: [string, EditValue][] }
  | { kind: "insert"; values: [string, EditValue][] }
  | { kind: "delete"; key: RowKey };

/**
 * Result of changes_apply. Not applied: everything was rolled back; `failedIndex` is the
 * change that failed, null when the commit itself failed.
 */
export interface ApplyOutcome {
  applied: boolean;
  /** Rows touched by each statement that ran (the failed one included). */
  affected: number[];
  failedIndex: number | null;
  error: AppError | null;
}

// ---- Structure editing (driver/ddl/mod.rs) ----

/** A column's default: none, DEFAULT NULL, or a SQL expression as typed (`0`, `'a'`, `now()`). */
export type ColumnDefault = { t: "none" } | { t: "null" } | { t: "expression"; v: string };

export interface NewColumn {
  name: string;
  /** The SQL type as typed (`numeric(12, 2)`). */
  typeName: string;
  nullable: boolean;
  default: ColumnDefault;
  /** Absent, null or "": no comment. */
  comment?: string | null;
}

/** What changes on an existing column; a field left out stays as it is. */
export interface ColumnPatch {
  name?: string;
  typeName?: string;
  nullable?: boolean;
  default?: ColumnDefault;
  /** "" clears the comment. */
  comment?: string;
}

export interface NewIndex {
  name: string;
  columns: string[];
  unique: boolean;
}

/** One structure change of a table; the backend writes the SQL (`structure_preview`). */
export type AlterOp =
  | { kind: "addColumn"; column: NewColumn }
  | { kind: "alterColumn"; name: string; patch: ColumnPatch }
  | { kind: "dropColumn"; name: string }
  | { kind: "addIndex"; index: NewIndex }
  | { kind: "dropIndex"; name: string }
  | { kind: "renameTable"; name: string };

/** Truncate or drop a whole table (`table_action_preview`); options left out are off. */
export type TableAction =
  | { kind: "truncate"; cascade?: boolean; restartIdentity?: boolean }
  | { kind: "drop"; cascade?: boolean };

/** What the preview of a structure commit warns about. */
export type DdlNote =
  /** SQLite: the table is rebuilt (new table, copy, swap). */
  | { kind: "tableRebuild" }
  /** The statements do not run in one transaction (MySQL / MariaDB). */
  | { kind: "nonTransactional" }
  /** MySQL / MariaDB without a strict sql_mode: a type change may truncate values silently. */
  | { kind: "notStrictSqlMode" }
  /** Indexes the commit drops along with a dropped column. */
  | { kind: "indexesAffected"; names: string[] }
  /** Foreign keys and CHECK constraints the commit drops along with a dropped column (PostgreSQL). */
  | { kind: "constraintsAffected"; names: string[] }
  /** A serial column changes type; the sequence it owns keeps its own type (PostgreSQL). */
  | { kind: "sequenceTypeKept"; column: string; sequence: string; typeName: string }
  /** SQLite rebuild: these retyped columns' values are stored as their new type converts them
   * (type affinity), and a value a STRICT type cannot store fails the commit. */
  | { kind: "valuesConverted"; columns: string[] }
  /** The index of a UNIQUE (or EXCLUDE) constraint is dropped with its constraint (PostgreSQL DROP CONSTRAINT), and its copy on each of `partitions` partitions of a partitioned table (0: none). */
  | { kind: "constraintDropped"; index: string; constraint: string; exclusion: boolean; partitions: number }
  /** PostgreSQL: the commit changes columns of a table with inheritance children or partitions, and
   * ALTER TABLE makes the same change on every one of them (every level). `tables`: the first 20,
   * `schema.name`; `count`: all of them. MySQL, MariaDB and SQLite have no table inheritance. */
  | { kind: "childrenAffected"; tables: string[]; count: number }
  /** Table actions, PostgreSQL: CASCADE chosen. Drop: also drops every object that depends on the
   * table, recursively (views, foreign keys of other tables, inheritance children, columns typed
   * with its row type ...). Truncate: also empties every table that references it, transitively.
   * The preview names none of them. */
  | { kind: "cascade" }
  /** Table actions, MySQL / MariaDB: TRUNCATE resets AUTO_INCREMENT to its start value. */
  | { kind: "autoIncrementReset" }
  /** Table actions, PostgreSQL and MySQL / MariaDB: TRUNCATE runs no ON DELETE trigger. */
  | { kind: "deleteTriggersSkipped" }
  /** Table actions, SQLite: foreign keys of these tables reference it (their ON DELETE actions
   * apply when foreign keys are enforced; otherwise their rows are left orphaned). */
  | { kind: "referencedBy"; tables: string[] }
  /** Table actions, SQLite drop: these views name the table and fail once it is gone. */
  | { kind: "viewsBroken"; names: string[] }
  /** Table actions, SQLite truncate: DELETE FROM fires the table's DELETE triggers (TRUNCATE elsewhere
   * does not) and applies ON DELETE actions of referencing foreign keys. Shown for every SQLite truncate. */
  | { kind: "deleteTriggersFire" }
  /** Who waits for the table while a long step of the commit runs (with a `tableRewrite` note):
   * "readsAndWrites" (PostgreSQL ACCESS EXCLUSIVE) or "writes" (readers go on). */
  | { kind: "tableLocked"; waits: LockWaits }
  /** The commit may read or rewrite the whole table; `names`: the columns (indexes, for an
   * index build) concerned. */
  | { kind: "tableRewrite"; reason: RewriteReason; names: string[] };

/** Who waits for a table a structure commit holds (`DdlNote` "tableLocked"). */
export type LockWaits = "readsAndWrites" | "writes";

/** Why a structure commit may read or rewrite the whole table (`DdlNote` "tableRewrite"). */
export type RewriteReason = "typeChange" | "nullability" | "addedDefault" | "indexBuild" | "dropColumn";

/** The exact SQL a structure commit runs (never executed by the preview). */
export interface StructurePreview {
  statements: string[];
  /** All statements run in one transaction (all or nothing). */
  transactional: boolean;
  notes: DdlNote[];
}

/**
 * Result of structure_apply / table_action_apply. Not applied: `failedIndex` is the
 * statement of the plan that failed (null when the commit itself failed); `committed` is
 * how many statements stayed applied (always 0 when all or nothing).
 */
export interface StructureOutcome {
  applied: boolean;
  failedIndex: number | null;
  error: AppError | null;
  committed: number;
}

// ---- end of structure editing ----

export type RowCount = { t: "exact"; v: number } | { t: "estimate"; v: number };

/** What the interface may offer on a connection (driver::Capabilities). */
export interface Capabilities {
  /** Keys and a command console instead of tables and SQL (Redis). */
  keyValue: boolean;
  sqlEditor: boolean;
  gridEditing: boolean;
  routines: boolean;
  ddl: boolean;
  foreignKeys: boolean;
  documents: boolean;
  /** The workspace can move to another database (PostgreSQL). */
  databaseSwitch: boolean;
  /** Its network bytes are counted (`workspace_throughput`): PostgreSQL, MySQL, MariaDB, Redis. */
  throughput: boolean;
  /** Tables can be altered, truncated and dropped (`driver::structure_editing_ready`). */
  structureEditing: boolean;
  /** Metrics boards (off everywhere until the feature ships). */
  boards: boolean;
  /** ER diagrams (`schema_graph`): SQL drivers, while `TABLEMAX_EXPERIMENTAL=diagrams` is set. */
  diagrams: boolean;
  /** Users and privileges can be read (`users_list`, `user_detail`); off until its dialog is complete. */
  users: boolean;
  /** The Process List; off everywhere until its dialog ships. */
  processes: boolean;
  /** Back Up Database… (`backup_*`); off everywhere until the backup plan's Task 12. */
  backup: boolean;
}

/** Bytes per second moved by a workspace's connections (`workspace_throughput`, #112). */
export interface Throughput {
  /** Received from the server. */
  readPerSec: number;
  /** Sent to the server. */
  writtenPerSec: number;
}

export interface WorkspaceInfo {
  workspaceId: string;
  connectionId: string;
  /** Null for a connection without SQL (documents, keys). */
  dialect: Dialect | null;
  capabilities: Capabilities;
  serverVersion: string;
  /** Database the browse connection is on; null when unknown or not applicable. */
  database: string | null;
  /** What the browse connection really negotiated (#612); refreshed by every (re)connect. */
  security: SessionSecurity;
  /**
   * Opaque name of the server account the workspace reaches (host, port, user, database,
   * SQLite file, SSH server: the saved connection's target, #597). A table tab records it and
   * sends it back with its commits: the backend refuses them once it changed (#768).
   */
  target: string;
}

/**
 * What an open session's handshake negotiated (driver/tls.rs `TlsState`, #612): TLS with a
 * verified certificate (`verifiedCa`: its chain only, not the host name), TLS accepting any certificate, clear text, no network (SQLite), or
 * not reported by the driver (the configured mode's wording applies then).
 */
export type TlsState = "verified" | "verifiedCa" | "unverified" | "off" | "notApplicable" | "unknown";

/** manager.rs `SessionSecurity`: the TLS state, and whether the session went through the SSH tunnel. */
export interface SessionSecurity {
  tls: TlsState;
  sshTunnel: boolean;
}

/** What a page learns when it loads (commands.rs WindowReady, `windowReady`). */
export interface WindowReady {
  /** The label of this page's window ("main", "window-1"…). */
  label: string;
  /** The connection this window was opened for, to open once; null when none. */
  openConnection: string | null;
}

export type ExecEvent =
  | { event: "statementStarted"; data: { index: number } }
  | { event: "statementFinished"; data: { index: number; outcome: StatementOutcome } }
  /** `received`: the result sets the statement sent before its error (a MySQL / MariaDB procedure that fails after a SELECT). */
  | { event: "statementFailed"; data: { index: number; error: AppError; received?: StatementOutcome } }
  | { event: "batchFinished"; data: { cancelled: boolean } };

// ---- File transfers: export and import (transfer/mod.rs) ----

/**
 * What a running transfer reports on its channel: `progress` at most every 200 ms, then
 * exactly one final event (`finished`, `failed` or `cancelled`). `bytes`: written (export)
 * or read (import); `totalBytes`: the file size when known (import); `line`: the file line
 * a failure is about (1 = the first line). A backup also sends `step` (what the job is doing,
 * e.g. "Compressing"; a new step may start its byte count again) and, at the end, `log` (the
 * dump tool's last stderr lines, password scrubbed); both are absent for an export or an import.
 */
export type TransferEvent =
  | { event: "progress"; data: { rows: number; bytes: number; totalBytes: number | null; step?: string } }
  | { event: "finished"; data: { rows: number; bytes: number; notes: string[]; log?: string[] } }
  | { event: "failed"; data: { rows: number; line: number | null; error: AppError; log?: string[] } }
  | { event: "cancelled"; data: { rows: number } };

/** A started transfer: its job id (for `transferCancel`) and the file, for display only. */
export interface TransferStart {
  jobId: string;
  fileName: string;
  path: string;
}

// ---- Database backup (backup/mod.rs; plan 2026-12-08-tablemax-backup-restore-01.md) ----

/** backup/mod.rs ToolKind: which dump program. */
export type DumpToolKind = "pgDump" | "mysqlDump" | "mariadbDump";
/** backup/mod.rs Flavor: a server's or a tool's family (a `mysqldump` may be MariaDB's). */
export type BackupFlavor = "postgres" | "mysql" | "mariadb";
/** backup/mod.rs ToolSource: an added folder, the PATH, or a known install place. */
export type DumpToolSource = "folder" | "path" | "known";

/** A usable dump tool. `id` is opaque: the only way to name a tool to the backend. `path`: display only. */
export interface DumpTool {
  id: string;
  kind: DumpToolKind;
  flavor: BackupFlavor;
  version: string;
  path: string;
  source: DumpToolSource;
}

/** The Backup Tools settings: added folders (removed by index) and every tool of the last scan. */
export interface BackupToolsState {
  /** The oldest pg_dump the backend uses (an older one is listed with the reason it is not). */
  pgDumpMinMajor: number;
  folders: string[];
  tools: DumpTool[];
}

export type BackupContent = "full" | "schemaOnly" | "dataOnly";
/** `custom`: pg_dump's archive (PostgreSQL); `plain`: SQL; `sqliteFile`: a SQLite copy. */
export type BackupFormat = "custom" | "plain" | "sqliteFile";

/** pg_dump options; all off by default. `clean` in `plain` only. */
export interface PgBackupOptions {
  noOwner: boolean;
  noPrivileges: boolean;
  create: boolean;
  clean: boolean;
}

/** mysqldump / mariadb-dump options; `routines` (with triggers) and `singleTransaction` on by default. */
export interface MySqlBackupOptions {
  routines: boolean;
  events: boolean;
  singleTransaction: boolean;
  /** MySQL servers only. */
  gtid: boolean;
  /** `--databases`; not with selected tables. */
  createDatabase: boolean;
}

/**
 * backup/mod.rs BackupRequest (`deny_unknown_fields`: never add a field here alone). No path:
 * the tool is `toolId` (null: the backend picks), the file comes from the save dialog.
 * `database` null: the workspace's current one; `tables` empty: all; `stamp`: local time
 * `YYYYMMDD-HHMMSS` for the proposed file name.
 */
export interface BackupRequest {
  database: string | null;
  tables: ObjectRef[];
  content: BackupContent;
  format: BackupFormat;
  gzip: boolean;
  toolId: string | null;
  pg: PgBackupOptions;
  mysql: MySqlBackupOptions;
  stamp: string;
}

/** No usable tool for the server: which one and from which version. */
export interface MissingTool {
  kind: DumpToolKind;
  minVersion: string;
  serverVersion: string;
}

/**
 * What a backup would do, built by the backend. `command` holds placeholders
 * (`<password file>`, `<output file>`), never a secret. SQLite: `flavor`, `tool` and `command`
 * are null. No tool: `missing`.
 */
export interface BackupPreview {
  serverVersion: string;
  flavor: BackupFlavor | null;
  tool: DumpTool | null;
  alternatives: DumpTool[];
  warnings: string[];
  command: string | null;
  fileName: string;
  missing: MissingTool | null;
}

/** transfer/formats.rs LineBreak: the line break after each CSV record. */
export type LineBreak = "crlf" | "lf";

/**
 * transfer/export.rs ExportSource: what an export reads. `columns`: the exported columns by
 * name, in the file's order; empty = every column, in definition order. `table`: every row
 * through the grid's filters and order; `page`: exactly the page the grid shows; `rows`: the
 * selected rows, read again by their row key (1,000 at most); `sqlResult`: a SQL tab's result.
 */
export type ExportSource =
  | {
      kind: "table";
      object: ObjectRef;
      columns: string[];
      filters: Filter[];
      combine: FilterCombine;
      sort: [string, SortDir] | null;
    }
  | { kind: "page"; request: PageRequest; columns: string[] }
  | { kind: "rows"; object: ObjectRef; columns: string[]; keys: RowKey[] }
  /**
   * The whole result of a statement a SQL tab ran, run again on the tab's session
   * (`sessionId`): `sql` as the tab wrote it (no automatic LIMIT), one the session's last run
   * ran, and a read (the backend refuses anything else); `columns` by position in the result.
   */
  | { kind: "sqlResult"; sessionId: string; sql: string; columns: number[] };

/**
 * transfer/export.rs ExportFormat. CSV: `delimiter` one character (`,` `;` tab `|`…),
 * `nullText` what NULL is written as (64 characters at most). SQL: `table` the table the
 * INSERTs name when not the exported one, `rowsPerStatement` 1–1000, `createTable` the
 * exported object's own DDL first (not with another `table`).
 */
export type ExportFormat =
  | { kind: "csv"; delimiter: string; header: boolean; nullText: string; lineBreak: LineBreak; bom: boolean }
  | { kind: "json" }
  | { kind: "sql"; table: ObjectRef | null; rowsPerStatement: number; dropTable: boolean; createTable: boolean };

/** transfer/export.rs ExportRequest (`exportStart`). No path: Rust opens the save dialog. */
export interface ExportRequest {
  source: ExportSource;
  format: ExportFormat;
}

/** transfer/csv_in.rs CsvEncoding: the text encoding of a CSV file. */
export type CsvEncoding = "utf8" | "windows1252";

/**
 * transfer/csv_in.rs CsvReadOptions: how a CSV file is read. `delimiter`: one ASCII
 * character other than the quote, a letter or a digit (tab accepted); `quote`: `"` or `'`;
 * `header`: the first record holds the column names.
 */
export interface CsvReadOptions {
  delimiter: string;
  quote: string;
  encoding: CsvEncoding;
  header: boolean;
}

/** transfer/csv_in.rs HeaderIssue: a header name a preview shows as `column_<n>`. */
export interface CsvHeaderIssue {
  field: number;
  kind: "empty" | "duplicate";
  name: string;
}

/**
 * transfer/csv_in.rs CsvPreview: the first records of a file, for display (fields cut to
 * 1,000 characters). `lines`: the file line each row starts on; `problem`: the first thing
 * an import would fail on; `truncated`: the preview stopped at its read budget.
 */
export interface CsvPreview {
  options: CsvReadOptions;
  headers: string[];
  rows: string[][];
  lines: number[];
  sizeBytes: number;
  headerIssues: CsvHeaderIssue[];
  problem: { line: number | null; message: string } | null;
  truncated: boolean;
  /**
   * The column type proposed for each field of a new table, in the workspace's dialect
   * (transfer/infer.rs, read from the first 1,000 records).
   */
  inferred: string[];
}

/**
 * transfer/import.rs CsvPick (`importCsvPick`): the picked file, behind an opaque id (its
 * path stays in the backend), with a first preview. `encodingCertain` is false when
 * Windows-1252 was assumed.
 */
export interface CsvPick {
  importId: string;
  fileName: string;
  encodingCertain: boolean;
  preview: CsvPreview;
}

/** transfer/ddl.rs NewColumn: a column of a table an import creates, its type as chosen (checked by the backend). */
export interface ImportNewColumn {
  name: string;
  typeSql: string;
}

/**
 * transfer/import.rs ImportTarget: where the rows go. `new`: a table the import creates
 * (its name must be free; the mapping names `columns`; `idColumn` adds an `id` primary key first).
 */
export type ImportTarget =
  | { kind: "existing"; object: ObjectRef }
  | { kind: "new"; object: ObjectRef; columns: ImportNewColumn[]; idColumn: boolean };

/** transfer/import.rs ColumnMapping: column `column` receives field `field` (0 = the first). */
export interface ColumnMapping {
  column: string;
  field: number;
}

/**
 * transfer/import.rs ImportRequest (`importCsvStart`, `importCsvSqlPreview`). `nullText`: a
 * field equal to it is NULL (64 characters at most; empty: an empty field is NULL).
 * Columns not in `mapping` get their default.
 */
export interface ImportRequest {
  options: CsvReadOptions;
  nullText: string;
  target: ImportTarget;
  mapping: ColumnMapping[];
}

// ---- Key-value family (driver/keyvalue.rs): Redis keys, values and console ----
// A key travels in an escaped form (driver/redis/key.rs): UTF-8 text as is, "\\" for a
// backslash, "\xHH" for a control byte or a byte that is not UTF-8. A logical database is
// the schema "db<n>"; an open key is ObjectRef { schema: "db3", name: <escaped key> }.

/** The keys of one logical database. */
export interface DbKeyspace {
  /** "db<n>". */
  schema: string;
  keys: number;
  /** Keys with a TTL. */
  expires: number;
}

/** One step of a key scan (SCAN, never KEYS). */
export interface KeyScan {
  /** "0" to start; the previous page's `cursor` to go on. */
  cursor: string;
  /** What the user typed; "" = every key. */
  search: string;
  /** A Redis type ("string", "hash"…) to keep only; null = every type. */
  kind: string | null;
}

export interface KeyEntry {
  /** Escaped form. */
  key: string;
  /** Redis type (TYPE). */
  kind: string;
  /** Time to live in milliseconds; null = no expiry. */
  ttlMs: number | null;
}

export interface KeyScanPage {
  keys: KeyEntry[];
  /** Where the next page starts; "0" = the scan is over. A string: it may exceed 2^53. */
  cursor: string;
}

/** The header of a key tab; a field the server refuses (ACL) or does not know is null. */
export interface KeyInfo {
  key: string;
  kind: string;
  ttlMs: number | null;
  /** Bytes of a string, elements of a collection. */
  length: number | null;
  encoding: string | null;
  memoryBytes: number | null;
}

/** One page of a collection value (hash, list, set, zset, stream). */
export interface ValueRequest {
  /** "" = the start; else the previous page's `next`. */
  from: string;
  count: number;
  /** Hash fields and set members only. */
  search: string;
}

export interface ValuePage {
  result: ResultSet;
  /** Where the next page starts; null = no more. */
  next: string | null;
  /** Elements of the whole value, when known. */
  total: number | null;
}

/** A string value: exact bytes in base64, cut at the asked maximum. */
export interface StringValue {
  /** Bytes of the whole value. */
  len: number;
  base64: string;
  truncated: boolean;
}

/** A console reply (RESP2), capped for the interface. */
export type RespReply =
  | { t: "nil" }
  | { t: "int"; v: number }
  /** An integer beyond ±(2^53 − 1), in decimal. */
  | { t: "bigInt"; v: string }
  | { t: "simple"; v: string }
  /** `text`: UTF-8, else the escaped form (`binary`); `len` = bytes of the whole value. */
  | { t: "bulk"; v: { text: string; len: number; binary: boolean; truncated: boolean } }
  | { t: "error"; v: string }
  /** `len` = elements of the whole reply. */
  | { t: "array"; v: { items: RespReply[]; len: number; truncated: boolean } };

/** What a console command may do (spec R11): its safe-mode guard. */
export type CommandClass = "read" | "write" | "admin" | "refused";

export interface CommandCheck {
  class: CommandClass;
  /** Why a refused command is never sent. */
  reason: string | null;
}

/** Streamed by consoleRun; `index` is the position in the list of lines sent. */
export type ConsoleEvent =
  | { event: "commandStarted"; data: { index: number } }
  /** `db`: the console's database after the command (SELECT moves it). */
  | { event: "commandFinished"; data: { index: number; reply: RespReply; elapsedMs: number; db: number } }
  | { event: "commandFailed"; data: { index: number; error: AppError } }
  | { event: "batchFinished"; data: { cancelled: boolean } };

// settings.rs (camelCase on the wire).
export type ThemeSetting = "system" | "light" | "dark";

export interface Settings {
  version: number;
  theme: ThemeSetting;
  /** "" = use the --font-mono token. */
  editorFontFamily: string;
  editorFontSize: number;
  pageSize: number;
  exactCountThreshold: number;
  autoLimitDefault: boolean;
  autoLimitValue: number;
  /** Action id to its combinations (one spec, or several separated by spaces, #156); empty = defaults. */
  keymap: Record<string, string>;
  /** Native zoom of the whole interface, 0.9–1.3 in steps of 0.05 (1 = 100 %). */
  interfaceScale: number;
  /** Font size of the data (grid, sidebar tree), 10–24. */
  dataFontSize: number;
  /** Native window decorations instead of the frameless window (applied at startup). */
  useSystemTitleBar: boolean;
  /** When to look for updates (updates.rs); a file without it reads "ask". */
  updateCheck: UpdateCheck;
}

// ---- Updates (updates.rs) ----

/**
 * settings.rs UpdateCheck. "ask" (default): no automatic check until the user answers the
 * question of the second launch; "auto": at most once a day; "off": never automatically.
 * A manual check works under every value.
 */
export type UpdateCheck = "ask" | "auto" | "off";

/** `updateStatus`: no request is made. `lastCheck`: ms since the Unix epoch. */
export interface UpdateStatus {
  policy: UpdateCheck;
  lastCheck: number | null;
  /** Ask "Check for updates automatically?" now (policy "ask", second launch or later). */
  askNow: boolean;
  currentVersion: string;
}

/**
 * What this install can do with an update: replace itself (`inPlace`), send the user to the
 * release page (`downloadPage`, a `.deb`), or nothing (`unsupported`, with the reason).
 */
export type InstallMode =
  | { kind: "inPlace" }
  | { kind: "downloadPage"; url: string }
  | { kind: "unsupported"; reason: string };

/** An update found by a check (`updateCheck`, event `update-available`). Notes: plain text. */
export interface UpdateInfo {
  version: string;
  currentVersion: string;
  /** RFC 3339, when the manifest gives one. */
  date: string | null;
  notes: string;
  install: InstallMode;
}

/** A download's events: `progress`, then exactly one of `ready`, `failed`, `cancelled`. */
export type UpdateEvent =
  | { event: "progress"; data: { downloaded: number; total: number | null } }
  | { event: "ready" }
  | { event: "failed"; data: { error: AppError } }
  | { event: "cancelled" };

// ---- Query history and saved queries (history.rs / saved_queries.rs) ----

export interface HistoryEntry {
  id: number;
  connectionId: string;
  sql: string;
  /** Milliseconds since the Unix epoch. */
  executedAt: number;
  elapsedMs: number | null;
  /** Rows returned, or rows touched by a write. */
  rows: number | null;
  error: string | null;
}

export interface SavedQuery {
  /** File name without the `.sql` extension. */
  name: string;
  /** Milliseconds since the Unix epoch. */
  modifiedAt: number;
  size: number;
}

// ---- Completion catalog and routines (driver/catalog.rs) ----

export interface CatalogColumn {
  name: string;
  typeName: string;
}

export interface CatalogTable {
  name: string;
  /** Same values as DbObject.kind. */
  kind: DbObject["kind"];
  /** In definition order. */
  columns: CatalogColumn[];
}

export interface Catalog {
  schema: string | null;
  /** Sorted by name. */
  tables: CatalogTable[];
}

export type RoutineKind = "function" | "procedure";

export interface DbRoutine {
  schema: string | null;
  name: string;
  kind: RoutineKind;
}

// ---- Schema graph for ER diagrams (driver/graph.rs) ----

export interface GraphColumn {
  name: string;
  typeName: string;
  nullable: boolean;
}

export interface GraphTable {
  name: string;
  /** In definition order. */
  columns: GraphColumn[];
  /** Empty when the table has none. */
  primaryKey: string[];
  /** Other unique keys: never the primary key again, never twice the same columns. */
  uniqueKeys: string[][];
}

/** A foreign key of `table` (a table of the graph). */
export interface GraphLink {
  name: string;
  table: string;
  columns: string[];
  /** null when the referenced table is in the graph's schema; else that other schema. */
  refSchema: string | null;
  /** May name a table absent from the graph (a dangling SQLite reference). */
  refTable: string;
  refColumns: string[];
  /** `NO ACTION`, `RESTRICT`, `CASCADE`, `SET NULL` or `SET DEFAULT`, as the server reports. */
  onUpdate: string;
  onDelete: string;
}

/** Something the read could not fully read (a table listed without its columns). */
export type GraphNote = { kind: "columnsUnreadable"; table: string; message: string };

export interface SchemaGraph {
  /** The schema read, resolved (`public`, the current database, `main`). */
  schema: string;
  /** Sorted by name. */
  tables: GraphTable[];
  /** Sorted by table, then name. */
  links: GraphLink[];
  notes: GraphNote[];
}

/** transfer/image.rs ImageFormat: the format of a diagram image (`diagramExportSave`). */
export type ImageFormat = "png" | "svg";

/**
 * transfer/image.rs SavedFile: the file `diagramExportSave` wrote, for display only: its
 * name (not the folder) and its size in bytes.
 */
export interface SavedFile {
  fileName: string;
  bytes: number;
}

// ---- Metrics boards (boards.rs) ----

export type WidgetKind = "value" | "table" | "bar" | "line";

/** What a line chart's x axis shows: a result column, or the time of each refresh. */
export type XAxis = "column" | "refreshTime";

/** Grid cells (12 columns, see `features/boards/limits.ts`). */
export interface WidgetLayout {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface WidgetOptions {
  labelColumn: string | null;
  valueColumns: string[];
  xAxis: XAxis;
}

export interface Widget {
  id: string;
  title: string;
  kind: WidgetKind;
  /** One read statement. */
  sql: string;
  /** Seconds between refreshes, one of `REFRESH_CHOICES`; null = Off. */
  refreshSecs: number | null;
  layout: WidgetLayout;
  options: WidgetOptions;
}

export interface Board {
  /** Empty for a board not saved yet. */
  id: string;
  connectionId: string;
  name: string;
  version: number;
  locked: boolean;
  widgets: Widget[];
  /** Milliseconds since the Unix epoch, set by the backend. */
  updatedAt: number;
}

export interface BoardSummary {
  id: string;
  name: string;
  widgetCount: number;
  updatedAt: number;
}

/** `changed`: the board was saved elsewhere since it was read; `v` is the saved version. */
export interface BoardSaveOutcome {
  t: "saved" | "changed";
  v: Board;
}

// ---- Users and privileges, read only (driver/accounts/mod.rs) ----

/** A PostgreSQL role (`host` null), a MySQL / MariaDB account `name@host`, or a MariaDB role (`host` null). */
export interface AccountRef {
  name: string;
  host: string | null;
}

/** `user`: can log in; `role`: cannot. */
export type AccountKind = "user" | "role";

/** A catalog the connection's account cannot read; the interface writes a note for each. */
export type Limitation =
  | "ownAccountOnly"
  | "rolesHidden"
  | "routinesHidden"
  | "globalPrivilegesHidden";

export type PrivilegeScope = "global" | "database" | "schema" | "table" | "column" | "routine" | "sequence";

/** Why a privilege applies besides a direct grant: the account owns the object, or PUBLIC has it. */
export type Via = "owner" | "public";

export interface AccountSummary {
  account: AccountRef;
  kind: AccountKind;
  /** Built-in account (`pg_*` roles, `mysql.sys`…), hidden by default. */
  system: boolean;
  locked: boolean;
}

export interface AccountList {
  /** Sorted by name, then host. */
  accounts: AccountSummary[];
  limitations: Limitation[];
}

/** A stable key (labels in `strings.users.attribute`); booleans are "true" / "false". */
export interface AccountAttribute {
  key: string;
  /** Null: not applicable or unlimited. */
  value: string | null;
}

export interface RoleGrant {
  role: AccountRef;
  /** Granted with the admin option. */
  admin: boolean;
}

export interface PrivilegeRow {
  scope: PrivilegeScope;
  /** Null for a global privilege; else "db", "schema", "schema.table", "db.table", "schema.func(args)". */
  object: string | null;
  column: string | null;
  privilege: string;
  grantable: boolean;
  /** Null for a direct grant. */
  via: Via | null;
}

export interface AccountDetail {
  account: AccountRef;
  kind: AccountKind;
  attributes: AccountAttribute[];
  /** Roles the account is a member of. */
  memberOf: RoleGrant[];
  /** Accounts that are members of this one (a role). */
  members: RoleGrant[];
  privileges: PrivilegeRow[];
  /** More than 5,000 privilege rows: only the first ones are kept. */
  truncated: boolean;
  /** PostgreSQL: the database whose objects were read. */
  database: string | null;
  limitations: Limitation[];
}

// ---- Window (commands.rs) ----

/** The edge or corner a frameless window is resized from (`window_start_resize`). */
export const RESIZE_DIRECTIONS = [
  "North",
  "South",
  "East",
  "West",
  "NorthEast",
  "NorthWest",
  "SouthEast",
  "SouthWest",
] as const;

export type ResizeDirection = (typeof RESIZE_DIRECTIONS)[number];

// driver/processes.rs (camelCase on the wire): the Process List.

/** One server process (a session or a background worker). */
export interface ProcessInfo {
  /** PostgreSQL pid, MySQL / MariaDB thread id (at most 2^53 − 1). */
  id: number;
  /**
   * PostgreSQL: when the session started (µs since the epoch), the identity a kill checks;
   * null when the account may not read it (that process cannot be killed). Always null on
   * MySQL / MariaDB, which give no start time.
   */
  started: number | null;
  user: string | null;
  /** `address:port` of the client; null for a local socket or a background process. */
  host: string | null;
  database: string | null;
  /** PostgreSQL `application_name`; null on MySQL / MariaDB. */
  application: string | null;
  /** PostgreSQL `state`, MySQL / MariaDB `Command`. */
  state: string | null;
  /** PostgreSQL `wait_event_type: wait_event`, MySQL / MariaDB `State`. */
  wait: string | null;
  /** Time in the current state. */
  seconds: number | null;
  /** Age of the open transaction (PostgreSQL only). */
  transactionSeconds: number | null;
  /** The statement text, cut like a cell. */
  query: string | null;
  idle: boolean;
  /** A statement is executing now (what Kill Query can stop); false when idle in a transaction. */
  running: boolean;
  /** Not a client session (PostgreSQL background worker, MySQL system thread). */
  background: boolean;
}

export interface ProcessList {
  /** Without the list's own session. */
  processes: ProcessInfo[];
  /** Capped at 10 000 processes. */
  truncated: boolean;
}

/** Stop the running statement (the session stays) or the whole connection. */
export type KillAction = "query" | "connection";

/** One process to kill, as the list showed it: its id and its start (`ProcessInfo.started`). */
export interface KillTarget {
  id: number;
  started: number | null;
}

/** The statement a kill would send for one target, for the confirmation (`processesKillSql`). */
export interface KillStatement {
  id: number;
  sql: string;
  /** Not a client session (replication, autovacuum, the event scheduler…): worth a warning. */
  background: boolean;
}

/**
 * What came of one kill. `notSent`: nothing left for it (the list's own session, not in the
 * last list read on this session, or the run stopped before it); `lost`: in flight when the
 * session was cancelled or lost, it may have reached the server.
 */
export type KillOutcomeKind = "killed" | "notFound" | "notPermitted" | "notAClient" | "lost" | "notSent" | "failed";

/** One kill: the exact statement sent and what came of it (`error` null exactly when killed). */
export interface KillOutcome {
  id: number;
  sql: string;
  kind: KillOutcomeKind;
  error: string | null;
}
