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
    /// The SSH server (`host:port`, after `~/.ssh/config`) a `HostKeyUnknown` /
    /// `HostKeyChanged` error is about: the name its key is checked and stored under.
    /// Serialized only when set, so every other error keeps the `{kind, message}` shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The server's own code for a statement it refused, for decisions the backend makes
    /// (a kill refused for lack of privilege, for instance). Never serialized: the wire
    /// shape stays `{kind, message}`.
    #[serde(skip)]
    pub code: Option<ServerCode>,
}

/// The code a database server gives with an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCode {
    /// PostgreSQL SQLSTATE (five characters, `42501`).
    Sqlstate(String),
    /// MySQL / MariaDB error number (`1095`).
    Mysql(u16),
}

impl AppError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            host: None,
            code: None,
        }
    }

    pub fn with_code(mut self, code: ServerCode) -> Self {
        self.code = Some(code);
        self
    }

    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }
}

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
        let hk = AppError::new(ErrorKind::HostKeyUnknown, "SHA256:x").with_host("db.example:2222");
        assert_eq!(
            serde_json::to_string(&hk).unwrap(),
            r#"{"kind":"hostKeyUnknown","message":"SHA256:x","host":"db.example:2222"}"#
        );
        // The server's code stays in the backend.
        let coded = AppError::new(ErrorKind::Query, "permission denied")
            .with_code(ServerCode::Sqlstate("42501".into()));
        assert_eq!(
            serde_json::to_string(&coded).unwrap(),
            r#"{"kind":"query","message":"permission denied"}"#
        );
    }
}
