import { ArrowLeft, Link, Trash2 } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, type ClipboardEvent, type DragEvent } from "react";
import { importConnectionUrl, looksLikeUrl, toConnectionUrl } from "../../lib/connectionUrl";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { isModalOpen } from "../../lib/shortcuts";
import { confirmAllApplies } from "../../lib/safeMode";
import { strings } from "../../lib/strings";
import { capabilitiesOfKind } from "../../stores/workspaces";
import { tip } from "../../lib/tooltip";
import {
  SWATCHES,
  type ConnectionConfig,
  type DriverKind,
  type EnvTag,
  type PasswordMode,
  type SslConfig,
  type SslMode,
} from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { dotClass } from "../chrome/swatch";
import { ConfirmDialog } from "../workspace/ConfirmDialog";
import { ConnectPrompt } from "./ConnectPrompt";
import {
  blankConnection,
  connectionKey,
  driverPatch,
  editDraft,
  forBackend,
  hostProblem as hostProblemOf,
  isNativeClickHousePort,
  normalize,
  errorText,
  rebaseDraft,
  redisProblem,
  sameAccount,
  sameDraft,
  sslChoiceOf,
  tidyHost,
  tlsWeaker,
  urlPasswordMovesStorage,
  withClickHousePort,
  withUrlImport,
} from "./connectionDraft";
import { DriverTile } from "./DriverTile";
import { MongoHostsRow, MongoSection, MongoSshNote, MongoUriRow, mongoSshBlocked, useMongoUri } from "./MongoSection";
import {
  buttonClass,
  fieldBaseClass,
  fieldClass,
  formClass,
  iconButtonBaseClass,
  iconButtonClass,
  inlineLabelClass,
  labelClass,
  primaryButtonClass,
  rowClass,
} from "./formStyles";
import { RedisSection } from "./RedisSection";
import { SafetySection } from "./SafetySection";
import { SecretInput } from "./SecretInput";
import { SshSection } from "./SshSection";
import { SslSection } from "./SslSection";
import { UrlImportDialog } from "./UrlImportDialog";
import { flowTarget, lowersSsl, useConnectFlow, type FlowSecrets, type SecretPromptKind } from "./useConnectFlow";
import { useSyncRef } from "../../lib/useSyncRef";

interface Props {
  /** null = new connection. */
  connection: ConnectionConfig | null;
  /**
   * A new connection's starting values (Open SQLite file…, #117), shown as unsaved edits
   * over a blank form: nothing is stored before Save or Connect. Ignored with `connection`.
   */
  draft?: ConnectionConfig;
  /**
   * Called with the saved config and the DB / SSH secrets typed in the form or answered in
   * the Save's prompt (null when none). The form stays busy until the promise it returns
   * settles (the workspace opened, or the attempt reported).
   */
  onConnect: (cfg: ConnectionConfig, password: string | null, sshSecret: string | null) => void | Promise<void>;
  /**
   * Cancel of a running Connect (#608), once the connection is saved: the attempt
   * `onConnect` started for `connectionId` stops. Before that, the form ends its own Save.
   */
  onCancelConnect?: (connectionId: string) => void;
  /**
   * The form's connection settings or typed secrets changed, or a Test / Save / Connect
   * started: a message about an earlier attempt that the form does not own (the app's
   * connect error above it) is stale (#597).
   */
  onStale?: () => void;
  onSaved?: (cfg: ConnectionConfig) => void;
  onDeleted?: (id: string) => void;
  /** The header's back button, and Escape: the connection list. */
  onClose?: () => void;
  /**
   * Whether the form holds unsaved edits: the draft differs from what was loaded (or last
   * saved), or a password or SSH secret is typed. The app asks before dropping them.
   */
  onDirtyChange?: (dirty: boolean) => void;
  /**
   * False while the form is kept, hidden, behind a workspace: its dialogs (URL import,
   * Delete, the Test prompts) wait until it is on screen again, and Escape is not its.
   * Default true.
   */
  active?: boolean;
  /** SQL Server is offered for a new connection (experimental: `TABLEMAX_EXPERIMENTAL=sqlserver`, #327). */
  sqlserver?: boolean;
  /** Redis is offered for a new connection (experimental: `TABLEMAX_EXPERIMENTAL=redis`, #297). */
  redis?: boolean;
  /**
   * ClickHouse is offered for a new connection (experimental: `TABLEMAX_EXPERIMENTAL=clickhouse`,
   * plan ClickHouse step 1 Task 12). Off (also while the app has not read its flags yet), a
   * saved ClickHouse connection shows why it cannot be tested, saved or opened.
   */
  clickhouse?: boolean;
  /**
   * Counts the requests to focus the CA… button ("Provide the CA certificate" after a refused
   * certificate on Connect, #588): each new value focuses it.
   */
  caFocusRequest?: number;
}

/**
 * The form's one message line (#597). `key`: what it is about, a `connectionKey` (a Test,
 * Save or Connect result, a URL import's note), or `nameKey` of the name it was said for;
 * "" for a note set together with a draft change, which takes the key of the draft it
 * produced. It goes as soon as the form no longer has that key.
 */
