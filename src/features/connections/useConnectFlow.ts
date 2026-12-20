import { useCallback, useEffect, useRef, useState } from "react";
import {
  isCertificateUntrusted,
  isDbLoginRefused,
  isHostKeyChanged,
  isHostKeyUnknown,
  isPasswordRequired,
  isSshAuthFailed,
  isSshPassphraseRequired,
  isSshPasswordRequired,
  isTlsUnavailable,
  toAppError,
} from "../../lib/errors";
import { sslModesFor } from "../../lib/ssl";
import { strings } from "../../lib/strings";
import type { AppError, ConnectionConfig, SshAuth, SslMode } from "../../lib/types";
import { useSyncRef } from "../../lib/useSyncRef";

export interface FlowSecrets {
  password: string | null;
  sshSecret: string | null;
  acceptFingerprint: string | null;
}

export type SecretPromptKind = "password" | "sshPassword" | "sshPassphrase";

/** Why the server's TLS could not be used (#588): its certificate, or no TLS at all. */
export type TlsProblem = "certificate" | "unavailable";

export type FlowPrompt =
  /**
   * `noPassword`: the prompt offers "No password" (#608), set only for the DB password asked
   * with none given, when the flow has a `noPassword` handler.
   */
  | { kind: SecretPromptKind; error: string | null; noPassword?: true }
  | { kind: "hostKey"; fingerprint: string; host: string }
  /** `message`: the backend's fixed text of why. */
  | { kind: "tls"; problem: TlsProblem; message: string };

/** The SSL mode a TLS refusal can be answered with: it no longer checks what failed. */
const LOWER_TO: Record<TlsProblem, SslMode> = { certificate: "require", unavailable: "disable" };

/** The SSL modes, from the weakest. */
const STRENGTH: SslMode[] = ["disable", "prefer", "require", "verifyCa", "verifyFull"];

/**
 * `mode` is strictly weaker than `cfg`'s SSL mode and offered by its driver: only then can a
 * TLS refusal be answered with it (a refusal in Require that Require cannot get past is
 * reported, never asked about, #588).
 */
export function lowersSsl(mode: SslMode, cfg: ConnectionConfig): boolean {
  return STRENGTH.indexOf(mode) < STRENGTH.indexOf(cfg.ssl.mode) && sslModesFor(cfg.kind).includes(mode);
}

/**
 * What a flow can do about a TLS refusal (#588). The question is asked only with `lowerSsl`
 * and when `canLower` says the mode it offers lowers the connection's; otherwise the
 * refusal is reported.
 */
export interface TlsHandlers<C> {
  /**
   * "Send my password to an unverified server / unencrypted": puts `mode` on the connection
   * (saved where the connection is) and returns the context to connect again with. A
   * rejection is handled like the connect's own (a secret the save asks for is prompted, then
   * the lowering is retried).
   */
  lowerSsl?: (mode: SslMode, secrets: FlowSecrets, context: C) => Promise<C>;
  /** Whether `mode` lowers the context's SSL mode (`lowersSsl` for a ConnectionConfig). */
  canLower?: (mode: SslMode, context: C) => boolean;
  /** "Provide the CA certificate": the flow ends, the caller shows where the CA file goes. */
  provideCa?: (context: C) => void;
  /**
   * "No password" in the password prompt (#608), for an account that has none: puts the None
   * password mode on the connection (saved where the connection is) and returns the context
   * to connect again with, without a password. Offered only when the backend asks for the
   * DB password and none was given (never after a refusal: the server wants one). A rejection
   * is handled like the connect's own. Without it, the choice is not offered.
   */
  noPassword?: (secrets: FlowSecrets, context: C) => Promise<C>;
}

/** What a flow knows about the SSH side of the connection it runs for. */
export interface FlowTarget {
  /** The SSH server as configured: the host-key prompt's label when the error names none. */
  host: string;
  /** null without SSH. */
  sshAuth: SshAuth | null;
  /** With no SSH secret typed, the backend uses the one in the keyring. */
  sshSecretStored: boolean;
  /**
   * The connection sends a DB password (Keyring or Ask; not SQLite, not "none"): a login the
   * server refuses asks for it again.
   */
  dbPassword: boolean;
}

const NO_TARGET: FlowTarget = { host: "", sshAuth: null, sshSecretStored: false, dbPassword: false };

