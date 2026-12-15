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
    /// The server's own error number, where a driver keeps it (MySQL / MariaDB: 1142
    /// "command denied"…). For the backend only: the message is in the server's language
    /// (`lc_messages`), the number is not. Never serialized.
    #[serde(skip)]
    pub code: Option<u16>,
    /// The server's SQLSTATE for this error (PostgreSQL, MySQL, MariaDB), when it sent one.
    /// Never serialized: the frontend branches on `kind`.
    #[serde(skip)]
    pub sqlstate: Option<String>,
}

impl AppError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            widget_id: None,
            host: None,
            code: None,
            sqlstate: None,
        }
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
