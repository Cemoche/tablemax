import { X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  MONGO_ALLOWED_OPTIONS,
  MONGO_REPEATABLE_OPTION,
  mongoUriPassword,
  parseMongoUri,
  toMongoUri,
} from "../../lib/mongoUri";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { ConnectionConfig, MongoAuth, MongoSettings, SslMode } from "../../lib/types";
import {
  applyUriEdit,
  blankMongo,
  maskUri,
  mongoHostsText,
  parseMongoHosts,
  takeUriPassword,
  unwrapMongoUri,
  URI_MASK,
  uriEditOf,
  uriEditIsSafe,
  uriHiddenSpan,
  type UriEdit,
  withMongoUri,
} from "./connectionDraft";
import { SecretInput } from "./SecretInput";
import { buttonClass, fieldBaseClass, fieldClass, iconButtonClass, inlineLabelClass, labelClass, rowClass } from "./formStyles";
import { useSyncRef } from "../../lib/useSyncRef";

// The MongoDB lines of the connection form (plan mongodb-01 Task 6, spec §3 "Connexion"):
// the URI kept in sync with the fields, other hosts and SRV, authentication, replica set,
// advanced options, and the notes on what an SSH tunnel cannot carry. Host, port, user,
// password, database, TLS and SSH are the form's shared lines.

interface RowsProps {
  cfg: ConnectionConfig;
  onPatch: (p: Partial<ConnectionConfig>) => void;
}

const MECHANISMS: MongoAuth[] = ["default", "scramSha1", "scramSha256", "plain"];
const checkboxClass = "accent-accent-control outline-none focus-visible:focus-ring";

const settingsOf = (cfg: ConnectionConfig): MongoSettings => cfg.mongo ?? blankMongo();

/** A line of text in the field column, under the field it is about. */
function NoteRow({ id, role, tone, children }: { id?: string; role: "alert" | "note"; tone: string; children: ReactNode }) {
  return (
    <div data-form-row="" className="grid min-h-7 grid-cols-[104px_minmax(0,1fr)] items-center gap-x-3">
      <span />
      <p id={id} role={role} className={`text-sm ${tone}`}>
        {children}
      </p>
    </div>
  );
}

/** The URI field's state: what it shows, and what is wrong with a typed URI. */
export interface MongoUriField {
  /** The real text (a password waiting for its "@" included: the row shows it as dots). */
  text: string;
  /** Where the text's hidden part starts once hidden (`uriHiddenSpan`), null when none. */
  maskFrom: number | null;
  /**
   * Takes the real text after an edit, and where its hidden part starts; returns the text
   * the field holds now (without a password) and its hidden part.
   */
  onChange: (text: string, maskFrom?: number | null) => { text: string; maskFrom: number | null };
  /** Why the typed URI cannot be used (not valid, refused options); Save, Test and Connect wait. */
  error: string | null;
  /** Options of the typed URI that are not kept. */
  ignored: string[];
}

interface Typed {
  text: string;
  maskFrom: number | null;
  /** The URI of the draft this text was typed for (`toMongoUri`). */
  uri: string;
  error: string | null;
  ignored: string[];
}

const sameValue = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/**
 * The draft without what the last applied URI gave it (#721), for a URI that gained a hidden
 * part: the text of that part may be what some field shows. A field still holding exactly what
 * `applied` gave it follows the URI and is cleared; one that differs was typed by hand since
 * and is the user's. (The form keeps no per-field mark: equality with the applied value is the
 * rule, so a hand-typed value identical to the URI's is cleared too.) The SSH tunnel and the
 * password storage never came from a URI. Returns `c` itself when nothing is cleared.
 */
export function clearDerived(c: ConnectionConfig, applied: Partial<ConnectionConfig>): ConnectionConfig {
  const blank: Partial<ConnectionConfig> = {
    host: "",
    port: 27017,
    user: "",
    database: null,
    ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null },
    mongo: blankMongo(),
  };
  let next = c;
  for (const key of Object.keys(blank) as (keyof ConnectionConfig)[]) {
    if (key in applied && sameValue(c[key], applied[key]) && !sameValue(c[key], blank[key])) {
      next = { ...next, [key]: blank[key] };
    }
  }
  return next;
}