type Notice = { tone: "ok" | "warn" | "error"; text: string; key: string } | null;
const nameKey = (name: string) => `name:${name}`;
/** The draft's fields that never reach the server (`connectionKey` leaves them out). */
const LOCAL_FIELDS = new Set<string>(["id", "name", "color", "envTag", "group", "safeMode"]);
/** A Test or a Save, run through the form's prompt flow (#597): the same secrets rule. */
type FormJob = { action: "test" | "save"; config: ConnectionConfig };
/** Under a secret prompt of a saved connection whose settings changed: why it asks again. */
const CHANGE_NOTES: Record<SecretPromptKind, string> = {
  password: strings.form.passwordRequired,
  sshPassword: strings.form.sshPasswordRequired,
  sshPassphrase: strings.form.sshPassphraseRequired,
};
/** One text colour per tone (a literal each: Tailwind reads the class names). */
const NOTICE_TONE = { ok: "text-success", warn: "text-warning", error: "text-danger-text" } as const;

/**
 * The engines the form offers; SQL Server (#327), ClickHouse, MongoDB (#70) and Redis (#297)
 * too, each while its experimental flag is on.
 */
const DRIVERS: DriverKind[] = ["postgres", "mySql", "mariaDb", "sqlite"];
const TAGS = ["local", "dev", "staging", "prod"] as const;
/**
 * Password storages, the same for every engine: a Redis server often has no password, and
 * so does ClickHouse's `default` user, a PostgreSQL role under `trust` or a MySQL account
 * created without one (#608): "No password" is offered to all, and the password prompt
 * offers it too.
 */
const PASSWORD_MODES: PasswordMode[] = ["keyring", "ask", "none"];
/**
 * What the SSL mode line says itself, in or under its field: not repeated after a pasted URL
 * (the verify-full a URL without sslmode gets is the mode on show, #588).
 */
const SSL_LINE_WARNINGS: string[] = [
  strings.ssl.cleartextWarning,
  strings.ssl.unverifiedWarning,
  strings.url.sslModeDefault(strings.ssl.modes.verifyFull),
];

/** A text field with a suggestion list (`list` naming a datalist with options): Group, SSH host. */
function suggests(el: EventTarget | null): el is HTMLInputElement {
  if (!(el instanceof HTMLInputElement)) return false;
  const id = el.getAttribute("list");
  return id !== null && document.getElementById(id)?.querySelector("option") != null;
}

/**
 * The compact connection form (spec §2.4, §5.2): 620 px wide, labels right-aligned in a
 * 104 px column, 28 px lines in the order name ; colour + tag ; safe mode ; host + port ;
 * user ; password + storage ; database ; SSL mode + CA… / Cert… / Key… ; the Over SSH box ;
 * then Import from URL… / Test / Save / Connect. PostgreSQL and MySQL without SSH fit a
 * 900 px window without scrolling (ConnectionForm.test.tsx). Typed secrets go to the
 * backend (keyring) on Save / Connect / Test only. On mount the focus goes to Name for a
 * saved connection, to Driver for a new one. Escape closes it like ← (`onClose`, #118).
 */
