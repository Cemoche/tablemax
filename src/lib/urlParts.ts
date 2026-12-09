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
 * after it, so that no part of the password is read as a host, a port or a database. That
 * fallback only serves an authority that is not a host (`isHost`, #483): `h:27017/?appName=a@b`
 * is host `h`, not user `h` at host `b`; a raw "@" left after a host is `rawAtAfterHost`'s.
 */
/**
 * `host`, `host:port`, `[v6]` or `[v6]:port` (SQL Server's `host,port` too): an authority
 * without user info. Rust's `store::is_host_port` is the same rule (`user-info-cases.json`).
 */
export const isHostPort = (authority: string): boolean => /^(?:\[[^\]]*\]|[^:[\]@]*)(?::[0-9]*)?$/.test(authority);

export function userInfoEnd(rest: string, isHost: (authority: string) => boolean = () => false): number {
  const authority = /^[^/?#]*/.exec(rest)?.[0] ?? "";
  const standard = authority.lastIndexOf("@");
  if (standard >= 0) return standard;
  if (isHost(authority)) return -1;
  const node = /^[^:@/?#]*:[^@]*@/.exec(rest);
  return node ? node[0].length - 1 : -1;
}

/**
 * What a Host never holds (#483): a user info, a path, a query or fragment, a parameter
 * (`;`, `=`, `&`), a backslash, white space or a control character. A host that holds one is
 * a URL, `user:password@host` or a connection string typed in the field: saved, its password
 * would sit in the stored settings and the connection list.
 */
export const NOT_A_HOST = /[@/\s\\;?#=&\p{Cc}]/u;

/** The words of a parameter name: split at `_ - .` and where a lower-case letter or a digit meets an upper-case one. */
function nameWords(name: string): string[] {
  return name
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[^A-Za-z0-9]+/)
    .filter((w) => w !== "")
    .map((w) => w.toLowerCase());
}

const SECRET_WORDS = new Set([
  "password",
  "passwd",
  "pass",
  "pwd",
  "passphrase",
  "secret",
  "token",
  "key",
  "apikey",
  "accesskey",
  "privatekey",
  "credential",
  "credentials",
  "sslpassword",
]);

/**
 * Whether a parameter's name says it carries a secret (#483): one of its whole words is a
 * password, a passphrase, a token, a key (`sslPassword`, `api_key`, libpq's `sslpassword`);
 * never a name whose last word is `file` or `path` (`keyFile`), nor a word that merely holds
 * one (`Passport`, `Bypass`). Such a parameter is never kept, and the import says so without
 * its value. Rust's `store::is_secret_name` reads the same cases (`user-info-cases.json`).
 */
export function isSecretParam(name: string): boolean {
  const words = nameWords(name);
  const last = words[words.length - 1];
  if (last === "file" || last === "path") return false;
  return words.some((w) => SECRET_WORDS.has(w));
}

/**
 * A parameter's name as a message shows it: up to its first character outside
 * `[A-Za-z0-9_.-]` (so no `=value`, no control or bidi character), 40 characters at most.
 */
export const paramName = (name: string): string => /^[A-Za-z0-9_.-]{0,40}/.exec(name)?.[0] ?? "";

/** The warning of a parameter a URL's parser does not read: a secret's says so (#483), never its value. */
export function droppedParam(name: string): string {
  const shown = paramName(name);
  return isSecretParam(shown) ? strings.url.secretParamDropped(shown) : strings.url.unknownParam(shown);
}

/**
 * Whether `text` (a user name, a database) holds a `name=value` whose name is a secret's, as a
 * JDBC or ADO.NET string writes them (`app;password=…`): such a URL is refused, never kept.
 */
export function holdsSecretParam(text: string): boolean {
  return text.split(/[;&?]/).some((part) => {
    const eq = part.indexOf("=");
    return eq > 0 && isSecretParam(part.slice(0, eq).trim());
  });
}

/**
 * Whether a raw "@" after the host is what is left of a password cut short by a raw "/", "?"
 * or "#" (`scheme://admin:1234/abc@host` reads as host `admin`, port 1234, database `abc@host`):
 * one in the path or the fragment, in a parameter's name, or in the value of a parameter
 * other than `free` ones (an `ssh=user@bastion`). Such a URL is refused, never guessed: what
 * is read there would be saved or shown (#483, review of #558).
 */
export function rawAtAfterHost(
  path = "",
  query = "",
  fragment = "",
  free: (name: string) => boolean = (name) => name === "ssh",
): boolean {
  if (path.includes("@") || fragment.includes("@")) return true;
  return query.split("&").some((pair) => {
    const eq = pair.indexOf("=");
    const name = eq >= 0 ? pair.slice(0, eq) : pair;
    if (name.includes("@")) return true;
    return eq >= 0 && pair.slice(eq + 1).includes("@") && !free(decode(name));
  });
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
  warnings.push(strings.url.invalidSshAuth);
  return null;
}

/** The tunnel of a URL once all its parameters are read: `ssh=` with the `ssh-auth=` method. */
export function withSshAuth(ssh: SshSettings | null, auth: SshAuth | null, warnings: string[]): SshSettings | null {
  if (!ssh && auth) warnings.push(strings.url.sshAuthWithoutSsh);
  return ssh && auth ? { ...ssh, auth, secretMode: auth === "agent" ? "none" : "keyring" } : ssh;
}