/**
 * The URI field, in sync with the fields both ways. A typed URI fills the fields at once
 * (`onApply` with the new draft and the URI's TLS mode, the user's choice) and stays as
 * typed while the draft is the one it gave and the form took it as it is (through SSH a
 * `tls=true` is require: the field then shows the draft's URI). An edit of a field changes
 * the draft's URI, and the field shows that one. A URI that is not valid, or carries a
 * refused option, changes no field and is reported. A paste in quotes or after `NAME=` is
 * read as its URI.
 *
 * A password in the typed text never stays there: it goes to `onPassword`, with storage
 * switched to the keyring when it was "ask" (the draft given to `onApply` has it too). Its
 * text leaves the field with its ":", except when typed into an empty `user:@` slot: then
 * the ":" stays and each character typed there is added to the password (`append`).
 */
export function useMongoUri(
  cfg: ConnectionConfig,
  onApply: (next: ConnectionConfig, sslChoice: SslMode) => void,
  onPassword: (password: string, append: boolean) => void,
): MongoUriField {
  const [typed, setTyped] = useState<Typed | null>(null);
  // What the last applied URI gave the fields it fills: a field still holding it follows the URI.
  const applied = useRef<Partial<ConnectionConfig> | null>(null);
  const current = cfg.kind === "mongoDb" ? toMongoUri(cfg) : "";
  const live = typed !== null && typed.uri === current ? typed : null;
  const shown = live?.text ?? current;
  const onChange = (raw: string, rawMask: number | null = null): { text: string; maskFrom: number | null } => {
    const taken = takeUriPassword(raw);
    const span = mongoUriPassword(raw);
    let text = taken.text;
    let base = cfg;
    if (taken.password !== null && span) {
      const intoSlot = raw.slice(0, span.start + 1) + raw.slice(span.end) === shown;
      if (intoSlot) text = shown;
      onPassword(taken.password, intoSlot);
      if (cfg.passwordMode !== "keyring") base = { ...cfg, passwordMode: "keyring" };
    }
    // An edit of a hidden part is not a paste to unwrap: a trailing space there is the password's.
    if (rawMask === null || text !== raw) text = unwrapMongoUri(text) ?? text;
    // A hidden part is kept while the text is the one edited; other text is judged afresh.
    const maskFrom = uriHiddenSpan(text, text === raw ? rawMask : null)?.start ?? null;
    const keep = (error: string | null, ignored: string[] = []) => {
      setTyped({ text, maskFrom, uri: current, error, ignored });
      return { text, maskFrom };
    };
    if (text.trim() === "") return keep(null);
    // A password waiting for its "@" is never applied (digits typed there are not a port). The
    // fields it gave stay on screen otherwise, though their text now stands in a password position.
    if (maskFrom !== null) {
      const cleared = applied.current ? clearDerived(base, applied.current) : base;
      applied.current = null;
      if (cleared === base) return keep(strings.url.invalid);
      onApply(cleared, cleared.ssl.mode);
      setTyped({ text, maskFrom, uri: toMongoUri(cleared), error: strings.url.invalid, ignored: [] });
      return { text, maskFrom };
    }
    let parsed: ReturnType<typeof parseMongoUri>;
    try {
      parsed = parseMongoUri(text);
    } catch (e) {
      return keep(e instanceof Error ? e.message : strings.url.invalid);
    }
    if (parsed.refused.length > 0) return keep(strings.url.mongoRefused(parsed.refused), parsed.ignored);
    const next = withMongoUri(base, parsed.patch);
    onApply(next, parsed.patch.ssl?.mode ?? next.ssl.mode);
    applied.current = parsed.patch;
    const uri = toMongoUri(next);
    const asTyped = toMongoUri({ ...base, ...parsed.patch }) === uri;
    setTyped({ text: asTyped ? text : uri, maskFrom: null, uri, error: null, ignored: parsed.ignored });
    return { text: asTyped ? text : uri, maskFrom: null };
  };
  return { text: shown, maskFrom: live?.maskFrom ?? null, onChange, error: live?.error ?? null, ignored: live?.ignored ?? [] };
}