export function ConnectionForm({
  connection,
  draft,
  onConnect,
  onCancelConnect,
  onSaved,
  onDeleted,
  onClose,
  onDirtyChange,
  onStale,
  active = true,
  sqlserver = false,
  redis = false,
  clickhouse = false,
  caFocusRequest,
}: Props) {
  /** What the form starts from: the connection, else the draft, else a blank one. */
  const initial = () => normalize(connection ?? draft ?? blankConnection());
  const [cfg, setCfg] = useState<ConnectionConfig>(initial);
  /**
   * What the draft is compared with to tell unsaved edits: as loaded, or as last saved
   * (a blank one under a `draft`, so that it counts as unsaved).
   */
  const [baseline, setBaseline] = useState<ConnectionConfig>(() => normalize(connection ?? blankConnection()));
  const [password, setPassword] = useState("");
  const [sshSecret, setSshSecret] = useState("");
  /**
   * The SSL mode the user chose; until then (null) it follows host and SSH (defaultSslMode).
   * A loaded connection keeps a non-default mode, a URL import or the MongoDB URI field a
   * mode its URL stated. The choice outlives the tunnel: a MongoDB verify-full is require
   * through SSH and verify-full again without it (withSslChoice).
   */
  const [sslChoice, setSslChoice] = useState<SslMode | null>(() => sslChoiceOf(connection, false));
  const [confirmDelete, setConfirmDelete] = useState(false);
  const firstField = useRef<HTMLElement>(null);
  const hostField = useRef<HTMLInputElement>(null);
  /** The SSL line's CA… button: "Provide the CA certificate" focuses it (#588). */
  const caButton = useRef<HTMLButtonElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);
  const [busy, setBusy] = useState<"test" | "save" | "connect" | null>(null);
  const [notice, setNotice] = useState<Notice>(null);
  const [urlDialog, setUrlDialog] = useState(false);
  const urlButton = useRef<HTMLButtonElement>(null);
  const formRef = useRef<HTMLFormElement>(null);
  /**
   * The field whose suggestion list may be open: the webview shows it on typing, ↓ / ↑ or a
   * click, and closes it on Escape in its default action, after the page's listeners. No
   * API tells whether it is open, so its first Escape is left to it (one Escape too many when
   * nothing matched); Enter, Escape and leaving the field end it.
   */
  const suggesting = useRef<HTMLInputElement | null>(null);
  const items = useConnections((s) => s.items);
  const save = useConnections((s) => s.save);
  const remove = useConnections((s) => s.remove);
  const colorName = `${useId()}-color`;

  // `draft` is fixed for the form's life (the app remounts the form for each opening).
  useEffect(() => {
    setCfg(initial());
    setBaseline(normalize(connection ?? blankConnection()));
    setPassword("");
    setSshSecret("");
    setSslChoice(sslChoiceOf(connection, false));
    setNotice(null);
  }, [connection]);

  useEffect(() => firstField.current?.focus(), []);

  // Escape closes the form like ←, through the app's discard question (#118): the form's own
  // Escape, as a dialog's, so a text field does not keep it. A window listener, not the
  // form's onKeyDown: after a dialog, a disabled button or a click on the page the focus is
  // on the body, and Escape must still close the form. Not taken: another region's keys
  // (focus outside the form), a dialog's (`isModalOpen`; the form's dialogs and the app's
  // discard question handle their Escape), a shown tooltip's (TooltipLayer stops it first,
  // in the capture phase), an IME composition's, a suggestion list's; never while hidden
  // behind a workspace. A native select's open popup and the native file picker take the
  // key before the page.
  const close = useRef(onClose);
  useSyncRef(close, onClose);
  const closable = onClose !== undefined;
  useEffect(() => {
    if (!active || !closable) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || e.repeat || e.isComposing) return;
      if (e.shiftKey || e.ctrlKey || e.altKey || e.metaKey || isModalOpen()) return;
      const t = e.target;
      const inForm = t instanceof Node && formRef.current?.contains(t) === true;
      if (!inForm && t !== document.body && t !== document.documentElement && t !== document) return;
      if (t !== null && t === suggesting.current) {
        suggesting.current = null;
        return;
      }
      e.preventDefault();
      close.current?.();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [active, closable]);

  // The connection may change in the store behind the form (the toolbar's safe mode menu
  // while the form waits behind a workspace): a clean draft takes the stored settings, an
  // edited one keeps its edits over them. Saving must never revert such a change.
  const storedCfg = useConnections((s) => (cfg.id ? s.items.find((c) => c.id === cfg.id) : undefined));
  useEffect(() => {
    if (!storedCfg) return;
    const next = normalize(storedCfg);
    if (sameDraft(next, baseline)) return;
    setCfg((c) => (sameDraft(c, baseline) ? next : rebaseDraft(c, baseline, next)));
    setBaseline(next);
    // Only a change of the stored connection; baseline and draft are read as they are now.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [storedCfg]);

  const dirty = !sameDraft(cfg, baseline) || password !== "" || sshSecret !== "";
  const dirtyChange = useRef(onDirtyChange);
  useSyncRef(dirtyChange, onDirtyChange);
  useEffect(() => dirtyChange.current?.(dirty), [dirty]);

  /** What a Test, Save or Connect of the draft is about (#597): its messages go when it changes. */
  const key = connectionKey(cfg);
  const staleRef = useRef(onStale);
  useSyncRef(staleRef, onStale);
  /** A note set with a draft change takes the key of the draft it produced (`Notice`). */
  const adopt = useRef(false);
  const noteWithDraft = (tone: "ok" | "warn" | "error", text: string) => {
    adopt.current = true;
    setNotice({ tone, text, key: "" });
  };

  // A ClickHouse port follows the TLS mode while it is that mode's default (editDraft).
  const patch = (p: Partial<ConnectionConfig>) => {
    setCfg((c) => editDraft(c, p, sslChoice));
    // Name, colour, tag, group and safe mode stay in the app: no attempt is about them.
    if (Object.keys(p).some((k) => !LOCAL_FIELDS.has(k))) staleRef.current?.();
  };
  const setSsl = (ssl: SslConfig) => {
    if (ssl.mode !== cfg.ssl.mode) setSslChoice(ssl.mode);
    setCfg((c) => withClickHousePort(c, { ...c, ssl }));
    staleRef.current?.();
  };
  const isSqlServer = cfg.kind === "sqlServer";
  const isSqlite = cfg.kind === "sqlite";
  const isMongo = cfg.kind === "mongoDb";
  const isRedis = cfg.kind === "redis";
  const isClickHouse = cfg.kind === "clickHouse";
  /**
   * A ClickHouse connection while its experimental flag is off (or not read yet): said under
   * the driver, and it holds Test, Save and Connect (the backend would refuse them), so the
   * connection is never saved as another engine behind the user's back.
   */
  const clickHouseOff = isClickHouse && !clickhouse;
  // The URI field states the TLS mode, as a URL import does; a password typed in it is
  // offered for the keyring (spec mongodb §3), so "Ask each time" switches to the keyring.
  const mongoUri = useMongoUri(
    cfg,
    (next, choice) => {
      setCfg(next);
      setSslChoice(choice);
      staleRef.current?.();
    },
    (pw, append) => {
      setPassword((p) => (append ? p + pw : pw));
      secretTyped();
      if (cfg.passwordMode === "keyring") return;
      setCfg((c) => ({ ...c, passwordMode: "keyring" }));
      noteWithDraft("ok", strings.mongo.passwordToKeyring);
    },
  );
  /**
   * What holds Save, Test and Connect: a ClickHouse connection with its flag off, a typed
   * MongoDB URI that cannot be used (refused options, not valid), a Redis database or key
   * separator the backend would refuse.
   */
  const blocked = clickHouseOff ? strings.clickHouseForm.flagOff : isMongo ? mongoUri.error : redisProblem(cfg);
  const typed = !isSqlite && cfg.passwordMode === "keyring" && password !== "" ? password : null;
  const ssh = isSqlite ? null : cfg.ssh;
  const typedSsh =
    ssh && ssh.auth !== "agent" && ssh.secretMode === "keyring" && sshSecret !== "" ? sshSecret : null;
  const isExisting = cfg.id !== "";
  // The experimental engines, each while its flag is on: SQL Server (#327) and ClickHouse after
  // the other SQL engines, then MongoDB (in every build since #76) and Redis. A saved
  // connection of an experimental engine keeps its driver in the list without the flag; a
  // saved ClickHouse one keeps it even once switched to another driver, so that the switch
  // can be undone.
  const offered: DriverKind[] = [
    ...DRIVERS,
    ...(sqlserver || isSqlServer ? (["sqlServer"] as const) : []),
    ...(clickhouse || isClickHouse || baseline.kind === "clickHouse" ? (["clickHouse"] as const) : []),
    "mongoDb",
    ...(redis || isRedis ? (["redis"] as const) : []),
  ];
  /**
   * A Host that cannot be used (a URL or `user:password@host` typed in it, a SQL Server
   * syntax the driver does not take): said under Host, and it holds Save, Test and Connect,
   * which send the focus back to the field (its error is read with it).
   */
  const hostProblem = hostProblemOf(cfg);
  /** A ClickHouse port of the native protocol (9000, 9440): said under Port, not refused. */
  const nativePort = isClickHouse && isNativeClickHousePort(cfg.port);

  /** The saved SSH settings (to tell a stored secret), as saved now. */
  const stored = storedCfg ? storedCfg.ssh : connection?.id ? connection.ssh : null;
  const outgoing = () => forBackend(tidyHost({ ...cfg, group: cfg.group?.trim() || null }), stored, typedSsh);

  const groups = [...new Set(items.map((c) => c.group?.trim()).filter((g): g is string => !!g))].sort(
    (a, b) => a.localeCompare(b),
  );

  const onCopyUrl = async () => {
    // A Host that holds a typed URL would put its password on the clipboard.
    if (hostProblem) return hostField.current?.focus();
    try {
      await navigator.clipboard.writeText(toConnectionUrl(cfg));
      say("ok", strings.form.urlCopied);
    } catch {
      say("error", strings.form.urlCopyFailed);
    }
  };

  /** "Provide the CA certificate" after a refused Test (#588): counts the requests. */
  const [caFocus, setCaFocus] = useState(0);
  /** The secrets the form's last flow attempt used: typed, or answered in its prompts. */
  const usedSecrets = useRef<FlowSecrets | null>(null);
  const flow = useConnectFlow(
    (s, job: FormJob): Promise<string | ConnectionConfig> => {
      usedSecrets.current = s;
      return job.action === "test"
        ? ipc.connectionTest(job.config, s.password, s.sshSecret, s.acceptFingerprint)
        : save(job.config, s.password, s.sshSecret);
    },
    {
      // A refused TLS on Test, on the user's click only (#588). Test never saves: the lower
      // mode goes into the draft (its warning shows under SSL mode), saved by Save or Connect.
      // The lowered draft is the one under test from now on: `testKey` moves to it BEFORE the
      // draft changes, or the edit would end this very Test (#597). A weaker mode does not take
      // the stored password along: the retried Test asks for it once, a typed one follows.
      lowerSsl: async (mode, _s, job) => {
        const lower = (c: ConnectionConfig) => withClickHousePort(c, { ...c, ssl: { ...c.ssl, mode } });
        const next = lower(cfg);
        testKey.current = connectionKey(next);
        setSslChoice(mode);
        setCfg(next);
        staleRef.current?.();
        return { ...job, config: lower(job.config) };
      },
      canLower: (mode, job) => job.action === "test" && lowersSsl(mode, job.config),
      provideCa: () => setCaFocus((n) => n + 1),
      // "No password" in the password prompt (#608): Password storage becomes None in the
      // draft (saved by this Save, or by Save / Connect after a Test), as if picked in the
      // form; the Test under way follows it (`testKey` first, as for a lowered TLS mode).
      noPassword: async (_s, job): Promise<FormJob> => {
        const next: ConnectionConfig = { ...cfg, passwordMode: "none" };
        if (job.action === "test") testKey.current = connectionKey(next);
        setCfg(next);
        setPassword("");
        staleRef.current?.();
        return { ...job, config: { ...job.config, passwordMode: "none" as const } };
      },
    },
  );
  // After the prompt is gone (its focus restore runs first, in its unmount).
  useEffect(() => {
    if (caFocus > 0 || (caFocusRequest ?? 0) > 0) caButton.current?.focus();
  }, [caFocus, caFocusRequest]);

  /** A message about the draft of `key` (default: the draft on screen). */
  const say = (tone: "ok" | "warn" | "error", text: string, about: string = key) =>
    setNotice({ tone, text, key: about });
  const fail = (e: unknown, about: string) => say("error", errorText(toAppError(e)), about);

  const busyRef = useRef(busy);
  /** The draft a running Test is about: an edit of it ends the Test (its answer would be stale). */
  const testKey = useRef<string | null>(null);
  const run = async <T,>(kind: "test" | "save" | "connect", about: string, fn: () => Promise<T>) => {
    busyRef.current = kind;
    setBusy(kind);
    setNotice(null);
    staleRef.current?.();
    try {
      return await fn();
    } catch (e) {
      fail(e, about);
      return undefined;
    } finally {
      busyRef.current = null;
      setBusy(null);
    }
  };

  /** The prompt answers of a Test that worked go into the form's Keyring fields, so Save and Connect use them. */
  const keepAnswers = (used: FlowSecrets | null) => {
    if (!used) return;
    if (!isSqlite && cfg.passwordMode === "keyring" && used.password !== null && used.password !== typed) {
      setPassword(used.password);
    }
    if (ssh && ssh.auth !== "agent" && ssh.secretMode === "keyring" && used.sshSecret !== null && used.sshSecret !== typedSsh) {
      setSshSecret(used.sshSecret);
    }
  };

  /**
   * Saves through the prompt flow: a secret the change needs again (another server or account,
   * weaker TLS settings) is asked, as Test and Connect ask it. Resolves with the saved config
   * and the secrets it went with, or undefined when a prompt was cancelled.
   */
  const saveFlow = async () => {
    const initial = { password: typed, sshSecret: typedSsh, acceptFingerprint: null };
    const saved = await flow.start(initial, { action: "save", config: outgoing() }, flowTarget(cfg));
    if (saved === undefined) return undefined;
    const used = usedSecrets.current;
    const cfgSaved = saved as ConnectionConfig;
    setCfg(normalize(cfgSaved));
    setBaseline(normalize(cfgSaved));
    setPassword("");
    setSshSecret("");
    onSaved?.(cfgSaved);
    return { saved: cfgSaved, password: used?.password ?? null, sshSecret: used?.sshSecret ?? null };
  };

  const onTest = () => {
    if (blocked) return say("error", blocked);
    if (hostProblem) return hostField.current?.focus();
    const about = key;
    testKey.current = about;
    return run("test", about, async () => {
      const initial = { password: typed, sshSecret: typedSsh, acceptFingerprint: null };
      // The answer is about the draft under test: a TLS prompt may have lowered it (#588).
      try {
        const version = await flow.start(initial, { action: "test", config: outgoing() }, flowTarget(cfg));
        if (version === undefined) return;
        keepAnswers(usedSecrets.current);
        say("ok", strings.form.testOk(version as string), testKey.current ?? about);
      } catch (e) {
        fail(e, testKey.current ?? about);
      }
    });
  };

  const onSave = () => {
    if (blocked) return say("error", blocked);
    if (hostProblem) return hostField.current?.focus();
    if (!cfg.name.trim()) return say("error", strings.form.nameRequired, nameKey(cfg.name));
    return run("save", key, saveFlow);
  };

  /** The running Connect was cancelled: a Save that ends after the click connects nothing. */
  const connectCancelled = useRef(false);
  const onConnectClick = async () => {
    if (blocked) return say("error", blocked);
    if (hostProblem) return hostField.current?.focus();
    if (!cfg.name.trim()) return say("error", strings.form.nameRequired, nameKey(cfg.name));
    connectCancelled.current = false;
    await run("connect", key, async () => {
      const done = await saveFlow();
      if (done && !connectCancelled.current) await onConnect(done.saved, done.password, done.sshSecret);
    });
  };
  /**
   * Cancel of a running Connect (#608): its Save's flow ends (a prompt included), and the
   * connection's open, once it started, stops in the backend. The form is free at once.
   */
  const cancelConnect = () => {
    connectCancelled.current = true;
    flow.abort();
    if (cfg.id) onCancelConnect?.(cfg.id);
  };

  const onDelete = () =>
    run("save", key, async () => {
      setConfirmDelete(false);
      await remove(cfg.id);
      onDeleted?.(cfg.id);
    });

  // A message goes once the draft it is about is gone (#597): another connection setting, a
  // driver switch, a URL import; a "name required" once the name is typed. A note set with
  // a draft change takes that draft's key. A running Test of an earlier draft ends: its
  // answer would be about settings no longer on screen.
  useLayoutEffect(() => {
    // Read now: the updater runs later, after the reset below.
    const adopting = adopt.current;
    const name = nameKey(cfg.name);
    setNotice((n) => {
      if (n === null) return n;
      if (n.key === "" && adopting) return { ...n, key };
      return n.key === key || n.key === name ? n : null;
    });
    if (busyRef.current === "test" && testKey.current !== key) flow.abort();
  }, [key, cfg.name, flow.abort]);
  useLayoutEffect(() => {
    adopt.current = false;
  });

  /** A password or SSH secret typed: a result obtained with the previous one is stale. */
  const secretTyped = () => {
    setNotice((n) => (n && n.key.startsWith("name:") ? n : null));
    if (busyRef.current === "test") flow.abort();
    staleRef.current?.();
  };
  const typePassword = (value: string) => {
    setPassword(value);
    secretTyped();
  };
  const typeSshSecret = (value: string) => {
    setSshSecret(value);
    secretTyped();
  };

  const setKind = (kind: DriverKind) => {
    if (kind === "sqlite") {
      setPassword("");
      setSshSecret("");
    }
    patch(driverPatch(cfg, kind));
  };

  /** The URL dialog closes with the focus back on its button. */
  const closeUrlDialog = () => {
    setUrlDialog(false);
    urlButton.current?.focus();
  };

  // Import from URL…: the URL's fields over the draft (the connection keeps its name,
  // colour, tag, group and safe mode); its password is typed in, saved with the connection.
  // `warnings`: what the URL's parser warned about, when no dialog has shown it (a URL
  // pasted in Host); what the SSL mode line says itself is not repeated.
  const applyUrl = (
    imported: Partial<ConnectionConfig>,
    urlPassword: string | null,
    explicit: boolean,
    warnings: string[] = [],
  ) => {
    const next = normalize(withUrlImport(cfg, imported, urlPassword));
    setCfg(next);
    // The URL's password, else the one typed while the login stays the same (#597): a
    // password typed for another server or user is not sent to the URL's. The SSH settings
    // are not in a URL: their secret stays (none for SQLite).
    setPassword(urlPassword ?? (sameAccount(cfg, next) ? password : ""));
    if (next.kind === "sqlite") setSshSecret("");
    setSslChoice(sslChoiceOf(next, explicit));
    if (busyRef.current === "test") flow.abort();
    staleRef.current?.();
    // The URL's password moved the storage to the keyring, where its field is: said.
    const toKeyring = urlPasswordMovesStorage(cfg, imported, urlPassword);
    const said = warnings.filter((w) => !SSL_LINE_WARNINGS.includes(w));
    const lines = [
      ...(toKeyring ? [strings.url.passwordToKeyring] : []),
      ...(said.length > 0 ? [strings.url.pastedWarnings(said)] : []),
    ];
    if (lines.length > 0) noteWithDraft(said.length > 0 ? "warn" : "ok", lines.join(" "));
    else setNotice(null);
  };
  const onUrlResult = (imported: Partial<ConnectionConfig>, urlPassword: string | null, explicit: boolean) => {
    applyUrl(imported, urlPassword, explicit);
    closeUrlDialog();
  };

  // A connection URL pasted or dropped in Host (#327) is taken as an import, whatever the
  // driver: the text never enters the field, where a `user:password@` would be on screen and
  // then saved as the host. It is read as Import from URL… reads it (`importConnectionUrl`):
  // one that is refused changes nothing, and its message holds no part of it. Returns whether
  // `text` was a URL (the event's own insertion is then prevented).
  const takeUrl = (text: string): boolean => {
    if (!looksLikeUrl(text)) return false;
    const parsed = importConnectionUrl(text, { sqlserver, redis, clickhouse });
    if ("ok" in parsed) applyUrl(parsed.ok.config, parsed.ok.password, parsed.ok.sslExplicit, parsed.ok.warnings);
    else say("error", parsed.error);
    return true;
  };
  const onHostPaste = (e: ClipboardEvent<HTMLInputElement>) => {
    if (takeUrl(e.clipboardData.getData("text"))) e.preventDefault();
  };
  const onHostDrop = (e: DragEvent<HTMLInputElement>) => {
    if (takeUrl(e.dataTransfer.getData("text"))) e.preventDefault();
  };
  /** Leaving Host: no space around it; SQL Server's `server,1433` becomes Host and Port. */
  const onHostBlur = () => {
    const tidy = tidyHost(cfg);
    if (tidy !== cfg) patch({ host: tidy.host, port: tidy.port });
  };

  /**
   * Why a secret prompt asks, when its own line says nothing: Save asks only for a change
   * that needs the secret again; a Test does too when the settings differ from the saved ones.
   */
  const p = flow.prompt;
  const promptKind = p && p.kind !== "hostKey" && p.kind !== "tls" ? p.kind : null;
  const changed = flow.context?.action === "save" || (isExisting && connectionKey(baseline) !== key);
  const promptNote =
    promptKind === null || !changed
      ? null
      : promptKind === "password" && isExisting && tlsWeaker(baseline.ssl, cfg.ssl)
        ? strings.form.passwordWeakerTls
        : CHANGE_NOTES[promptKind];

  return (
    <>
      <form
        ref={formRef}
        data-connection-form=""
        onSubmit={(e) => e.preventDefault()}
        onInput={(e) => {
          if (suggests(e.target)) suggesting.current = e.target;
        }}
        onClick={(e) => {
          if (suggests(e.target)) suggesting.current = e.target;
        }}
        onKeyDown={(e) => {
          if (!suggests(e.target)) return;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") suggesting.current = e.target;
          else if (e.key === "Enter") suggesting.current = null;
        }}
        onBlur={(e) => {
          // React types a bubbled blur's target as the form itself: widened to compare.
          if (suggesting.current === (e.target as EventTarget)) suggesting.current = null;
        }}
        className={formClass}
      >
        <div className="flex h-10 items-center gap-3">
          <DriverTile kind={cfg.kind} />
          <h1 className="min-w-0 flex-1 truncate text-lg font-semibold text-text">
            {isExisting ? strings.form.editTitle : strings.form.newTitle}
          </h1>
          {isExisting && (
            <button
              type="button"
              className={iconButtonClass}
              aria-label={strings.form.copyUrl}
              {...tip(strings.form.copyUrl)}
              onClick={onCopyUrl}
            >
              <Link aria-hidden className="size-4" />
            </button>
          )}
          {isExisting && (
            <button
              ref={deleteButton}
              type="button"
              className={`${iconButtonBaseClass} text-danger-text`}
              aria-label={strings.form.delete}
              {...tip(strings.form.delete)}
              disabled={busy !== null}
              onClick={() => setConfirmDelete(true)}
            >
              <Trash2 aria-hidden className="size-4" />
            </button>
          )}
          {onClose && (
            <button
              type="button"
              className={iconButtonClass}
              aria-label={strings.connections.back}
              {...tip(strings.connections.back)}
              onClick={onClose}
            >
              <ArrowLeft aria-hidden className="size-4" />
            </button>
          )}
        </div>

        <div data-form-row="" className={rowClass}>
          <label htmlFor="cf-driver" className={labelClass}>
            {strings.form.driver}
          </label>
          <select
            id="cf-driver"
            ref={isExisting ? undefined : (el) => void (firstField.current = el)}
            className={fieldClass}
            value={cfg.kind}
            aria-describedby={clickHouseOff ? "cf-driver-off" : undefined}
            onChange={(e) => setKind(e.target.value as DriverKind)}
          >
            {offered.map((k) => (
              <option key={k} value={k}>
                {strings.driver[k]}
              </option>
            ))}
          </select>
        </div>
        {clickHouseOff && (
          <div data-form-row="" className="grid min-h-7 grid-cols-[104px_minmax(0,1fr)] items-center gap-x-3">
            <span />
            <p id="cf-driver-off" role="note" className="text-sm text-warning">
              {strings.clickHouseForm.flagOff}
            </p>
          </div>
        )}

        <div data-form-row="" className={rowClass}>
          <label htmlFor="cf-name" className={labelClass}>
            {strings.form.name}
          </label>
          <div className="flex min-w-0 items-center gap-2">
            <input
              id="cf-name"
              ref={isExisting ? (el) => void (firstField.current = el) : undefined}
              className={fieldClass}
              value={cfg.name}
              onChange={(e) => patch({ name: e.target.value })}
            />
            <label htmlFor="cf-group" className={inlineLabelClass}>
              {strings.form.group}
            </label>
            <input
              id="cf-group"
              className={`${fieldBaseClass} w-40 shrink-0`}
              list="cf-groups"
              value={cfg.group ?? ""}
              placeholder={strings.form.groupPlaceholder}
              onChange={(e) => patch({ group: e.target.value || null })}
            />
            <datalist id="cf-groups">
              {groups.map((g) => (
                <option key={g} value={g} />
              ))}
            </datalist>
          </div>
        </div>

        <div data-form-row="" className={rowClass}>
          <span id="cf-color-label" className={labelClass}>
            {strings.form.color}
          </span>
          <div className="flex min-w-0 items-center gap-2">
            <div role="radiogroup" aria-labelledby="cf-color-label" className="flex items-center gap-1.5">
              {SWATCHES.map((s, i) => (
                <label
                  key={s}
                  // The ring goes around the whole swatch, outside its checked ring (a box-shadow too).
                  // `has-[:focus-visible]` has no fallback without `:has()`: WebKitGTK 2.42 or later
                  // (TabBar relies on `:has()` already).
                  className="relative flex size-6 items-center justify-center rounded-full has-[:focus-visible]:focus-ring"
                  {...tip(strings.form.colorLabel(i + 1))}
                >
                  <input
                    type="radio"
                    name={colorName}
                    value={s}
                    aria-label={strings.form.colorLabel(i + 1)}
                    checked={cfg.color === s}
                    onChange={() => patch({ color: s })}
                    className="peer absolute inset-0 m-0 cursor-pointer opacity-0"
                  />
                  <span
                    aria-hidden
                    className={`size-4.5 rounded-full ring-offset-2 ring-offset-content peer-checked:ring-2 peer-checked:ring-text ${dotClass(s)}`}
                  />
                </label>
              ))}
            </div>
            <span className="flex-1" />
            <label htmlFor="cf-tag" className={inlineLabelClass}>
              {strings.form.env}
            </label>
            <select
              id="cf-tag"
              className={`${fieldBaseClass} w-40 shrink-0`}
              value={cfg.envTag}
              onChange={(e) => patch({ envTag: e.target.value as EnvTag })}
            >
              {TAGS.map((t) => (
                <option key={t} value={t}>
                  {strings.env[t]}
                </option>
              ))}
            </select>
          </div>
        </div>

        <SafetySection
          value={cfg.safeMode}
          envTag={cfg.envTag}
          onChange={(safeMode) => patch({ safeMode })}
          confirmAllApplies={confirmAllApplies(capabilitiesOfKind(cfg.kind))}
        />

        {isSqlite ? (
          <div data-form-row="" className={rowClass}>
            <label htmlFor="cf-sqlite-path" className={labelClass}>
              {strings.form.sqlitePath}
            </label>
            <input
              id="cf-sqlite-path"
              className={`${fieldClass} font-mono`}
              value={cfg.sqlitePath ?? ""}
              onChange={(e) => patch({ sqlitePath: e.target.value || null })}
            />
          </div>
        ) : (
          <>
            {isMongo && <MongoUriRow field={mongoUri} />}
            <div data-form-row="" className={rowClass}>
              <label htmlFor="cf-host" className={labelClass}>
                {strings.form.host}
              </label>
              <div className="flex min-w-0 items-center gap-2">
                {/* A SecretInput, shown as text: a URL or `user:password@host` typed here is held
                    by the error under the field, and until it is corrected it stays out of the
                    markup (a controlled input would copy it into its `value` attribute, #372). */}
                <SecretInput
                  id="cf-host"
                  ref={hostField}
                  revealed
                  className={fieldClass}
                  aria-invalid={hostProblem !== null || undefined}
                  aria-describedby={hostProblem !== null ? "cf-host-error" : undefined}
                  value={cfg.host}
                  onValueChange={(host) => patch({ host })}
                  onPaste={onHostPaste}
                  onDrop={onHostDrop}
                  onBlur={onHostBlur}
                />
                <label htmlFor="cf-port" className={inlineLabelClass}>
                  {strings.form.port}
                </label>
                <input
                  id="cf-port"
                  type="number"
                  className={`${fieldBaseClass} w-24 shrink-0`}
                  disabled={isMongo && cfg.mongo?.srv === true}
                  aria-describedby={nativePort ? "cf-port-note" : undefined}
                  value={cfg.port}
                  onChange={(e) => patch({ port: Number(e.target.value) })}
                />
              </div>
            </div>
            {hostProblem !== null && (
              <div data-form-row="" className="grid min-h-7 grid-cols-[104px_minmax(0,1fr)] items-center gap-x-3">
                <span />
                <p id="cf-host-error" role="alert" className="text-sm text-danger-text">
                  {hostProblem}
                </p>
              </div>
            )}
            {nativePort && (
              <div data-form-row="" className="grid min-h-7 grid-cols-[104px_minmax(0,1fr)] items-center gap-x-3">
                <span />
                <p id="cf-port-note" role="note" className="text-sm text-warning">
                  {strings.clickHouseForm.nativePort}
                </p>
              </div>
            )}
            {isMongo && <MongoHostsRow cfg={cfg} onPatch={patch} />}
            <div data-form-row="" className={rowClass}>
              <label htmlFor="cf-user" className={labelClass}>
                {strings.form.user}
              </label>
              <input
                id="cf-user"
                className={fieldClass}
                value={cfg.user}
                // Redis: no user is the ACL user "default"; ClickHouse: the server's `default` user.
                placeholder={
                  isRedis
                    ? strings.redisForm.userPlaceholder
                    : isClickHouse
                      ? strings.clickHouseForm.userPlaceholder
                      : undefined
                }
                onChange={(e) => patch({ user: e.target.value })}
              />
            </div>
            <div data-form-row="" className={rowClass}>
              <label htmlFor={cfg.passwordMode === "keyring" ? "cf-password" : "cf-password-mode"} className={labelClass}>
                {strings.form.password}
              </label>
              <div className="flex min-w-0 items-center gap-2">
                {cfg.passwordMode === "keyring" && (
                  <SecretInput
                    id="cf-password"
                    className={fieldClass}
                    value={password}
                    placeholder={isExisting ? strings.form.passwordStored : ""}
                    onValueChange={typePassword}
                  />
                )}
                <select
                  id="cf-password-mode"
                  aria-label={strings.form.passwordMode}
                  className={`${fieldBaseClass} ${cfg.passwordMode === "keyring" ? "w-44 shrink-0" : "w-full"}`}
                  value={cfg.passwordMode}
                  onChange={(e) => patch({ passwordMode: e.target.value as PasswordMode })}
                >
                  {PASSWORD_MODES.map((m) => (
                    <option key={m} value={m}>
                      {strings.passwordMode[m]}
                    </option>
                  ))}
                </select>
              </div>
            </div>
            {isRedis ? (
              <RedisSection cfg={cfg} onPatch={patch} />
            ) : (
              <div data-form-row="" className={rowClass}>
                <label htmlFor="cf-database" className={labelClass}>
                  {strings.form.database}
                </label>
                <input
                  id="cf-database"
                  className={fieldClass}
                  // SQL Server: no database is the login's default one; ClickHouse: the user's.
                  placeholder={
                    isSqlServer
                      ? strings.sqlServer.form.databasePlaceholder
                      : isClickHouse
                        ? strings.clickHouseForm.databasePlaceholder
                        : undefined
                  }
                  value={cfg.database ?? ""}
                  onChange={(e) => patch({ database: e.target.value || null })}
                />
              </div>
            )}
            {isMongo && <MongoSection cfg={cfg} onPatch={patch} />}
            <SslSection
              kind={cfg.kind}
              host={cfg.host}
              overSsh={ssh !== null}
              ssl={cfg.ssl}
              onChange={setSsl}
              caRef={caButton}
            />
            <SshSection
              ssh={ssh}
              stored={stored}
              onChange={(next) => patch({ ssh: next })}
              secret={sshSecret}
              onSecretChange={typeSshSecret}
              unavailable={isMongo && mongoSshBlocked(cfg)}
            />
            {isMongo && <MongoSshNote cfg={cfg} />}
          </>
        )}

        {notice && (
          <p
            role="status"
            className={`flex min-h-7 items-center text-sm ${NOTICE_TONE[notice.tone]}`}
          >
            {notice.text}
          </p>
        )}

        <div className="flex h-8 items-end gap-2">
          <button ref={urlButton} type="button" className={buttonClass} onClick={() => setUrlDialog(true)}>
            {strings.form.importUrl}
          </button>
          <span className="flex-1" />
          {/* Left of Test, so that a second click on Test lands on the disabled Test (#597). */}
          {busy === "test" && (
            <button type="button" className={buttonClass} onClick={flow.abort}>
              {strings.form.cancelTest}
            </button>
          )}
          {busy === "connect" && (
            <button type="button" className={buttonClass} onClick={cancelConnect}>
              {strings.form.cancelConnect}
            </button>
          )}
          <button type="button" className={buttonClass} disabled={busy !== null} onClick={onTest}>
            {busy === "test" ? strings.form.testing : strings.form.test}
          </button>
          <button type="button" className={buttonClass} disabled={busy !== null} onClick={onSave}>
            {busy === "save" ? strings.form.saving : strings.form.save}
          </button>
          <button type="button" className={primaryButtonClass} disabled={busy !== null} onClick={onConnectClick}>
            {busy === "connect" ? strings.form.connecting : strings.form.connect}
          </button>
        </div>
      </form>
      {active && urlDialog && (
        <UrlImportDialog
          sqlserver={sqlserver}
          redis={redis}
          clickhouse={clickhouse}
          onCancel={closeUrlDialog}
          onResult={onUrlResult}
        />
      )}
      {active && confirmDelete && (
        <ConfirmDialog
          title={strings.connections.deleteTitle(cfg.name)}
          message={strings.connections.deleteMessage}
          confirmLabel={strings.connections.deleteOk}
          cancelLabel={strings.connections.deleteCancel}
          onConfirm={() => void onDelete()}
          onCancel={() => {
            setConfirmDelete(false);
            deleteButton.current?.focus();
          }}
        />
      )}
      {active && (
        <ConnectPrompt
          flow={flow}
          connectionName={flow.context?.config.name || strings.form.newTitle}
          note={promptNote}
          okLabel={flow.context?.action === "save" ? strings.secretPrompt.okSave : undefined}
        />
      )}
    </>
  );
}