/** The flow target of `cfg`. */
export function flowTarget(cfg: ConnectionConfig): FlowTarget {
  const dbPassword = cfg.kind !== "sqlite" && cfg.passwordMode !== "none";
  const ssh = cfg.ssh;
  if (!ssh) return { ...NO_TARGET, dbPassword };
  return {
    host: ssh.port !== null ? `${ssh.host}:${ssh.port}` : ssh.host,
    sshAuth: ssh.auth,
    sshSecretStored: cfg.id !== "" && ssh.auth !== "agent" && ssh.secretMode === "keyring",
    dbPassword,
  };
}

/**
 * The secrets rule of Test, Save and Connect (#597), one place for all three: which prompt
 * an error asks for, or null when the flow cannot continue.
 *
 * The backend decides when a secret is missing, the same way for the three (`manager.rs`
 * `resolve_password`, `store::secret_follows`): Ask mode always; Keyring mode when nothing
 * is typed and nothing stored follows the connection (a new one; another server, account or
 * SSH target; TLS settings weaker than the stored ones); never when it is typed, or stored
 * and still following. It answers "… required", asked here with no error line, or with the
 * "not accepted" line when a secret was given. A login the server refused (a wrong or
 * outdated password) asks again with the server's words; an SSH password refused too. A
 * changed host key never asks (`start` rejects); an unknown one asks to be trusted.
 *
 * A TLS refusal (#588) asks only when `lowerable` says the mode it offers may be used (the
 * flow can lower the connection's mode to it, and has not lowered it yet); otherwise it is
 * reported. Lowering never releases the stored password: a weaker mode makes the backend
 * ask for it again (`store::secret_follows`).
 */
export function promptFor(
  err: AppError,
  secrets: FlowSecrets,
  target: FlowTarget,
  lowerable: (mode: SslMode) => boolean = () => false,
): FlowPrompt | null {
  // A secret that was given (typed, or stored for the SSH one) was rejected: say so.
  const secret = (kind: SecretPromptKind, rejected: boolean): FlowPrompt => ({
    kind,
    error: rejected ? strings.secretPrompt[kind].retry : null,
  });
  const sshGiven = secrets.sshSecret !== null || target.sshSecretStored;
  if (isPasswordRequired(err)) return secret("password", secrets.password !== null);
  if (isSshPasswordRequired(err)) return secret("sshPassword", secrets.sshSecret !== null);
  if (isSshPassphraseRequired(err)) return secret("sshPassphrase", sshGiven);
  // The server refused the SSH password (typed or stored): ask for it again.
  if (isSshAuthFailed(err) && target.sshAuth === "password") return secret("sshPassword", true);
  if (isDbLoginRefused(err) && target.dbPassword) return { kind: "password", error: err.message };
  if (isHostKeyUnknown(err)) {
    return { kind: "hostKey", fingerprint: err.message, host: err.host ?? target.host };
  }
  const tls = (problem: TlsProblem): FlowPrompt | null =>
    lowerable(LOWER_TO[problem]) ? { kind: "tls", problem, message: err.message } : null;
  if (isCertificateUntrusted(err)) return tls("certificate");
  if (isTlsUnavailable(err)) return tls("unavailable");
  return null;
}

/**
 * Whether a connect without any secret given that failed with `err` would show a prompt
 * (a secret to type, a host key to trust, a TLS refusal to answer): a reconnect then runs the
 * flow (#123).
 */
export function flowPrompts(err: AppError, target: FlowTarget, cfg?: ConnectionConfig): boolean {
  const lowerable = (mode: SslMode) => (cfg ? lowersSsl(mode, cfg) : true);
  return promptFor(err, { password: null, sshSecret: null, acceptFingerprint: null }, target, lowerable) !== null;
}

/** `secrets` with the prompt's answer applied. */
function answered(secrets: FlowSecrets, prompt: FlowPrompt, value: string): FlowSecrets {
  switch (prompt.kind) {
    case "password":
      return { ...secrets, password: value };
    case "sshPassword":
    case "sshPassphrase":
      return { ...secrets, sshSecret: value };
    case "hostKey":
      return { ...secrets, acceptFingerprint: prompt.fingerprint };
    case "tls":
      return secrets;
  }
}

/** What a flow's wait resolves with once `abort` (or a newer `start`) ended it. */
const ABORTED = Symbol("aborted");
/** The password prompt's "No password" answer (#608). */
const NO_PASSWORD = Symbol("noPassword");
type Answer = string | null | typeof NO_PASSWORD;