/**
 * The URI line (first of the MongoDB lines), with its error or the options it does not keep.
 * A `SecretInput` shown as text (#439): its text reaches only the DOM property, never the
 * markup. A password waiting for its "@" is shown as dots (#651): the field holds the dots,
 * `field.text` the real text. While dots are shown, every edit is taken at `beforeinput`,
 * where the selection and the event's data say exactly what it does (`uriEditOf`), applied to
 * the real text and the field redrawn; an edit of any other kind (undo, redo, a drop, a spell
 * checker's or autocomplete's replacement, anything unknown) is refused, and one that reaches
 * the field without a cancelable `beforeinput` is undone at `input` (fail closed: an edit is
 * never guessed from the field's text). An IME composition cannot be cancelled: it runs in
 * the field, and its text is read at its end from the selection it started on. Without dots
 * the field's text is the real text and edits are the browser's. The dots are not copied, cut
 * or dragged out (as a password field), and a note under the field says the password is hidden.
 */
export function MongoUriRow({ field }: { field: MongoUriField }) {
  const input = useRef<HTMLInputElement>(null);
  // The field as last drawn: real text, hidden part, what it shows.
  const drawn = useRef({ text: field.text, maskFrom: field.maskFrom, shown: maskUri(field.text, field.maskFrom) });
  useSyncRef(drawn, { text: field.text, maskFrom: field.maskFrom, shown: maskUri(field.text, field.maskFrom) });
  // An IME composition: the selection it replaces and the field before it.
  const composition = useRef<{ from: number; to: number; text: string; maskFrom: number | null; shown: string } | null>(null);
  // Whether the input event being handled is part of a composition (set by onInput).
  const composing = useRef(false);
  const span = uriHiddenSpan(field.text, field.maskFrom);
  const hidden = span && span.end > span.start ? span : null;
  const described = [
    hidden && "cf-mongo-uri-hidden",
    field.error && "cf-mongo-uri-error",
    field.ignored.length > 0 && "cf-mongo-uri-ignored",
  ]
    .filter(Boolean)
    .join(" ");

  /** Draws `shown` with the caret at `at`, when the field shows something else. */
  const draw = (shown: string, at: number) => {
    const el = input.current;
    if (!el) return;
    if (el.value !== shown) el.value = shown;
    const pos = Math.min(Math.max(0, at), shown.length);
    if (document.activeElement === el) el.setSelectionRange(pos, pos);
  };
  /** Refuses an edit: the field shows what it showed, the caret where the edit started. */
  const refuse = (at: number) => draw(drawn.current.shown, at);
  /** Applies an edit to the real text, then draws the result. */
  const apply = (edit: UriEdit) => {
    const before = drawn.current;
    // A "•" typed into a hidden part cannot be told from its dots: refused (type it in Password).
    if (before.maskFrom !== null && edit.insert.includes(URI_MASK)) return refuse(edit.start);
    const next = applyUriEdit(before.text, before.maskFrom, edit);
    if (!uriEditIsSafe(before.text, next.text, edit.insert, maskUri(next.text, next.maskFrom))) return refuse(edit.start);
    const out = field.onChange(next.text, next.maskFrom);
    const shown = maskUri(out.text, out.maskFrom);
    drawn.current = { text: out.text, maskFrom: out.maskFrom, shown };
    // The caret goes where the edit put it, less what left before it (a password taken out).
    draw(shown, next.caret - (next.text.length - out.text.length));
  };

  // Native listener: React has no `beforeinput` of its own (its onBeforeInput is another event).
  useEffect(() => {
    const el = input.current;
    if (!el) return;
    const onBeforeInput = (e: InputEvent) => {
      const { text, maskFrom } = drawn.current;
      if (maskFrom === null || e.isComposing || e.inputType.includes("Composition")) return;
      const from = el.selectionStart ?? text.length;
      const to = el.selectionEnd ?? from;
      const data = e.data ?? e.dataTransfer?.getData("text/plain") ?? null;
      const edit = uriEditOf(text, from, to, e.inputType, data);
      e.preventDefault();
      if (edit) apply(edit);
    };
    el.addEventListener("beforeinput", onBeforeInput);
    return () => el.removeEventListener("beforeinput", onBeforeInput);
  });

  /** The field's text changed without a handled `beforeinput`. */
  const changed = (value: string, composing: boolean) => {
    const el = input.current;
    if (!el || composing) return;
    const started = composition.current;
    composition.current = null;
    const before = drawn.current;
    if (started) {
      // A composition replaced [from, to) of what was shown: its text is what now stands there.
      const tail = started.shown.length - started.to;
      const ok =
        value.length >= started.from + tail &&
        value.startsWith(started.shown.slice(0, started.from)) &&
        value.endsWith(started.shown.slice(started.to));
      if (!ok || started.shown !== before.shown) return refuse(started.from);
      return apply({ start: started.from, end: started.to, insert: value.slice(started.from, value.length - tail) });
    }
    // With a hidden part, an edit that did not come through `beforeinput` is not known: undone.
    if (before.maskFrom !== null) return refuse(el.selectionStart ?? 0);
    // Without a hidden part, the field's text is the real text.
    const pos = el.selectionStart ?? value.length;
    const out = field.onChange(value, null);
    const shown = maskUri(out.text, out.maskFrom);
    drawn.current = { text: out.text, maskFrom: out.maskFrom, shown };
    if (shown !== value) draw(shown, pos - (value.length - out.text.length));
  };

  // Copy, cut or drag of a selection that holds dots: refused, as from a password field.
  const guard = (e: { preventDefault: () => void }) => {
    const el = input.current;
    if (!el || !hidden) return;
    const from = el.selectionStart ?? 0;
    const to = el.selectionEnd ?? 0;
    if (from < hidden.end && to > hidden.start) e.preventDefault();
  };
  return (
    <>
      <div data-form-row="" className={rowClass}>
        <label htmlFor="cf-mongo-uri" className={labelClass}>
          {strings.mongo.uri}
        </label>
        <SecretInput
          ref={input}
          id="cf-mongo-uri"
          revealed
          autoCorrect="off"
          autoCapitalize="off"
          className={`${fieldClass} font-mono`}
          placeholder={strings.mongo.uriPlaceholder}
          aria-invalid={field.error !== null || undefined}
          aria-describedby={described || undefined}
          value={maskUri(field.text, field.maskFrom)}
          onValueChange={(value) => changed(value, composing.current)}
          // React calls onInput before onChange for the same event: a mid-composition input
          // is left to the composition's end (per event, never a flag that could stick).
          onInput={(e) => {
            composing.current = (e.nativeEvent as InputEvent).isComposing === true;
          }}
          onCompositionStart={(e) => {
            const el = e.currentTarget;
            composition.current = {
              from: el.selectionStart ?? 0,
              to: el.selectionEnd ?? el.selectionStart ?? 0,
              ...drawn.current,
            };
          }}
          onCompositionEnd={(e) => changed(e.currentTarget.value, false)}
          onBlur={() => {
            // A composition that never ended is dropped; the field shows the real text masked.
            composition.current = null;
            const el = input.current;
            if (el && el.value !== drawn.current.shown) el.value = drawn.current.shown;
          }}
          onCopy={guard}
          onCut={guard}
          onDragStart={guard}
        />
      </div>
      {hidden && (
        <NoteRow id="cf-mongo-uri-hidden" role="note" tone="text-muted">
          {strings.mongo.passwordHidden}
        </NoteRow>
      )}
      {field.error && (
        <NoteRow id="cf-mongo-uri-error" role="alert" tone="text-danger-text">
          {field.error}
        </NoteRow>
      )}
      {field.ignored.length > 0 && (
        <NoteRow id="cf-mongo-uri-ignored" role="note" tone="text-warning">
          {strings.mongo.ignored(field.ignored)}
        </NoteRow>
      )}
    </>
  );
}

