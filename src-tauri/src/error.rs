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
    /// Safe mode: the batch needs a confirmation and nothing of it was run; the message
    /// lists the indices of the statements to confirm, comma-separated (`"0,2"`).
    ConfirmationRequired,
}

#[derive(Debug, Clone, thiserror::Error, Serialize)]
#[error("{message}")]
pub struct AppError {
    pub kind: ErrorKind,
    pub message: String,
    /// The widget an `Invalid` board save is about (`boards::validate`): its id, as the
    /// interface sent it. Serialized as `widgetId` only when set. Boxed, like `sqlstate`
    /// is packed: an `AppError` travels in every `Result` (clippy's `result_large_err`).
    #[serde(rename = "widgetId", skip_serializing_if = "Option::is_none")]
    pub widget_id: Option<Box<WidgetId>>,
    /// PostgreSQL's SQLSTATE (five ASCII characters, `25006`), for the backend only, like
    /// `code`. Never serialized; read it with [`AppError::sqlstate`].
    #[serde(skip)]
    pub sqlstate: Option<[u8; 5]>,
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
}

impl AppError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            widget_id: None,
            sqlstate: None,
            host: None,
            code: None,
        }
    }

    pub fn with_code(mut self, code: u16) -> Self {
        self.code = Some(code);
        self
    }

    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }

    pub fn with_widget(mut self, widget_id: impl Into<String>) -> Self {
        self.widget_id = Some(Box::new(WidgetId(widget_id.into())));
        self
    }

    /// `sqlstate` when it is five ASCII characters, as every SQLSTATE is; else none.
    pub fn with_sqlstate(mut self, sqlstate: &str) -> Self {
        self.sqlstate = <[u8; 5]>::try_from(sqlstate.as_bytes())
            .ok()
            .filter(|b| b.is_ascii());
        self
    }

    pub fn widget_id(&self) -> Option<&str> {
        self.widget_id.as_deref().map(|w| w.0.as_str())
    }

    pub fn sqlstate(&self) -> Option<&str> {
        self.sqlstate
            .as_ref()
            .and_then(|b| std::str::from_utf8(b).ok())
    }
}

/// See [`AppError::widget_id`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct WidgetId(pub String);

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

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
    fn widget_id_is_serialized_only_when_set_and_codes_never() {
        let e = AppError::new(ErrorKind::Invalid, "widget \"Sales\": not a read")
            .with_widget("a1")
            .with_sqlstate("25006")
            .with_code(1792);
        assert_eq!(e.sqlstate(), Some("25006"));
        assert_eq!(e.widget_id(), Some("a1"));
        assert_eq!(e.code, Some(1792));
        assert_eq!(
            AppError::new(ErrorKind::Query, "x")
                .with_sqlstate("2500")
                .sqlstate(),
            None
        );
        // It travels inside every `Result`, apply outcomes included: small enough for
        // clippy's `result_large_err` (128 bytes) around `driver::dml::Halt`.
        assert!(std::mem::size_of::<AppError>() <= 72);
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"kind":"invalid","message":"widget \"Sales\": not a read","widgetId":"a1"}"#
        );
    }
}
