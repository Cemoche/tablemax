// Pieces shared by the connection URL readers and writers (connectionUrl.ts, mongoUri.ts,
// redisUrl.ts): hosts, percent-decoding, where the user info ends, the `ssh=` parameters.
import { strings } from "./strings";
import type { SshAuth, SshSettings } from "./types";

/** An IPv6 address in brackets, any other host as it is. */
export const bracket = (host: string) => (host.includes(":") && !host.startsWith("[") ? `[${host}]` : host);

/** Percent-decoded; a malformed escape leaves the text as written. */
export const decode = (s: string) => {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
};

/**
 * Where the user info of a URL's text after the scheme ends (the index of its "@"), or -1.
 * As the Node.js MongoDB driver: the last "@" of the authority; when the authority has none,
 * a `user:password@` whose password holds a raw "/", "?" or "#" still ends at the first "@"
 * after it, so that no part of the password is read as a host, a port or a database.
 */
export function userInfoEnd(rest: string): number {
  const standard = (/^[^/?#]*/.exec(rest)?.[0] ?? "").lastIndexOf("@");
  if (standard >= 0) return standard;
  const node = /^[^:@/?#]*:[^@]*@/.exec(rest);
  return node ? node[0].length - 1 : -1;
}

/** The value of an `ssh=` parameter: `[user@]host[:port]`, never a password. */
export function sshParam(ssh: SshSettings): string {
  // The user is percent-encoded so a ":" in it is not read back as a password separator.
  return `${ssh.user ? `${encodeURIComponent(ssh.user)}@` : ""}${bracket(ssh.host)}${ssh.port !== null ? `:${ssh.port}` : ""}`;
}

/** The `ssh=` and `ssh-auth=` parameters of a tunnel; none without one. */
export function sshQuery(ssh: SshSettings | null): string[] {
  if (!ssh) return [];
  const params = [`ssh=${encodeURIComponent(sshParam(ssh))}`];
  // Key file and secret storage are local choices and are not exported.
  if (ssh.auth !== "password") params.push(`ssh-auth=${ssh.auth}`);
  return params;
}

/** The SSH settings of an `ssh=` value; a password after "user:" is never kept. */
export function parseSsh(value: string, warnings: string[]): SshSettings | null {
  const m = /^(?:([^@]+)@)?(\[[^\]]+\]|[^:@[\]]+)(?::(\d{1,5}))?$/.exec(value);
  if (!m) return null;
  const host = m[2].replace(/^\[|\]$/g, "");
  let user: string | null = m[1] ?? null;
  if (user?.includes(":")) {
    user = user.slice(0, user.indexOf(":")) || null;
    warnings.push(strings.url.sshPasswordIgnored);
  }
  if (user) user = decode(user) || null;
  return {
    host,
    port: m[3] ? Number(m[3]) : null,
    user,
    auth: "password",
    keyFile: null,
    secretMode: "keyring",
  };
}

/** The value of an `ssh-auth=` parameter, or null with a warning. */
export function parseSshAuth(value: string, warnings: string[]): SshAuth | null {
  if (value === "password" || value === "key" || value === "agent") return value;
  warnings.push(strings.url.invalidSshAuth(value));
  return null;
}

/** The tunnel of a URL once all its parameters are read: `ssh=` with the `ssh-auth=` method. */
export function withSshAuth(ssh: SshSettings | null, auth: SshAuth | null, warnings: string[]): SshSettings | null {
  if (!ssh && auth) warnings.push(strings.url.sshAuthWithoutSsh);
  return ssh && auth ? { ...ssh, auth, secretMode: auth === "agent" ? "none" : "keyring" } : ssh;
}