const sameHosts = (a: string[], b: string[]) => a.length === b.length && a.every((h, i) => h === b[i]);

/**
 * Other hosts (comma-separated, after the Host line's) and the SRV box. SRV takes one DNS
 * name: no other host. Through SSH neither can be turned on (one host only).
 */
export function MongoHostsRow({ cfg, onPatch }: RowsProps) {
  const m = settingsOf(cfg);
  const set = (p: Partial<MongoSettings>) => onPatch({ mongo: { ...m, ...p } });
  // The text as typed ("h2, " while typing the next one) while it means the stored hosts.
  const [text, setText] = useState(() => mongoHostsText(m.extraHosts));
  const shown = sameHosts(parseMongoHosts(text), m.extraHosts) ? text : mongoHostsText(m.extraHosts);
  const overSsh = cfg.ssh !== null;
  return (
    <div data-form-row="" className={rowClass}>
      <label htmlFor="cf-mongo-hosts" className={labelClass}>
        {strings.mongo.otherHosts}
      </label>
      <div className="flex min-w-0 items-center gap-2">
        <input
          id="cf-mongo-hosts"
          className={fieldClass}
          placeholder={strings.mongo.otherHostsPlaceholder}
          disabled={m.srv || (overSsh && m.extraHosts.length === 0)}
          value={shown}
          onChange={(e) => {
            setText(e.target.value);
            set({ extraHosts: parseMongoHosts(e.target.value) });
          }}
        />
        <label className="flex h-7 shrink-0 items-center gap-2 text-text" {...tip(strings.mongo.srvHint)}>
          <input
            type="checkbox"
            className={checkboxClass}
            checked={m.srv}
            disabled={overSsh && !m.srv}
            onChange={(e) => set(e.target.checked ? { srv: true, extraHosts: [] } : { srv: false })}
          />
          {strings.mongo.srv}
        </label>
      </div>
    </div>
  );
}

