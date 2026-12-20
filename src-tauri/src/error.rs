use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum ErrorKind {
    Connection,
    Auth,
    Query,
    Cancelled,
    ConnectionLost,
    NotFound,
    Secret,
    Io,
    Invalid,
    HostKeyUnknown,
    HostKeyChanged,
    /// The connection, or the workspace, SQL session or transfer a command names, is open
    /// in another window. The message is a fixed text: it tells nothing about that window.
    OpenInOtherWindow,
    /// Safe mode: the batch needs a confirmation and nothing of it was run; the message
    /// lists the indices of the statements to confirm, comma-separated (`"0,2"`).
    ConfirmationRequired,
    /// The server's TLS certificate failed verification (`driver::tls::certificate_error`).
    /// The message is one fixed text per cause: never the certificate, a host name or the
    /// TLS library's own text.
    CertificateUntrusted,
    /// The SSL mode asks for TLS and the server offers none (fixed text,
    /// `driver::tls::TLS_UNAVAILABLE`).
    TlsUnavailable,
    /// The server asks for a login method TableMax does not answer (MySQL / MariaDB:
    /// `mysql_clear_password`, `mysql_old_password`, an unknown plugin, a second change of
    /// method; `driver::mysql::login_refusal`). Not `Auth`: another password cannot help, so
    /// the interface shows the message instead of asking for one (#608). TableMax's own text.
    AuthUnsupported,
}

#[derive(Debug, Clone, thiserror::Error, Serialize)]
#[error("{message}")]
pub struct AppError {
    pub kind: ErrorKind,
    pub message: String,
    /// The widget an `Invalid` board save is about (`boards::validate`): its id, as the
    /// interface sent it. Serialized as `widgetId` only when set.
    #[serde(rename = "widgetId", skip_serializing_if = "Option::is_none")]
    pub widget_id: Option<String>,
    /// The SSH server (`host:port`, after `~/.ssh/config`) a `HostKeyUnknown` /
    /// `HostKeyChanged` error is about: the name its key is checked and stored under.
    /// Serialized only when set, so every other error keeps the `{kind, message}` shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// A `HostKeyChanged` error only: the known_hosts entry holding the conflicting key,
    /// `<file>:<line>` (OpenSSH's "Offending key in …"), so the user knows which file to
    /// edit. A path of the user's: shown to them, never logged. Serialized only when set.
    /// A `Box<str>` keeps `AppError` under clippy's `result_large_err` bound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offending: Option<Box<str>>,
    /// The server's own error number, where a driver keeps it (MySQL / MariaDB: 1142
    /// "command denied"…). For the backend only: the message is in the server's language
    /// (`lc_messages`), the number is not. Never serialized.
    #[serde(skip)]
    pub code: Option<u16>,
    /// The server's SQLSTATE for this error (PostgreSQL, MySQL, MariaDB), when it sent one.
    /// Never serialized: the frontend branches on `kind`.
    #[serde(skip)]
    pub sqlstate: Option<String>,
    /// Set by `secrets::BoundedSecretStore` only (#386): why a keyring call has no answer.
    /// For the backend only (a timed-out write may still take effect). Never serialized.
    #[serde(skip)]
    pub keyring: Option<KeyringUnanswered>,
    /// The error comes from the SSH side of the connection (the tunnel, its server, the SSH
    /// agent, a missing SSH secret), never from the database server (#608). Set by TableMax
    /// only ([`AppError::from_ssh`]: `manager` marks everything opening a tunnel returns), so
    /// a database server cannot pass its refusal off as an SSH one by its text. Serialized
    /// as `"ssh": true` only when set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ssh: bool,
}

/// Why a keyring call has no answer (#386).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyringUnanswered {
    /// Sent, and the keyring did not answer in time: it may still take effect.
    TimedOut,
    /// Not sent: an earlier call is still unanswered. Nothing changed.
    NotTried,
}