/**
 * Runs `run` and, on each recognised error (`promptFor`), shows the matching prompt, keeps
 * the secrets already given and runs again. `start` resolves with run's result, or
 * undefined when the user cancels a prompt; it rejects with any other error — a changed
 * host key rejects with `strings.ssh.hostKeyChanged`, never prompting — and with the
 * refusal itself when the user cancels the prompt that followed a refused login (DB or SSH
 * password), so that the caller can say why it failed.
 *
 * With `tls.lowerSsl`, a TLS refusal (a certificate that failed verification, encryption
 * refused) asks too (#588), when `tls.canLower` says the mode it offers (`require` /
 * `disable`) is weaker than the connection's: Cancel ends the flow; "Provide the CA
 * certificate" ends it through `tls.provideCa`; the lowering button lowers the mode through
 * `lowerSsl`, then runs once more. Only that choice lowers it, and only once per flow: a TLS
 * refusal after it is reported.
 *
 * With `tls.noPassword`, a password asked with none given offers "No password" too (#608):
 * the handler puts the None mode on the connection, then the flow runs again without one.
 *
 * `after`: an error an attempt made outside the flow already met (a reconnect, #597): the
 * flow starts at its prompt instead of trying again with the same secrets first (a stored
 * password the server just refused would be refused once more, and lock-out policies count).
 *
 * `context` (e.g. the connection) is bound to one `start`: every attempt of that flow
 * gets it, and `context` exposes it while the flow's prompt is open. `target`
 * (`flowTarget(cfg)`) tells which SSH secret a refusal concerns and labels the host-key
 * prompt when the backend does not name the server.
 *
 * Single flight: a new `start` supersedes the running flow, which then resolves
 * undefined at once, without waiting for its run (or its lowering), prompting, retrying or
 * reporting its result or error, and never touches the new flow's prompt. `abort` does the
 * same with no new flow (Cancel of a running Test, #597; the backend's attempt ends on its
 * own timeouts and its answer is dropped), and so does an unmount.
 */