/**
 * Authentication (auth database and mechanism, the LDAP-password warning), replica set
 * and advanced options: the MongoDB lines after Database.
 */
export function MongoSection({ cfg, onPatch }: RowsProps) {
  const m = settingsOf(cfg);
  const set = (p: Partial<MongoSettings>) => onPatch({ mongo: { ...m, ...p } });
  const plain = m.authMechanism === "plain";
  // LDAP authenticates against $external; SCRAM against the database, else admin.
  const setMechanism = (authMechanism: MongoAuth) => {
    const switching = (authMechanism === "plain") !== plain;
    set(switching ? { authMechanism, authSource: null } : { authMechanism });
  };
  const options = m.options;
  const setOption = (i: number, kv: [string, string]) => set({ options: options.map((o, j) => (j === i ? kv : o)) });
  // An option name is used once, but tag sets (a list) may repeat.
  const taken = (k: string, row: number) =>
    k !== MONGO_REPEATABLE_OPTION && options.some(([o], j) => j !== row && o === k);
  const addOption = () => {
    const key = MONGO_ALLOWED_OPTIONS.find((k) => !options.some(([o]) => o === k)) ?? MONGO_REPEATABLE_OPTION;
    set({ options: [...options, [key, ""]] });
  };
  const optionsLabel = <span className={labelClass}>{strings.mongo.options}</span>;

  return (
    <>
      <div data-form-row="" className={rowClass}>
        <label htmlFor="cf-mongo-auth-source" className={labelClass}>
          {strings.mongo.authSource}
        </label>
        <div className="flex min-w-0 items-center gap-2">
          <input
            id="cf-mongo-auth-source"
            className={fieldClass}
            placeholder={plain ? strings.mongo.externalAuthSource : (cfg.database ?? strings.mongo.defaultAuthSource)}
            value={m.authSource ?? ""}
            onChange={(e) => set({ authSource: e.target.value || null })}
          />
          <label htmlFor="cf-mongo-mechanism" className={inlineLabelClass}>
            {strings.mongo.mechanism}
          </label>
          <select
            id="cf-mongo-mechanism"
            className={`${fieldBaseClass} w-40 shrink-0`}
            value={m.authMechanism}
            onChange={(e) => setMechanism(e.target.value as MongoAuth)}
          >
            {MECHANISMS.map((k) => (
              <option key={k} value={k}>
                {strings.mongo.mechanisms[k]}
              </option>
            ))}
          </select>
        </div>
      </div>
      {plain && cfg.ssl.mode !== "verifyFull" && (
        <NoteRow role="note" tone="text-warning">
          {cfg.ssh ? strings.mongo.ldapUnverifiedSsh : strings.mongo.ldapUnverified}
        </NoteRow>
      )}
      <div data-form-row="" className={rowClass}>
        <label htmlFor="cf-mongo-replica-set" className={labelClass}>
          {strings.mongo.replicaSet}
        </label>
        <input
          id="cf-mongo-replica-set"
          className={fieldClass}
          placeholder={strings.mongo.replicaSetPlaceholder}
          disabled={cfg.ssh !== null && !m.replicaSet}
          value={m.replicaSet ?? ""}
          onChange={(e) => set({ replicaSet: e.target.value || null })}
        />
      </div>
      {options.map(([key, value], i) => (
        <div key={i} data-form-row="" className={rowClass}>
          {i === 0 ? optionsLabel : <span />}
          <div className="flex min-w-0 items-center gap-2">
            <select
              aria-label={strings.mongo.optionName(i + 1)}
              className={`${fieldBaseClass} w-56 shrink-0`}
              value={key}
              onChange={(e) => setOption(i, [e.target.value, value])}
            >
              {MONGO_ALLOWED_OPTIONS.map((k) => (
                <option key={k} value={k} disabled={taken(k, i)}>
                  {k}
                </option>
              ))}
            </select>
            <input
              aria-label={strings.mongo.optionValue(i + 1)}
              className={fieldClass}
              autoComplete="off"
              spellCheck={false}
              value={value}
              onChange={(e) => setOption(i, [key, e.target.value])}
            />
            <button
              type="button"
              className={iconButtonClass}
              aria-label={strings.mongo.removeOption(key)}
              {...tip(strings.mongo.removeOption(key))}
              onClick={() => set({ options: options.filter((_, j) => j !== i) })}
            >
              <X aria-hidden className="size-4" />
            </button>
          </div>
        </div>
      ))}
      <div data-form-row="" className={rowClass}>
        {options.length === 0 ? optionsLabel : <span />}
        <div className="flex min-w-0 items-center">
          <button type="button" className={buttonClass} onClick={addOption}>
            {strings.mongo.addOption}
          </button>
        </div>
      </div>
    </>
  );
}

/** An SRV record, other hosts or a replica set: no SSH tunnel (it leads to one host). */
export function mongoSshBlocked(cfg: ConnectionConfig): boolean {
  const m = settingsOf(cfg);
  return m.srv || m.extraHosts.length > 0 || (m.replicaSet ?? "").trim() !== "";
}

/**
 * Under the Over SSH box: what a tunnel allows (TLS verify-full, SRV, other hosts and
 * replica set are off through it), or why the box is off. Mirrors `mongo::options::check_tunnel`.
 */
export function MongoSshNote({ cfg }: { cfg: ConnectionConfig }) {
  const text = cfg.ssh !== null ? strings.mongo.sshLimits : mongoSshBlocked(cfg) ? strings.mongo.sshUnavailable : null;
  if (!text) return null;
  return (
    <NoteRow role="note" tone="text-text-2">
      {text}
    </NoteRow>
  );
}