impl AppError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            widget_id: None,
            host: None,
            offending: None,
            code: None,
            sqlstate: None,
            keyring: None,
            ssh: false,
        }
    }

    /// The same error, marked as coming from the SSH side ([`Self::ssh`]).
    pub fn from_ssh(mut self) -> Self {
        self.ssh = true;
        self
    }

    /// The same error, marked as a keyring call without an answer.
    pub fn with_keyring(mut self, why: KeyringUnanswered) -> Self {
        self.keyring = Some(why);
        self
    }

    pub fn with_code(mut self, code: u16) -> Self {
        self.code = Some(code);
        self
    }

    /// The same error carrying the server's SQLSTATE.
    pub fn with_sqlstate(mut self, sqlstate: impl Into<String>) -> Self {
        self.sqlstate = Some(sqlstate.into());
        self
    }

    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }

    pub fn with_offending(mut self, offending: impl Into<String>) -> Self {
        self.offending = Some(offending.into().into_boxed_str());
        self
    }

    pub fn with_widget(mut self, widget_id: impl Into<String>) -> Self {
        self.widget_id = Some(widget_id.into());
        self
    }
}

pub type AppResult<T> = Result<T, AppError>;

/// What a call answers when its command panicked (`ipc_boundary`), or when a task it waited
/// for did. A fixed text: a panic's own message can quote SQL, server data, a path or a
/// secret, and is never shown nor sent anywhere.
pub const INTERNAL_ERROR: &str =
    "Internal error: the operation stopped unexpectedly. Its outcome is unknown.";

/// A task a call waited for was cancelled (the runtime shutting down): a fixed text, not
/// tokio's (which names the task).
pub const TASK_CANCELLED: &str = "Internal error: a background task was stopped.";

impl AppError {
    /// [`INTERNAL_ERROR`], as `Io`: the kind the frontend already reads as "failed, outcome
    /// unknown" (a grid commit, `pendingChanges.ts`) and shows with its message elsewhere.
    pub fn internal() -> Self {
        Self::new(ErrorKind::Io, INTERNAL_ERROR)
    }
}

/// A `spawn_blocking` or spawned task that did not return: its panic message (tokio's
/// `Display` quotes it) never reaches the error.
impl From<tokio::task::JoinError> for AppError {
    fn from(e: tokio::task::JoinError) -> Self {
        if e.is_panic() {
            Self::internal()
        } else {
            Self::new(ErrorKind::Io, TASK_CANCELLED)
        }
    }
}

