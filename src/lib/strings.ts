import macosMenu from "./macos-menu.json";
import nativeDialogs from "./native-dialogs.json";

/** A capped result set's note, after its row count (" (truncated to first 10,000)"). */
const truncatedNote = (rows: number, truncated: boolean) =>
  truncated ? ` (truncated to first ${rows.toLocaleString("en-US")})` : "";

/** A set of a several-set statement cut by the statement's row limit (#36). */
const cutNote = (cutAt: number | null) =>
  cutAt === null ? "" : ` (cut: ${cutAt.toLocaleString("en-US")} rows at most per statement)`;

/** Longest table name a question prints; the rest is cut (a name is data, of any length). */
/** How to install the dump tools: the backup window and Settings → Backup Tools show the same lines. */
const dumpToolInstall = {
  label: "How to install the dump tools",
  lines: [
    { system: "Debian / Ubuntu", how: "sudo apt install postgresql-client, default-mysql-client or mariadb-client" },
    { system: "Fedora", how: "sudo dnf install postgresql, community-mysql or mariadb" },
    { system: "macOS (Homebrew)", how: "brew install libpq, mysql-client or mariadb (keg-only: add its bin folder)" },
    { system: "Windows", how: "the official PostgreSQL, MySQL or MariaDB installer, then add its bin folder" },
  ],
};

const NAME_MAX = 60;
/** Direction controls, which a name must not smuggle into a sentence (they reorder what follows). */
const BIDI_CONTROLS = /[\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069]/g;

/**
 * A table name (data) as a question prints it: direction controls removed, cut to NAME_MAX
 * characters, and isolated (FSI...PDI) when it holds non-ASCII text so that right-to-left letters
 * cannot reorder the sentence around them. Plain ASCII names are printed as they are.
 */
export function questionName(name: string): string {
  const clean = [...name.slice(0, NAME_MAX * 4).replace(BIDI_CONTROLS, "")];
  const text = clean.length > NAME_MAX ? `${clean.slice(0, NAME_MAX - 1).join("")}…` : clean.join("");
  return /[^\x20-\x7e]/.test(text) ? `\u2068${text}\u2069` : text;
}

/** Longest server message a prompt shows (#597): the server's text is data, of any length. */
const SERVER_TEXT_MAX = 300;

/** Control characters (C0 and C1, except tab and line feed) that data must not carry into a panel or prompt. */
// eslint-disable-next-line no-control-regex
const CONTROL_CHARS = /[\u0000-\u0008\u000B-\u001F\u007F-\u009F]/g;

/**
 * Text that is data, as a panel or prompt shows it: direction and control characters removed, then cut
 * to `max` code points (never inside a surrogate pair), the last one being "…" when it was cut.
 */
export function boundedData(text: string, max: number): string {
  const clean = [...text.slice(0, max * 4).replace(BIDI_CONTROLS, "").replace(CONTROL_CHARS, "")];
  return clean.length > max ? `${clean.slice(0, max - 1).join("")}…` : clean.join("");
}

/** A server's message as a prompt shows it: direction controls removed, cut to SERVER_TEXT_MAX. */
export function serverText(text: string): string {
  return boundedData(text, SERVER_TEXT_MAX);
}

/** The first tables of a close question, then how many more (names are data: no markup). */
function windowCloseTables(tables: readonly string[]): string {
  const shown = [...new Set(tables)];
  const head = shown.slice(0, 3).map(questionName).join(", ");
  return shown.length > 3 ? `${head} and ${shown.length - 3} more` : head;
}

/** The connections a repair notice names (#483): the first five, cut and isolated as data, then how many more. */
function repairNames(names: readonly string[]): string {
  const head = names.slice(0, 5).map(questionName).join(", ");
  return names.length > 5 ? `${head} and ${names.length - 5} more` : head;
}
/** Rebuilt connections as the repair notice names them: name (now host), both data, bounded like `repairNames`. */
function rebuiltNames(items: readonly { name: string; host: string }[]): string {
  const head = items
    .slice(0, 5)
    .map((c) => `${questionName(c.name)} (now host ${questionName(c.host)})`)
    .join(", ");
  return items.length > 5 ? `${head} and ${items.length - 5} more` : head;
}
/** A raw "@" after a URL's host: what is left of a password cut short by a raw "/", "?" or "#" (#483). */
const RAW_AT =
  "This URL has an @ after its host: a password holding @, /, ? or # must be percent-encoded (%40, %2F, %3F, %23), and so must an @ in the database";