export function useConnectFlow<C, T>(
  run: (secrets: FlowSecrets, context: C) => Promise<T>,
  tls: TlsHandlers<C> = {},
) {
  /**
   * `key`: one per question asked, so a question that replaces another one remounts.
   * `afterLowering`: asked once the user chose to lower the TLS mode in this flow.
   */
  const [active, setActive] = useState<{ prompt: FlowPrompt; context: C; key: number; afterLowering: boolean } | null>(
    null,
  );
  const askedRef = useRef(0);
  const runRef = useRef(run);
  useSyncRef(runRef, run);
  const tlsRef = useRef(tls);
  useSyncRef(tlsRef, tls);
  /** Resolves the prompt on screen with its answer, or null for Cancel. */
  const answerRef = useRef<((value: Answer) => void) | null>(null);
  /** Generation of the current flow; older flows are superseded. */
  const genRef = useRef(0);
  /** Ends the current flow's wait for its run at once (a newer start, abort, unmount). */
  const abortRef = useRef<() => void>(() => {});

  /** Closes the prompt and hands its answer (null = Cancel) to the waiting flow. */
  const settle = useCallback((value: Answer) => {
    const answer = answerRef.current;
    answerRef.current = null;
    setActive(null);
    answer?.(value);
  }, []);

  const start = useCallback(
    async (
      initial: FlowSecrets,
      started: C,
      target: Partial<FlowTarget> = {},
      after: AppError | null = null,
    ): Promise<T | undefined> => {
      const tgt: FlowTarget = { ...NO_TARGET, ...target };
      const gen = ++genRef.current;
      const current = () => genRef.current === gen;
      abortRef.current(); // the previous flow resolves now, not when its run answers
      settle(null); // supersede the previous flow's prompt, if any
      let abort = () => {};
      const aborted = new Promise<typeof ABORTED>((resolve) => {
        abort = () => resolve(ABORTED);
      });
      abortRef.current = abort;
      /** The context of this flow: the one it started with, then the lowered one. */
      let context = started;
      let secrets = initial;
      /** The error an earlier attempt already met: the flow starts at its prompt. */
      let met: AppError | null = after;
      /** The mode chosen in the TLS prompt, until the lowering went through. */
      let lowering: SslMode | null = null;
      let lowered = false;
      /** "No password" was chosen, until the handler applied it (#608). */
      let skipping = false;
      const ask = (prompt: FlowPrompt) =>
        new Promise<Answer>((resolve) => {
          answerRef.current = resolve;
          const afterLowering = lowered || lowering !== null;
          setActive({ prompt, context, key: ++askedRef.current, afterLowering });
        });
      try {
        for (;;) {
          let result: T | typeof ABORTED;
          try {
            if (met !== null) {
              const e = met;
              met = null;
              throw e;
            }
            const lowerSsl = tlsRef.current.lowerSsl;
            if (lowering !== null && lowerSsl) {
              const next = await Promise.race([lowerSsl(lowering, secrets, context), aborted]);
              if (next === ABORTED || !current()) return undefined;
              context = next;
              lowering = null;
              lowered = true;
            }
            const noPassword = tlsRef.current.noPassword;
            if (skipping && noPassword) {
              const next = await Promise.race([noPassword(secrets, context), aborted]);
              if (next === ABORTED || !current()) return undefined;
              context = next;
              skipping = false;
              secrets = { ...secrets, password: null };
            }
            result = await Promise.race([runRef.current(secrets, context), aborted]);
          } catch (e) {
            if (!current()) return undefined;
            const err = toAppError(e);
            if (isHostKeyChanged(err)) {
              throw { kind: err.kind, message: strings.ssh.hostKeyChanged(err.message, err.host, err.offending) };
            }
            const lowerable = (mode: SslMode) =>
              !lowered &&
              lowering === null &&
              tlsRef.current.lowerSsl !== undefined &&
              (tlsRef.current.canLower?.(mode, context) ?? false);
            let next = promptFor(err, secrets, tgt, lowerable);
            if (!next) throw e;
            if (next.kind === "password" && isPasswordRequired(err) && secrets.password === null && tlsRef.current.noPassword) {
              next = { ...next, noPassword: true };
            }
            const value = await ask(next);
            if (!current()) return undefined;
            if (value === null) {
              if (isDbLoginRefused(err) || isSshAuthFailed(err)) throw e;
              return undefined;
            }
            if (value === NO_PASSWORD) {
              skipping = true;
              continue;
            }
            if (next.kind === "tls") {
              if (value !== "lower") {
                tlsRef.current.provideCa?.(context);
                return undefined;
              }
              lowering = LOWER_TO[next.problem];
              continue;
            }
            secrets = answered(secrets, next, value);
            continue;
          }
          return result !== ABORTED && current() ? result : undefined;
        }
      } finally {
        if (current()) {
          answerRef.current = null;
          setActive(null);
        }
      }
    },
    [settle],
  );

  const submit = useCallback((secret: string) => settle(secret), [settle]);
  const trust = useCallback(() => settle(""), [settle]);
  /** The TLS prompt's choices other than Cancel: lower the mode, or provide the CA file. */
  const chooseTls = useCallback((choice: "lower" | "ca") => settle(choice), [settle]);
  const cancel = useCallback(() => settle(null), [settle]);
  /** The password prompt's "No password" (#608): the flow's `noPassword` handler applies it. */
  const skipPassword = useCallback(() => settle(NO_PASSWORD), [settle]);
  /** Ends the running flow, prompt included: it resolves undefined at once. */
  const abort = useCallback(() => {
    genRef.current++;
    abortRef.current();
    settle(null);
  }, [settle]);

  // An unmount ends the running flow, its prompt included.
  useEffect(
    () => () => {
      genRef.current++;
      abortRef.current();
      answerRef.current?.(null);
    },
    [],
  );

  /**
   * `submit` answers a secret prompt, `trust` accepts the host-key prompt's fingerprint,
   * `chooseTls` answers the TLS prompt, `skipPassword` the password prompt's "No password",
   * `abort` ends the flow.
   */
  return {
    start,
    prompt: active?.prompt ?? null,
    /** Changes with each question asked: the `key` of the prompt's component. */
    promptKey: active?.key ?? 0,
    /** The context of the flow whose prompt is open. */
    context: active?.context ?? null,
    /**
     * The open prompt follows the user's choice to lower the TLS mode: a password asked then
     * is asked because a weaker mode does not take the stored one along (#597).
     */
    afterLowering: active?.afterLowering ?? false,
    submit,
    trust,
    chooseTls,
    cancel,
    skipPassword,
    abort,
  };
}