/// Defence in depth for a driver that shows a server's or a library's message: they never
/// put the password in it, so a message that contains it does so by coincidence (password
/// `admin`, "not authorized on admin"). Substituting it would point at the password; the
/// whole message is replaced instead, by a generic one of the same kind that names the
/// `server` ("MongoDB", "Redis").
pub fn withhold_if_password(err: AppError, password: Option<&str>, server: &str) -> AppError {
    match password {
        Some(p) if !p.is_empty() && err.message.contains(p) => {
            let message = match err.kind {
                ErrorKind::Auth => "authentication failed".to_string(),
                _ => format!("cannot connect to the {server} server"),
            };
            AppError::new(err.kind, message)
        }
        _ => err,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_containing_the_password_is_withheld_whole() {
        let err = AppError::new(
            ErrorKind::Query,
            "not authorized on admin to execute command { hello: 1 }",
        );
        let out = withhold_if_password(err, Some("admin"), "MongoDB");
        assert_eq!(out.kind, ErrorKind::Query);
        assert_eq!(out.message, "cannot connect to the MongoDB server");
        assert!(!out.message.contains("<redacted>"));
        assert!(!out.message.contains("admin"));

        let auth = AppError::new(
            ErrorKind::Auth,
            "SCRAM failure for user a: Authentication failed.",
        );
        let out = withhold_if_password(auth, Some("a"), "MongoDB");
        assert_eq!(out.kind, ErrorKind::Auth);
        assert_eq!(out.message, "authentication failed");

        let redis = AppError::new(ErrorKind::Connection, "LOADING s3cret is loading");
        let out = withhold_if_password(redis, Some("s3cret"), "Redis");
        assert_eq!(
            (out.kind, out.message.as_str()),
            (ErrorKind::Connection, "cannot connect to the Redis server")
        );

        // No password, an empty one, or no match: the message is kept as is.
        for pw in [None, Some(""), Some("s3cret-pw")] {
            let err = AppError::new(ErrorKind::Connection, "cannot reach the server: refused");
            let out = withhold_if_password(err, pw, "Redis");
            assert_eq!(out.message, "cannot reach the server: refused", "{pw:?}");
        }
    }

    #[test]
    fn the_ssh_marker_is_serialized_only_when_set() {
        let ssh = AppError::new(ErrorKind::Auth, "ssh authentication failed").from_ssh();
        assert_eq!(
            serde_json::to_string(&ssh).unwrap(),
            r#"{"kind":"auth","message":"ssh authentication failed","ssh":true}"#
        );
        // A database server's text, whatever it says, carries no marker.
        let db = AppError::new(ErrorKind::Auth, "ssh authentication failed");
        assert_eq!(
            serde_json::to_string(&db).unwrap(),
            r#"{"kind":"auth","message":"ssh authentication failed"}"#
        );
        let unsupported = AppError::new(ErrorKind::AuthUnsupported, "x");
        assert_eq!(
            serde_json::to_string(&unsupported).unwrap(),
            r#"{"kind":"authUnsupported","message":"x"}"#
        );
    }

    #[test]
    fn host_is_serialized_only_when_set() {
        let plain = AppError::new(ErrorKind::Auth, "password required");
        assert_eq!(
            serde_json::to_string(&plain).unwrap(),
            r#"{"kind":"auth","message":"password required"}"#
        );
        // A server's error number stays in the backend.
        let numbered = AppError::new(ErrorKind::Auth, "password required").with_code(1045);
        assert_eq!(numbered.code, Some(1045));
        assert_eq!(
            serde_json::to_string(&numbered).unwrap(),
            r#"{"kind":"auth","message":"password required"}"#
        );
        let hk = AppError::new(ErrorKind::HostKeyUnknown, "SHA256:x").with_host("db.example:2222");
        assert_eq!(
            serde_json::to_string(&hk).unwrap(),
            r#"{"kind":"hostKeyUnknown","message":"SHA256:x","host":"db.example:2222"}"#
        );
        let changed = AppError::new(ErrorKind::HostKeyChanged, "SHA256:x")
            .with_host("db.example:22")
            .with_offending("/home/demo/.ssh/known_hosts:3");
        assert_eq!(
            serde_json::to_string(&changed).unwrap(),
            r#"{"kind":"hostKeyChanged","message":"SHA256:x","host":"db.example:22","offending":"/home/demo/.ssh/known_hosts:3"}"#
        );
    }

    #[test]
    fn sqlstate_is_never_serialized() {
        let e = AppError::new(ErrorKind::Query, "x")
            .with_code(1054)
            .with_sqlstate("42S22");
        assert_eq!((e.code, e.sqlstate.as_deref()), (Some(1054), Some("42S22")));
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"kind":"query","message":"x"}"#
        );
    }

    #[test]
    fn open_in_other_window_kind_serde() {
        assert_eq!(
            serde_json::to_value(ErrorKind::OpenInOtherWindow).unwrap(),
            serde_json::json!("openInOtherWindow")
        );
        // Both refusals of the kind are fixed texts with nothing after them: no window
        // label, no connection name, no id (not even the one the caller sent).
        for message in [
            crate::manager::OPEN_IN_OTHER_WINDOW,
            crate::manager::NOT_THIS_WINDOW,
        ] {
            let refusal = AppError::new(ErrorKind::OpenInOtherWindow, message);
            assert_eq!(
                serde_json::to_value(&refusal).unwrap(),
                serde_json::json!({"kind": "openInOtherWindow", "message": message})
            );
        }
        assert_eq!(
            crate::manager::OPEN_IN_OTHER_WINDOW,
            "This connection is open in another window."
        );
        assert_eq!(
            crate::manager::NOT_THIS_WINDOW,
            "This workspace is open in another window."
        );
    }

    /// A panicking blocking task: the error is the fixed one, without the panic's text
    /// (tokio's own `Display` of the join error quotes it).
    #[tokio::test]
    async fn a_join_error_never_carries_the_panic_message() {
        let joined = tokio::task::spawn_blocking(|| -> u32 { panic!("SELECT secret FROM t") }).await;
        let e = joined.unwrap_err();
        assert!(e.to_string().contains("SELECT secret"), "tokio quotes the payload: {e}");
        let e = AppError::from(e);
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            serde_json::json!({ "kind": "io", "message": INTERNAL_ERROR })
        );
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        let e = AppError::from(task.await.unwrap_err());
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Io, TASK_CANCELLED));
    }

    // ---- No join error formatted into an error (#579), read from the sources ----

    /// Lines (1-based) of `src` where the result of a spawned task (`spawn_blocking`,
    /// `tokio::spawn`, `task::spawn`, `async_runtime::spawn`) is awaited, directly or through
    /// the variable it was bound to (`let worker = spawn_blocking(…); … worker.await`), and
    /// its error is formatted into a message: a `map_err(|e| …)` / `unwrap_or_else(|e| …)`
    /// whose closure uses `e.to_string()`, `{e}` or `{e:…}`. tokio's `Display` of a
    /// `JoinError` quotes the panic's message.
    ///
    /// Blind spots: a join error reached through a `JoinSet`, a `timeout(…)` or a
    /// `select!` arm, a handle moved into another function or struct, a `match` on the
    /// awaited result, and any other name than a closure parameter.
    fn join_errors_formatted(src: &str) -> Vec<usize> {
        const SPAWNS: &[&str] = &["spawn_blocking(", "tokio::spawn(", "task::spawn(", "async_runtime::spawn("];
        let line_of = |at: usize| src[..at].matches('\n').count() + 1;
        // The end of the parenthesis opened right before `from`.
        let close_of = |from: usize| {
            let mut depth = 1usize;
            for (i, c) in src[from..].char_indices() {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => {
                        depth -= 1;
                        if depth == 0 {
                            return from + i + 1;
                        }
                    }
                    _ => {}
                }
            }
            src.len()
        };
        // The rest of the statement from `from`: up to the first `;` or a `,` / `}` that
        // closes an enclosing group.
        let tail_of = |from: usize| {
            let mut depth = 0i32;
            for (i, c) in src[from..].char_indices() {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' if depth == 0 => return &src[from..from + i],
                    ')' | ']' | '}' => depth -= 1,
                    ';' | ',' if depth == 0 => return &src[from..from + i],
                    _ => {}
                }
            }
            &src[from..]
        };
        let formats_param = |tail: &str| {
            ["map_err(|", "unwrap_or_else(|"].iter().any(|opening| {
                tail.match_indices(opening).any(|(at, _)| {
                    let rest = &tail[at + opening.len()..];
                    let Some(end) = rest.find('|') else { return false };
                    let param = rest[..end].trim();
                    if param.is_empty() || param.starts_with('_') {
                        return false;
                    }
                    let body = &rest[end + 1..];
                    [format!("{param}.to_string()"), format!("{{{param}}}"), format!("{{{param}:")]
                        .iter()
                        .any(|use_| body.contains(use_.as_str()))
                })
            })
        };
        let mut found = Vec::new();
        for spawn in SPAWNS {
            for (at, _) in src.match_indices(spawn) {
                let after = close_of(at + spawn.len());
                let tail = tail_of(after);
                if tail.trim_start().starts_with(".await") && formats_param(tail) {
                    found.push(line_of(at));
                }
                // Bound to a variable: `let [mut] name = <spawn>`, awaited later.
                let line_start = src[..at].rfind('\n').map_or(0, |n| n + 1);
                let head = src[line_start..at].trim_start();
                let Some(binding) = head.strip_prefix("let ") else { continue };
                let name = binding.trim_start_matches("mut ").split([' ', '=', ':']).next().unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                // `name`, whitespace allowed, then `.await`, within the next 20 000 bytes.
                let scan_end = (after + 20_000).min(src.len());
                let is_ident = |c: char| c.is_alphanumeric() || c == '_';
                for (rel, _) in src[after..scan_end].match_indices(name) {
                    let pos = after + rel;
                    let rest = &src[pos + name.len()..];
                    let whole = !src[..pos].ends_with(is_ident) && !rest.starts_with(is_ident);
                    let Some(chain) = rest.trim_start().strip_prefix(".await") else { continue };
                    if whole && formats_param(tail_of(src.len() - chain.len())) {
                        found.push(line_of(pos));
                    }
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    #[test]
    fn the_join_error_scan_finds_the_shapes_it_names() {
        let spawn = "tokio::task::spawn_blocking";
        let leaks = [
            format!("let x = {spawn}(move || f())\n    .await\n    .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;"),
            format!("let x = {spawn}(|| f()).await.map_err(|err| AppError::new(ErrorKind::Io, format!(\"task: {{err}}\")))?;"),
            format!("let r = {spawn}(|| f()).await.unwrap_or_else(|e| Err(AppError::new(ErrorKind::Io, e.to_string())));"),
            format!("let worker = {spawn}(move || {{ g(a, (b, c)) }});\nlet out = run().await;\nlet served = worker\n    .await\n    .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;"),
            "let t = tokio::spawn(async move { s.close().await }).await.map_err(|e| AppError::new(ErrorKind::Io, format!(\"{e:?}\")))?;".to_string(),
        ];
        for src in &leaks {
            // The line of the spawn, or of `name.await` for a bound handle.
            let line = if src.contains("let worker") { 3 } else { 1 };
            assert_eq!(join_errors_formatted(src), vec![line], "{src}");
        }
        let fine = [
            format!("let x = {spawn}(move || f()).await.map_err(AppError::from)?;"),
            format!("let x = {spawn}(|| f()).await.unwrap_or_else(|e| Err(e.into()));"),
            format!("let x = {spawn}(|| f()).await.map_err(|_| AppError::new(ErrorKind::Connection, COMMIT_INTERRUPTED))?;"),
            // The closure's own errors, inside the task: not a join error.
            format!("let x = {spawn}(move || open(p).map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))).await.map_err(AppError::from)?;"),
            format!("let worker = {spawn}(|| f());\nlet a = workers.await.map_err(|e| e.to_string());"),
        ];
        for src in &fine {
            assert!(join_errors_formatted(src).is_empty(), "{src}");
        }
    }

    /// No production source formats a join error into an error: a panic's text would reach
    /// the page through an ordinary answer, past the panic boundary (`ipc_boundary`).
    /// Test code (`#[cfg(test)] mod tests` onward, `tests/` folders) is not read.
    #[test]
    fn no_join_error_is_formatted_into_an_error() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending = vec![root.clone()];
        let (mut files, mut found) = (0, Vec::new());
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "tests") {
                        pending.push(path);
                    }
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&path).unwrap();
                let production = src.split("#[cfg(test)]\nmod tests").next().unwrap_or_default();
                files += 1;
                for line in join_errors_formatted(production) {
                    found.push(format!("{}:{line}", path.strip_prefix(&root).unwrap().display()));
                }
            }
        }
        assert!(files > 50, "{files} source files read");
        assert!(
            found.is_empty(),
            "a join error formatted into an error (use `AppError::from`): {found:?}"
        );
    }

    #[test]
    fn widget_id_is_serialized_only_when_set() {
        let e = AppError::new(ErrorKind::Invalid, "widget \"Sales\": not a read")
            .with_widget("a1")
            .with_code(1792)
            .with_sqlstate("25006");
        assert_eq!(e.widget_id.as_deref(), Some("a1"));
        assert_eq!(e.sqlstate.as_deref(), Some("25006"));
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"kind":"invalid","message":"widget \"Sales\": not a read","widgetId":"a1"}"#
        );
    }
}