export const strings = {
  appName: "TableMax",
  tagline: "A free, fast database client",
  connections: {
    title: "Connections",
    searchLabel: "Search connections",
    empty: "No connections yet",
    noMatch: "No matching connection",
    new: "New connection",
    connect: "Connect",
    connecting: "Connecting…",
    loadFailed: "Could not load connections",
    ungrouped: "Ungrouped",
    groupToggle: (name: string) => `Toggle group ${name}`,
    searchPlaceholder: "Search for connection…",
    /** Between the parts of a row's subtitle: `tag : host:port : database`. */
    subtitleSeparator: " : ",
    /** After the first hosts of a replica set in a subtitle or popover: `a:1, b:2 +3`. */
    moreHosts: (n: number) => `+${n}`,
    edit: "Edit…",
    menuLabel: "Connection actions",
    welcomeLabel: "Welcome",
    version: (v: string) => `Version ${v}`,
    create: "Create connection…",
    importConnections: "Import connections…",
    importHint: "Import connections from a TablePlus export",
    openSqlite: "Open SQLite file…",
    openSqliteHint: "Pick a SQLite database file: a new connection on it, ready to connect",
    back: "Back to the connections",
    discardTitle: "Discard changes to this connection?",
    discardMessage: (name: string) =>
      name ? `Your changes to ${name} are not saved.` : "This new connection is not saved.",
    discardOk: "Discard",
    discardCancel: "Cancel",
    deleteTitle: (name: string) => `Delete ${name}?`,
    deleteMessage:
      "The connection and its passwords stored in the system keyring are removed. This cannot be undone.",
    deleteOk: "Delete",
    deleteCancel: "Cancel",
  },
  url: {
    invalid: "Not a valid connection URL",
    verifyCaMysql: "verify-ca is not supported for MySQL; using verify-full",
    unknownParam: (name: string) => `unknown parameter "${name}"`,
    /** Without the value: a password pasted there would be repeated (review of #586). */
    invalidSslMode: "sslmode was ignored: it is disable, prefer, require, verify-ca or verify-full",
    invalidSshAuth: "ssh-auth was ignored: it is password, key or agent",
    sslAllowUnsupported: 'sslmode "allow" is not supported; the default mode is used',
    /** A URL without sslmode whose host is remote: the mode it gets (verify-full, #567, #588). */
    sslModeDefault: (mode: string) => `SSL mode: ${mode}; the URL names none`,
    sshAuthWithoutSsh: "ssh-auth was ignored: the URL has no ssh parameter",
    sshPasswordIgnored: "ssh password in the URL was ignored",
    mongoTlsConflict: (option: string) => `tls=false conflicts with ${option}`,
    mongoRefused: (names: string[]) => `MongoDB options not supported: ${names.join(", ")}`,
    /** Redis URLs (redisUrl.ts, #297). None of these messages repeats a part of the URL. */
    redisDatabase: "The database of a Redis URL is its index: a whole number from 0, as in redis://host:6379/2",
    redisTlsConflict: "rediss:// means TLS: it cannot go with sslmode=disable (redis:// is the URL without TLS)",
    redisNoPrefer:
      "Redis has no opportunistic TLS (it would fall back to clear text): sslmode is disable, require, verify-ca or verify-full",
    redisInsecureIgnored: "#insecure was ignored: it only applies to rediss://",
    redisInsecureOverruled: "#insecure was ignored: sslmode says how the certificate is checked",
    redisFragmentIgnored: "the part after # was ignored",
    unixRefused: "Unix sockets are not supported yet: give a host and a port",
    /** #483: none of these repeats a part of the URL; a parameter is named, never its value. */
    rawAt: RAW_AT,
    secretParamDropped: (name: string) =>
      `parameter "${name}" holds a secret: it was not kept (a password goes in the Password field, kept in the system keyring)`,
    misplacedSecret:
      "This URL has a password parameter in its host, user or database: give the password after the user name (user:password@host), percent-encoded",
    /** After a URL pasted or dropped in Host: what its parser warned about (the dialog lists them itself). */
    pastedWarnings: (warnings: string[]) => `Imported with warnings: ${warnings.join("; ")}`,
    dialogTitle: "Import from URL",
    label: "Connection URL",
    placeholder: "postgresql://user@host:5432/database",
    show: "Show URL",
    passwordNote: "The password in this URL will be pre-filled and is only saved when you save the connection.",
    /** After an import whose URL had a password while the storage was not the keyring. */
    passwordToKeyring: "The password from the URL is in the Password field: storage set to the keyring.",
    warningsTitle: "Warnings",
    open: "Import",
    cancel: "Cancel",
  },
  /**
   * The one-time notice of the start-up repair of saved connections that held a password in
   * their settings (#483). Names only, never a value; kept in its own block.
   */
  secretRepair: {
    repaired: (names: string[]) =>
      `A password stored in clear text in the settings of ${repairNames(names)} was moved to the system keyring or removed. Change it on the server: copies of the settings file made before may still hold it.`,
    check: (names: string[]) =>
      `Check ${repairNames(names)}: the settings may hold part of a password, left in a field by a connection URL imported with an earlier version (a connection that may have pointed elsewhere now asks for its password).`,
    rebuilt: (items: { name: string; host: string }[]) =>
      `The host, user and database of ${rebuiltNames(items)} were rebuilt from a connection URL imported with an earlier version. Check them in the connection's form and save it: until then it does not connect.`,
    dismiss: "Dismiss",
  },
  /**
   * The notice of a data folder that could not be written at start (#593,
   * `store::DataFolderNotice`): the app runs, nothing is saved this session. The backend
   * answers it as long as the app runs; Dismiss hides it for this window only.
   */
  dataFolder: {
    readOnly: (folder: string) =>
      `TableMax cannot write to its data file, app.db in ${folder}: the file or its folder is not writable. Your saved connections can be used, but nothing you change will be saved until that is fixed and TableMax is restarted.`,
    diskFull: (folder: string) =>
      `The disk that holds TableMax's data folder (${folder}) is full. Your saved connections can be used, but nothing you change will be saved until space is freed and TableMax is restarted.`,
    locked: (folder: string) =>
      `TableMax's data file, app.db in ${folder}, is in use by another program. Nothing you change will be saved, and your saved connections may be missing from the list. Once the other program has let go of the file, restart TableMax and your connections are back.`,
    unreadable: (folder: string) =>
      `TableMax could not read its data file, app.db in ${folder}. It did not change your saved connections: they are not shown for now, and come back if the file can be read again and TableMax is restarted. Nothing you change will be saved until then.`,
    damaged: (folder: string) =>
      `TableMax's data file, app.db in ${folder}, is damaged. TableMax did not change it and does not read it: your saved connections are not shown, and nothing you change will be saved. TableMax keeps no backup of this file: if you have a copy (from your own backups), put it back in that folder and restart TableMax. Otherwise move app.db out of the folder and restart to start again with an empty list.`,
    dismiss: "Dismiss",
  },
  import: {
    title: "Import TablePlus export",
    password: "Export password",
    passwordHint: "The password chosen when the connections were exported.",
    chooseFile: "Choose file…",
    chooseAnother: "Choose another file…",
    retry: "Try again",
    reading: "Reading…",
    listLabel: "Connections to import",
    pillPassword: "password",
    pillSsh: "SSH",
    duplicateOf: (name: string) => `duplicate of ${name}`,
    viaSsh: (host: string) => `via ${host}`,
    warningsTitle: "Warnings",
    warning: (entry: string, message: string) => `${entry}: ${message}`,
    submit: (n: number) => `Import ${n} ${n === 1 ? "connection" : "connections"}`,
    importing: "Importing…",
    stillSaving: "Still saving… waiting for the system keyring? You can close this window; the import keeps going.",
    done: (n: number) => `Imported ${n} ${n === 1 ? "connection" : "connections"}`,
    cancel: "Cancel",
    close: "Close",
  },
  form: {
    newTitle: "New connection",
    editTitle: "Edit connection",
    name: "Name",
    color: "Color",
    env: "Tag",
    driver: "Driver",
    host: "Host",
    port: "Port",
    user: "User",
    password: "Password",
    passwordStored: "Stored in keyring",
    passwordMode: "Password storage",
    database: "Database",
    sqlitePath: "Database file",
    test: "Test",
    testing: "Testing…",
    /** Ends a running Test (#597): its answer is dropped. */
    cancelTest: "Cancel",
    /** Ends a running Connect (#608): the attempt stops, nothing is left open. */
    cancelConnect: "Cancel",
    save: "Save",
    saving: "Saving…",
    connecting: "Connecting…",
    delete: "Delete",
    connect: "Connect",
    testOk: (version: string) => `Connected — server ${version}`,
    passwordRequired: "Re-enter the password to apply this change",
    /** Under the password prompt when the SSL settings accept more servers than the saved ones (#597). */
    passwordWeakerTls:
      "The saved password is only sent with SSL settings at least as strict as when it was saved: enter it to use these settings",
    sshPasswordRequired: "Re-enter the SSH password to apply this change",
    sshPassphraseRequired: "Re-enter the key passphrase to apply this change",
    nameRequired: "A name is required",
    group: "Group",
    groupPlaceholder: "No group",
    copyUrl: "Copy URL",
    urlCopied: "URL copied (without the password)",
    urlCopyFailed: "Could not copy the URL",
    colorLabel: (n: number) => `Color ${n}`,
    importUrl: "Import from URL…",
    /** Under Host when it holds more than a server (a URL, user@host, a path, a space). Fixed text. */
    hostOnly:
      "Host takes a server name or IP address only: no user, password, path or space. To use a connection URL, choose Import from URL…",
  },
  env: { local: "local", dev: "dev", staging: "staging", prod: "prod" },
  safety: {
    sectionLabel: "Safe mode",
    modeOff: "Off",
    modeConfirmWrites: "Confirm writes",
    modeConfirmAll: "Confirm all queries",
    /** The choice on a document connection (MongoDB): shown, disabled, with its reason. */
    modeConfirmAllNotApplicable: "Confirm all queries (does not apply)",
    confirmAllNotApplicable: "Does not apply to MongoDB: this connection is read only.",
    defaultOption: (effective: string) => `Default (by tag): ${effective}`,
    bannerMode: (mode: string) => `Safe mode: ${mode}`,
    bannerModeOff: "off",
    bannerModeConfirmWrites: "confirm writes",
    bannerModeConfirmAll: "confirm all queries",
    dialogTitle: "Confirm before running",
    dialogIntro: (connection: string, tag: string) =>
      `Connection ${connection} · ${tag}. Statements marked below need your confirmation; nothing has run yet.`,
    needsConfirmation: "Needs confirmation",
    statementLabel: (n: number) => `Statement ${n}`,
    confirmRun: "Run",
    confirmCancel: "Cancel",
    /** A hidden or text-reordering character of a statement, drawn as a marked escape. */
    hiddenChar: (codePoint: string) => `hidden character ${codePoint}`,
    hiddenCharsShown:
      "These statements hold hidden or text-reordering characters: each is shown as a marked escape, in a dashed box. What runs holds the characters themselves.",
  },
  windowTitle: { separator: " — " },
  driver: {
    postgres: "PostgreSQL",
    mySql: "MySQL",
    mariaDb: "MariaDB",
    sqlite: "SQLite",
    sqlServer: "SQL Server",
    clickHouse: "ClickHouse",
    mongoDb: "MongoDB",
    redis: "Redis",
  },
  passwordMode: {
    keyring: "Keyring",
    ask: "Ask each time",
    none: "No password",
  },
  secretPrompt: {
    ok: "Connect",
    /** The OK button of a prompt that Save asks (#597): nothing connects. */
    okSave: "Save",
    cancel: "Cancel",
    /** The password prompt's choice for an account that has none (#608). */
    noPassword: "No password",
    noPasswordTip: "This account has no password: Password storage becomes None, and TableMax stops asking",
    password: {
      title: "Password required",
      label: "Password",
      body: (name: string) => `Enter the database password for “${name}”.`,
      retry: "The password was not accepted",
    },
    sshPassword: {
      title: "SSH password required",
      label: "SSH password",
      body: (name: string) => `Enter the SSH password for “${name}”.`,
      retry: "The SSH password was not accepted",
    },
    sshPassphrase: {
      title: "Key passphrase required",
      label: "Passphrase",
      body: (name: string) => `The SSH key of “${name}” is encrypted: enter its passphrase.`,
      retry: "Wrong passphrase — try again",
    },
  },
  ssl: {
    mode: "SSL mode",
    modes: {
      disable: "Disable",
      prefer: "Prefer",
      require: "Require (no verification)",
      verifyCa: "Verify CA",
      verifyFull: "Verify CA and host name",
    },
    caFile: "CA certificate",
    /** The SSL mode line's buttons for the CA, client certificate and client key files. */
    caShort: "CA…",
    certShort: "Cert…",
    keyShort: "Key…",
    caPlaceholder: "System certificates",
    certFile: "Client certificate",
    keyFile: "Client key",
    noFile: "None",
    browse: "Browse…",
    browseFor: (what: string) => `Browse for ${what}`,
    clear: "Clear",
    clearFor: (what: string) => `Clear ${what}`,
    cleartextWarning:
      "Traffic to this host may be unencrypted and its certificate is not checked: use a verify mode or an SSH tunnel.",
    unverifiedWarning:
      "The certificate of this host is not verified: traffic is encrypted, but anyone on the network path could pose as the server. Use a verify mode or an SSH tunnel.",
  },
  /**
   * The question after a connection refused for its TLS (#588): a certificate that failed
   * verification (`certificateUntrusted`), or a server without TLS (`tlsUnavailable`). The
   * backend's message says why; nothing here repeats a host name.
   */
  tls: {
    certificateTitle: "Cannot verify the server's certificate",
    certificateExplain:
      "TableMax cannot confirm this is the real server. A server using its own (self-signed) certificate causes this; so does someone on the network posing as the server. Provide the server's CA certificate if you have it.",
    provideCa: "Provide the CA certificate",
    /** Sets the connection's SSL mode to Require, saves it and connects again. */
    connectUnverified: "Send my password to an unverified server (Require)",
    /** What Require gives up, said above its button. */
    unverifiedConsequence: "Without verification, whoever answers receives your password and every query and result.",
    unavailableTitle: "Encryption refused",
    unavailableExplain:
      "This connection requires encryption. Anyone on the network path can cause this answer. Continue only for a server you know has no TLS, on a network you trust.",
    /** The other way to protect the connection, said under the explanation. */
    sshHint: "An SSH tunnel (Over SSH) can encrypt the connection up to the SSH server instead.",
    /** Sets the connection's SSL mode to Disable, saves it and connects again. */
    connectUnencrypted: "Send my password unencrypted (Disable)",
    /** What Disable gives up, said above its button. */
    cleartextConsequence:
      "Without encryption, your password, queries and results can be read and changed by anyone on the network path.",
    cancel: "Cancel",
  },
  /** SQL Server (plan 2026-12-08 SQL Server step 1): each task adds keys to its own part only. */
  sqlServer: {
    // Task 3
    url: { verifyCa: "verify-ca is not supported for SQL Server; using verify-full" },
    // Task 6
    editor: {
      goCountTooLarge: "A GO count must be between 1 and 1000. Nothing was run.",
      tooManyBatches: "The GO counts add up to more than 100,000 batch runs. Nothing was run.",
      batchesTooLarge: "The GO counts repeat more than 16 million characters of SQL. Nothing was run.",
      autoTopHint: (rows: number) => `Run adds TOP (${rows}) to a batch that is one SELECT without TOP or OFFSET`,
    },
    // Task 7
    form: {
      /** Placeholder of Database: what an empty one means. */
      databasePlaceholder: "The login's default database",
      /** Under Host when it names an instance (`server\INSTANCE`). Fixed text: nothing of what was typed. */
      namedInstance:
        "Named instances (server\\INSTANCE) are not supported yet: enter the server alone as Host and the instance's port as Port.",
      /** Under Host for `tcp:server`, `np:…`, `lpc:…`, `admin:…`. */
      protocolPrefix: "Protocol prefixes (tcp:, np:, lpc:, admin:) are not supported: enter the server name alone.",
      /** Under Host for `(local)`, `(localdb)…` and `.`. */
      localAlias: "(local), (localdb) and . are not supported: enter localhost or the server's name.",
      /** Under Host for a comma that is not followed by a port (`server,1433` becomes Host and Port). */
      commaPort: "After a comma, Host takes a port from 1 to 65535 (server,1433): or enter the port in Port.",
    },
  },
  /** The MongoDB lines of the connection form (#70). */
  mongo: {
    uri: "URI",
    uriPlaceholder: "mongodb://host:27017/database",
    /** Under the URI while a password typed there waits for its "@" (#651): it is shown as dots. */
    passwordHidden: "The password is hidden: undo, redo, drag and drop and typing \"•\" do nothing here, and after its \"@\" it moves to the Password field.",
    ignored: (names: string[]) => `Not kept (unsupported here): ${names.join(", ")}`,
    otherHosts: "Other hosts",
    otherHostsPlaceholder: "host:27017, host:27017",
    srv: "SRV record",
    /** Tooltip of the SRV box. */
    srvHint: "mongodb+srv://: the host is a DNS name that lists the servers (TLS on by default)",
    authSource: "Auth database",
    /** Placeholders of Auth database: what is used when it is empty. */
    defaultAuthSource: "admin",
    externalAuthSource: "$external",
    passwordToKeyring: "The password from the URI is in the Password field: storage set to the keyring.",
    mechanism: "Mechanism",
    mechanisms: {
      default: "Default",
      scramSha1: "SCRAM-SHA-1",
      scramSha256: "SCRAM-SHA-256",
      plain: "LDAP (PLAIN)",
    },
    replicaSet: "Replica set",
    replicaSetPlaceholder: "None: one server, or discovered",
    options: "Options",
    addOption: "Add option",
    optionName: (n: number) => `Option ${n}`,
    optionValue: (n: number) => `Value of option ${n}`,
    removeOption: (name: string) => `Remove ${name}`,
    /** LDAP (PLAIN) sends the password as is: shown for every mode that does not verify the certificate and host name (#760). */
    ldapUnverified:
      "The server is not verified: LDAP sends the password as is, so it can be read by someone between this computer and the server. Use Verify-full (with a CA certificate if the server uses a private one).",
    /** The same, through an SSH tunnel, where Verify-full is not available. */
    ldapUnverifiedSsh:
      "The server is not verified: LDAP sends the password as is. The SSH tunnel protects it only up to the SSH server; past it, someone between the SSH server and MongoDB can read it. Connect directly with Verify-full if you can.",
    sshLimits:
      "Through an SSH tunnel: one host only (no SRV record, other hosts or replica set) and TLS Disable or Require; the tunnel already encrypts the way to the SSH server.",
    sshUnavailable:
      "An SSH tunnel leads to one host: it cannot be used with an SRV record, other hosts or a replica set.",
  },
  /** The Redis lines of the connection form (#297). */
  redisForm: {
    /** Placeholders: what is used when the field is empty. */
    userPlaceholder: "default",
    databasePlaceholder: "0",
    databaseInvalid: "The database is its index: a whole number from 0 (0, 1, 2…)",
    separator: "Key separator",
    separatorPlaceholder: "None",
    /** Tooltip of the key separator. */
    separatorHint: "Splits key names into the sidebar's folders (user:42 is 42 in user); empty: a flat list",
    separatorBackslash: "The key separator cannot contain a backslash",
    separatorTooLong: "The key separator is 8 characters at most",
  },
  /**
   * The ClickHouse lines of the connection form and its `clickhouse://` URLs (plan
   * 2026-12-08 ClickHouse step 1, Task 12). Fixed texts: none repeats a part of a URL.
   */
  clickHouseForm: {
    /** Placeholders: what is used when the field is empty. */
    userPlaceholder: "default",
    databasePlaceholder: "The user's default database",
    /** Under Port for 9000 / 9440, the native protocol's ports (spec §4). */
    nativePort: "TableMax uses the HTTP interface (8123, or 8443 with TLS)",
    /** After the clear-text warning: what HTTP without TLS sends in clear. */
    passwordInClear: "ClickHouse sends the password in a request header: without TLS it crosses the network in clear text.",
    /** A saved ClickHouse connection opened while the experimental flag is off. */
    flagOff:
      "ClickHouse support is experimental and switched off: start TableMax with TABLEMAX_EXPERIMENTAL=clickhouse to test, save or open this connection.",
    urlPrefer: "ClickHouse has no sslmode prefer (HTTP and HTTPS are separate ports): it was read as disable",
    urlEncoding: "This URL has a malformed %-escape in its user, password, database or parameters",
    urlControl: "A ClickHouse user name, password or database cannot contain control characters (such as %00 or a line break)",
    urlPort: "The port of this URL must be a number from 1 to 65535",
    urlFragmentIgnored: "the part after # was ignored",
    /** A raw "@" after the host: what is left of a password cut short by a raw "/", "?" or "#". */
    urlRawAt: RAW_AT,
    /** A URL whose port is the other TLS mode's default: the request would fail, said before. */
    urlHttpsPortWithoutTls: "Port 8443 is ClickHouse's HTTPS port, but TLS is off for this URL: check the SSL mode, or use 8123",
    urlHttpPortWithTls: "Port 8123 is ClickHouse's HTTP port, but TLS is on for this URL: check the SSL mode, or use 8443",
  },
  ssh: {
    enable: "Over SSH",
    /** The Over SSH box. */
    box: "SSH tunnel settings",
    /** Visible label of the authentication line (its field is named by `auth`). */
    authShort: "Auth",
    /** Visible label of the key file line (its field is named by `keyFile`). */
    keyFileShort: "Key file",
    host: "SSH host",
    hostPlaceholder: "alias or host name",
    port: "SSH port",
    defaultPort: "22",
    user: "SSH user",
    fromConfig: "from ~/.ssh/config",
    auth: "SSH authentication",
    authModes: { password: "Password", key: "Private key", agent: "SSH agent" },
    keyFile: "Private key file",
    keyFilePlaceholder: "IdentityFile or ~/.ssh/id_*",
    password: "SSH password",
    passphrase: "Passphrase",
    secretMode: "Secret storage",
    noPassphrase: "No passphrase",
    unknownHostTitle: "Unknown SSH host",
    unknownHostExplain:
      "TableMax has no record of this server's key. Compare this fingerprint with the one given by the server administrator (ssh-keygen -lf) before trusting it.",
    fingerprint: "Fingerprint",
    trust: "Trust and connect",
    cancel: "Cancel",
    hostKeyChanged: (fingerprint: string, host?: string, offending?: string) =>
      `The SSH host key${host ? ` of ${host}` : ""} has changed: the server sent ${fingerprint}, which differs from the key in known_hosts${offending ? ` (offending key at ${offending})` : ""}. The server may have been reinstalled, or someone may be intercepting the connection. Check the fingerprint with the server administrator before editing known_hosts.`,
  },
  workspace: {
    openFailed: "Could not open the workspace",
    noTabs: "No open tabs",
    noTabsHint: (shortcut: string) => `Pick a table in the sidebar or press ${shortcut} for a new query`,
    tabsLabel: "Open tabs",
    tabContentLabel: "Tab content",
    /** A tab's content failed to render (TabErrorBoundary): the panel shown in its place. */
    tabFailed: "This tab could not be shown.",
    tabFailedHint: "The rest of TableMax still works. Close this tab, then open it again.",
    tabFailedClose: "Close tab",
    tabFailedUnknown: "Unknown error",
    /** The console line logged with the error (not shown in the window). */
    tabFailedLog: "TableMax: a tab's content failed to render",
    closeTab: (title: string) => `Close ${title}`,
    queryTitle: (n: number) => `Query ${n}`,
    tabList: "Search tabs",
    tabListFilter: "Filter tabs",
    tabListLabel: "All tabs",
    tabListEmpty: "No matching tab",
    tabSwitcherLabel: "Recent tabs",
    tabKind: {
      table: "Table",
      query: "Query",
      board: "Board",
      // ER diagrams, Task 8
      diagram: "Diagram",
    },
    switchDatabasePending: (n: number) =>
      `Commit or discard the ${n} pending change${n === 1 ? "" : "s"} first: switching the database closes the table tabs`,
    // #40: a second switch while one runs; the schemas of the new database failed.
    switchDatabaseRunning: "A database switch is already running",
    // #725: a table tab while its workspace switches database, and one left open on the old one.
    switchingDatabaseTab: "The workspace is switching database: edits wait until it ends.",
    tabOnOtherDatabase: (database: string | null) =>
      `This tab was opened on ${database === null ? "another database" : `database ${database}`}, not the one the workspace shows now: nothing can be edited or committed here. Close the tab.`,
    // #768: the saved connection was edited to reach another server since a table tab was opened.
    tabOnOtherServer:
      "This tab was opened while the connection reached another server (its settings were edited since): nothing can be edited or committed here. Discard its changes or close the tab.",
    otherServer: (kept: number) =>
      kept === 0
        ? "The connection now reaches another server: its table tabs were closed."
        : `The connection now reaches another server: its table tabs were closed, except ${kept === 1 ? "1 tab" : `${kept} tabs`} with pending changes, kept but locked. Discard their changes or close them.`,
    schemasFailedAfterSwitch: (database: string, message: string) =>
      `Switched to database ${database}, but its schemas could not be listed: ${message}`,
    // Plan 4 review fixes: a query tab keeps the database of its session.
    tabDatabase: (database: string) => `Runs on database ${database}`,
    dismissNotice: "Dismiss",
    // #796: names the workspace notice's status region, next to the tabs' own.
    noticeLabel: "Workspace notice",
    // #123: Reconnect on a connected workspace.
    reconnectBusy: "Finish the commit or the cell edit in progress, then reconnect",
    reconnectTitle: "Reconnect?",
    /**
     * Before a live reconnect closes the SQL sessions of `sessions` SQL tabs, `running` of
     * them running a query: what is lost with them.
     */
    reconnectMessage: (name: string, running: number, sessions: number) =>
      `${
        running === 0
          ? ""
          : running === 1
            ? "A query is running: reconnecting cancels it. "
            : `${running} queries are running: reconnecting cancels them. `
      }Reconnecting ${name} closes the session${sessions === 1 ? "" : "s"} of ${
        sessions === 1 ? "1 SQL tab" : `${sessions} SQL tabs`
      }: an uncommitted transaction is rolled back, and temporary tables and session settings (search path, variables, USE) are lost.`,
    reconnectOk: "Reconnect",
    reconnectCancel: "Cancel",
    // #371: a new SQL tab (or console) asked for on a disconnected workspace.
    connectForTabTitle: "Connect?",
    connectForTabMessage: (name: string) =>
      `${name} is not connected. A new query tab needs its connection: connect now, and the tab opens once connected.`,
    /** The same offer for a Run (History "Run in new tab", a saved query's Run): it runs too. */
    connectForTabRunMessage: (name: string) =>
      `${name} is not connected. Connect now, and the query opens in a new tab and runs once connected.`,
    connectForTabOk: "Connect",
    connectForTabCancel: "Cancel",
    /** #44: the filter mark beside a filtered table tab's title (its tooltip and name). */
    tabFiltered: (summary: string) => `Filtered: ${summary}`,
    // Task 4: capsule tab bar.
    back: "Back",
    forward: "Forward",
    // The split button: a toggle (aria-pressed) that keeps this name; its tooltip says what a
    // press does (#267).
    split: "Split view",
    splitRight: "Split Pane Right",
    closeSplit: "Close Split Pane",
    // Said to a screen reader when the layout changes (#267): the choice of a direction is heard.
    splitAnnounce: { right: "Two panes, side by side", down: "Two panes, stacked", closed: "One pane" },
    // Split view (#17, #266): the two panes' names (first, second) by direction, and their separator.
    paneNames: { right: ["Left pane", "Right pane"], down: ["Top pane", "Bottom pane"] },
    resizePanes: "Resize panes",
    tabMenu: {
      label: "Tab actions",
      newTab: "New tab",
      close: "Close",
      closeOthers: "Close others",
      // #267: without a split the tab opens a pane on the right; with one it changes pane.
      splitRight: "Split Right",
      moveToOtherPane: "Move to Other Pane",
      rename: "Rename…",
      renameLabel: "Tab name",
      renameEmpty: "A tab needs a name",
    },
  },
  query: {
    editorLabel: "SQL editor",
    cancel: "Cancel",
    running: "Running…",
    cancelled: "Cancelled",
    /** Cancel did not stop the statement (it still runs): the backend's reason (#437). */
    cancelFailed: (message: string) => `Could not cancel: ${message}`,
    // Task 9 (#89): the editor toolbar.
    toolbarLabel: "SQL editor toolbar",
    runCurrent: "Run Current",
    runCurrentHint: "Run the statement under the cursor, or the selection",
    runAll: "Run All",
    runMenu: "More run options",
    runMenuLabel: "Run",
    beautify: "Beautify",
    beautifyHint: "Format the SQL: the selection, or all of it",
    noLimit: "No limit",
    limitRows: (rows: number) => `Limit ${rows}`,
    /** The row limit menu button's name; `current` is its visible text. */
    limitButton: (current: string) => `Row limit: ${current}`,
    limitMenu: "Row limit",
    // Task 9 (#89): the results, Data / Message.
    resultsLabel: "Results",
    dataTab: "Data",
    messageTab: "Message",
    /** The Message tab's name while Data is shown and the run failed (#156). */
    messageTabError: "Message (error)",
    resultSetsLabel: "Result sets",
    resultTab: (n: number) => `Result ${n}`,
    resultHeader: (rows: number, ms: number, truncated = false) =>
      `${rows.toLocaleString("en-US")} ${rows === 1 ? "row" : "rows"}${truncatedNote(rows, truncated)} · ${ms} ms`,
    /**
     * The header of one result set of a statement that sent several (a MySQL CALL, #36), or of
     * a set it sent before it failed. `dropped`: the statement's sets past the limit, not kept;
     * `cutAt`: the statement's row limit when this set was cut by it. The time is the statement's.
     */
    setHeader: (
      set: number,
      sets: number,
      dropped: number,
      rows: number,
      ms: number,
      cutAt: number | null,
      beforeError: boolean,
    ) =>
      `Set ${set} of ${sets}${dropped > 0 ? ` (${dropped.toLocaleString("en-US")} more not kept)` : ""}${beforeError ? ", sent before the error" : ""} · ${rows.toLocaleString("en-US")} ${rows === 1 ? "row" : "rows"}${cutNote(cutAt)} · ${ms} ms`,
    noData: "No rows: this run returned no result set (see Message)",
    /** Announced (screen readers only) when a run ended well: the last statement's line, after this. */
    runFinished: (last: string) => `Run finished. ${last}`,
    statementRows: (stmt: number, rows: number, ms: number, truncated = false) =>
      `Statement ${stmt}: ${rows.toLocaleString("en-US")} ${rows === 1 ? "row" : "rows"} returned${truncatedNote(rows, truncated)} (${ms} ms)`,
    /** Message: a statement that sent several result sets (#36); `cutAt` as in `setHeader`, when any set was cut. */
    statementSets: (stmt: number, sets: number, rows: number, ms: number, cutAt: number | null) =>
      `Statement ${stmt}: ${sets.toLocaleString("en-US")} result sets, ${rows.toLocaleString("en-US")} ${rows === 1 ? "row" : "rows"} returned${cutNote(cutAt)} (${ms} ms)`,
    /** Message: the result sets read past the limit of sets per statement and not kept (#36). */
    setsDropped: (stmt: number, dropped: number, kept: number) =>
      `Statement ${stmt}: ${dropped.toLocaleString("en-US")} more result ${dropped === 1 ? "set was" : "sets were"} read and not kept (${kept.toLocaleString("en-US")} at most per statement)`,
    /** Message: what a statement sent before it failed, shown in Data (#36); its error follows. */
    receivedBeforeError: (stmt: number, sets: number, rows: number) =>
      `Statement ${stmt}: ${sets.toLocaleString("en-US")} result ${sets === 1 ? "set" : "sets"} (${rows.toLocaleString("en-US")} ${rows === 1 ? "row" : "rows"}) received before the error, shown in Data`,
    rowsAffected: (stmt: number, rows: number, ms: number) =>
      `Statement ${stmt}: ${rows.toLocaleString("en-US")} ${rows === 1 ? "row" : "rows"} affected (${ms} ms)`,
    done: (stmt: number, ms: number) => `Statement ${stmt}: done (${ms} ms)`,
    failed: (stmt: number, message: string) => `Statement ${stmt}: ${message}`,
    failedNoIndex: (message: string) => message,
    /** A statement's SQL in Message, cut after its first characters (#156). */
    sqlCut: (head: string) => `${head}…`,
    connectionLostHint: "Connection lost — run again to reconnect",
    /** Message (#434): the whole list as plain text, every entry, whatever is drawn. */
    copyAllMessages: "Copy all messages",
    /** `running`: the run is still going, the copy holds the entries so far. */
    messagesCopied: (copied: number, total: number, running = false) =>
      (copied === total
        ? `Copied ${total.toLocaleString("en-US")} ${total === 1 ? "message" : "messages"}`
        : `Copied ${copied.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} messages (1 MiB at most)`) +
      (running ? " so far" : ""),
    messagesCopyFailed: "Could not copy to the clipboard",
    /** The last line of a copy cut at 1 MiB. */
    messagesCopyCut: (left: number) =>
      `[${left.toLocaleString("en-US")} ${left === 1 ? "entry" : "entries"} left out: a copy stops at 1 MiB]`,
    empty: (shortcut: string) => `Write a query and press ${shortcut} to run it`,
    autoLimitHint: (rows: number) => `Run adds LIMIT ${rows} to SELECT statements that have none`,
    formatFailed: "Could not format: the SQL could not be parsed",
    // Plan 4 review fixes.
    formatDelimiter: "Formatting is not available for scripts with DELIMITER lines",
    formatClickHouse:
      "Formatting is not available for INSERT statements with inline data or for nested block comments",
  },
  sidebar: {
    label: "Sidebar",
    itemsLabel: "Objects",
    segments: {
      label: "Sidebar content",
      items: "Items",
      queries: "Queries",
      history: "History",
    },
    search: "Search for item…",
    searchLabel: "Search items",
    searchOptions: "Search options",
    match: {
      contains: "Contains",
      startsWith: "Starts with",
      endsWith: "Ends with",
    },
    show: "Show",
    showTables: "Tables",
    showViews: "Views",
    schema: "Schema",
    empty: "No tables or views",
    noMatch: "No matching object",
    loading: "Loading…",
    loadFailed: "Could not load objects",
    /** Accessible names of the object icons (ObjectIcon). */
    kinds: {
      table: "Table",
      view: "View",
      materializedView: "Materialized view",
      function: "Function",
      procedure: "Procedure",
    },
    tables: "Tables",
    views: "Views",
    routines: "Functions",
    /** Under a table or view opened in the tree (#104). */
    columnsLoading: "Loading columns…",
    columnsFailed: (message: string) => `Could not load columns: ${message}`,
    resize: "Resize the sidebar",
    newQuery: "New SQL query",
    more: "More actions",
    refresh: "Refresh",
    menuLabel: "Object actions",
    menu: {
      openNewTab: "Open in new tab",
      openStructure: "Open structure",
      copyName: "Copy name",
      copyScriptAs: "Copy script as",
      create: "CREATE",
      selectTop: "SELECT top 100",
      copyCreate: "Copy script as CREATE",
      copySelectTop: "Copy script as SELECT top 100",
      refresh: "Refresh",
      // ER diagrams, Task 11
      showInDiagram: "Show in Diagram",
      // Import / export, Task 8
      export: "Export…",
      // Import / export, Task 12: a table only (a view takes no rows), where the grid edits.
      importCsv: "Import from CSV…",
    },
    treeLabel: "Database objects",
    copyFailed: (message: string) => `Could not copy: ${message}`,
    exportFailed: (message: string) => `Could not prepare the export: ${message}`,
    clipboardUnavailable: "the clipboard is not available",
  },
  /**
   * Truncate… and Drop… of a table in the sidebar (plan 2026-12-08 structure editing, Task 16):
   * the menu entries and their dialog. Names given as arguments are already made visible
   * (`shownName`).
   */
  tableActions: {
    menu: { truncate: "Truncate…", drop: "Drop…" },
    title: { truncate: "Truncate table", drop: "Drop table" },
    intro: {
      truncate: (table: string) => `Every row of ${table} is deleted. The table, its columns and its indexes stay.`,
      drop: (table: string) =>
        `The table ${table} is deleted, with every row, index and trigger it has. This cannot be undone.`,
    },
    connection: (connection: string, tag: string) => `Connection ${connection} · ${tag}`,
    optionsLabel: "Options",
    options: {
      cascade: "Cascade",
      restartIdentity: "Restart identity",
      resetAutoincrement: "Reset AUTOINCREMENT",
    },
    sqlLabel: "SQL that will run",
    previewLoading: "Preparing the SQL…",
    previewFailed: (message: string) => `Could not prepare the SQL: ${message}`,
    tableUnread: (message: string) => `Could not read the table: ${message}`,
    notesLabel: "What else happens",
    notes: {
      cascadeTruncate:
        "Cascade: every table with a foreign key to this one is emptied too, and the tables that reference those, and so on. They are not listed here.",
      cascadeDrop:
        "Cascade: every object that depends on this table is dropped too (views, foreign keys of other tables, child tables…). They are not listed here.",
      autoIncrementReset: "The AUTO_INCREMENT counter starts again from its first value.",
      deleteTriggersSkipped: "No ON DELETE trigger runs for the deleted rows.",
      deleteTriggersFire:
        "SQLite deletes the rows one by one: the table's DELETE triggers run, and the ON DELETE actions of foreign keys that reference it apply.",
      referencedBy: (tables: string) =>
        `Foreign keys of these tables reference it: their ON DELETE actions apply when foreign keys are enforced, otherwise their rows are left pointing at nothing: ${tables}`,
      viewsBroken: (names: string) => `These views use the table and fail once it is gone: ${names}`,
    },
    typeName: (table: string) => `Type ${table} to confirm`,
    typeNameLabel: "Table name to confirm",
    pendingChanges: "A tab of this table has pending changes: commit or discard them first.",
    safeModeQuestion: (tag: string, mode: string) =>
      `This connection is tagged ${tag} and its safe mode asks to confirm writes (${mode}). Press Run again to run it.`,
    run: { truncate: "Truncate", drop: "Drop" },
    runOn: (tag: string) => `Run on ${tag}`,
    running: "Running…",
    cancel: "Cancel",
    stop: "Stop",
    cancelled: "Stopped: nothing was changed.",
    tableChanged: "The table changed since this SQL was prepared, so nothing ran. Review the new SQL, then run again.",
    tableReplaced:
      "The table was dropped and created again, or changed, since this window read it: nothing ran. Close this window and open it again.",
    databaseStructureChanged:
      "The database's structure changed since this window read the table: nothing ran. Close this window and open it again.",
    serverChanged:
      "The connection now reaches another server or database file than the one this window read the table on: nothing ran.",
    serverRestarted:
      "The server restarted, or the connection reaches another server, since this window read the table: nothing ran. Close this window and open it again.",
    tableNotIdentified: "The table could not be identified: nothing ran. Close this window and open it again.",
    failed: (message: string) => `The statement failed: ${message}`,
    outcomeUnknown: (message: string) => `The connection failed while the statement ran: ${message}`,
    unknownError: "unknown error",
  },
  /** The Items tab of a key-value workspace (Redis plan, Task 8): databases and the key tree. */
  keySidebar: {
    label: "Keys",
    treeLabel: "Keys of the database",
    database: "Database",
    /** A database in the picker: "db3 · 1,234 keys"; just its name while the count is unknown. */
    databaseOption: (schema: string, keys: number | null) =>
      keys === null ? schema : `${schema} · ${keys.toLocaleString("en-US")} ${keys === 1 ? "key" : "keys"}`,
    search: "Search for key…",
    searchLabel: "Search keys",
    type: "Key type",
    allTypes: "All types",
    /** A segment between two separators with nothing in it ("a::b"), and the key named "". */
    emptySegment: "(empty)",
    /** A name too long to show: its start, its length and a fingerprint of the whole name. */
    longName: (head: string, chars: number, fingerprint: string) =>
      `${head}… (${chars.toLocaleString("en-US")} characters, #${fingerprint})`,
    /** Accessible name of a key row: name, type, and "expires" when it has a TTL. */
    keyRow: (name: string, kind: string, expires: boolean) => `${name}, ${kind}${expires ? ", expires" : ""}`,
    /** Accessible name of a namespace row: name and loaded keys under it. */
    folderRow: (name: string, count: number) =>
      `${name}, ${count.toLocaleString("en-US")} ${count === 1 ? "key" : "keys"}`,
    loading: "Loading keys…",
    loaded: (loaded: number, total: number | null) =>
      total === null
        ? `${loaded.toLocaleString("en-US")} ${loaded === 1 ? "key" : "keys"} loaded`
        : `${loaded.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} keys loaded`,
    scanning: "Scanning…",
    scanDone: "End of the scan",
    noKeys: "No keys in this database",
    noMatch: "No matching key",
    noMatchYet: "No matching key so far: load more to keep scanning",
    capped: (cap: number) =>
      `Only the first ${cap.toLocaleString("en-US")} keys are kept: narrow the search to see others`,
    loadMore: "Load more",
    loadAll: "Load all",
    stop: "Stop",
    refresh: "Refresh",
    loadMoreHint: "Scan the next batch of keys",
    loadAllHint: (cap: number) => `Scan to the end, up to ${cap.toLocaleString("en-US")} keys`,
    stopHint: "Stop loading keys",
    nothingMore: "Every key of the scan is loaded",
    notLoading: "No scan is running",
    scanFailed: (message: string) => `Could not load keys: ${message}`,
    databasesFailed: (message: string) => `Could not count the keys: ${message}`,
    menuLabel: "Key actions",
    menu: {
      copyName: "Copy Key Name",
      openNewTab: "Open in New Tab",
    },
    /** After Copy Key Name on a name that is not text (bytes that are not UTF-8, a NUL). */
    copiedEscaped: "Copied in its escaped form (\\xHH): this name is not plain text",
  },
  /** The column of open connections (workspaces) on the far left. */
  connectionsColumn: {
    label: "Open connections",
    connections: "Connections",
    close: (name: string) => `Close workspace ${name}`,
  },
  grid: {
    sortAsc: "▲",
    sortDesc: "▼",
    nullText: "NULL",
    emptyText: "EMPTY",
    countUnknown: "…",
    estimatePrefix: "≈ ",
    footerRange: (from: number, to: number, total: string) =>
      `${from.toLocaleString("en-US")}–${to.toLocaleString("en-US")} of ${total} rows`,
    footerEmpty: "No rows",
    /** The bottom bar's centre with nothing selected, the whole table on one page. */
    rowCount: (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "row" : "rows"}`,
    rowsSelected: (selected: number, total: number) =>
      `${selected.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} ${total === 1 ? "row" : "rows"} selected`,
    prev: "Previous page",
    next: "Next page",
    /** The bar under the grid (spec §2.3). */
    bottomBar: "Table",
    /** Bottom bar tooltips; the key is shown next to them (#109). */
    addRowHint: "Add a row",
    filtersHint: "Show or hide the filters",
    columns: "Columns",
    columnsHint: "Choose the columns shown",
    columnsPopover: {
      label: "Columns shown",
      showAll: "Show all",
      /** Forgets the table's widths, order and hidden columns (kept across sessions). */
      reset: "Reset layout",
      /** The last shown column cannot be hidden. */
      lastShown: "At least one column stays shown",
    },
    pageSettings: "Offset and limit",
    pagePopover: {
      label: "Offset and limit",
      offset: "Offset",
      limit: "Limit",
      go: "Go",
      /** Back to the page size setting (a limit typed here lasts for the tab). */
      resetLimit: (setting: number) => `Reset limit to ${setting.toLocaleString("en-US")}`,
      offsetInvalid: "Offset: a whole number, 0 or more",
      limitInvalid: (min: number, max: number) =>
        `Limit: a whole number from ${min} to ${max.toLocaleString("en-US")}`,
    },
    loading: "Loading…",
    retry: "Retry",
    loadFailed: "Could not load the table",
    reopenHint: "The connection was lost. Retry to reconnect.",
    binary: (len: number, hex: string) => `<binary ${len} B> ${hex}`,
    defaultText: "DEFAULT",
    readOnlyView: "Read-only: this is a view.",
    /** The engine has no grid editing (`Capabilities.gridEditing` off: ClickHouse): first of the read-only reasons. */
    readOnlyEngine:
      "Read-only: rows of this database cannot be edited in the grid yet. Use the SQL editor to change data.",
    /** The same for a connection without a SQL editor (documents, keys): no pointer to it. */
    readOnlyEngineNoSql: "Read-only: rows of this database cannot be edited in the grid yet.",
    readOnlyNoKey:
      "Read-only: this table has no primary key and no unique index on NOT NULL columns, so a row cannot be identified.",
    infoFailed: (message: string) => `Read-only: could not load the table structure (${message}).`,
    generatedColumn: "This is a generated column: it cannot be edited.",
    /** SQL Server: an identity column's value is generated by the server, on insert and never updated. */
    identityColumn: "This is an identity column: SQL Server generates its value.",
    binaryReadOnly: "Binary values cannot be edited yet.",
    nullKey: "This row has a NULL key: it cannot be edited.",
    truncatedKey: "The key of this row is too long to be loaded: it cannot be edited.",
    addRow: "+ Row",
    committing: "Committing…",
    pendingCount: (n: number) => `${n.toLocaleString("en-US")} pending ${n === 1 ? "change" : "changes"}`,
    commitOrDiscardFirst: "Commit or discard the pending changes first.",
    changeFailed: (n: number, message: string) => `Change ${n} failed: ${message}`,
    commitFailed: (message: string) => `Commit failed: ${message}`,
    commitCancelled: "The commit was cancelled: nothing was written.",
    // #791: the table was dropped and created again (or changed) since the tab read it.
    tableReplaced:
      "This table was dropped and created again, or changed, since this tab read it: nothing was written. Discard the changes to reload it, then make them again.",
    databaseStructureChanged:
      "The database's structure changed since this tab read the table (a table, index or view was created, changed or dropped): nothing was written. Discard the changes to reload the table, then make them again.",
    // #790: the saved connection now reaches another server (or another SQLite file).
    serverChanged:
      "This connection now reaches another server, or another database file, than the one this tab read the table on: nothing was written. Discard the changes to reload the table from this one, then make them again.",
    serverRestarted:
      "The server restarted, or this connection now reaches another server, since this tab read the table: nothing was written. Discard the changes to reload the table, then make them again.",
    tableNotIdentified:
      "This tab did not record which table its changes were made on: nothing was written. Discard the changes to reload the table, then make them again.",
    otherTableChanges: (table: string) =>
      `These changes belong to the table ${table}: nothing was written. Go back to it to commit them.`,
    nothingWritten: "Nothing was written; the changes are still pending.",
    commitOutcomeUnknown:
      "The commit was interrupted: some or all changes may have been saved. Reload and check before committing again.",
    cancelCommitLabel: "Cancel the commit",
    /** Cancel did not stop the commit (it still runs): the backend's reason (#437). */
    cancelCommitFailed: (message: string) => `Could not cancel the commit: ${message}`,
    otherTabCommitting: "Another tab of this connection is committing.",
    confirmPreviewFailed: (message: string) => `the statements to confirm could not be prepared: ${message}`,
    previewCountMismatch: (got: number, expected: number) =>
      `${got} ${got === 1 ? "statement" : "statements"} for ${expected} ${expected === 1 ? "change" : "changes"}`,
    closeWhileCommitting: "Committing… wait for the commit to finish.",
    editorLabel: "Cell value",
    editorLoading: "loading…",
    editorLoadFailed: (message: string) => `Could not load the full value: ${message}`,
    /** A Duplicate whose long values were still loading when a commit started. */
    duplicateNotAdded: "The duplicate was not added: a commit started while its values were loading.",
    menuLabel: "Row actions",
    /** The cell menu of a query result (read-only). */
    resultMenuLabel: "Result actions",
    /** The table a query result's SQL INSERT copy names: the result has none, the user replaces it. */
    resultInsertTable: "table_name",
    menu: {
      quickLook: "Quick Look",
      /** Heading of the NULL / EMPTY / DEFAULT entries (their text is the placeholder). */
      setValue: "Set value",
      setNull: "Set value NULL",
      setEmpty: "Set value EMPTY",
      setDefault: "Set value DEFAULT",
      revertCell: "Revert cell",
      copyRows: "Copy rows",
      copyRowsAs: "Copy rows as",
      copyCells: "Copy selected cells",
      quickFilter: "Quick filter",
      filterIsNullText: "IS NULL",
      filterIsNull: (column: string) => `Quick filter ${column} IS NULL`,
      filterEqualsText: (value: string) => `= ${value}`,
      filterEquals: (column: string, value: string) => `Quick filter ${column} = ${value}`,
      /** Heading of the sort entries: the keyboard's way to sort (the headers take no focus). */
      sort: "Sort",
      sortAscText: "Ascending",
      sortAsc: (column: string) => `Sort by ${column} ascending`,
      sortDescText: "Descending",
      sortDesc: (column: string) => `Sort by ${column} descending`,
      sortNone: "Remove sort",
      addRow: "Add row",
      duplicateRow: "Duplicate row",
      duplicateRows: (n: number) => `Duplicate ${n.toLocaleString("en-US")} rows`,
      deleteRow: "Delete row",
      deleteRows: (n: number) => `Delete ${n.toLocaleString("en-US")} rows`,
      restoreRow: "Restore row",
      restoreRows: (n: number) => `Restore ${n.toLocaleString("en-US")} rows`,
      openReferenced: "Open referenced row",
      // Import / export, Task 9: the export window on the rows of the tab.
      export: "Export",
      exportAll: "All rows…",
      exportAllLabel: "Export all rows…",
      exportPage: "Current page…",
      exportPageLabel: "Export the current page…",
      exportSelected: "Selected rows…",
      exportSelectedLabel: "Export the selected rows…",
      /** Selected rows… while it is off: the reason is part of the entry. */
      exportSelectedOff: (reason: string) => `Selected rows (${reason})`,
      // Import / export, Task 12: the CSV import window on the tab's table.
      import: "Import",
      importCsv: "From CSV…",
      importCsvLabel: "Import from CSV…",
    },
    /** Why the selected rows cannot be exported (they are read again by their row key). */
    exportReason: {
      view: "not for a view",
      noKey: "the table has no row key",
      onlyNew: "new rows are not saved yet",
      none: "no row selected",
      tooMany: "1,000 rows at most",
      cut: "a key value is only partly loaded",
      nullKey: "a row's key is NULL",
      looseKey: "its FLOAT key cannot find the rows again",
    },
    /** The export window's note when the tab has pending changes: the file is read from the database. */
    exportPendingNote: (n: number) =>
      `Read from the database: this tab's ${n.toLocaleString("en-US")} pending ${n === 1 ? "change is" : "changes are"} not in the file.`,
    /** A value too long for a menu entry is cut with this suffix. */
    menuValueEllipsis: "…",
    headerMenuLabel: (column: string) => `Column ${column}`,
    headerMenu: {
      filter: "Filter with column",
      hide: "Hide column",
      fit: "Fit to content",
      resetPositions: "Reset positions",
      showAll: "Show all columns",
      sortAsc: "Sort ascending",
      sortDesc: "Sort descending",
      sortNone: "Remove sort",
      copyName: "Copy column name",
    },
    quickLook: {
      title: (column: string) => `Quick Look: ${column}`,
      close: "Close",
      loading: "Loading the whole value…",
      failed: (message: string) => `Could not load the whole value: ${message}`,
      partial: "Only the start of this value was loaded.",
    },
    /** A column in several foreign keys: one menu entry per referenced table. */
    openReferencedIn: (table: string) => `Open referenced row in ${table}`,
    /** Drawn at the right of a foreign key cell that links to a row (Mod+click opens it). */
    fkIndicator: "↗",
    fkLinkButton: (table: string) => `→ ${table}`,
    /** #44: a key whose referenced row cannot be opened; its menu entry (disabled) says why. */
    openReferencedBlocked: (why: string) => `Open referenced row: ${why}`,
    openReferencedInBlocked: (table: string, why: string) => `Open referenced row in ${table}: ${why}`,
    fkBlocked: {
      binary: "a binary key cannot be matched",
      json: "a json key cannot be compared",
      truncated: "the key is too long to match",
    },
    /** #44: above the copy entries when the rows copied hold pending changes. */
    copyIncludesPending: "Copies include pending changes",
    /** Accessible names of the "Copy rows as" entries. */
    copyAs: {
      tsv: "Copy rows as TSV",
      csv: "Copy rows as CSV",
      csvHeader: "Copy rows as CSV with a header",
      json: "Copy rows as JSON",
      markdown: "Copy rows as Markdown",
      insert: "Copy rows as SQL INSERT",
    },
    /** Their text, under the "Copy rows as" heading. */
    copyAsText: {
      tsv: "TSV",
      csv: "CSV",
      csvHeader: "CSV + header",
      json: "JSON",
      markdown: "Markdown",
      insert: "SQL INSERT",
    },
    copyFailed: (message: string) => `Could not copy: ${message}`,
    dismiss: "Dismiss",
    dismissText: "×",
    /** #436: a copy loads its truncated values whole first, or is refused (nothing is copied). */
    copyLoading: (n: number) =>
      `Loading ${n.toLocaleString("en-US")} truncated ${n === 1 ? "value" : "values"} in full to copy…`,
    copyLoaded: (n: number) =>
      `Copied, with ${n.toLocaleString("en-US")} truncated ${n === 1 ? "value" : "values"} loaded in full.`,
    copyStillTruncated: "the value came back truncated",
    copyRefused: {
      binary: (n: number) =>
        `Nothing was copied: ${n.toLocaleString("en-US")} binary ${n === 1 ? "value is" : "values are"} longer than the 64 bytes the grid holds, and the whole bytes cannot be copied from here.`,
      notLoadable: (n: number, chars: number) =>
        `Nothing was copied: ${n.toLocaleString("en-US")} ${n === 1 ? "value is" : "values are"} cut at ${chars.toLocaleString("en-US")} characters here and cannot be loaded in full.`,
      /** After notLoadable in a SQL tab's results: the table grid can load the whole value. */
      openTableHint: "To copy them whole, open the table and copy from there.",
      tooMany: (n: number, max: number) =>
        `Nothing was copied: ${n.toLocaleString("en-US")} values are cut in the grid, more than the ${max.toLocaleString("en-US")} a copy loads in full. Copy fewer rows.`,
      tooLarge: (n: number, max: number) =>
        `Nothing was copied: the ${n.toLocaleString("en-US")} cut ${n === 1 ? "value holds" : "values hold"} more than ${max.toLocaleString("en-US")} characters, too much to load for a copy. Copy fewer rows.`,
      /** The backend refuses to load a value over its 16 MB limit (MAX_EDIT_BYTES). */
      valueTooLarge: "Nothing was copied: a cut value is larger than the 16 MB TableMax loads for one value.",
      failed: (message: string) => `Nothing was copied: a cut value could not be loaded in full (${message}).`,
    },
    /** The explicit way out where a value cannot be loaded: copy the previews, said as such. */
    copyAnyway: (n: number, chars: number) =>
      `Copy anyway: ${n.toLocaleString("en-US")} ${n === 1 ? "value" : "values"} cut at ${chars.toLocaleString("en-US")} characters`,
    copiedWithCut: (n: number, chars: number) =>
      `Copied with ${n.toLocaleString("en-US")} cut ${n === 1 ? "value" : "values"}: only the first ${chars.toLocaleString("en-US")} characters of each.`,
    copiedInsertWithoutCut: (n: number) =>
      `Copied: ${n.toLocaleString("en-US")} ${n === 1 ? "row holds a cut value and was" : "rows hold a cut value and were"} left out (a comment marks each).`,
    copySkippedInserts: (n: number) =>
      `${n.toLocaleString("en-US")} new ${n === 1 ? "row was" : "rows were"} not copied (not committed yet).`,
    trail: {
      label: "Navigation trail",
      separator: "›",
      crumb: (table: string, filter: string) => (filter ? `${table} (${filter})` : table),
      /** The trail's tooltip, with the Back key. */
      back: "Back",
    },
    discardTitle: "Discard pending changes?",
    /** `table` names the tab's table (split view: two tables may have pending changes). */
    discardConfirm: (n: number, table?: string | null) =>
      `Discard ${n.toLocaleString("en-US")} pending ${n === 1 ? "change" : "changes"}${table ? ` to ${questionName(table)}` : ""}?`,
    discardConfirmWorkspace: (n: number, tabs: number) =>
      `Discard ${n.toLocaleString("en-US")} pending ${n === 1 ? "change" : "changes"} in ${tabs} ${tabs === 1 ? "tab" : "tabs"}?`,
    discardOk: "Discard",
    discardCancel: "Cancel",
    changes: {
      label: "Pending changes",
      title: (n: number) => `Pending changes (${n.toLocaleString("en-US")})`,
      update: "UPDATE",
      insert: "INSERT",
      delete: "DELETE",
      newRow: "new row",
      allDefaults: "all defaults",
      keyPart: (column: string, value: string) => `${column} = ${value}`,
      keySeparator: ", ",
      quoted: (value: string) => `'${value.replace(/'/g, "''")}'`,
      columnSeparator: ", ",
      undo: "Undo",
      undoLabel: (n: number) => `Undo change ${n}`,
      previewFailed: (message: string) => `Could not build the SQL preview: ${message}`,
    },
    panelOpen: "▾",
    panelClosed: "▸",
    rowDetails: "Row details",
    rowDetailsClose: "Close the row details",
    rowDetailsEmpty: "No row selected",
    rowDetailsSearch: "Search for field…",
    rowDetailsSearchLabel: "Search for field",
    rowDetailsNoMatch: "No field matches",
    rowDetailsResize: "Resize the row details",
    view: {
      label: "Table view",
      data: "Data",
      structure: "Structure",
      index: "Index",
      dataHint: "Show the rows",
      structureHint: "Show the structure",
      indexHint: "Show the indexes",
    },
    countAtLeast: (n: number) => `${n.toLocaleString("en-US")}+`,
    /** The button next to the counter while a count runs long (it holds the connection). */
    countStop: "Stop counting",
    countStopHint: "Stop counting the rows",
    /** The counter after a stopped count: the range, of at least the rows seen so far. */
    countCancelled: (range: string) => `${range}, count cancelled`,
    /** The button next to the counter while a page loads long (e.g. waiting on a lock, #946). */
    pageStop: "Stop loading",
    pageStopHint: "Stop loading the page",
    /** Title of the grid's message after a stopped page (Retry loads it again). */
    pageStopped: "Loading stopped",
    /** The counter after a Stop the server did not carry out: the count may still run there. */
    countStillRunning: (range: string, why: string) => `${range}, count still running: ${why}`,
  },
  filters: {
    /** The bottom bar's button (the count of applied filters). */
    button: (n: number) => (n === 0 ? "Filters" : `Filters (${n})`),
    barLabel: "Filters",
    rowLabel: (row: number, applied: boolean) => (applied ? `Condition ${row}, applied` : `Condition ${row}`),
    enabledLabel: (row: number) => `Use condition ${row}`,
    anyColumn: "Any column",
    rawSql: "Raw SQL",
    columnLabel: (row: number) => `Column ${row}`,
    opLabel: (row: number) => `Operator ${row}`,
    valueLabel: (row: number) => `Value ${row}`,
    valuePlaceholder: "Value",
    secondValueLabel: (row: number) => `Second value ${row}`,
    listLabel: (row: number) => `Values ${row}`,
    listPlaceholder: "a, b, 'c, d'",
    rawLabel: (row: number) => `SQL condition ${row}`,
    rawPlaceholder: "notes contains 'x'  or SQL: total > 2 * quantity",
    and: "and",
    applyRow: (row: number) => `Apply condition ${row}`,
    applyRowText: "Apply",
    addAfter: (row: number) => `Add a condition after condition ${row}`,
    addAfterText: "+",
    removeRow: (row: number) => `Remove condition ${row}`,
    removeRowText: "−",
    applyAll: "Apply All",
    combineAnd: "AND",
    combineOr: "OR",
    /** The ⌄ next to Apply All: it shows the join and opens the AND / OR menu. */
    combineButton: (join: string) => `Apply All joins the conditions with ${join}: choose`,
    combineMenu: "Apply All with",
    applyAllWith: (join: string) => `Apply All with ${join}`,
    /** The line under the rows (#103). */
    footer: "Filter actions",
    options: "Filter options",
    optionsMenu: "Filter options",
    toggleRow: (row: number) => `Turn condition ${row} on or off`,
    clearAll: "Clear all conditions",
    hide: "Hide the filters",
    export: "Export",
    exportUnavailable: "Export is not available for this connection",
    exportTitle: "Export the filtered rows",
    sql: "SQL",
    sqlTitle: "Show the SQL WHERE clause of the conditions",
    sqlPreviewLabel: "SQL of the conditions",
    sqlLoading: "Building the SQL…",
    sqlNone: "No condition: every row is shown.",
    sqlParams: "Values are written in for reading. The query itself sends them apart as parameters.",
    sqlFailed: (message: string) => `Could not build the SQL: ${message}`,
    sqlRowErrors: "Fix the conditions marked in red first.",
    sqlCopy: "Copy",
    sqlCopied: "Copied",
    sqlCopyFailed: "Could not copy to the clipboard",
    sqlClose: "Close",
    clear: "Clear",
    clearTitle: "Remove all conditions and show every row",
    /** The dim line of shortcuts, built from the live keymap. */
    hint: (label: string, shortcut: string) => `${label}: ${shortcut}`,
    hintSeparator: "  ",
    hints: {
      show: "Show",
      hide: "Hide",
      insert: "Insert",
      remove: "Remove",
      toggle: "On/Off",
      applyAll: "Apply All",
      up: "Up",
      down: "Down",
      column: "Column",
      operator: "Operator",
    },
    ops: {
      eq: "=",
      neq: "!=",
      lt: "<",
      gt: ">",
      lte: "<=",
      gte: ">=",
      in: "IN",
      notIn: "NOT IN",
      between: "BETWEEN",
      notBetween: "NOT BETWEEN",
      like: "LIKE",
      notLike: "NOT LIKE",
      ilike: "ILIKE",
      contains: "contains",
      notContains: "not contains",
      isNull: "IS NULL",
      isNotNull: "IS NOT NULL",
      raw: "Raw SQL",
    },
    listEmpty: "enter at least one value",
    listUnterminated: (quote: string) => `unterminated ${quote} quote`,
    listAfterQuote: "expected , after a quoted value",
    listEmptyItem: "empty value: write '' for an empty string",
    listStrayQuote: "quote a value that contains a quote ('O''Brien')",
    rawEmpty: "enter an SQL condition",
    rawOrNeedsSql:
      "Under OR, write this row as plain SQL with the database's own quoting (or one condition per row)",
    /** A Raw SQL row with ILIKE on MySQL / SQLite, which have no ILIKE. */
    ilikePostgresOnly: (dialect: "mySql" | "sqlite" | "sqlServer") =>
      dialect === "mySql"
        ? "ILIKE is PostgreSQL only: write LIKE, which ignores case on MySQL (except under a _bin collation)"
        : dialect === "sqlite"
          ? "ILIKE is PostgreSQL only: write LIKE, which ignores case on SQLite (ASCII letters)"
          : "ILIKE is PostgreSQL only: write LIKE, which ignores case on SQL Server under a case-insensitive (CI) collation",
    /** How a Raw SQL row is read, shown next to it. */
    rawRead: {
      bound: "filter",
      boundHint: "Read as filter syntax: the values are sent as parameters",
      sql: "SQL",
      sqlHint: "Sent to the database as written",
      error: "needs SQL",
      /** ILIKE on MySQL / SQLite / SQL Server (`ilikePostgresOnly`). */
      useLike: "use LIKE",
      /** Added to each reading's long text. */
      applyNote: "This is how Apply All reads it; the row's own Apply always joins with AND.",
    },
  },
  /** A Redis key's tab (plan redis-01, Task 9): its header, the string viewer, the key delete. */
  keyTab: {
    loading: "Loading key…",
    notFound: "Key not found",
    notFoundHint: "It may have expired or been deleted. Refresh to look again.",
    loadFailed: (message: string) => `Could not load the key: ${message}`,
    refresh: "Refresh",
    refreshing: "Refreshing…",
    noViewer: "No viewer for this type yet",
    header: {
      label: "Key details",
      copyName: "Copy key name",
      copied: "Copied",
      copyFailed: "Could not copy to the clipboard",
      type: "Type",
      ttl: "TTL",
      noExpiry: "No expiry",
      expired: "Expired",
      /** A time to live, largest unit first: "2d 03h 04m 05s", "4m 05s", "5s". */
      duration: (days: number, hours: number, minutes: number, seconds: number) => {
        const two = (n: number) => String(n).padStart(2, "0");
        if (days > 0) return `${days.toLocaleString("en-US")}d ${two(hours)}h ${two(minutes)}m ${two(seconds)}s`;
        if (hours > 0) return `${hours}h ${two(minutes)}m ${two(seconds)}s`;
        if (minutes > 0) return `${minutes}m ${two(seconds)}s`;
        return `${seconds}s`;
      },
      size: "Size",
      elements: (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "element" : "elements"}`,
      encoding: "Encoding",
      memory: "Memory",
      delete: "Delete…",
      deleteHint: "Delete this key",
    },
    /** Sizes in bytes: "512 B", "1.5 KiB", "16 MiB". */
    bytes: (n: number) => {
      const units = ["KiB", "MiB", "GiB", "TiB"];
      if (n < 1024) return `${n.toLocaleString("en-US")} B`;
      let v = n / 1024;
      let u = 0;
      while (v >= 1024 && u < units.length - 1) {
        v /= 1024;
        u++;
      }
      return `${v.toLocaleString("en-US", { maximumFractionDigits: 1 })} ${units[u]}`;
    },
    viewer: {
      formats: "Value format",
      format: { text: "Text", json: "JSON", hex: "Hex" },
      value: "Value",
      loading: "Loading value…",
      loadFailed: (message: string) => `Could not load the value: ${message}`,
      undecodable: "The value could not be decoded",
      retry: "Retry",
      empty: "Empty string",
      partial: (shown: string, total: string) => `First ${shown} of ${total}`,
      loadWhole: "Load whole value",
      loadingWhole: "Loading the whole value…",
      tooLarge: (max: string) => `Values over ${max} are not loaded whole.`,
      hexPartial: (shown: string) => `The hex view shows the first ${shown}.`,
      notUtf8: "Not valid UTF-8: the bytes that are not text are written \\xHH.",
      notJson: "Not a JSON object or array: shown as text.",
      jsonTooLarge: (max: string) => `JSON is read and indented up to ${max} only: shown as text.`,
    },
    delete: {
      title: "Delete this key?",
      /** `tag`: the environment tag in capitals; `db`: the logical database ("db3"). */
      target: (connection: string, tag: string, db: string) => `Connection ${connection} · ${tag} · database ${db}`,
      key: "Key",
      command: "Command that will run",
      /** The Redis command, as typed in redis-cli (not translated). */
      unlink: (key: string) => `UNLINK ${key}`,
      nameCut: (chars: number) =>
        `The key name is ${chars.toLocaleString("en-US")} characters long: only its start is shown. The whole key is deleted.`,
      irreversible: "The key and its value are removed. This cannot be undone.",
      confirm: "Delete Key",
      cancel: "Cancel",
      /** Asked before the delete is sent, when tabs of the key hold uncommitted changes (#812). */
      discardAsk: (key: string, tabs: number, changes: number) =>
        `${tabs.toLocaleString("en-US")} ${tabs === 1 ? "tab holds" : "tabs hold"} ${changes.toLocaleString("en-US")} uncommitted ${changes === 1 ? "change" : "changes"} to ${key}. Delete the key and discard ${changes === 1 ? "it" : "them"}? Cancel deletes nothing.`,
      discardConfirm: "Discard and Delete",
      running: "Deleting the key…",
      failed: (message: string) => `Could not delete the key: ${message}`,
    },
  },
  structure: {
    tabsLabel: "Structure sections",
    tabs: { columns: "Columns", foreignKeys: "Foreign keys", ddl: "DDL" },
    refresh: "Refresh",
    loading: "Loading structure…",
    loadFailed: (message: string) => `Could not load the table structure: ${message}`,
    ddlLoading: "Loading DDL…",
    ddlFailed: (message: string) => `Could not load the DDL: ${message}`,
    ddlLabel: "Table DDL",
    copy: "Copy",
    copied: "Copied",
    copyFailed: "Could not copy to the clipboard",
    yes: "Yes",
    no: "No",
    noColumns: "No columns",
    noIndexes: "No indexes",
    noForeignKeys: "No foreign keys",
    columnHeaders: {
      name: "Name",
      type: "Type",
      nullable: "Nullable",
      default: "Default",
      extra: "Extra",
      comment: "Comment",
    },
    /** The table tab's Index view (its indexes, apart from the structure). */
    indexView: {
      label: "Indexes",
      headers: { name: "Name", columns: "Columns", unique: "Unique", type: "Type", condition: "Condition" },
    },
    fkHeaders: { name: "Name", columns: "Columns", references: "References", onUpdate: "ON UPDATE", onDelete: "ON DELETE" },
    primaryKey: "PK",
    primaryKeyLabel: "Primary key",
    foreignKey: "FK",
    foreignKeyLabel: "Foreign key",
    autoIncrement: "auto-increment",
    generated: "generated",
    primary: "primary",
    openReferenced: (table: string) => `Open table ${table} in a new tab`,
  },
  /** Structure editing (plan 2026-12-08): one sub-object per task, each adds keys only to its own. */
  structureEdit: {
    // Task 12
    store: {
      rowChangesFirst: "Commit or discard the row changes first",
      structureChangesFirst: "Commit or discard the structure changes first",
      /** `n`: the failing statement of the commit, 1-based. */
      statementFailed: (n: number, message: string) => `Statement ${n} failed: ${message}`,
      partiallyApplied: (n: number) =>
        `Only part of the commit was applied (${n.toLocaleString("en-US")} ${n === 1 ? "statement" : "statements"}): the other structure changes were discarded`,
    },
    // Task 13
    changes: {
      label: "Structure changes",
      title: (n: number) => `Structure changes (${n.toLocaleString("en-US")})`,
      listLabel: "Changes to commit",
      badge: {
        addColumn: "Add column",
        alterColumn: "Change column",
        dropColumn: "Drop column",
        addIndex: "Add index",
        dropIndex: "Drop index",
        renameTable: "Rename table",
      },
      /** What a change does, in words (names and typed fragments are shown as text, cut). */
      renamedTo: (name: string) => `rename to ${name}`,
      typeTo: (type: string) => `type ${type}`,
      nullable: "NULL allowed",
      notNull: "NOT NULL",
      defaultTo: (expression: string) => `default ${expression}`,
      defaultNull: "default NULL",
      noDefault: "no default",
      commentSet: "comment changed",
      commentCleared: "comment removed",
      indexOn: (columns: string) => `on ${columns}`,
      unique: "unique",
      tableTo: (from: string, to: string) => `${from} to ${to}`,
      detailSeparator: ", ",
      /** A name or typed fragment cut for display. */
      ellipsis: "…",
      undo: "Undo",
      undoLabel: (badge: string, name: string) => `Undo: ${badge} ${name}`,
      /** A destructive change says so in words next to its icon, never by colour alone. */
      dropsData: "Destructive: deletes the column and its data",
      mayLoseData: "May lose data: the server's SQL mode is not strict, so values that do not fit the new type are cut silently",
      refused: (reason: string) => `Refused: ${reason}`,
      sqlTitle: "SQL of the commit",
      sqlLabel: "Statements the commit will run",
      statementLabel: (n: number) => `Statement ${n.toLocaleString("en-US")}`,
      sqlPending: "Reading the table and planning the SQL…",
      /** Announced once per preview (a polite live region). */
      sqlReady: (n: number) =>
        `SQL ready: ${n.toLocaleString("en-US")} ${n === 1 ? "statement" : "statements"}. Nothing has run yet.`,
      allOrNothing: "All statements run in one transaction: all or nothing.",
      /** Said next to `safety.hiddenCharsShown` when the SQL holds hidden characters. */
      copyKeepsHidden: "Copy SQL copies them as they are.",
      /** The columns of an added index past the ones listed. */
      moreColumns: (n: number) => `and ${n.toLocaleString("en-US")} more`,
      copy: "Copy SQL",
      copied: "Copied",
      copyFailed: "Could not copy to the clipboard",
      previewFailed: (message: string) => `Could not plan the SQL: ${message}`,
      retry: "Retry",
      notesLabel: "Notes from the database",
      notes: {
        tableRebuild:
          "SQLite cannot make these changes in place: the table is rebuilt (a new table is created, the rows are copied, then it replaces the old one). This can take a while on a large table.",
        nonTransactional:
          "These statements do not run in one transaction: if one fails, the ones before it stay applied.",
        notStrictSqlMode:
          "The server's SQL mode is not strict: a type change may cut or change stored values without an error.",
        indexesAffected: (names: string) => `Dropping a column also drops these indexes: ${names}`,
        /** Task 6: SQLite stores the copied values of retyped columns as their new type converts them. */
        valuesConverted: (columns: string) =>
          `The rows are copied into the new type of these columns, and SQLite converts their values to it (for example the text '007' becomes the number 7 in an INTEGER column, and a REAL keeps 15 significant digits in a TEXT column). On a STRICT table, a value that does not convert stops the commit: ${columns}`,
        constraintsAffected: (names: string) =>
          `Dropping a column also drops these foreign keys and CHECK constraints: ${names}`,
        /** A serial column whose type changes keeps its sequence's type (PostgreSQL). */
        sequenceTypeKept: (column: string, sequence: string, typeName: string) =>
          `The type of ${column} changes but its sequence ${sequence} stays ${typeName}: new values still stop at the largest ${typeName}.`,
        /** Dropping the index of a UNIQUE / EXCLUDE constraint drops the constraint (PostgreSQL). */
        constraintDropped: (index: string, constraint: string, exclusion: boolean, partitions = 0) =>
          `Dropping the index ${index} drops the ${exclusion ? "EXCLUDE" : "UNIQUE"} constraint ${constraint}: the table no longer enforces it.` +
          (partitions > 0
            ? ` The constraint and its index are dropped from ${
                partitions === 1 ? "the 1 partition" : `all ${partitions.toLocaleString("en-US")} partitions`
              } of the table too (sub-partitions included).`
            : ""),
        /** Column changes on a PostgreSQL table reach its inheritance children and partitions too. */
        childrenAffected: (tables: string, count: number) =>
          `These column changes are also made on ${
            count === 1 ? "the 1 table that inherits" : `all ${count.toLocaleString("en-US")} tables that inherit`
          } from this one (inheritance children and partitions, at every level): ${tables}`,
        /** Who waits for the table while the commit's long step runs (`waits` of the note). */
        tableLocked: (waits: string) =>
          waits === "writes"
            ? "Until the commit ends, other sessions can read the table but their changes to it wait."
            : waits === "readsAndWrites"
              ? "Until the commit ends, other sessions can neither read nor change the table: their queries wait."
              : "Until the commit ends, other sessions may have to wait for the table.",
        /** Why the commit may read or rewrite the whole table (`reason` of the note). */
        tableRewrite: (reason: string, names: string) => {
          switch (reason) {
            case "typeChange":
              return `Changing the type of these columns may rewrite the whole table and its indexes, which takes a while on a large table: ${names}`;
            case "nullability":
              return `Changing whether these columns accept NULL reads (or rebuilds) the whole table, which takes a while on a large table: ${names}`;
            case "addedDefault":
              return `The default of these new columns may be computed for every existing row (a volatile default such as clock_timestamp() or random(), or a serial type), which rewrites the whole table: ${names}`;
            case "indexBuild":
              return `Building these indexes reads the whole table, which takes a while on a large table: ${names}`;
            case "dropColumn":
              return `Dropping these columns may rebuild the whole table, depending on the server version: ${names}`;
            default:
              return `The commit may read or rewrite the whole table: ${names}`;
          }
        },
        /** A note of a kind this version cannot explain: said, with its kind, never hidden. */
        unknown: (kind: string) => `The database reports something this version cannot explain (${kind}).`,
        /** The names past the ones listed. */
        moreNames: (n: number) => `and ${n.toLocaleString("en-US")} more`,
        nameSeparator: ", ",
      },
      /** Commit is off until the SQL of the changes as they are now is on screen. */
      previewFirst: "Commit is available once the SQL of these changes is shown below.",
      /** The backend planned different statements than the ones shown: nothing ran. */
      tableChanged:
        "The table changed since this SQL was planned, so nothing was committed. Review the new SQL below, then commit again.",
      /** `tab`: the title of the tab holding them (null: not known); it may be in the other pane. */
      rowChangesElsewhere: (tab: string | null, otherPane: boolean) =>
        `${tab === null ? "Another tab" : `The tab "${tab}"`}${otherPane ? " in the other pane" : ""} has pending row changes for this table: commit or discard them there first.`,
      structureCommitRunning: "The structure of this table is being changed: wait for that commit to end.",
      /** Never "failed" nor "done": the connection was lost while the commit ran. */
      outcomeUnknown:
        "The connection was lost during the commit: the structure changes may or may not have been applied. The structure is read again; check it, then reload the table before committing again.",
      nothingApplied: "Nothing was applied; the changes are still pending.",
    },
    // Task 14
    columns: {
      add: "+ Column",
      addHint: "Add a column",
      /** Under the editable columns: how to work them (shortcuts from the live keymap). */
      keysHelp: (menu: string, drop: string) =>
        `Enter or F2 edits a cell (Enter keeps it, Escape cancels), Space switches NULL allowed, ${menu} lists types and defaults, Delete or ${drop} drops a column or brings it back.`,
      /** The last column: what is pending on the line, and its Undo. */
      changeHeader: "Pending",
      state: { added: "New", changed: "Changed", dropped: "Dropped" },
      /** Read after a changed cell's value (screen readers; an icon shows it). */
      cellChanged: "(changed)",
      undo: "Undo",
      restore: "Restore",
      undoLabel: (name: string) => `Undo the changes to column ${name}`,
      removeLabel: (name: string) => `Remove the new column ${name}`,
      restoreLabel: (name: string) => `Restore column ${name}`,
      /** The field of a cell being edited. */
      editLabel: {
        name: (column: string) => `Name of column ${column}`,
        type: (column: string) => `Type of column ${column}`,
        default: (column: string) => `Default of column ${column}`,
        comment: (column: string) => `Comment of column ${column}`,
      },
      nullableLabel: (column: string) => `NULL allowed in column ${column}`,
      /** A default set to NULL (an expression shows as typed). */
      defaultNull: "NULL",
      rowMenuLabel: (column: string) => `Column ${column}`,
      cellMenuLabel: (column: string) => `Values for column ${column}`,
      menu: {
        newColumn: "New column",
        dropColumn: "Delete column",
        restoreColumn: "Restore column",
        removeColumn: "Remove new column",
        copyName: "Copy name",
        types: "Types",
        noDefault: "No default",
        null: "NULL",
        emptyString: "Empty string",
        currentTimestamp: "CURRENT_TIMESTAMP",
        /** An entry that is off, with the reason. */
        off: (label: string, reason: string) => `${label} (${reason})`,
      },
      copied: (column: string) => `Copied the name of column ${column}`,
      copyFailed: "Could not copy to the clipboard",
      /** Why a cell, or the whole view, cannot be changed now. */
      reasons: {
        primaryKeyDrop: "part of the primary key: it cannot be dropped at this step",
        primaryKeyNull: "part of the primary key: it stays NOT NULL",
        generated: "a generated column keeps its type and default",
        generatedMySql: "on MySQL and MariaDB a generated column can only be renamed or dropped at this step",
        dropped: "dropped: restore it to change it",
        missing: "no longer in the table: undo its change",
        committing: "A commit is running: wait for it to end.",
        confirming: "Answer the confirmation first.",
        reloading: "Reading the table again after the commit…",
        loading: "Reading the table…",
      },
      /** What the backend would refuse, told in place. */
      problems: {
        nameEmpty: "The name is empty.",
        nameNul: "The name contains a NUL character.",
        nameEdges: "The name starts or ends with a space.",
        nameHidden: (codePoint: string) => `The name contains the hidden or control character ${codePoint}.`,
        nameTooLongBytes: (n: number) => `The name is longer than ${n} bytes.`,
        nameTooLongChars: (n: number) => `The name is longer than ${n} characters.`,
        duplicate: (name: string) => `A column named ${name} already exists.`,
        duplicateChange: (name: string) => `Another new or renamed column is already named ${name}.`,
        reusesFreed: (name: string) =>
          `Column ${name} is dropped or renamed in these changes: commit that first, then reuse its name.`,
        fragment: {
          type: {
            empty: "The type is empty.",
            edges: "The type starts or ends with a space.",
            hidden: (codePoint: string) => `The type contains the hidden or control character ${codePoint}.`,
            tooLong: (n: number) => `The type is longer than ${n} characters.`,
            ascii: "MySQL and MariaDB take only ASCII characters in a type.",
          },
          default: {
            empty: "The default is empty.",
            edges: "The default starts or ends with a space.",
            hidden: (codePoint: string) => `The default contains the hidden or control character ${codePoint}.`,
            tooLong: (n: number) => `The default is longer than ${n} characters.`,
            ascii: "MySQL and MariaDB take only ASCII characters in a default: quote text in a string.",
          },
        },
        commentNul: "The comment contains a NUL character.",
        commentTooLong: (n: number) => `The comment is longer than ${n} characters.`,
        lastColumn: "A table keeps at least one column: this drop is refused.",
        missing: "This column is no longer in the table: undo its change.",
      },
      /** Why the structure is shown read-only while the connection can alter tables. */
      readOnly: {
        view: "This is a view: its structure is read-only.",
        system: "This is a system table: its structure is read-only.",
      },
      tableName: "Table name",
      /** Next to the table name field while a rename is pending (not applied before the commit). */
      tableRenamed: (from: string) => `Renamed from ${from} when you commit`,
    },
    // Task 15
    indexes: {
      add: "+ Index",
      addHint: "Add an index",
      actionsHeader: "Actions",
      drop: "Drop",
      restore: "Restore",
      remove: "Remove",
      dropLabel: (name: string) => `Drop index ${name}`,
      restoreLabel: (name: string) => `Restore index ${name}`,
      /** The index of a UNIQUE or EXCLUDE constraint: dropping it drops the constraint. */
      dropConstraintLabel: (name: string, constraint: string) => `Drop constraint ${constraint} (index ${name})`,
      restoreConstraintLabel: (name: string, constraint: string) => `Restore constraint ${constraint} (index ${name})`,
      dropsConstraint: (constraint: string, exclusion: boolean) =>
        `Dropping this index drops the ${exclusion ? "EXCLUDE" : "UNIQUE"} constraint ${constraint} of the table`,
      badgeConstraintDropped: "Constraint dropped",
      removeLabel: (n: number) => `Remove new index ${n.toLocaleString("en-US")}`,
      menuLabel: "Index actions",
      dropItem: "Drop index",
      restoreItem: "Restore index",
      removeItem: "Remove new index",
      /** The badges that say a row is pending, besides its colour. */
      badgeNew: "New",
      badgeDropped: "Dropped",
      /** `n`: the position of the new index among the new ones, 1-based. */
      nameField: (n: number) => `Name of new index ${n.toLocaleString("en-US")}`,
      columnsField: (n: number) => `Columns of new index ${n.toLocaleString("en-US")}`,
      uniqueField: (n: number) => `Unique, new index ${n.toLocaleString("en-US")}`,
      namePlaceholder: "Index name",
      columnsPlaceholder: "column, other_column",
      /** What the Columns field accepts: a name with a comma or a quote is written in quotes. */
      columnsSyntax:
        'Columns: separated by commas. A name with a comma, a double quote, or spaces at its ends goes in double quotes, with a double quote inside written twice: "a,b", "say ""hi""".',
      /** Reasons an index cannot be dropped (shown as the tooltip of its off button). */
      primaryKeyCannotBeDropped: "The primary key cannot be dropped here",
      constraintCannotBeDropped: "This index belongs to a UNIQUE or PRIMARY KEY constraint of the table and cannot be dropped alone",
      /** The same, naming what needs the index (PostgreSQL; foreign keys also on MySQL / MariaDB and SQLite, #668; names shown cut and inert, a table of another schema as schema.table). */
      ownedCannotBeDropped: {
        primaryKey: (name: string) =>
          `This index belongs to the PRIMARY KEY constraint ${name} of the table and cannot be dropped alone`,
        /** `table`: null for a foreign key of this same table. */
        foreignKey: (name: string, table: string | null) =>
          `The foreign key ${name} of ${table === null ? "this table" : `the table ${table}`} needs this index: it cannot be dropped alone`,
        parentIndex: (name: string, table: string | null) =>
          `This index belongs to the index ${name} of the partitioned table${table === null ? "" : ` ${table}`} and cannot be dropped alone`,
      },
      loading: "Reading the indexes again; wait for it to end",
      locked: "A commit is running or being confirmed; wait for it to end",
      /** Problems under the Name field (names are shown cut and inert). */
      nameTaken: (name: string) => `An index of this table is already named ${name}`,
      nameDropped: (name: string) => `The index ${name} is being dropped: commit that first, then reuse its name`,
      nameAddedTwice: (name: string) => `Another new index is already named ${name}`,
      /** Problems under the Columns field. */
      columnsEmpty: "An index needs at least one column",
      columnTwice: (name: string) => `The column ${name} is listed twice`,
      columnUnknown: (name: string) => `${name} is not a column of this table`,
      columnDropped: (name: string) => `The column ${name} is dropped by a pending change`,
      columnRenamed: (name: string, to: string) => `The column ${name} is renamed to ${to} by a pending change: use the new name`,
      syntaxEmptyItem: "A name is missing between two commas",
      syntaxOpenQuote: "A double quote is not closed",
      syntaxAfterQuote: "Only a comma may follow a quoted name",
      syntaxStrayQuote: "A name with a double quote goes entirely in double quotes",
      /** A commit refused this index (the backend's reason, cut). */
      refused: (reason: string) => `Refused: ${reason}`,
    },
  },
  settings: {
    open: "Settings",
    title: "Settings",
    close: "Close",
    /** The list of sections on the left of the dialog. */
    sectionsLabel: "Settings sections",
    sections: {
      general: "General",
      table: "Table",
      editor: "Editor",
      fonts: "Fonts & Themes",
      backupTools: "Backup Tools",
      keymap: "Keymap",
    },
    theme: "Theme",
    themeSystem: "System",
    themeLight: "Light",
    themeDark: "Dark",
    themeSystemHint: "System follows the light or dark mode of the desktop.",
    interfaceSize: "Interface size",
    /** One choice of the interface size, in percent. */
    interfaceSizeOption: (percent: number) => `${percent}%`,
    interfaceSizeHint: "Zooms the whole window, grid included.",
    fontFamily: "Editor font",
    fontFamilyPlaceholder: "Empty = default monospace font",
    fontFamilyInvalid:
      "Use font names separated by commas: letters, digits, spaces, - and _, each optionally in quotes (200 characters max)",
    dataFontSize: "Data font size",
    editorFontSize: "Editor font size",
    /** Under the font sizes: the effective font size shortcuts. */
    fontSizeKeysHint: (increase: string, decrease: string) =>
      `${increase} and ${decrease} make both font sizes larger or smaller.`,
    pageSize: "Page size (rows)",
    exactCount: "Exact count threshold (rows)",
    autoLimit: "Add a LIMIT to SELECT queries by default",
    autoLimitValue: "Default LIMIT",
    /** Row labels of the General and Editor sections. */
    window: "Window",
    queries: "Queries",
    systemTitleBar: "Use the system title bar",
    systemTitleBarHint: "Takes effect the next time TableMax starts.",
    /** Groups of the Keymap section: where the shortcuts act. */
    scopes: {
      global: "Everywhere",
      tableTab: "Table tabs",
      filterBar: "Filter bar",
      queryTab: "SQL tabs",
      editor: "SQL editor",
      connectionList: "Connection list",
    },
    /** Modifier names in shortcut labels; `Mod` resolves to cmd on macOS, ctrl elsewhere. */
    keyNames: {
      ctrl: "Ctrl",
      cmd: "⌘",
      alt: "Alt",
      option: "⌥",
      shift: "Shift",
      /** A literal Meta outside macOS (the Super/Windows key). */
      meta: "Super",
    },
    /** Key names that read better as symbols in shortcut labels. */
    keyLabels: {
      ArrowLeft: "←",
      ArrowRight: "→",
      ArrowUp: "↑",
      ArrowDown: "↓",
      Escape: "Esc",
      NumpadAdd: "Num +",
      NumpadSubtract: "Num −",
    } as Record<string, string>,
    keySeparator: "+",
    resetShortcut: "Reset",
    /** The button of one combination of an action (#156): `keys` is the combination it shows. */
    changeShortcutFor: (label: string, keys: string) => `Change shortcut: ${label} (${keys})`,
    changeShortcutHint: "Change this combination",
    /** Removes one combination of an action that has several (#432); `keys` is the one it names. */
    removeShortcutFor: (label: string, keys: string) => `Remove shortcut: ${label} (${keys})`,
    /** An action whose last combination was removed (#432) shows this, and a button to record one. */
    noShortcut: "No shortcut",
    setShortcutFor: (label: string) => `Set shortcut: ${label} (none)`,
    removeShortcutHint: "Remove this combination",
    resetShortcutFor: (label: string) => `Reset shortcut: ${label}`,
    recording: "Press a combination…",
    shortcutInvalid: "That combination cannot be used as a shortcut",
    shortcutConflict: (label: string) => `Already used by ${label}`,
    /** A saved custom binding that another action now uses too (a newer default, #90). */
    shortcutCollision: (label: string) => `Also used by ${label}. Change this shortcut or reset it.`,
    /**
     * Under a row whose custom combination a text field edits with (#377): it stays with the
     * field while one has the focus.
     */
    textFieldKeyNote: (keys: string) => `Text fields use ${keys} for editing, so this shortcut acts outside them only.`,
    /** The same for an AltGr combination (Ctrl+Alt off macOS): a character on some layouts only. */
    textFieldKeyLayoutNote: (keys: string) =>
      `On keyboard layouts where ${keys} types a character, this shortcut does not act in text fields.`,
    /** Who keeps a grid key (#149), in `shortcutConflict` / `shortcutCollision`. */
    gridKeysOwner: "the data grid",
    /** Who keeps a key of CodeMirror's own (#41), in `shortcutConflict` / `shortcutCollision`. */
    editorKeysOwner: "the SQL editor",
    /** Who keeps Ctrl+C / X / V (#41), in `shortcutConflict` / `shortcutCollision`. */
    clipboardKeysOwner: "copy, cut and paste",
    /**
     * Who keeps the combination of an action Settings does not list (its feature is not in
     * this build: `isActionListed`), in `shortcutConflict` / `shortcutCollision`.
     */
    reservedKeysOwner: "a feature of a later version",
    about: "About",
    version: "Version",
    versionUnknown: "…",
    license: "License: GPL-3.0-or-later",
    repository: "Repository",
    repositoryUrl: "github.com/Cemoche/tablemax",
    range: (min: number, max: number) => `Enter a whole number between ${min.toLocaleString("en-US")} and ${max.toLocaleString("en-US")}`,
    saveFailed: (message: string) => `Could not save: ${message}`,
  },
  /** Labels of the keyboard shortcut actions (src/lib/keymap.ts), keyed by action id. */
  keymap: {
    "query.new": "New query tab",
    "tab.close": "Close tab",
    "tab.next": "Next tab (the first key by most recent use, the other default keys in tab bar order)",
    "tab.previous": "Previous tab (the first key by most recent use, the other default keys in tab bar order)",
    "palette.all": "Open anything: objects, tabs, connections and actions",
    "settings.open": "Open settings",
    "query.save": "Save the query (query tabs)",
    "history.toggle": "Show the query history in the sidebar",
    "editor.run": "Run current statement or selection (SQL editor)",
    "editor.runAll": "Run all statements (SQL editor)",
    "editor.format": "Format the query (SQL editor)",
    "editor.comment": "Comment or uncomment the lines (SQL editor)",
    "grid.commit": "Commit pending changes (table tabs)",
    "grid.rowDetails": "Show or hide the row details (table tabs, SQL results; Space in the grid too)",
    "grid.viewData": "Show the rows (table tabs)",
    "grid.viewStructure": "Show the structure (table tabs)",
    "grid.viewIndex": "Show the indexes (table tabs)",
    "font.increase": "Increase the font size of the data and the editor",
    "font.decrease": "Decrease the font size of the data and the editor",
    "database.open": "Open a database or schema",
    "editor.open": "Open the SQL editor (new SQL tab)",
    "workspace.reload": "Reload the sidebar and the table data",
    "workspace.previous": "Previous open connection",
    "workspace.next": "Next open connection",
    "sidebar.toggle": "Show or hide the sidebar",
    "sidebar.search": "Search in the sidebar",
    "nav.back": "Go back (the foreign key trail of a table first, then the tabs visited)",
    "nav.forward": "Go forward (the foreign key trail of a table first, then the tabs visited)",
    "tab.goto1": "Go to tab 1",
    "tab.goto2": "Go to tab 2",
    "tab.goto3": "Go to tab 3",
    "tab.goto4": "Go to tab 4",
    "tab.goto5": "Go to tab 5",
    "tab.goto6": "Go to tab 6",
    "tab.goto7": "Go to tab 7",
    "tab.goto8": "Go to tab 8",
    "tab.goto9": "Go to tab 9",
    "grid.setValue": "Edit the active cell (table grid; Enter shows its whole value)",
    "grid.copyCells": "Copy the selected cells (table grid)",
    "grid.duplicateRows": "Duplicate the selected rows (table grid)",
    "grid.deleteRows": "Delete the selected rows (table grid; Delete too)",
    "grid.addRow": "Add a row (table tabs)",
    "grid.filters": "Show or hide the filter bar (table tabs)",
    "grid.columns": "Choose the columns shown (table tabs)",
    "grid.previousPage": "Previous page (table grid)",
    "grid.nextPage": "Next page (table grid)",
    "filters.toggle": "Turn the filter on or off (filter bar)",
    "filters.add": "Add a filter after this one (filter bar)",
    "filters.remove": "Remove this filter (filter bar)",
    "filters.applyAll": "Apply all filters joined by AND (filter bar)",
    "filters.applyAllOr": "Apply all filters joined by OR (filter bar)",
    "filters.up": "Previous condition (filter bar)",
    "filters.down": "Next condition (filter bar)",
    "filters.column": "Jump to the condition's column (filter bar)",
    "filters.operator": "Jump to the condition's operator (filter bar)",
    "connection.open": "Show the connection list",
    "connection.new": "New connection",
    "connections.search": "Search the connection list (connections screen)",
    "grid.discard": "Discard pending changes (table tabs)",
    "grid.preview": "Preview the SQL of pending changes (table tabs)",
    "tab.reload": "Reload the data of the table tab",
    "workspace.reconnect": "Reconnect the connection",
    "editor.complete": "Show completions (SQL editor)",
    "pane.split": "Split pane",
    "pane.focusNext": "Next pane",
    "pane.focusPrevious": "Previous pane",
    "processes.open": "Show the process list",
    "documents.cycleView": "Switch the documents view: Table, JSON, Tree (MongoDB collection tabs)",
  },
  session: {
    disconnected: "Disconnected",
    disconnectedHint: "Select a tab or reconnect to load its data.",
    reconnect: "Reconnect",
    connecting: "Connecting…",
    // #37: the restored workspace's connection was deleted since.
    connectionDeleted: "Its connection was deleted: this workspace cannot reconnect.",
    closeWorkspace: "Close workspace",
    // Closing a window (or quitting) with pending changes, a running query or a transfer in flight.
    windowClose: {
      closeTitle: "Close this window?",
      quitTitle: "Quit TableMax?",
      closeOk: "Discard and Close",
      quitOk: "Discard and Quit",
      /** A commit of some of the changes runs or lost its connection: they may be written. */
      closeOkUnsure: "Close anyway",
      quitOkUnsure: "Quit anyway",
      cancel: "Cancel",
      /** What would be lost, one sentence each; the dialog joins those that apply. */
      changes: (n: number, tabs: number, tables: readonly string[]) => {
        const where = tables.length > 0 ? ` (${windowCloseTables(tables)})` : "";
        return `${n.toLocaleString("en-US")} pending ${n === 1 ? "change" : "changes"} in ${tabs} ${tabs === 1 ? "tab" : "tabs"}${where} ${n === 1 ? "is" : "are"} not committed and will be discarded.`;
      },
      changesUnsure: (n: number, tabs: number, tables: readonly string[]) => {
        const where = tables.length > 0 ? ` (${windowCloseTables(tables)})` : "";
        return n > 0
          ? `${n.toLocaleString("en-US")} pending ${n === 1 ? "change" : "changes"} in ${tabs} ${tabs === 1 ? "tab" : "tabs"}${where}: a commit is still running or its outcome is unknown, so closing now may leave it applied or rolled back.`
          : `A commit is still running or its outcome is unknown${where}, so closing now may leave it applied or rolled back.`;
      },
      queries: (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "query is" : "queries are"} still running and will be cancelled.`,
      transfers: (n: number) =>
        `${n.toLocaleString("en-US")} ${n === 1 ? "import or export is" : "imports or exports are"} still in progress and will be cancelled.`,
      /** The pending state could not be read: nothing is known about what would be lost. */
      unchecked: "TableMax could not check what is pending in this window: closing may lose changes or interrupt work.",
      saveFailed: "The session could not be saved: this window's tabs may not come back at the next start.",
      /**
       * #585: macOS asked to quit for a log out, restart or shut down, and this question stopped
       * it. It does not resume by itself, whatever the answer.
       */
      systemStopped: "The log out, restart or shut down of macOS was stopped: once you have chosen, start it again.",
    },
    // Plan 4 review fixes: the restored database could not be selected again.
    databaseFallback: (wanted: string, actual: string | null) =>
      `Database ${wanted} is unavailable: connected to ${actual ?? "the default database"} instead, and its table tabs were closed.`,
  },
  palette: {
    label: "Command palette",
    inputLabel: "Search objects, tabs and connections; type > for actions",
    placeholder: "Search objects, tabs and connections, or type > for actions…",
    schemaPlaceholder: "Pick a schema…",
    databasePlaceholder: "Pick a database…",
    objects: "Objects",
    tabs: "Tabs",
    connections: "Connections",
    actions: "Actions",
    empty: "No results",
    loading: "Loading…",
    loadFailed: "Could not load objects",
    loadSubFailed: "Could not load the list",
    switchFailed: "Could not switch database",
    truncated: (shown: number, total: number) =>
      `Showing the first ${shown} of ${total}. Keep typing to narrow the list.`,
    action: {
      newQuery: "New SQL tab",
      closeTab: "Close tab",
      nextTab: "Next tab",
      previousTab: "Previous tab",
      newConnection: "New connection",
      showConnections: "Show connections",
      openSqliteFile: "Open SQLite file…",
      changeSchema: "Change schema…",
      changeDatabase: "Change database…",
      // User management plan, Task 5 (no shortcut).
      users: "Users and Privileges",
      format: "Format query",
      toggleComment: "Toggle comment",
      toggleSidebar: "Toggle sidebar",
      reloadCatalog: "Reload catalog",
      // Plan 4 Task 8
      openHistory: "Open history",
      // #154
      goBack: "Go back",
      goForward: "Go forward",
      discardChanges: "Discard changes",
      previewChanges: "Preview SQL",
      reloadTab: "Reload tab",
      processList: "Process List",
      // Split view (#267).
      splitRight: "Split Pane Right",
      splitDown: "Split Pane Down",
      closeSplit: "Close Split Pane",
      focusOtherPane: "Focus Other Pane",
      moveTabToOtherPane: "Move Tab to Other Pane",
      // Metrics boards (no shortcut, spec M16).
      metricsBoard: "Metrics Board",
      // ER diagrams, Task 8
      openDiagram: "Open ER Diagram",
      // ER diagrams, Task 11
      showTableInDiagram: "Show Table in Diagram",
      // Distribution plan, Task 13 (no shortcut; also the macOS menu item).
      checkForUpdates: "Check for Updates…",
      // Import / export, Task 9 (no shortcut): the active table tab's rows, through its filters.
      exportTable: "Export Table…",
      exportResult: "Export Result…",
      // Import / export, Task 12 (no shortcut): into the active table tab's table, or one chosen.
      importCsv: "Import CSV…",
    },
  },
  /**
   * Updates (distribution plan, Task 13): the Settings group, the question of the second
   * launch, the update dialog and its warning before the restart. Release notes come from
   * the manifest and are shown as plain text, never as markup.
   */
  updates: {
    group: "Updates",
    autoCheck: "Check for updates automatically",
    autoCheckHint:
      "Once a day, TableMax reads a public file on GitHub to see whether a new version is out. Nothing about you or your databases is sent.",
    checkNow: "Check Now",
    checking: "Checking for updates…",
    lastChecked: (when: string) => `Last checked: ${when}`,
    neverChecked: "Last checked: Never",
    upToDate: (version: string) => `TableMax ${version} is the latest version.`,
    checkFailed: (message: string) => `Could not check for updates: ${message}`,
    /** The question of the second launch (`UpdateQuestion`). */
    questionTitle: "Check for updates automatically?",
    questionBody:
      "TableMax can look for a new version once a day. It only reads a public file on GitHub: nothing about you or your databases is sent.",
    questionHint: "You can change this later in Settings, General.",
    checkAutomatically: "Check Automatically",
    dontCheck: "Don't Check",
    /** The update dialog. */
    dialogTitle: "Software Update",
    availableTitle: "A new version of TableMax is available",
    available: (version: string, current: string) => `TableMax ${version} is available — you have ${current}.`,
    notes: "Release notes",
    noNotes: "This version has no release notes.",
    skip: "Skip This Version",
    remindLater: "Remind Me Later",
    install: "Install Update",
    copyLink: "Copy Download Link",
    downloadPage: "Download page",
    downloadPageHint: "This copy of TableMax was installed from a package: download the new version from its release page.",
    linkCopied: "Link copied.",
    linkCopyFailed: "Could not copy the link: select it and copy it by hand.",
    unsupported: "This copy of TableMax cannot install updates itself.",
    progressLabel: "Download progress",
    /** Announced at the start, every 25 % and the end of a download, never at every tick. */
    downloadMilestone: (percent: number) => `Downloading the update: ${percent}%`,
    downloadingUnknown: "Downloading the update…",
    cancel: "Cancel",
    downloadCancelled: "Download cancelled.",
    ready: "The update is downloaded and verified. TableMax restarts to install it.",
    restart: "Restart to Update",
    installing: "Installing the update…",
    downloadFailed: (message: string) => `The download failed: ${message}`,
    installFailed: (message: string) => `The update could not be installed: ${message}`,
    sessionSaveFailed:
      "Your open tabs could not be saved, so TableMax did not restart. Try again, or close the tabs you need to keep first.",
    tryAgain: "Try Again",
    ok: "OK",
    close: "Close",
    /** The warning before the restart, when work would be lost or interrupted. */
    warnTitle: "Restart TableMax now?",
    warnTabs: (n: number) => (n === 1 ? "1 tab has unsaved changes" : `${n} tabs have unsaved changes`),
    warnUnsure: "a commit has not finished, or its outcome is not known",
    warnQueries: (n: number) => (n === 1 ? "1 query is running" : `${n} queries are running`),
    warnSessions: (n: number) =>
      n === 1
        ? "1 SQL tab holds a session: an open transaction in it is rolled back"
        : `${n} SQL tabs hold a session: an open transaction in them is rolled back`,
    warnTransfers: (n: number) => (n === 1 ? "1 export or import is running" : `${n} exports or imports are running`),
    warnMessage: (parts: string[]) =>
      `${parts.join("; ")}. Restarting to install the update loses or interrupts this work.`,
    warnConfirm: "Restart Anyway",
    warnCancel: "Cancel",
  },
  // Plan 4 Task 8: query history panel (right side of the SQL tab).
  history: {
    label: "Query history",
    list: "History entries",
    search: "Search history",
    searchPlaceholder: "Search for query…",
    empty: "No history yet",
    noMatch: "No matching query",
    loading: "Loading…",
    loadFailed: "Could not load the history",
    clearFailed: "Could not clear the history",
    itemHint: "Click to open in a new SQL tab; right-click for more",
    deleteFailed: "Could not delete the entry",
    copyFailed: "Could not copy the query",
    menuLabel: "History actions",
    duration: (ms: number) => `${ms.toLocaleString("en-US")} ms`,
    rows: (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "row" : "rows"}`,
    /** Relative date ("2 minutes ago", "now"). */
    relative: (value: number, unit: Intl.RelativeTimeFormatUnit) =>
      new Intl.RelativeTimeFormat("en-US", { numeric: "auto" }).format(value, unit),
    clear: "Clear history",
    clearTitle: "Clear history?",
    clearBody: (connection: string) =>
      `Delete every query recorded for ${connection}? The history may hold sensitive values. This cannot be undone.`,
    clearConfirm: "Clear",
    cancel: "Cancel",
  },
  // Plan 4 Task 8: saved queries (the sidebar's Queries tab since the redesign).
  savedQueries: {
    label: "Saved queries",
    search: "Search saved queries",
    searchPlaceholder: "Search for query…",
    noMatch: "No matching query",
    menuLabel: "Saved query actions",
    empty: "No saved queries",
    loadFailed: "Could not load the saved queries",
    save: "Save",
    saveHint: "Save the query",
    open: (name: string) => `Open ${name}`,
    linked: (name: string) => `Saved as ${name}`,
    modified: "Modified since last save",
    modifiedDot: "●",
    saveTitle: "Save query",
    renameTitle: "Rename saved query",
    nameLabel: "Name",
    saveConfirm: "Save",
    renameConfirm: "Rename",
    cancel: "Cancel",
    replaceTitle: "Replace saved query?",
    replaceBody: (name: string) => `A saved query named ${name} already exists. Replace it?`,
    replaceConfirm: "Replace",
    deleteTitle: "Delete saved query?",
    deleteBody: (name: string) => `Delete the saved query ${name}? Open tabs keep their text.`,
    deleteConfirm: "Delete",
    saveFailed: (message: string) => `Could not save the query: ${message}`,
    actionFailed: (message: string) => `Saved queries: ${message}`,
  },
  /** Recent and favorite queries of a collection tab (MongoDB query bar, History button). */
  queryHistory: {
    button: "History",
    buttonHint: "Recent and favorite queries of this collection",
    label: "Query history",
    favorites: "Favorites",
    recent: "Recent",
    loading: "Loading…",
    loadFailed: "Could not load the query history",
    empty: "No query run on this collection yet",
    noRecent: "No recent query",
    /** The summary of a query whose filter is empty. */
    emptyFilter: "{}",
    /** The other inputs of a query, in its one-line summary ("sort {a: 1}"). */
    parts: {
      project: "project",
      sort: "sort",
      collation: "collation",
      hint: "hint",
      skip: "skip",
      limit: "limit",
      maxTimeMs: "max time",
    },
    part: (label: string, text: string) => `${label} ${text}`,
    partSeparator: " · ",
    /** A summary cut for display (the whole query is recalled). */
    cut: "…",
    recallHint: "Put this query in the bar and run it",
    saveFavorite: "Save as favorite",
    /** The star's hint once the collection holds MAX_FAVORITES favorites. */
    favoritesFull: "At most 100 favorites per collection: remove one first",
    rename: "Rename favorite",
    unfavorite: "Remove from favorites",
    nameLabel: "Favorite name",
    save: "Save",
    cancel: "Cancel",
    actionFailed: (message: string) => `Could not change the favorite: ${message}`,
    clear: "Clear history",
    clearHint: "Delete the recent queries of this collection; favorites stay",
    clearQuestion: "Delete the recent queries of this collection? They may hold sensitive values. Favorites stay.",
    clearConfirm: "Clear",
    clearFailed: "Could not clear the history",
  },
  /** Context menu of a saved query or a history entry (the sidebar's Queries and History). */
  sqlMenu: {
    run: "Run",
    copy: "Copy",
    insert: "Insert into SQL editor",
    rename: "Rename…",
    delete: "Delete",
  },
  /** A metrics board's layout grid (features/boards/BoardGrid): keyboard moves and their announcements. */
  boardLayout: {
    move: (title: string) => `Move ${title}`,
    resize: (title: string) => `Resize ${title}`,
    /** Read after the Move and Resize buttons' names. */
    moveHint: "Arrow keys move the widget by one cell",
    resizeHint: "Arrow keys change the widget's size by one cell",
    /** Announced after each step; columns and rows count from 1. */
    position: (title: string, column: number, row: number) => `${title}: column ${column}, row ${row}`,
    size: (title: string, columns: number, rows: number) => `${title}: ${columns} columns by ${rows} rows`,
  },
  /** The unified toolbar at the top of the window (features/chrome). */
  toolbar: {
    groups: {
      navigation: "Sidebar and connection",
      changes: "Pending changes",
      database: "Safe mode, database and SQL",
      search: "Reload and Open anything",
      panels: "Panels",
    },
    sidebar: "Toggle sidebar",
    connection: "Connection",
    discard: "Discard changes",
    preview: "Preview SQL",
    commit: "Commit changes",
    /** The pending count on Commit, above 99. */
    pendingCountMax: "99+",
    safeMode: (mode: string) => `Safe mode: ${mode}`,
    safeModeMenu: "Safe mode",
    /** The button of a document connection saved with Confirm all queries (it confirms nothing). */
    safeModeNotApplicable: "Safe mode: confirm all queries does not apply, this connection is read only",
    safeModeLater: "A looser mode applies the next time the connection opens.",
    /** Closes the message of a failed safe mode save. */
    dismissError: "Dismiss",
    database: "Open a database",
    sql: "Open SQL editor",
    sqlText: "SQL",
    reload: "Reload",
    openAnything: "Open anything",
    rowDetails: "Row details",
  },
  /**
   * Labels of the macOS application menu, built by Rust (src-tauri/src/menu.rs), which
   * reads the same file.
   */
  menu: macosMenu.labels,
  /**
   * Native dialogs shown by Rust when no page can show anything (src-tauri/src/close_gate.rs:
   * a window that does not answer its close request, #795; src-tauri/src/setup_failure.rs:
   * a start that failed before any window, #736), which read the same file.
   */
  nativeDialogs,
  /** Buttons of the frameless window (features/chrome/WindowControls). */
  window: {
    controls: "Window",
    minimize: "Minimize",
    maximize: "Maximize",
    restore: "Restore",
    close: "Close",
    /**
     * The window's content failed to render (RootErrorBoundary, #581): the panel shown in its
     * place. No raw error text by default (it may quote data); details on request.
     */
    failed: "This window could not be shown.",
    failedLost:
      "Reload window closes this window's connections and stops running queries and exports: changes not yet committed in a table are lost, and open transactions are not committed (a structure change under way may stay partly applied on MySQL and MariaDB). The saved connections and the tabs of your last saved session come back; each connects again when you open it.",
    failedClose: "Close window ends the same way, then closes the window.",
    failedReload: "Reload window",
    /** Second reload: for a crash that comes back with the saved session (#700). */
    failedReloadWithoutSession: "Reload without session",
    failedReloadWithoutSessionHint:
      "Reload without session does the same but opens none of the saved tabs, and the window then saves no session: the saved one is kept and opens again at the next start.",
    failedCloseWindow: "Close window",
    failedShowDetails: "Show details",
    failedHideDetails: "Hide details",
    failedUnknown: "Unknown error",
    /** The console line logged with the error (not shown in the window). */
    failedLog: "TableMax: the window's content failed to render",
  },
  /**
   * "Copy the saved queries" (#810): the query tabs' names and SQL of the saved session, read
   * as text and put on the clipboard, for a session that crashes the window. Nothing is restored.
   */
  sessionQueriesCopy: {
    copy: "Copy the saved queries",
    hint: "Copies the name and text of the saved session's query tabs only (no connection, no secret, nothing is opened or run).",
    copied: (n: number, partial: boolean) =>
      `${n} saved ${n === 1 ? "query" : "queries"} copied${partial ? "; part of the session could not be read" : ""}.`,
    none: "No query text could be read from the saved session.",
    failed: "The saved queries could not be copied.",
  },
  /** The window runs after "Reload without session" and saves no session (#735). */
  sessionSkipped: {
    notice:
      "This window was reloaded without the saved session and does not save its tabs: the saved session is kept as it was and opens again at the next start.",
    /** Replaces the kept session with this window's tabs. */
    saveThisWindow: "Save this window's tabs instead",
  },
  statusPill: {
    separator: " : ",
    /** The connection's tag, at the start of the pill. */
    tags: { local: "LOCAL", dev: "DEV", staging: "STAGING", prod: "PROD" },
    /** Between the tag and the text in the pill's accessible name. */
    tagSeparator: " | ",
    /** Said when the connection goes through an SSH tunnel. */
    ssh: "SSH",
    connecting: (name: string) => `Connecting to ${name}…`,
    reconnecting: (name: string) => `Reconnecting to ${name}…`,
    error: (name: string) => `${name} : connection failed`,
    disconnected: (name: string) => `${name} : disconnected`,
    /** Tooltip of a failed connection: the text, then why. */
    errorTitle: (text: string, message: string) => `${text}\n${message}`,
    /** Network throughput units (1 KB = 1000 B), smallest first. */
    rateUnits: ["B/s", "KB/s", "MB/s", "GB/s"],
    rate: (value: string, unit: string) => `${value} ${unit}`,
    /** The throughput in the pill's accessible name. */
    rateLabel: (rate: string) => `network ${rate}`,
  },
  /**
   * The permanent TLS indicator of a saved connection outside its form (#602): the list row,
   * the status pill and its popover, the open-connections tile. Its tooltip adds the
   * consequence (`tls.cleartextConsequence` / `tls.unverifiedConsequence`).
   */
  tlsIndicator: {
    /** disable (or a prefer the engine does not have) on a remote host, no SSH tunnel. */
    cleartext: "Not encrypted",
    /** prefer on a remote host, no SSH tunnel: the session may have fallen back to clear text. */
    maybeCleartext: "Encryption not guaranteed",
    /** require on a remote host, no SSH tunnel. */
    unverified: "Certificate not verified",
    /** The tooltip: the state, then what it means. */
    tip: (label: string, consequence: string) => `${label}. ${consequence}`,
    /**
     * What the open session's handshake negotiated (#612), in the connection popover's TLS
     * row when no indicator already says it.
     */
    session: {
      verified: "Encrypted, certificate verified",
      /** verify-ca: the chain is checked, not the name of the host that presents it. */
      verifiedCa: "Encrypted, certificate issuer checked, host name not checked",
      unverified: "Encrypted, certificate not verified",
      /**
       * prefer that got TLS: true of the browse connection now; a later one (a query tab, a
       * rebuilt connection) runs its own prefer and may fall back to clear text.
       */
      encryptedNowOnly: "This connection is encrypted now; later ones may not be",
      off: "Not encrypted",
      /** Through an SSH tunnel: the tunnel encrypts up to the SSH server, not beyond it. */
      offPastSsh: "Not encrypted past the SSH server",
    },
  },
  connectionPopover: {
    label: "Connection details",
    engine: "Engine",
    server: "Server",
    host: "Host",
    file: "File",
    user: "User",
    database: "Database",
    tls: "TLS",
    overSsh: (host: string) => `over SSH via ${host}`,
    none: "—",
    edit: "Edit",
    reconnect: "Reconnect",
    disconnect: "Disconnect",
  },
  /** ER diagrams (plan 2026-12-08-tablemax-er-diagrams-01): each task fills its own block. */
  diagram: {
    // Task 7
    scene: {
      /** The last row of a table box that does not show every column. */
      moreColumns: (n: number) => `+ ${n.toLocaleString("en-US")} more ${n === 1 ? "column" : "columns"}`,
      /** Under the name of a referenced table that the schema does not have. */
      notFound: "not found",
      /** The end of a name cut to fit its box. */
      ellipsis: "…",
    },
    // Task 8
    tab: {
      /** The tab's title until the user renames it. */
      title: (schema: string) => `Diagram: ${schema}`,
      reading: "Reading schema…",
      cancel: "Cancel",
      cancelled: "Cancelled",
      retry: "Retry",
      reload: "Reload",
      counts: (tables: number, links: number) =>
        `${tables.toLocaleString("en-US")} ${tables === 1 ? "table" : "tables"} · ${links.toLocaleString("en-US")} ${
          links === 1 ? "relationship" : "relationships"
        }`,
      /** A restored tab on a connection that does not draw diagrams (another driver, the flag removed). */
      unavailable: "ER diagrams are not available on this connection.",
      unavailableHint: "Close this tab, or open it again on a connection that supports them.",
      /** A graph over the table cap that the backend let through: nothing of it is kept. */
      tooManyTables: (tables: number, max: number) =>
        `This schema has ${tables.toLocaleString("en-US")} tables; diagrams show up to ${max.toLocaleString("en-US")}.`,
      /** A graph within the table cap whose columns or relationships are past what the tab keeps. */
      tooLarge: "This schema is too large to draw.",
      /** The end of a backend message cut to what the tab keeps. */
      ellipsis: "…",
    },
    // Task 9
    canvas: {
      /** The tab's toolbar and its group of view controls. */
      toolbar: "Diagram",
      viewGroup: "View",
      zoomOut: "Zoom Out",
      zoomIn: "Zoom In",
      /** The zoom level, the text of the button that resets it. */
      zoomPercent: (zoom: number) => `${Math.round(zoom * 100)}%`,
      /** That button's name: its text, then what it does. */
      zoomReset: (percent: string) => `Zoom ${percent}, reset to 100%`,
      zoomResetHint: "Actual Size (100%)",
      /** Said politely once a change of zoom settles. */
      zoomAnnounce: (percent: string) => `Zoom ${percent}`,
      fit: "Fit",
      fitHint: "Show the whole diagram",
      keysOnly: "Keys Only",
      keysOnlyHint: "Show only primary and foreign key columns",
      refresh: "Refresh",
      refreshHint: "Read the schema again",
      openData: "Open Data",
      openDataHint: "Open the selected table's data (or double-click it)",
      /** After "Open Data" in its name, for a screen reader: the table it opens. */
      openDataOf: (table: string) => `: ${table}`,
      /** The tables are being placed (in a worker). */
      layingOut: "Laying out…",
      layoutCancelled: "Layout cancelled",
      layoutFailed: "The diagram could not be laid out.",
      /** A schema read without a single table. */
      empty: "This schema has no tables.",
    },
    // Task 10
    layout: {
      reset: "Reset Layout",
      resetHint: "Forget the saved positions and arrange the tables again",
      /** New tables of a saved layout, placed beside it (said once). */
      placed: (n: number) =>
        `${n.toLocaleString("en-US")} new ${n === 1 ? "table" : "tables"} placed on the right. Reset Layout to rearrange.`,
      /** Saved tables that overlapped with the boxes of the other "Keys only" mode (said once). */
      separated: (n: number) =>
        `${n.toLocaleString("en-US")} ${n === 1 ? "table" : "tables"} moved to the right to avoid overlap. Reset Layout to rearrange.`,
    },
    // Task 11
    panel: {
      /** The toolbar's group of find and neighbours controls. */
      findGroup: "Find",
      find: "Find table",
      findPlaceholder: "Find table",
      /** After a search: how many tables it found (said politely). */
      found: (n: number) => (n === 0 ? "No tables found" : `${n.toLocaleString("en-US")} ${n === 1 ? "table" : "tables"} found`),
      neighbours: "Neighbours",
      neighboursHint: "Show only the selected table and the tables it is linked to",
      /** The depth choice of the neighbours view: how many links away. */
      depth: "Depth",
      depthOption: (n: 1 | 2) => (n === 1 ? "1 link away" : "2 links away"),
      /** Said in the status line while the neighbours view is shown. */
      neighboursOf: (table: string) => `Neighbours of ${table}`,
      notSaved: "Positions in this view are not saved",
      /** The neighbours of a table the diagram does not have (dropped since, a view): every table is shown. */
      notInDiagram: (table: string) => `${table} is not in this diagram; showing all tables`,
      allTablesHint: "Show every table of the schema again",
      /** The button that shows or hides the panel, and the panel itself. */
      toggle: "Tables Panel",
      toggleHint: "Show or hide the list of tables",
      label: "Tables",
      resize: "Resize the tables panel",
      list: "Tables",
      noMatch: "No tables match",
      /** A table of another schema, or one the schema does not have, in the list. */
      external: "other schema",
      missing: "not found",
      details: (table: string) => `Details of ${table}`,
      noSelection: "Select a table to see its columns and relationships.",
      columns: "Columns",
      colName: "Name",
      colType: "Type",
      colKey: "Key",
      colNullable: "Nullable",
      yes: "Yes",
      no: "No",
      pk: "PK",
      fk: "FK",
      moreColumns: (n: number) => `${n.toLocaleString("en-US")} more ${n === 1 ? "column" : "columns"} not shown`,
      references: "References",
      referencedBy: "Referenced by",
      none: "None",
      /** One relationship's button: the other table, the key's name and its columns. */
      relation: (table: string, key: string, columns: string) => `${table} · ${key} (${columns})`,
      openData: "Open Data",
      openStructure: "Open Structure",
      showNeighbours: "Show Neighbours",
      /** After Open Data / Open Structure in their names, for a screen reader: the table. */
      of: (table: string) => `: ${table}`,
      notes: "Notes",
    },
    // Task 12
    keyboard: {
      /** What a screen reader calls the canvas area (a list box of tables underneath). */
      roleDescription: "diagram",
      /** The canvas area's name. */
      area: (schema: string, tables: number, relationships: number) =>
        `Diagram of schema ${schema}: ${tables.toLocaleString("en-US")} ${tables === 1 ? "table" : "tables"}, ` +
        `${relationships.toLocaleString("en-US")} ${relationships === 1 ? "relationship" : "relationships"}`,
      /** Read once when the area takes the focus: its keys. */
      help:
        "Arrow keys move between tables, Home and End go to the first and last by name. " +
        "Enter opens the table's data, Space selects it, Escape clears the selection. " +
        "Shift with an arrow key moves the table. Plus and minus zoom, 0 fits the diagram. " +
        "Typing any other character searches; to search for a name that starts with 0, type in the Find field. " +
        "Tab leaves the diagram.",
      /** A table reached with the keyboard: its name, its columns and its relationships. */
      table: (name: string, columns: number, references: string, referencedBy: string) =>
        [
          `${name}, ${columns.toLocaleString("en-US")} ${columns === 1 ? "column" : "columns"}`,
          references ? `references ${references}` : "",
          referencedBy ? `referenced by ${referencedBy}` : "",
        ]
          .filter(Boolean)
          .join(", "),
      /** A table of another schema, and one the schema does not have, after their name. */
      otherSchema: (name: string) => `${name}, other schema`,
      notFound: (name: string) => `${name}, not found`,
      /** A list of at most three table names, and how many are left out. */
      names: (names: string[], more: number) =>
        more > 0
          ? `${names.join(", ")} and ${more.toLocaleString("en-US")} more`
          : names.length > 1
            ? `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`
            : (names[0] ?? ""),
      /** An arrow key with no table that way: the focus stays. */
      noTable: (dir: "left" | "right" | "up" | "down") =>
        dir === "left"
          ? "No table to the left"
          : dir === "right"
            ? "No table to the right"
            : dir === "up"
              ? "No table above"
              : "No table below",
      /** Shift + arrow keys moved a table (said once the keys rest). */
      moved: (name: string) => `${name} moved`,
      /** Space selected the focused table; Escape cleared the selection. */
      selected: (name: string) => `${name} selected`,
      selectionCleared: "Selection cleared",
    },
    // Task 14
    export: {
      /** The toolbar's menu button and its menu. */
      button: "Export",
      hint: "Save the diagram as an image",
      menu: "Export diagram",
      png: "PNG Image…",
      svg: "SVG Image…",
      /** Why the menu's items are off while an image is made. */
      busy: "An export is in progress",
      /** The suggested file name (no extension): the schema's diagram, or a table's neighbours. */
      fileName: (schema: string) => `${schema}-diagram`,
      neighboursFileName: (table: string) => `${table}-neighbours`,
      /** Said once when the image starts. */
      rendering: "Rendering…",
      progress: (done: number, total: number) =>
        `Rendering… ${done.toLocaleString("en-US")} / ${total.toLocaleString("en-US")}`,
      cancel: "Cancel",
      cancelHint: "Stop making the image",
      cancelled: "Export cancelled",
      saving: "Saving…",
      saved: (file: string) => `Saved ${file}`,
      tooLargeForPng: "Too large for PNG; export as SVG.",
      tooLarge: (mib: number) => `Too large to export: the image would be over ${mib} MiB.`,
      failed: "The image could not be made.",
    },
  },
  /** The SVG charts of metrics board widgets (features/boards/charts). */
  charts: {
    /** A bar chart's summary, its accessible name after the widget title. */
    barSummary: (categories: number, series: number) =>
      `Bar chart, ${categories.toLocaleString("en-US")} ${categories === 1 ? "category" : "categories"}, ${series} series`,
    lineSummary: (points: number, series: number) =>
      `Line chart, ${points.toLocaleString("en-US")} ${points === 1 ? "point" : "points"}, ${series} series`,
    /** The chart's accessible name: the widget title (when there is one), then the summary. */
    label: (title: string, summary: string) => (title ? `${title}: ${summary}` : summary),
    legend: "Legend",
    /** A missing value (NULL) in the data table. */
    noValue: "—",
    /** The end of a category label cut to fit under its bar. */
    ellipsis: "…",
    /** Thousands, millions, billions, trillions on a value axis (25K, 1.5M). */
    compactUnits: ["K", "M", "B", "T"],
    months: ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
    /** Time axis labels: a day ("Dec 9"), a month ("Jan 2027"). */
    dayLabel: (month: string, day: number) => `${month} ${day}`,
    monthLabel: (month: string, year: number) => `${month} ${year}`,
  },
  widgets: {
    /** A widget whose query has not answered yet. */
    noData: "No data yet",
    noRows: "No rows",
    /** The statement ran but gave no result set (nothing a widget can show). */
    noResultSet: "The query returned no result set.",
    /** A value widget whose value column is not in the result. */
    noValue: "No value to show",
    /** A chart without a single number to draw. */
    noNumbers: "No numeric values to draw",
    /** A widget body that failed to draw (the board keeps running). */
    renderFailed: "This widget could not be drawn.",
    /** The backend kept only the first rows of the result. */
    truncated: (rows: number) => `Showing the first ${rows.toLocaleString("en-US")} rows`,
    missingColumns: (names: readonly string[]) =>
      `${names.length === 1 ? "Column" : "Columns"} not found: ${names.join(", ")}`,
    ignoredValues: (n: number) =>
      `${n.toLocaleString("en-US")} ${n === 1 ? "value is not a number and was" : "values are not numbers and were"} left out`,
    barsCapped: (shown: number, total: number) =>
      `Showing the first ${shown.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} categories`,
    rowsWithoutX: (n: number) =>
      `${n.toLocaleString("en-US")} ${n === 1 ? "row has" : "rows have"} no X value and ${n === 1 ? "was" : "were"} left out`,
    /** The X column of a "Time of refresh" line chart, in its data table. */
    refreshTime: "Time",
    showData: "Show data",
    showChart: "Show chart",
    /** The data table of a chart (its caption and its scrolling region), after the widget title. */
    chartData: (title: string) => (title ? `${title}: data` : "Chart data"),
    /** The list of notes under a widget (rows cut, columns not found…). */
    notes: "Notes",
  },
  /** The widget editor dialog (features/boards/WidgetEditor). */
  widgetEditor: {
    titleLabel: "Title",
    typeLabel: "Type",
    kind: { value: "Value", table: "Table", bar: "Bar", line: "Line" },
    queryLabel: "Query",
    /** Read after the Query field's name. */
    queryHint: "One read statement (SELECT, WITH, SHOW, EXPLAIN…). The database checks it when you run or save.",
    refreshLabel: "Refresh",
    refreshOff: "Off",
    /** A refresh rate: "5 s", "1 min", "30 min". */
    refreshEvery: (secs: number) => (secs % 60 === 0 ? `${secs / 60} min` : `${secs} s`),
    run: "Run",
    /** The Run button's tooltip. */
    runHint: "Run the query and preview the widget",
    running: "Running…",
    save: "Save",
    saving: "Saving…",
    cancel: "Cancel",
    /** Save's tooltip once the widget is saved and nothing changed since. */
    saved: "Saved",
    previewLabel: "Preview",
    previewEmpty: "Run the query to preview the widget.",
    /** The preview shows the result of a text that was edited since. */
    previewStale: "The query changed since this preview.",
    columnsLabel: "Columns",
    labelColumn: "Label column",
    valueColumn: "Value column",
    valueColumns: "Value columns",
    automatic: "Automatic",
    /** Under "Value columns": the limit, and what no choice means. */
    valueColumnsHint: (max: number) => `Tick up to ${max}. With none ticked, the numeric columns are drawn.`,
    /** A chosen column the last result does not have. */
    notInResult: (name: string) => `${name} (not in the result)`,
    /** No result yet: only the columns already chosen are listed. */
    columnsHint: "Run the query to list its columns.",
    /** What the widget does with a chosen column the query stops returning (WidgetBody does it). */
    missingHint:
      "If the query stops returning a chosen column, the widget names it in a note: a missing value column is left out, a missing label column falls back to the automatic one.",
    columnsCut: (shown: number) => `Showing the first ${shown.toLocaleString("en-US")} columns.`,
    xAxisLabel: "X axis",
    xAxisColumn: "Column",
    xAxisRefreshTime: "Time of refresh",
    xAxisRefreshTimeHint: "Each refresh adds the first row of the result as one point.",
    // ---- Problems, each with its limit (the numbers of board-limits.json) ----
    titleEmpty: "Give the widget a title.",
    titleTooLong: (chars: number, max: number) =>
      `The title is ${chars.toLocaleString("en-US")} characters long; the limit is ${max.toLocaleString("en-US")}.`,
    titleControl: "The title holds a control character (a tab or a line break, for example).",
    /** Not an error: the backend takes these characters. `shown` has each of them replaced by a mark. */
    titleInvisible: (shown: string) => `This title holds invisible or direction-changing characters. As written: ${shown}`,
    sqlEmpty: "Write the widget's query.",
    sqlTooLong: (bytes: number, max: number) =>
      `The query is ${bytes.toLocaleString("en-US")} bytes long; the limit is ${max.toLocaleString("en-US")} bytes.`,
    /** A paste or an edit that would have taken the text over the limit: nothing was inserted. */
    sqlNotInserted: (max: number) =>
      `That text was not inserted: a widget query holds at most ${max.toLocaleString("en-US")} bytes.`,
    /** A stored query too long to open in the editor. */
    sqlTooLongToEdit: (bytes: number, max: number) =>
      `This query is ${bytes.toLocaleString("en-US")} bytes long, over the limit of ${max.toLocaleString("en-US")} bytes: it cannot be edited here.`,
    sqlClear: "Clear the query",
    refreshNotAChoice: (min: string, max: string) => `Pick Off or one of the listed rates, from ${min} to ${max}.`,
    tooManyValueColumns: (max: number) => `A widget draws at most ${max} value columns.`,
    columnNameTooLong: (max: number) => `A chosen column has a name longer than ${max} characters.`,
    tooManyWidgets: (max: number) => `A board holds at most ${max} widgets.`,
    /** The backend refused the preview (not a read statement, for example): nothing ran. */
    previewRefused: (message: string) => `The preview was refused: ${message}`,
    previewFailed: (message: string) => `The preview failed: ${message}`,
    saveFailed: (message: string) => `The widget was not saved: ${message}`,
    discardTitle: "Discard changes?",
    discardBody: "Your changes to this widget will be lost.",
    discardConfirm: "Discard",
    discardCancel: "Keep Editing",
    /** Cancel or Escape while the save has not answered yet. */
    leaveSavingTitle: "Still saving",
    leaveSavingBody: "The save has not answered yet. If you close now and it fails, your changes to this widget are lost.",
    leaveSavingConfirm: "Close Anyway",
    leaveSavingCancel: "Keep Waiting",
  },
  /** Errors the metrics board runner makes itself (features/boards/useBoardRunner). */
  boardRunner: {
    /** A query, or the opening of the session, that got no answer before the runner's deadline. */
    noAnswer: (seconds: number) => `The database did not answer within ${seconds} s`,
    /** A preview given up because its board tab was left or closed (error kind `cancelled`). */
    cancelled: "query cancelled",
  },
  /** The Metrics Board tab and its list of boards (features/boards/BoardTab, BoardList). */
  boards: {
    /** The tab's title until a board is shown. */
    tabTitle: "Metrics Board",
    listLabel: "Boards",
    /** The listbox inside that section. */
    listboxLabel: "Board list",
    newBoard: "New Board",
    rename: "Rename",
    duplicate: "Duplicate",
    delete: "Delete",
    /** Rename, Duplicate and Delete without a board selected. */
    selectFirst: "Select a board first",
    /** The name of a new board: "Board 1", "Board 2"… */
    defaultName: (n: number) => `Board ${n}`,
    /** The name of a duplicate: "Sales copy", then "Sales copy 2"… */
    copyName: (name: string, n: number) => (n <= 1 ? `${name} copy` : `${name} copy ${n}`),
    /** A stored board whose name is empty. */
    unnamed: "Untitled board",
    widgetCount: (n: number) => (n === 1 ? "1 widget" : `${n.toLocaleString("en-US")} widgets`),
    /** A row of the list as it is read: its name, then its count ("Board 52, 0 widgets", never "Board 520 widgets"). */
    rowLabel: (name: string, count: string) => `${name}, ${count}`,
    renameLabel: "Board name",
    nameEmpty: "Name the board.",
    nameTaken: (name: string) => `A board named "${name}" already exists.`,
    deleteTitle: "Delete board",
    deleteBody: (name: string, widgets: number) =>
      widgets === 0
        ? `Delete "${name}"? This cannot be undone.`
        : `Delete "${name}" and its ${widgets === 1 ? "widget" : `${widgets.toLocaleString("en-US")} widgets`}? This cannot be undone.`,
    deleteConfirm: "Delete",
    cancel: "Cancel",
    loading: "Loading…",
    retry: "Try again",
    listFailed: (message: string) => `Could not load the boards: ${message}`,
    listCut: (shown: number) => `Showing the first ${shown.toLocaleString("en-US")} boards.`,
    empty: "No boards yet",
    emptyHint: "Create one with New Board.",
    /** Announced after each change of the list. */
    created: (name: string) => `${name} created`,
    renamed: (name: string) => `Renamed to ${name}`,
    duplicated: (name: string) => `${name} created`,
    deleted: (name: string) => `${name} deleted`,
    actionFailed: (message: string) => `Boards: ${message}`,
    changedElsewhere: "This board was changed in another tab; it was reloaded.",
    /** The board a restored tab showed is not in the list any more; another one is shown. */
    missing: "The board this tab showed no longer exists.",
    foreign: "This board belongs to another connection.",
    unreadable: "This board could not be read.",
    loadFailed: (message: string) => `Could not load the board: ${message}`,
    saveFailed: (message: string) => `Could not save the board: ${message}`,
    /** `board_save` got no answer in time (the change is given up). */
    saveNoAnswer: (seconds: number) => `the board store did not answer within ${seconds} s`,
    /** A save nobody waits for any more (its tab was closed or left): error kind `cancelled`. */
    saveCancelled: "save cancelled",
    noWidgets: "This board has no widgets yet.",
    choose: "Select a board in the list.",
    /** A board tab on a connection without metrics boards (restored from another version or connection kind). */
    unavailable: "Metrics boards are not available on this connection.",
    closeTab: "Close tab",
    /** The live board (features/boards/BoardTab): its bar, its banners. */
    toolbar: "Board actions",
    refreshAll: "Refresh All",
    pause: "Pause",
    resume: "Resume",
    /** The layout lock: no handles, no gestures (the widgets keep refreshing). */
    lock: "Lock layout",
    unlock: "Unlock layout",
    lockHint: "Lock the layout: widgets can no longer be moved or resized",
    unlockHint: "Unlock the layout",
    /** The board's state, next to its name. */
    paused: "Paused",
    /**
     * How many widgets show a failure or a refusal, said once for the board (its frames
     * carry their own message as plain text); "" when none.
     */
    problems: (failed: number, refused: number) => {
      const widgets = (n: number) => (n === 1 ? "1 widget" : `${n.toLocaleString("en-US")} widgets`);
      if (failed > 0 && refused > 0) return `${widgets(failed)} failed, ${refused.toLocaleString("en-US")} refused`;
      if (failed > 0) return `${widgets(failed)} failed`;
      return refused > 0 ? `${widgets(refused)} refused` : "";
    },
    /** A widget's refresh rate, in the confirmation of "confirm all queries". */
    rateOff: "refresh off",
    rateSeconds: (n: number) => `every ${n} s`,
    rateMinutes: (n: number) => `every ${n} min`,
    /** Which widget runs a query to confirm, and how often: "Orders today (every 5 s)". */
    confirmWidget: (title: string, rate: string) => `${title} (${rate})`,
    confirmWidgetSeparator: ", ",
    /** Why Refresh, Refresh All or Pause cannot act now (their tooltip). */
    off: {
      notStarted: "The board is not started",
      paused: "The board is paused",
      connectionLost: "The connection was lost",
      confirm: "The board waits for your confirmation",
      refused: "Edit the query to run it again",
      noWidgets: "This board has no widgets",
    },
    connectionLost: "Connection lost. The widgets are paused.",
    retryConnection: "Retry",
    /** Safe mode "confirm all queries": nothing runs before Start and its confirmation. */
    confirmAll: "This connection confirms every query.",
    confirmCount: (n: number) =>
      n === 1 ? "1 query waits for your confirmation." : `${n.toLocaleString("en-US")} queries wait for your confirmation.`,
    start: "Start",
    /** The scrolling area of the widgets. */
    widgetsLabel: "Widgets",
    /** One widget's frame (features/boards/WidgetFrame). */
    frame: {
      /** A widget saved without a title. */
      untitled: "Untitled widget",
      actions: "Widget actions",
      refresh: "Refresh",
      refreshing: "Refreshing…",
      loading: "Loading…",
      /** The age of the value shown: "Updated just now", "Updated 12 s ago", "Updated 5 min ago". */
      updatedNow: "Updated just now",
      updatedSeconds: (n: number) => `Updated ${n} s ago`,
      updatedMinutes: (n: number) => `Updated ${n} min ago`,
      updatedHours: (n: number) => `Updated ${n} h ago`,
      updatedDays: (n: number) => `Updated ${n} d ago`,
      /** The tooltip of that line: how long the query took. */
      took: (ms: number) => `Query took ${ms.toLocaleString("en-US")} ms`,
      /** The value shown is older than the last try (which failed, was refused or waits). */
      stale: "Stale",
      staleSeparator: " · ",
      failed: "Query failed:",
      retry: "Retry",
      /** That button's name (a board has one per failed widget, and its own Retry). */
      retryWidget: (title: string) => `Retry ${title}`,
      /** The backend refused the query (not a read): its reason follows. */
      refused: "Query refused:",
      refusedHint: "Edit the query to run it again.",
      needsConfirm: "Waiting for confirmation",
      /** The end of an error message cut to a bounded length. */
      ellipsis: "…",
    },
    /** Adding, editing, duplicating and deleting widgets (features/boards/BoardTab, boardEdits). */
    edit: {
      addWidget: "Add Widget",
      /** The widget editor's name. */
      addTitle: "Add Widget",
      editTitle: "Edit Widget",
      /** A widget's menu. */
      edit: "Edit",
      duplicate: "Duplicate",
      delete: "Delete",
      /** A new widget's title: "Widget 1", "Widget 2"… (the first one no widget of the board has). */
      defaultTitle: (n: number) => `Widget ${n}`,
      /** A duplicate's title: "Sales copy", then "Sales copy 2"… */
      copyTitle: (title: string, n: number) => (n <= 1 ? `${title} copy` : `${title} copy ${n}`),
      /** Why Add Widget and Duplicate are off. */
      full: (max: number) => `A board holds at most ${max} widgets`,
      locked: "Unlock the layout to add, duplicate or delete widgets",
      deleteTitle: "Delete widget",
      deleteBody: (title: string) => `Delete widget "${title}"? This cannot be undone.`,
      deleteConfirm: "Delete",
      cancel: "Cancel",
      /** The widget being edited was deleted in another tab: the dialog stays open. */
      gone: "This widget was deleted in another tab. Save adds it back to the board.",
      /** The widget being edited was edited in another tab meanwhile: the dialog stays open. */
      editedElsewhere: "This widget was changed in another tab. Save again to replace that version with yours.",
      /** The board changed elsewhere twice while the widget was being saved: the dialog stays open. */
      changedTwice: "The board was changed in another tab while your widget was being saved. Save to try again.",
      /** An edit that would change nothing on the board as it is now (never reported as saved). */
      notApplied: "This change could not be made on the board as it is now.",
      /** The board filled up (another tab) before a new widget or a duplicate could be added. */
      boardFull: (max: number) => `The board already holds ${max} widgets.`,
    },
  },
  /** The Process List dialog (server sessions; plan process-list-01). */
  processes: {
    title: "Process List",
    close: "Close",
    filter: "Filter processes",
    database: "Database",
    allDatabases: "All databases",
    hideIdle: "Hide idle",
    hideBackground: "Hide background",
    autoRefresh: "Auto refresh",
    autoRefreshOff: "Off",
    autoRefreshEvery: (seconds: number) => `${seconds} s`,
    refresh: "Refresh",
    loading: "Reading the process list…",
    count: (shown: number, total: number) =>
      `${shown.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} ${total === 1 ? "process" : "processes"}`,
    updatedAt: (time: string) => `Updated at ${time}`,
    gridLabel: "Processes",
    columns: {
      id: "ID",
      user: "User",
      host: "Host",
      database: "Database",
      application: "Application",
      state: "State",
      wait: "Waiting",
      seconds: "Time",
      transactionSeconds: "Transaction",
      query: "Query",
    },
    sortAsc: "▲",
    sortDesc: "▼",
    empty: "No process matches the filters.",
    loadFailed: (message: string) => `Could not read the process list: ${message}`,
    /** The reason given to `loadFailed` when the workspace is not connected. */
    disconnected: "the connection is closed",
    truncated: (read: number) =>
      `The server has more processes: only the first ${read.toLocaleString("en-US")} were read.`,
    capped: (shown: number, matching: number) =>
      `Showing the first ${shown.toLocaleString("en-US")} of ${matching.toLocaleString("en-US")} matching processes. Filter the list to see the others.`,
    rightsNote:
      "Only the sessions your account may see are listed: MySQL and MariaDB show other accounts' sessions only with the PROCESS privilege, and PostgreSQL hides other roles' statements without pg_read_all_stats.",
    statement: "Statement",
    statementOf: (id: number) => `Statement of process ${id}`,
    statementHint: "Select a process to read its whole statement.",
    noStatement: "This process shows no statement.",
    ellipsis: "…",
    duration: {
      seconds: (s: number) => `${s} s`,
      minutes: (m: number, s: number) => `${m} min ${String(s).padStart(2, "0")} s`,
      hours: (h: number, m: number) => `${h} h ${String(m).padStart(2, "0")} min`,
      days: (d: number, h: number) => `${d} d ${h} h`,
    },
    /** Stopping processes: the two actions, their confirmation and their results. */
    kill: {
      query: "Kill Query",
      connection: "Kill Connection",
      queryHint: "Stop the running statement of the selected processes; their sessions stay connected",
      connectionHint: "Close the sessions of the selected processes; their open transactions are rolled back",
      needSelection: "Select one or more processes first",
      noSession: "The process list is not connected",
      busy: "A kill is already in progress",
      title: {
        query: (n: number) => (n === 1 ? "Kill query?" : `Kill ${n.toLocaleString("en-US")} queries?`),
        connection: (n: number) => (n === 1 ? "Kill connection?" : `Kill ${n.toLocaleString("en-US")} connections?`),
      },
      consequence: {
        query: (n: number) =>
          n === 1
            ? "The running statement stops; the session stays connected."
            : "The running statements stop; the sessions stay connected.",
        connection: (n: number) =>
          n === 1
            ? "The session is closed and its open transaction is rolled back."
            : "The sessions are closed and their open transactions are rolled back.",
      },
      on: (connection: string) => `Connection ${connection}`,
      statements: (n: number) => (n === 1 ? "The statement that will be sent:" : "The statements that will be sent:"),
      /** Under a target the backend flags as a process of the server itself, not a client session. */
      backgroundTarget:
        "A server process, not a client session: stopping it can disturb replication, vacuuming or scheduled events.",
      /** One target: its id, then who it is as the list showed it when the confirmation opened. */
      target: (id: number, user: string | null, host: string | null, database: string | null) =>
        [`Process ${id}`, [user, host].filter(Boolean).join("@"), database].filter(Boolean).join(" · "),
      cancel: "Cancel",
      confirm: {
        query: (n: number) => (n === 1 ? "Kill Query" : `Kill ${n.toLocaleString("en-US")} Queries`),
        connection: (n: number) => (n === 1 ? "Kill Connection" : `Kill ${n.toLocaleString("en-US")} Connections`),
      },
      alreadySent: "Already sent: waiting for the server",
      results: "Kill results",
      sending: (n: number) =>
        n === 1
          ? "Checking 1 process, then sending the kill…"
          : `Checking ${n.toLocaleString("en-US")} processes, then sending the kill…`,
      summary: (killed: number, failed: number) =>
        failed === 0
          ? `${killed.toLocaleString("en-US")} killed`
          : `${killed.toLocaleString("en-US")} killed, ${failed.toLocaleString("en-US")} failed`,
      killedLine: { query: (id: number) => `${id}: query killed`, connection: (id: number) => `${id}: connection killed` },
      failedLine: (id: number, error: string) => `${id}: ${error}`,
      /** Reasons written by the interface (the others are the server's own messages). */
      otherSession: "not sent: another session has this id now",
      gone: "not sent: it is not in the process list any more",
      idleNow: "not sent: it is idle, there is no statement to stop",
      otherQuery: "not sent: it runs another statement now",
      reconnected: "not sent: the process list reconnected after this was confirmed",
      noOutcome: "no result was reported for this process",
      otherStatement: (sql: string) => `a statement other than the confirmed one was reported: ${sql}`,
      previewMismatch: "the statements returned do not match the selected processes",
      previewFailed: (message: string) => `Could not prepare the kill: ${message}`,
      notSent: (message: string) => `Nothing was sent: ${message}`,
      checkFailed: (message: string) => `the processes could not be checked before the kill (${message})`,
      requestFailed: (message: string) =>
        `The kill request failed: ${message}. No process is confirmed as killed; check the refreshed list.`,
      dismiss: "Dismiss",
    },
  },
  // Users and Privileges (user management plan, Task 5): a read-only dialog. Account names,
  // hosts, attribute keys and values, and error messages are the server's data, shown as text.
  users: {
    title: "Users and Privileges",
    close: "Close",
    accounts: "Accounts",
    filter: "Filter users",
    showSystem: "Show system accounts",
    kind: { user: "User", role: "Role" },
    locked: "Locked",
    system: "System",
    /** An account whose name is empty (MySQL and MariaDB have one per host). */
    anonymous: "(anonymous)",
    /** The host part of an identity, after the name: `name@host`. */
    atHost: (host: string) => `@${host}`,
    /** The host named as its own part of a row's accessible name: "app, host localhost, User". */
    hostPart: (host: string) => `host ${host}`,
    /** An identity in words (tooltips): the name, then the host as its own part. */
    said: (name: string, host: string) => `${name}, host ${host}`,
    /** An account whose answer gave no type. */
    unknownKind: "Unknown type",
    /** The name of a list row, said whole: the identity, then what the row shows beside it. */
    rowLabel: (parts: string[]) => parts.join(", "),
    loading: "Reading the accounts…",
    count: (shown: number, total: number) =>
      shown === total
        ? `${total.toLocaleString("en-US")} ${total === 1 ? "account" : "accounts"}`
        : `${shown.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} accounts`,
    empty: "No account matches the filter.",
    emptyHidden: (hidden: number) =>
      `${hidden.toLocaleString("en-US")} system ${hidden === 1 ? "account is" : "accounts are"} hidden.`,
    noAccounts: "The server listed no account.",
    loadFailed: (message: string) => `Could not read the accounts: ${message}`,
    retry: "Retry",
    /** The dialog keeps this many accounts of a longer list. */
    listCut: (kept: number) =>
      `The server has more accounts: only the first ${kept.toLocaleString("en-US")} are listed.`,
    /** The rows drawn of a longer list (1-based, inclusive). */
    capped: (from: number, to: number, matching: number) =>
      `Showing accounts ${from.toLocaleString("en-US")} to ${to.toLocaleString("en-US")} of ${matching.toLocaleString("en-US")} matching accounts. Filter the list, or move with the keys, to reach the others.`,
    /** What the connection's account may not read (`Limitation`), one note each. */
    limitation: {
      ownAccountOnly:
        "Only your own account is listed: this connection's account may not read the other accounts (on MySQL and MariaDB that takes SELECT on the mysql database).",
      rolesHidden: "Role memberships are not shown: this connection's account may not read them.",
      routinesHidden: "Privileges on routines are not shown: this connection's account may not read them.",
      globalPrivilegesHidden:
        "Global privileges are not shown: the server does not list those of a MariaDB role, so this role may hold more than what appears here.",
    },
    limitationOther: (key: string) => `Part of this information could not be read (${key}).`,
    detail: "Account details",
    noSelection: "Select an account to see its attributes.",
    detailLoading: "Reading the account…",
    detailFailed: (message: string) => `Could not read this account: ${message}`,
    /** The answer was not an account list or the account asked for: nothing of it is shown. */
    unreadable: "the server's answer could not be read",
    general: "General",
    name: "Name",
    host: "Host",
    kindLabel: "Type",
    copyName: "Copy name",
    copyHost: "Copy host",
    copied: "Copied",
    copyFailed: "Could not copy",
    noAttributes: "This account shows no attribute.",
    attributesCut: (kept: number) => `Only the first ${kept.toLocaleString("en-US")} attributes are shown.`,
    /** `AccountDetail.truncated`: the backend kept the first privilege rows only. */
    privilegesTruncated: (kept: number) =>
      `This account has more privileges than were read: only the first ${kept.toLocaleString("en-US")} are kept.`,
    yes: "Yes",
    no: "No",
    /** A value the server left out: not applicable, or unlimited. */
    none: "—",
    /** An error message longer than the dialog shows: its start, then its length. */
    cut: (start: string, length: number) => `${start}… (${length.toLocaleString("en-US")} characters)`,
    /** Labels of the attribute keys (plan, Global Constraints); an unknown key is shown as it came. */
    attribute: {
      superuser: "Superuser",
      inherit: "Inherits privileges of its roles",
      createRole: "Can create roles",
      createDb: "Can create databases",
      canLogin: "Can log in",
      replication: "Replication",
      bypassRls: "Bypasses row-level security",
      connectionLimit: "Connection limit",
      validUntil: "Password valid until",
      authPlugin: "Authentication plugin",
      locked: "Locked",
      passwordExpired: "Password expired",
      passwordLastChanged: "Password last changed",
      passwordLifetime: "Password lifetime",
      maxQueriesPerHour: "Max queries per hour",
      maxUpdatesPerHour: "Max updates per hour",
      maxConnectionsPerHour: "Max connections per hour",
      maxUserConnections: "Max simultaneous connections",
      ssl: "TLS requirement",
      defaultRole: "Default role",
      maxStatementTime: "Max statement time",
    },
    readOnly: "Read-only: editing users and privileges comes later.",
    // ---- Tabs of the account (General, Privileges, Roles) ----
    tabs: { general: "General", privileges: "Privileges", roles: "Roles" },
    tabsLabel: "Account information",
    /** `AccountDetail` answered `notFound`: gone, or hidden from this connection's account. */
    detailNotFound: "This account could not be read: it no longer exists, or this connection's account may not see it.",
    /** `ownAccountOnly` in an account's detail, said in the tab it empties. */
    attributesHidden: "The attributes cannot be read: this connection's account may not read the account catalog.",
    noAttributesRead: "No attribute could be read.",
    privilegesMayBeMissing:
      "This list may be incomplete: this connection's account may not read the account catalog, so privileges it cannot see are not listed.",
    /** `AccountDetail.database` (PostgreSQL): what the rows of the current database cover. */
    databaseHeader: (database: string) =>
      `Objects of database ${database}. Database privileges cover every database of the server.`,
    scope: {
      global: "Global",
      database: "Database",
      schema: "Schema",
      table: "Table",
      column: "Column",
      routine: "Routine",
      sequence: "Sequence",
    },
    /** A row whose scope is not a text. */
    unknownScope: "Unknown scope",
    scopeFilter: "Scope",
    allScopes: (count: number) => `All scopes (${count.toLocaleString("en-US")})`,
    scopeOption: (scope: string, count: number) => `${scope} (${count.toLocaleString("en-US")})`,
    /** The head of a scope's group of rows. */
    scopeSection: (scope: string, count: number) =>
      `${scope}: ${count.toLocaleString("en-US")} ${count === 1 ? "privilege" : "privileges"}`,
    privilegeFilter: "Filter privileges",
    privilegesLabel: "Privileges of the account",
    column: {
      scope: "Scope",
      object: "Object",
      column: "Column",
      privilege: "Privilege",
      grantable: "Grantable",
      via: "Via",
    },
    /** `PrivilegeRow.via`: why the account has it. Said in words, never by a colour. */
    via: { owner: "Owner", public: "PUBLIC" },
    directGrant: "Direct grant",
    privilegeCount: (shown: number, total: number) =>
      shown === total
        ? `${total.toLocaleString("en-US")} ${total === 1 ? "privilege" : "privileges"}`
        : `${shown.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} privileges`,
    noPrivileges: "No privilege is listed for this account.",
    /** No direct row, and the account is a member of roles: what they grant is elsewhere. */
    noDirectPrivileges:
      "No privilege is granted to this account itself. It may hold privileges through the roles it is a member of: see the Roles tab.",
    /** No direct row, and `rolesHidden`: its roles are unknown, so never "none". */
    noDirectPrivilegesRolesUnknown:
      "No privilege is granted to this account itself. Its role memberships could not be read, so it may hold privileges through roles.",
    /** No row, and a superuser (PostgreSQL): the bypass note above says what it can do. */
    noDirectPrivilegesSuperuser: "No privilege is granted to this account itself: as a superuser it needs none.",
    /** Attributes under which the list does not say what the account can do (PostgreSQL), one note each. */
    bypass: {
      superuser:
        "This account is a superuser: privilege checks do not apply to it. It can read, change and drop anything on this server, whatever this list shows.",
      bypassRls: "This account bypasses row-level security: row security policies never limit what it reads or changes.",
      replication:
        "This account can connect for replication: a physical replication connection copies the data of every database, whatever this list shows.",
    },
    /** What the server's reader does not read (checked against driver/accounts/postgres.rs and mysql.rs), by server family. */
    notIncluded: {
      postgres:
        "Not included here: privileges held through roles (see the Roles tab); what PUBLIC is granted on tables, views, sequences, columns and routines; default privileges; and privileges on tablespaces, types, languages, foreign-data wrappers and servers, large objects and configuration parameters.",
      mysql:
        "Not included here: privileges held through roles (see the Roles tab), mandatory roles included; PROXY privileges; partial revokes.",
      mariadb:
        "Not included here: privileges held through roles (see the Roles tab); PROXY privileges; what is granted to the PUBLIC role, which every account holds.",
      unknown: "Not included here: privileges held through roles (see the Roles tab).",
    },
    /** Privilege rows or memberships the server sent in a form this version cannot read. */
    rowsUnreadable: (count: number) =>
      `${count.toLocaleString("en-US")} ${count === 1 ? "row" : "rows"} of the server's answer could not be read and ${count === 1 ? "is" : "are"} not shown.`,
    /** A `via`, `grantable` or admin option the server sent in a form this version cannot read. */
    unknownValue: "Unknown",
    /** No row, and a limitation says that some could not be read: never "no privileges". */
    noPrivilegesRead: "No privilege could be read for this account.",
    noPrivilegesMatch: "No privilege matches the filter.",
    /** The rows drawn of a longer list (1-based, inclusive). */
    rowsShown: (from: number, to: number, total: number) =>
      `Showing ${from.toLocaleString("en-US")} to ${to.toLocaleString("en-US")} of ${total.toLocaleString("en-US")}. Filter, or use Previous and Next, to reach the others.`,
    previousRows: "Previous",
    nextRows: "Next",
    memberOf: "Member of",
    members: "Members",
    roleColumn: "Role",
    memberColumn: "Account",
    typeColumn: "Type",
    adminColumn: "Admin option",
    /** A role or member the account list does not hold (hidden from this connection, or not listed): not selectable. */
    notListed: "Not in the account list",
    noMemberOf: "This account is not a member of any role.",
    noMembers: "No account is a member of this one.",
    /** Empty, and `rolesHidden`: never "none". */
    rolesNotRead: "None could be read.",
    /** `memberOfCut` / `membersCut`: the dialog keeps this many. */
    grantsCut: (kept: number) => `The server sent more: only the first ${kept.toLocaleString("en-US")} are kept.`,
    /** Spec U4: inherited privileges are not expanded (étape 4), and PostgreSQL 16's per-membership options are not read. */
    inheritedNote:
      "Privileges held through these roles are not listed in the Privileges tab, and whether a membership passes them on is not shown here.",
  },
  /** Progress and the transfer center (features/transfer, stores/transfers). Names and paths are data: never put them in a string here. */
  transfer: {
    center: "Transfers",
    centerLabel: (running: number) =>
      running === 0 ? "Transfers" : `Transfers, ${running} running`,
    list: "Transfers",
    /** The badge of running transfers, above 9. */
    badgeMax: "9+",
    /** Before the last two parts of a long path. */
    pathLead: "…/",
    /** Names the progress bar (a transfer's title is its aria-labelledby). */
    progressValue: (pct: number, rows: string) => `${pct}%, ${rows}`,
    kind: { export: "Export", import: "Import" },
    status: { running: "Running", finished: "Done", failed: "Failed", cancelled: "Cancelled" },
    cancelling: "Cancelling…",
    cancelWait: "Cancelling: waiting for the transfer to stop.",
    cancelFailed: (message: string) => `Could not cancel: ${message}`,
    rows: (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "row" : "rows"}`,
    line: (n: number) => `Line ${n.toLocaleString("en-US")}`,
    runInBackground: "Run in Background",
    cancel: "Cancel",
    copyPath: "Copy path",
    copied: "Path copied",
    copyFailed: "Could not copy the path",
    close: "Close",
    dismiss: "Dismiss",
    notes: "Notes",
    /** A backup's tool log (its last stderr lines, password scrubbed), folded at the end. */
    showLog: "Show log",
    hideLog: "Hide log",
    logLabel: "Tool log",
    /** A failed or cancelled export wrote nothing under the chosen name (part files are removed). */
    noFileExport: "No file was written. A file that already had this name is unchanged.",
    /** A failed or cancelled import is one transaction: rolled back. */
    nothingImported: "Nothing was imported: the transaction was rolled back.",
    announce: {
      finished: (name: string) => `Transfer finished: ${name}`,
      cancelled: (name: string) => `Transfer cancelled: ${name}`,
      failed: (name: string) => `Transfer failed: ${name}`,
    },
    /** The export window (import / export plan, Task 8). Names in it are data: text only. */
    export: {
      title: "Export",
      /** What is exported (the scope summary). */
      scope: "Rows",
      scopeTable: (name: string) => `Every row of ${name}`,
      scopeTableFiltered: (name: string) => `The rows of ${name} that match the filters`,
      /** `rows`: the page's row count when known; its size is not a count. */
      scopePage: (rows: string | null) => (rows === null ? "The page shown" : `The page shown (${rows})`),
      scopeRows: (rows: string) => `The selected rows (${rows})`,
      /** A SQL tab's result (Task 11): its statement is run again, without the automatic LIMIT. */
      scopeResult: (name: string) => `Every row of ${name}: the statement runs again, without the automatic LIMIT`,
      /** The export window's name for a SQL tab's result: its statement's number in the run. */
      resultTitle: (statement: number) => `the result of statement ${statement}`,
      /** A column name the result gives twice, told apart by its position. */
      resultColumn: (name: string, position: number) => `${name} (${position})`,
      /** The results bar's button and its tooltip. */
      resultButton: "Export…",
      resultHint: "Export every row of this result to a file (the statement runs again)",
      /** Why a result cannot be exported (said in the SQL tab's notice area). */
      resultRunning: "Wait for the query to finish, then export its result.",
      resultNoRows: "This statement returned no rows to export.",
      resultSeveralSets: "A statement that returned several result sets cannot be exported.",
      format: "Format",
      formats: { csv: "CSV", json: "JSON", sql: "SQL" },
      options: "Options",
      delimiter: "Delimiter",
      delimiters: { comma: "Comma (,)", semicolon: "Semicolon (;)", tab: "Tab", pipe: "Pipe (|)" },
      header: "Column names on the first line",
      nullText: "NULL written as",
      nullTexts: { empty: "Empty", null: "NULL", backslashN: "\\N" },
      lineBreak: "Line break",
      lineBreaks: { crlf: "CRLF (Windows)", lf: "LF (macOS, Linux)" },
      bom: "Byte order mark (BOM), for spreadsheets",
      csvRule: "Cells are written as stored, including text that a spreadsheet may read as a formula (=, +, -, @).",
      jsonHint: "An array of objects, one per row, with the column names as keys.",
      rowsPerStatement: "Rows per INSERT",
      rowsPerStatementHint: "Between 1 and 1,000",
      dropTable: "DROP TABLE IF EXISTS first",
      dropNeedsCreate: "Only with CREATE TABLE",
      createTable: "CREATE TABLE first",
      targetTable: "Table name in the INSERTs",
      targetTableHint: "A view has no table to insert into: name one.",
      needsTargetTable: "Name the table the INSERTs go to.",
      badRowsPerStatement: "Rows per INSERT must be a whole number between 1 and 1,000.",
      columns: "Columns",
      columnsHint: (up: string, down: string) => `${up} and ${down} move the focused column.`,
      /** Announced after a column moved: its new place in the file. */
      moved: (name: string, position: number, total: number) => `${name} moved to position ${position} of ${total}`,
      selectAll: "All",
      selectNone: "None",
      moveUp: (name: string) => `Move ${name} up`,
      moveDown: (name: string) => `Move ${name} down`,
      noColumns: "Choose at least one column.",
      export: "Export…",
      exportHint: "Choose the file, then export",
      starting: "Choosing the file…",
      cancel: "Cancel",
      failed: "The export could not start",
      transferTitle: (name: string) => `Export of ${name}`,
    },
    /** The CSV import window (import / export plan, Task 12). File names, headers, cells: data. */
    import: {
      title: "Import from CSV",
      file: "File",
      target: "Into table",
      chooseTable: "Choose a table",
      noTables: "This schema has no table to import into.",
      loadingTables: "Loading the tables…",
      tablesFailed: (message: string) => `Could not list the tables: ${message}`,
      columnsFailed: (message: string) => `Could not read the table's columns: ${message}`,
      options: "File options",
      delimiter: "Delimiter",
      delimiters: { comma: "Comma (,)", semicolon: "Semicolon (;)", tab: "Tab", pipe: "Pipe (|)", other: "Other" },
      otherDelimiter: "Other delimiter",
      quote: "Quote",
      quotes: { double: "Double (\")", single: "Single (')" },
      encoding: "Encoding",
      encodings: { utf8: "UTF-8", windows1252: "Windows-1252" },
      /** The encoding was assumed (the file is not certainly UTF-8): the preview tells. */
      encodingUncertain: "Detected encoding is uncertain: check accented letters in the preview.",
      header: "Column names on the first line",
      nullText: "NULL written as",
      nullTextHint: "Empty: an empty field is NULL",
      match: "Match columns",
      matchByName: "By name",
      matchByPosition: "By position",
      preview: "Preview",
      /** The mapping list: one row per field of the file. */
      columns: "Columns",
      fieldColumn: "Field of the file",
      sampleColumn: "First value",
      targetColumn: "Into column",
      /** A preview column's heading once its field goes to a column. */
      mappedHeader: (field: string, column: string) => `${field} → ${column}`,
      /** The preview grid's name. */
      previewLabel: (rows: number) => `First ${rows.toLocaleString("en-US")} rows of the file`,
      /** The select above each field of the file. */
      fieldTarget: (field: string) => `Column for ${field}`,
      doNotImport: "Do not import",
      fieldsMapped: (n: number, total: number) => `${n} of ${total} fields imported`,
      previewTruncated: "The preview stopped early: the file has long lines.",
      headerIssue: (field: number, name: string) => `Field ${field} is shown as ${name}: its name is empty or repeated.`,
      problem: "This file cannot be imported as read",
      reading: "Reading the file…",
      previewFailed: (message: string) => `Could not read the file: ${message}`,
      noColumns: "Choose a column for at least one field.",
      noTarget: "Choose the table to import into.",
      /** Required columns (NOT NULL, no default, not auto-increment) that no field goes to: the insert would be refused. */
      requiredUnmapped: (names: string[]) =>
        names.length === 1
          ? `Column ${names[0]} is required and not mapped`
          : `Columns ${names.join(", ")} are required and not mapped`,
      unsupported: "This connection cannot import CSV files.",
      import: "Import",
      importHint: "Import every row in one transaction: all or nothing",
      starting: "Starting the import…",
      cancel: "Cancel",
      failed: "The import could not start",
      /** The last import of this window failed: nothing was written, the file can be tried again. */
      lastFailed: "The import failed: nothing was written",
      transferTitle: (name: string) => `Import into ${name}`,
      /** The target list's entry for a table the import creates (Task 13). */
      newTable: "New table…",
      newTableName: "New table name",
      noTableName: "Name the new table.",
      /** The types of the new table's columns: as detected from the file, or text for all. */
      types: "Column types",
      detectTypes: "Detect types",
      allText: "All text",
      idColumn: "Add an id column",
      idColumnHint: "An id primary key, numbered by the database, as the table's first column",
      /** Next to the unchecked id column choice. */
      idColumnNote: "Without a primary key, the table cannot be edited in the grid.",
      newColumnName: (field: string) => `Column name for ${field}`,
      newColumnType: (field: string) => `Column type for ${field}`,
      importField: (field: string) => `Import ${field}`,
      nameColumn: "Column name",
      typeColumn: "Type",
      emptyColumnName: "Every imported field needs a column name.",
      /** The new table's types are checked by the database client before anything runs. */
      typeHint: "A type of this database, such as integer or varchar(100)",
    },
    sizeUnits: ["B", "KB", "MB", "GB", "TB"],
    size: (value: string, unit: string) => `${value} ${unit}`,
    elapsed: {
      seconds: (s: number) => `${s} s`,
      minutes: (m: number, s: number) => `${m} min ${String(s).padStart(2, "0")} s`,
      hours: (h: number, m: number) => `${h} h ${String(m).padStart(2, "0")} min`,
    },
  },
  /** The backup window (backup plan, Task 11). Names, paths and the tool's text are data: text only. */
  backup: {
    title: "Back Up Database",
    database: "Database",
    /** SQLite: the file itself, no choice. */
    file: "File",
    loadingDatabases: "Loading databases…",
    tool: "Tool",
    /** The tool picker's first choice: the backend picks by the server's version. */
    toolAuto: "Automatic",
    toolName: { pgDump: "pg_dump", mysqlDump: "mysqldump", mariadbDump: "mariadb-dump" },
    toolLine: (name: string, version: string, path: string) => `${name} ${version} — ${path}`,
    toolReason: (server: string) => `Picked for the server's version: ${server}.`,
    toolChosen: "Chosen by hand.",
    warnings: "Warnings",
    missing: (tool: string, min: string, server: string) =>
      `No usable ${tool} found. The server runs ${server}: install ${tool} ${min} or later, or add the folder that holds it in Settings, Backup Tools.`,
    installLabel: dumpToolInstall.label,
    install: dumpToolInstall.lines,
    openSettings: "Open Settings…",
    content: "Content",
    contents: { full: "Structure and data", schemaOnly: "Structure only", dataOnly: "Data only" },
    tables: "Tables",
    tablesAll: "All",
    tablesSelected: "Selected",
    tablesList: "Tables to back up",
    selectAll: "Select All",
    selectNone: "Select None",
    loadingTables: "Loading tables…",
    noTables: "This schema has no table.",
    noTableChosen: "Choose at least one table.",
    pgSelectionNote: "With a selection, pg_dump does not add what the tables depend on (functions, types, other schemas).",
    selectedOtherDatabase: "Only the tables of the database this workspace browses can be listed.",
    selectedWithCreateDatabase: "Not with Include CREATE DATABASE.",
    createDatabaseWithTables: "Not with a table selection.",
    format: "Format",
    formats: { custom: "Custom (pg_restore)", plain: "Plain SQL", sqliteFile: "SQLite file" },
    /** MySQL / MariaDB write SQL only. */
    formatSql: "SQL",
    gzip: "Compress with gzip",
    options: "Options",
    pg: {
      noOwner: "Skip owner",
      noPrivileges: "Skip privileges",
      create: "Include CREATE DATABASE",
      clean: "Add DROP statements",
    },
    mysql: {
      routines: "Routines and triggers",
      events: "Events",
      singleTransaction: "Consistent snapshot",
      singleTransactionNote: "MyISAM tables are not consistent in it.",
      createDatabase: "Include CREATE DATABASE",
      gtid: "GTID information",
    },
    command: "Command",
    commandNote: "What will run; the password file and the output file are placeholders.",
    previewing: "Checking…",
    previewFailed: (message: string) => `Cannot back up with these choices: ${message}`,
    backUp: "Back Up…",
    backUpHint: "Choose where to save the backup",
    cancel: "Cancel",
    starting: "Opening the save dialog…",
    failed: "The backup could not start",
    confirmTitle: "Back up a protected database?",
    confirmMessage: (p: { connection: string; tag: string; database: string; tool: string; command: string }) =>
      `${p.connection} (${p.tag}), database ${p.database}, with ${p.tool}. A backup reads the whole database and holds a long transaction on the server. ${p.command}`,
    confirm: "Back Up",
    /** SQLite's backup is a copy made by TableMax itself, not a dump tool. */
    sqliteCopy: "a built-in copy (VACUUM INTO)",
    /** The transfer's title in the window and the transfer center. */
    transferTitle: (database: string) => `Back up ${database}`,
  },
  /** Settings → Backup Tools (backup plan, Task 10): the dump tools found and the added folders. */
  backupTools: {
    intro:
      "Backups use the dump tools installed on this computer: pg_dump for PostgreSQL, mysqldump or mariadb-dump for MySQL and MariaDB. The tool is picked by the server's version.",
    toolsTitle: "Dump tools found",
    toolsLabel: "Dump tools found",
    loading: "Looking for dump tools…",
    loadFailed: (message: string) => `Could not look for dump tools: ${message}`,
    rescan: "Rescan",
    kind: { pgDump: "pg_dump", mysqlDump: "mysqldump", mariadbDump: "mariadb-dump" },
    flavor: { postgres: "PostgreSQL", mysql: "MySQL", mariadb: "MariaDB" },
    /** Where a tool was found. */
    source: { folder: "Added folder", path: "PATH", known: "System" },
    /** Under a pg_dump older than the minimum: why it is never used. */
    tooOld: (min: number) => `Not used: pg_dump ${min} or later is needed`,
    emptyTitle: "No dump tool found",
    emptyHint: "Install your database's client tools, then Rescan; or add the folder that holds them.",
    installLabel: dumpToolInstall.label,
    /** One line per system: the system, then what to install (shared with the backup window). */
    install: dumpToolInstall.lines,
    foldersTitle: "Added folders",
    foldersLabel: "Added folders",
    foldersHint: "Searched first, before the PATH and the usual install places.",
    noFolders: "No folder added.",
    addFolder: "Add Folder…",
    removeFolder: (folder: string) => `Remove ${folder}`,
    remove: "Remove",
  },
  /** The command console of a key-value connection (Redis; plan redis-01 Task 11). */
  console: {
    /** A query tab of a key-value workspace is a console: the entries that open one. */
    newConsole: "New console",
    openConsole: "Open a console",
    noTabsHint: (shortcut: string) => `Pick a key in the sidebar or press ${shortcut} for a console`,
    toolbarLabel: "Console toolbar",
    editorLabel: "Redis commands, one per line",
    runCurrent: "Run Current",
    runCurrentHint: "Run the command of the cursor's line, or the selected lines",
    runAll: "Run All",
    runMenu: "More run options",
    runMenuLabel: "Run",
    cancel: "Cancel",
    clear: "Clear output",
    copy: "Copy output",
    copied: "Output copied",
    copyFailed: (message: string) => `Could not copy the output: ${message}`,
    /** The console's database (its own connection: `SELECT` moves it). */
    dbLabel: (name: string) => `Database of the console: ${name}`,
    outputLabel: "Console output",
    outputEmpty: "No output yet. Run a command to see its reply here.",
    alertsLabel: "Commands that were not sent",
    dismissAlerts: "Dismiss",
    /** A command of the output, named by its line in the editor when it was sent. */
    lineLabel: (line: number) => `Line ${line.toLocaleString("en-US")}`,
    /** A refusal or a malformed line: the backend's text, after the editor line. */
    lineProblem: (line: number, detail: string) => `Line ${line.toLocaleString("en-US")}: ${detail}`,
    moreProblems: (n: number) => `… and ${n.toLocaleString("en-US")} more`,
    refusedNoReason: "this command is not available in the console",
    nothingSent: "Nothing was sent.",
    /** A batch that failed after `console_run` was called: nobody knows how far it went. */
    maybeSent: "Part of the batch may have been sent: check the output.",
    confirmTooMany: (lines: number, max: number) =>
      `${lines.toLocaleString("en-US")} lines need a confirmation and at most ${max.toLocaleString("en-US")} can be listed: run them in smaller batches.`,
    confirmLineTooLong: (chars: number, max: number) =>
      `this line needs a confirmation and is too long to be shown whole (${chars.toLocaleString("en-US")} characters, at most ${max.toLocaleString("en-US")})`,
    confirmTooLong: "The lines to confirm are too long to be shown whole together: run them in smaller batches.",
    checkMismatch: "The commands could not be checked.",
    confirmationVoid: "The text changed while the confirmation was open: run it again.",
    runFailed: (message: string) => `Could not run: ${message}`,
    running: (line: number) => `Running line ${line.toLocaleString("en-US")}…`,
    runningBatch: "Running…",
    elapsed: (ms: number) => `${ms.toLocaleString("en-US")} ms`,
    /** Said once to a screen reader when a batch ends (the log itself is not a live region). */
    batchDone: (commands: number, failed: number) =>
      `${commands.toLocaleString("en-US")} ${commands === 1 ? "command" : "commands"} run${
        failed > 0 ? `, ${failed.toLocaleString("en-US")} failed` : ""
      }`,
    batchCancelled: "Cancelled",
    cancelledNote:
      "Cancelled: the console's connection was closed. A command already sent may still have run on the server.",
    /** Cancelled after the batch was sent, its connection already gone. */
    cancelledSent: "Cancelled. A command already sent may still have run on the server.",
    cancelledUnsent: "Cancelled. Nothing was sent.",
    lostNote: "The console's connection was lost. The next command opens a new one.",
    reopenedNote: (name: string) => `New console connection on ${name}.`,
    droppedNote: (n: number) =>
      `The oldest output was dropped (${n.toLocaleString("en-US")} ${n === 1 ? "command" : "commands"}) to keep the console light.`,
    /** Reply types, shown beside each reply. */
    types: {
      nil: "nil",
      int: "integer",
      simple: "status",
      bulk: "bulk string",
      error: "error",
      array: "array",
      unknown: "unknown type",
    },
    typeWithSize: (type: string, size: string) => `${type} · ${size}`,
    bulkSize: (bytes: number) => `${bytes.toLocaleString("en-US")} ${bytes === 1 ? "byte" : "bytes"}`,
    arraySize: (items: number) => `${items.toLocaleString("en-US")} ${items === 1 ? "item" : "items"}`,
    /** redis-cli's own wording for the replies (English, like the tool). */
    reply: {
      nil: "(nil)",
      integer: (n: string) => `(integer) ${n}`,
      error: (text: string) => `(error) ${text}`,
      emptyArray: "(empty array)",
      unknown: "(reply of an unknown type, not shown)",
      tooDeep: "(nested reply not shown: too many levels)",
      more: (n: number) => `… ${n.toLocaleString("en-US")} more`,
      moreUnknown: "… more (truncated)",
      textCut: " … (truncated)",
      bulkCut: (bytes: number) => ` … (truncated, ${bytes.toLocaleString("en-US")} bytes in all)`,
      replyCut: "… the rest of this reply is not shown (too long)",
    },
    confirm: {
      dangerous: "Dangerous: server-wide or destructive",
      /** A long batch lists the lines to confirm (all of them) and counts the others. */
      onlyFlagged: (shown: number, total: number) =>
        `Only the ${shown.toLocaleString("en-US")} ${shown === 1 ? "line" : "lines"} to confirm ${shown === 1 ? "is" : "are"} listed; ${total.toLocaleString("en-US")} lines would be sent in all.`,
      /** In a long line that needs no confirmation: what its middle leaves out. */
      cut: (chars: number) => ` … [${chars.toLocaleString("en-US")} characters not shown] … `,
    },
  },
  /** A document collection's Structure view and the sidebar's statistics tooltips (MongoDB). */
  collectionStructure: {
    label: "Collection structure",
    loading: "Loading the structure…",
    loadFailed: "The structure could not be loaded",
    /** A part the server refuses to this account: never shown as 0 or as nothing. */
    refused: "Not available with this account",
    /** A part the server failed to give, or does not have. */
    failed: (message: string) => `Not available: ${message}`,
    /** A single number the server did not give. */
    unknown: "unknown",
    cut: "Cut: the server sent more than is shown here",
    sections: {
      stats: "Statistics",
      indexes: "Indexes",
      validation: "Validation",
      options: "Options",
      view: "View definition",
    },
    stats: {
      documents: "Documents",
      dataSize: "Data size",
      avgSize: "Average document",
      storageSize: "Storage size",
      indexes: "Indexes",
      indexSize: "Index size",
      capped: "Capped",
      yes: "Yes",
      no: "No",
    },
    indexes: {
      table: "Indexes",
      name: "Name",
      keys: "Keys",
      kind: "Kind",
      properties: "Properties",
      size: "Size",
      usage: "Usage",
      none: "No indexes",
      capped: (n: number) => `Only the first ${n} indexes are shown`,
      idIndex: "_id index",
      unique: "unique",
      sparse: "sparse",
      hidden: "hidden",
      ttl: (seconds: number) => `TTL ${seconds.toLocaleString("en-US")} s`,
      partial: "Partial filter",
      collation: "Collation",
      /** A server time, already written `YYYY-MM-DD HH:MM`, in UTC. */
      utc: (time: string) => `${time} UTC`,
      ops: (ops: number, since: string | null) =>
        `${ops.toLocaleString("en-US")} ${ops === 1 ? "use" : "uses"}${since ? ` since ${since}` : ""}`,
      sizesRefused: "Index sizes: not available with this account",
      usageRefused: "Index usage: not available with this account",
      sizesFailed: (message: string) => `Index sizes not available: ${message}`,
      usageFailed: (message: string) => `Index usage not available: ${message}`,
    },
    validation: {
      level: "Level",
      action: "Action",
      rules: "Rules",
      none: "No validation rules",
    },
    options: {
      none: "No options",
      json: "Collection options",
    },
    view: {
      on: "View on",
      pipeline: "Pipeline",
    },
    /** The sidebar's tooltips: statistics read when the pointer rests on a row. */
    tip: {
      loading: "Loading statistics…",
      database: (name: string) => `Database ${name}`,
      refused: "Statistics: not available with this account",
      failed: (message: string) => `Statistics not available: ${message}`,
      view: (on: string) => `View on ${on}`,
      documents: (n: string, size: string) => `${n} documents · ${size}`,
      storage: (avg: string, disk: string) => `Average ${avg} · ${disk} on disk`,
      indexes: (n: string, size: string) => `${n} indexes · ${size}`,
      capped: "Capped",
      collections: (n: string, indexes: string) => `${n} collections · ${indexes} indexes`,
      dataSize: (data: string, disk: string) => `${data} of data · ${disk} on disk`,
    },
  },
  /** The collection tab of a document connection (MongoDB, read only). */
  documents: {
    queryBar: "Query",
    /** Explain of the page shown (MongoDB, Task 11). Server texts are shown as text. */
    explain: {
      button: "Explain",
      buttonHint: "How the server runs the query of this page",
      title: "Explain",
      region: "Query plan",
      refresh: "Explain again",
      close: "Close",
      closeHint: "Close the query plan",
      cancel: "Cancel",
      running: "Explaining…",
      failed: "The explain failed",
      cancelled: "Explain cancelled.",
      returned: "Returned",
      docsExamined: "Documents examined",
      keysExamined: "Index keys examined",
      time: "Time",
      millis: (n: string) => `${n} ms`,
      unknown: "—",
      indexUsed: "Index used",
      indexesUsed: "Indexes used",
      noIndex: "None",
      notSummarised: "Plan not summarised: this reply's form is not read here. See the server reply below.",
      stopped: (why: string) => `The run did not finish: ${why}. The counts are those reached until then.`,
      collectionScan: "Full collection scan: every document was read. An index on the filtered or sorted fields would avoid it.",
      inMemorySort: "Sorted in memory: no index gives this order.",
      examinedRatio: (examined: string, returned: string) => `${examined} documents examined for ${returned} returned`,
      plan: "Winning plan",
      planCut: "The plan is longer than what is listed.",
      textsCut: "Some names were cut.",
      stageIndex: (stage: string, index: string) => `${stage} (${index})`,
      raw: "Server reply",
      rawCut: "The reply is cut.",
      rawTooLarge: (size: string) => `The reply is too large to show (${size}).`,
    },
    /** Export of the query's documents to a file (MongoDB, Task 11). */
    export: {
      button: "Export…",
      buttonHint: "Export the documents of this query to a JSON or CSV file",
      title: "Export documents",
      scope: "Documents",
      scopeAll: "Every document of the query",
      scopePage: (n: string) => `This page (${n})`,
      format: "Format",
      jsonRelaxed: "JSON (relaxed Extended JSON: numbers lose their exact type, Int32, Int64, Double and Decimal128 read back as plain numbers)",
      jsonCanonical: "JSON (canonical Extended JSON, keeps every type)",
      csv: "CSV",
      csvRule: "Cells are written as stored, including text that a spreadsheet may read as a formula (=, +, -, @).",
      fields: "Columns",
      fieldsHint: "Top-level fields; sub-documents and arrays are written as JSON in their cell. Other fields are left out.",
      selectAll: "All",
      selectNone: "None",
      noFields: "Choose at least one column.",
      noColumns: "No column known yet: run the query first.",
      export: "Export…",
      exportHint: "Choose the file, then export",
      starting: "Choosing the file…",
      cancel: "Cancel",
      failed: "The export could not start",
      transferTitle: (collection: string) => `Export of ${collection}`,
    },
    /** The labels of the query bar's inputs (their names in the backend's errors: filter, project…). */
    fields: {
      filter: "Filter",
      project: "Project",
      sort: "Sort",
      collation: "Collation",
      hint: "Hint",
      skip: "Skip",
      limit: "Limit",
      maxTimeMS: "Max time (ms)",
    },
    placeholders: {
      filter: "{ field: 'value' }",
      project: "{ field: 1 }",
      sort: "{ field: -1 }",
      collation: "{ locale: 'en' }",
      hint: "{ field: 1 } or an index name",
      skip: "0",
      limit: "None",
      /** The server-side time limit the backend uses when the field is empty. */
      maxTimeMS: "60000",
    },
    find: "Find",
    findHint: "Run the query",
    reset: "Reset",
    resetHint: "Empty the query and run it",
    cancel: "Cancel",
    cancelHint: "Stop the query",
    options: "Options",
    optionsHint: "Project, sort, collation, hint, skip, limit and time limit",
    /** Options holding text while folded: how many. */
    optionsSet: (n: number) => `Options (${n})`,
    /** A number the bar sends as a number: what it must be. */
    notCount: (field: string) => `${field}: a whole number, 0 or more`,
    loading: "Loading…",
    loadFailed: "The query failed",
    reopenHint: "The connection was lost. Find again to reconnect.",
    /** The bar was edited after the failure: Retry still sends the request that failed. */
    retryOldQuery: "Retry runs the query that failed, not the text now in the bar. Press Find to run the new one.",
    cancelled: "Query cancelled.",
    cancelFailed: (message: string) => `Could not stop the query: ${message}`,
    noDocuments: "No documents",
    footerRange: (from: number, to: number, total: string) =>
      `${from.toLocaleString("en-US")}–${to.toLocaleString("en-US")} of ${total} documents`,
    /** A count the backend capped (counted up to the exact count threshold, no further). */
    countMoreThan: (n: number) => `more than ${n.toLocaleString("en-US")}`,
    /** The total of the bottom bar when there is no count. */
    countNone: "?",
    /** After the range: the count failed (its reason in the tooltip) or was stopped. */
    countFailedNote: (text: string) => `${text} (count failed)`,
    countFailedHint: (reason: string) => `The count failed: ${reason}`,
    countCancelledNote: (text: string) => `${text} (count stopped)`,
    /** A text cut for display (a long field name, a long count error). */
    cutMark: "…",
    /** A header click on a field no key can name: nothing is sorted, and this says why. */
    notSortable: (name: string) =>
      `"${name}" cannot be sorted from its header: MongoDB reads a field name that is empty, holds a dot or starts with $ as a path or an operator.`,
    /** The header menu's entry for such a field, in place of the sort entries. */
    notSortableMenu: "Not sortable (an empty name, a dot or a leading $)",
    /** The page stopped at its size cap before the page size: Next goes on after it. */
    truncated: (n: number) =>
      `This page holds ${n.toLocaleString("en-US")} ${n === 1 ? "document" : "documents"}: it reached its size limit. Next page goes on from there.`,
    columnsCapped: "More than 1,000 fields: the fields past them have no column.",
    bottomBar: "Collection",
    readOnly: "Read only",
    /** The tooltip of the read-only badge. */
    readOnlyHint: "MongoDB is read only in this version: nothing can be edited.",
    detail: {
      label: "Document",
      close: "Close the document",
      empty: "No document selected",
      loading: "Loading the document…",
      failed: (message: string) => `Could not load the document: ${message}`,
      /** The page holds no `_id` for this document (projected out). */
      noId: "This document has no _id in the result: it cannot be loaded again. Add _id to the projection.",
      /** A document too long to show whole. */
      cut: (shown: number, total: number) =>
        `Showing the first ${shown.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} characters: copy the document to read it all.`,
      copy: "Copy document",
      copied: "Document copied",
      copyFailed: (message: string) => `Could not copy the document: ${message}`,
    },
    /** How the Data side shows the page (Table / JSON / Tree), kept per tab. */
    viewMode: {
      label: "Show documents as",
      table: "Table",
      tableHint: "One row per document",
      json: "JSON",
      jsonHint: "Each document as Extended JSON (relaxed)",
      tree: "Tree",
      treeHint: "Each document field by field, with the BSON type of each value",
      /** Announced (polite, not shown) after the view was switched by its shortcut. */
      shown: (view: string) => `Showing documents as ${view}`,
    },
    /** BSON types as the tree shows them. Relaxed JSON writes Int32 and small Int64 alike. */
    types: {
      string: "String",
      integer: "Int32 / Int64",
      int32: "Int32",
      int64: "Int64",
      double: "Double",
      decimal128: "Decimal128",
      boolean: "Boolean",
      null: "Null",
      document: "Document",
      array: "Array",
      objectId: "ObjectId",
      date: "Date",
      binary: "Binary",
      uuid: "UUID",
      regex: "Regex",
      timestamp: "Timestamp",
      javascript: "JavaScript",
      symbol: "Symbol",
      minKey: "MinKey",
      maxKey: "MaxKey",
      dbPointer: "DBPointer",
      undefined: "Undefined",
    },
    json: {
      label: "Documents as JSON",
      document: (n: number) => `Document ${n.toLocaleString("en-US")}`,
      /** A deferred document's block before it is loaded. */
      deferred: (size: string) => `This document is large (${size}): it is loaded on demand.`,
      copyMenu: "Copy…",
      copyMenuHint: "Copy this document",
    },
    tree: {
      label: "Documents as a tree",
      document: (n: number) => `Document ${n.toLocaleString("en-US")}`,
      fields: (n: number) => `{ ${n.toLocaleString("en-US")} ${n === 1 ? "field" : "fields"} }`,
      elements: (n: number) => `[ ${n.toLocaleString("en-US")} ${n === 1 ? "element" : "elements"} ]`,
      /** The row under a node cut at its first children: activating it shows the next ones. */
      more: (n: number) => `… ${n.toLocaleString("en-US")} more`,
      noText: "This document cannot be shown.",
      /** A document whose text the tree refuses to read (malformed or too deep). */
      unreadable: (why: string) => `Cannot read this document: ${why}.`,
      notJson: (at: number) => `its text is not valid JSON (at character ${at.toLocaleString("en-US")})`,
      tooDeep: (max: number) => `it is nested deeper than ${max.toLocaleString("en-US")} levels`,
      /** A closed document's row: its `_id`. */
      idSummary: (id: string) => `_id: ${id}`,
    },
    /** A document left out of the page for its size (`ejson: null`). */
    load: "Load document",
    docLoading: "Loading the document…",
    docLoadFailed: (message: string) => `Could not load the document: ${message}`,
    /** The menu of a value (table cell, tree row) and of a document. */
    valueMenu: {
      label: (name: string) => `Value ${name}`,
      documentLabel: "Document",
      filter: "Filter by this value",
      filterOff: (why: string) => `Filter by this value (${why})`,
      copyValue: "Copy value",
      copyPath: "Copy field path",
      copyRelaxed: "Copy document (relaxed Extended JSON)",
      copyCanonical: "Copy document (canonical Extended JSON)",
      copyShell: "Copy document (shell syntax)",
      copied: "Copied",
      /** "Copy field path" says which form it copied. */
      copiedDotted: "Copied the field path (dot notation)",
      copiedSegments: "Copied the field path as a JSON array (names as strings, array indexes as numbers): dot notation cannot write it exactly",
      copyFailed: (message: string) => `Could not copy: ${message}`,
      filterFailed: (message: string) => `Could not filter on this value: ${message}`,
      /** Why the filter is off. */
      noField: "a whole document",
      noValue: "the field is absent",
      notLoaded: "the document is not loaded",
      tooLarge: "the value is too large",
      notFilterable: (type: string) => `a ${type} value cannot be matched`,
      oddNameInArray: "a name with a dot or a leading $ inside an array",
      /** A document without `_id` in the page: only the page's own text can be copied. */
      noId: "no _id in the result",
    },
  },
  selectPrompt: "Select a connection or create a new one",
  unknownError: "Something went wrong",
} as const;
