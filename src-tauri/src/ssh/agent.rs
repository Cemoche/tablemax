//! The SSH agent a tunnel authenticates with (spec distribution §5, decision 6).
//!
//! Where it is depends on the OS. On Unix (Linux; macOS, where launchd provides it) only
//! `SSH_AUTH_SOCK`. On Windows, `SSH_AUTH_SOCK` when it names a pipe (a Unix-style value
//! left by Git Bash or Cygwin is ignored), then the pipe of the OpenSSH agent of Windows,
//! then Pageant. The first agent that answers a request for its identities is used.
//!
//! Agent authentication only ever moves on to another agent: never to a password, a key
//! file or anything weaker. Nothing about the keys is logged or put in an error.
use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Duration;

use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};

use crate::error::{AppError, AppResult, ErrorKind};

/// An agent client, whatever its transport (Unix socket, named pipe, Pageant).
pub type DynAgent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

/// The pipe of the OpenSSH agent service of Windows 10 / 11.
const OPENSSH_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// A pipe of this machine (`SSH_AUTH_SOCK` on Windows must start with it).
const LOCAL_PIPE_PREFIX: &str = r"\\.\pipe\";

/// Each try (connect, then list the identities) gets this long: a busy pipe or a stuck
/// agent moves on to the next try instead of holding the connection.
const TRY_TIMEOUT: Duration = Duration::from_secs(5);

/// Systems whose agents are looked for differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentOs {
    Unix,
    Windows,
}

impl AgentOs {
    /// The system this build runs on.
    pub const fn current() -> Self {
        if cfg!(windows) {
            AgentOs::Windows
        } else {
            AgentOs::Unix
        }
    }
}

/// One place an agent may answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEndpoint {
    UnixSocket(PathBuf),
    NamedPipe(String),
    Pageant,
}

impl AgentEndpoint {
    /// How the "not available" error names this try.
    fn label(&self) -> &'static str {
        match self {
            AgentEndpoint::NamedPipe(name) if is_openssh_pipe(name) => "OpenSSH agent",
            AgentEndpoint::UnixSocket(_) | AgentEndpoint::NamedPipe(_) => "SSH_AUTH_SOCK",
            AgentEndpoint::Pageant => "Pageant",
        }
    }
}

/// Pipe names are case-insensitive on Windows.
fn is_openssh_pipe(name: &str) -> bool {
    name.eq_ignore_ascii_case(OPENSSH_PIPE)
}

/// A pipe of this machine and nothing else: `\\.\pipe\<name>` where the name has no
/// separator, no control character and is not only dots. `\\.\` paths are normalized
/// (`/` becomes `\`, `..` goes up to `\\.\`), so `\\.\pipe\..\UNC\host\pipe\a` would open
/// a remote SMB pipe (and send NTLM to the host) and `\\.\pipe\..\C:\f` a plain file.
/// A pipe name never holds a backslash anyway.
fn is_local_pipe(sock: &str) -> bool {
    let Some((prefix, name)) = sock.split_at_checked(LOCAL_PIPE_PREFIX.len()) else {
        return false;
    };
    prefix.eq_ignore_ascii_case(LOCAL_PIPE_PREFIX)
        && !name.is_empty()
        && !name.chars().all(|c| c == '.')
        && !name.chars().any(|c| c == '\\' || c == '/' || c.is_control())
}

/// Where to look for an agent, in order, given the value of `SSH_AUTH_SOCK`.
pub fn agent_endpoints(os: AgentOs, ssh_auth_sock: Option<&OsStr>) -> Vec<AgentEndpoint> {
    let sock = ssh_auth_sock.filter(|s| !s.is_empty());
    match os {
        AgentOs::Unix => sock
            .map(|s| AgentEndpoint::UnixSocket(PathBuf::from(s)))
            .into_iter()
            .collect(),
        AgentOs::Windows => {
            let pipe = sock.and_then(OsStr::to_str).filter(|s| is_local_pipe(s));
            let mut endpoints = Vec::with_capacity(3);
            if let Some(pipe) = pipe {
                endpoints.push(AgentEndpoint::NamedPipe(pipe.to_owned()));
            }
            if !pipe.is_some_and(is_openssh_pipe) {
                endpoints.push(AgentEndpoint::NamedPipe(OPENSSH_PIPE.to_owned()));
            }
            endpoints.push(AgentEndpoint::Pageant);
            endpoints
        }
    }
}

/// The error when no agent answered, naming what was tried (nothing when `SSH_AUTH_SOCK`
/// is unset on Unix).
fn unavailable(tried: &[AgentEndpoint]) -> AppError {
    let message = if tried.is_empty() {
        "ssh agent not available".to_owned()
    } else {
        let labels: Vec<&str> = tried.iter().map(AgentEndpoint::label).collect();
        format!("ssh agent not available (tried: {})", labels.join(", "))
    };
    AppError::new(ErrorKind::Auth, message)
}

/// A client on `endpoint`, if something accepts the connection there. An endpoint of the
/// other system is never listed for this one.
async fn open(endpoint: &AgentEndpoint) -> Option<DynAgent> {
    match endpoint {
        #[cfg(unix)]
        AgentEndpoint::UnixSocket(path) => {
            let agent = AgentClient::connect_uds(path).await.ok()?;
            Some(agent.dynamic())
        }
        #[cfg(windows)]
        AgentEndpoint::NamedPipe(name) => {
            let agent = AgentClient::connect_named_pipe(name).await.ok()?;
            Some(agent.dynamic())
        }
        #[cfg(windows)]
        AgentEndpoint::Pageant => {
            let agent = AgentClient::connect_pageant().await.ok()?;
            Some(agent.dynamic())
        }
        _ => None,
    }
}

/// The agent at `endpoint`, if it lists its identities within [`TRY_TIMEOUT`]. Connecting
/// is not enough: Pageant's window-message transport "connects" when Pageant is not even
/// running.
async fn answering(endpoint: &AgentEndpoint) -> Option<DynAgent> {
    let probe = async {
        let mut agent = open(endpoint).await?;
        agent.request_identities().await.ok()?;
        Some(agent)
    };
    tokio::time::timeout(TRY_TIMEOUT, probe).await.ok().flatten()
}

/// The first of `endpoints` whose agent answers.
async fn first_answering(endpoints: &[AgentEndpoint]) -> AppResult<DynAgent> {
    for endpoint in endpoints {
        if let Some(agent) = answering(endpoint).await {
            return Ok(agent);
        }
    }
    Err(unavailable(endpoints))
}

/// The first agent that answers, in the order of [`agent_endpoints`] for this system.
pub async fn connect_agent() -> AppResult<DynAgent> {
    let sock = std::env::var_os("SSH_AUTH_SOCK");
    first_answering(&agent_endpoints(AgentOs::current(), sock.as_deref())).await
}

/// The comments of the keys the agent holds (for the CI test and a future interface).
pub async fn agent_identity_comments() -> AppResult<Vec<String>> {
    let mut agent = connect_agent().await?;
    let identities = agent
        .request_identities()
        .await
        .map_err(|_| unavailable(&[]))?;
    Ok(identities
        .into_iter()
        .map(|identity| match identity {
            AgentIdentity::PublicKey { comment, .. }
            | AgentIdentity::Certificate { comment, .. } => comment,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipe(name: &str) -> AgentEndpoint {
        AgentEndpoint::NamedPipe(name.into())
    }

    #[test]
    fn unix_uses_ssh_auth_sock_only() {
        assert_eq!(
            agent_endpoints(AgentOs::Unix, Some(OsStr::new("/tmp/ssh-x/agent.1"))),
            vec![AgentEndpoint::UnixSocket("/tmp/ssh-x/agent.1".into())]
        );
        // A pipe name means nothing on Unix: it is a (relative) socket path like any other.
        assert_eq!(
            agent_endpoints(AgentOs::Unix, Some(OsStr::new(r"\\.\pipe\agent"))),
            vec![AgentEndpoint::UnixSocket(r"\\.\pipe\agent".into())]
        );
        assert_eq!(agent_endpoints(AgentOs::Unix, None), vec![]);
    }

    #[test]
    fn windows_order_env_openssh_pageant() {
        assert_eq!(
            agent_endpoints(AgentOs::Windows, Some(OsStr::new(r"\\.\pipe\my-agent"))),
            vec![
                pipe(r"\\.\pipe\my-agent"),
                pipe(r"\\.\pipe\openssh-ssh-agent"),
                AgentEndpoint::Pageant,
            ]
        );
        assert_eq!(
            agent_endpoints(AgentOs::Windows, None),
            vec![pipe(r"\\.\pipe\openssh-ssh-agent"), AgentEndpoint::Pageant]
        );
        // Pipe names are case-insensitive on Windows.
        assert_eq!(
            agent_endpoints(AgentOs::Windows, Some(OsStr::new(r"\\.\PIPE\my-agent")))[0],
            pipe(r"\\.\PIPE\my-agent")
        );
    }

    #[test]
    fn windows_tries_the_openssh_pipe_once() {
        for sock in [r"\\.\pipe\openssh-ssh-agent", r"\\.\pipe\OpenSSH-SSH-Agent"] {
            assert_eq!(
                agent_endpoints(AgentOs::Windows, Some(OsStr::new(sock))),
                vec![pipe(sock), AgentEndpoint::Pageant],
                "{sock}"
            );
        }
    }

    #[test]
    fn windows_ignores_unix_style_sock() {
        for sock in [
            "/tmp/ssh-XXXX/agent.123",
            "/c/Users/me/.ssh/agent.sock",
            r"C:\Users\me\agent.sock",
            r"\\server\pipe\agent",
        ] {
            assert_eq!(
                agent_endpoints(AgentOs::Windows, Some(OsStr::new(sock))),
                vec![pipe(r"\\.\pipe\openssh-ssh-agent"), AgentEndpoint::Pageant],
                "{sock}"
            );
        }
    }

    #[test]
    fn windows_rejects_pipe_traversal() {
        // `\\.\` paths are normalized and `..` stops only at `\\.\`: these would open a
        // remote SMB pipe (NTLM sent to the host) or a plain file, not a local pipe.
        for sock in [
            r"\\.\pipe\..\UNC\host\pipe\a",
            r"\\.\pipe\..\C:\f",
            r"\\.\pipe\x/../../UNC/h/pipe/a",
            r"\\.\pipe\x\..\..\UNC\h\pipe\a",
            r"\\.\pipe\a\b",
            r"\\.\pipe\..",
            r"\\.\pipe\.",
            r"\\.\pipe\...",
            "\\\\.\\pipe\\a\0b",
        ] {
            assert_eq!(
                agent_endpoints(AgentOs::Windows, Some(OsStr::new(sock))),
                vec![pipe(r"\\.\pipe\openssh-ssh-agent"), AgentEndpoint::Pageant],
                "{sock}"
            );
        }
        // A name with dots in it is still a name.
        assert_eq!(
            agent_endpoints(AgentOs::Windows, Some(OsStr::new(r"\\.\pipe\my..agent.1")))[0],
            pipe(r"\\.\pipe\my..agent.1")
        );
    }

    #[test]
    fn empty_sock_is_absent() {
        let empty = Some(OsStr::new(""));
        assert_eq!(agent_endpoints(AgentOs::Unix, empty), vec![]);
        assert_eq!(
            agent_endpoints(AgentOs::Windows, empty),
            agent_endpoints(AgentOs::Windows, None)
        );
    }

    #[test]
    fn unavailable_message_lists_tries() {
        let windows = unavailable(&agent_endpoints(
            AgentOs::Windows,
            Some(OsStr::new(r"\\.\pipe\my-agent")),
        ));
        assert_eq!(windows.kind, ErrorKind::Auth);
        assert_eq!(
            windows.message,
            "ssh agent not available (tried: SSH_AUTH_SOCK, OpenSSH agent, Pageant)"
        );
        // Only what was tried: no SSH_AUTH_SOCK when it did not name a pipe.
        let windows = unavailable(&agent_endpoints(AgentOs::Windows, None));
        assert_eq!(
            windows.message,
            "ssh agent not available (tried: OpenSSH agent, Pageant)"
        );
        // The socket path itself is not repeated.
        let unix = unavailable(&agent_endpoints(
            AgentOs::Unix,
            Some(OsStr::new("/tmp/ssh-x/agent.1")),
        ));
        assert_eq!(unix.kind, ErrorKind::Auth);
        assert_eq!(unix.message, "ssh agent not available (tried: SSH_AUTH_SOCK)");
        // Nothing tried: the plain message (checked by tests/ssh_tunnel.rs on Linux).
        let unix = unavailable(&agent_endpoints(AgentOs::Unix, None));
        assert_eq!(unix.kind, ErrorKind::Auth);
        assert_eq!(unix.message, "ssh agent not available");
    }

    #[test]
    fn current_os_matches_the_build() {
        assert_eq!(AgentOs::current() == AgentOs::Windows, cfg!(windows));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dead_socket_is_not_an_agent() {
        // A socket path nobody listens on: no agent, and the error names the try.
        let dir = tempfile::tempdir().unwrap();
        let tried = [AgentEndpoint::UnixSocket(dir.path().join("agent.sock"))];
        let e = first_answering(&tried).await.err().expect("no agent");
        assert_eq!(e.kind, ErrorKind::Auth);
        assert_eq!(e.message, "ssh agent not available (tried: SSH_AUTH_SOCK)");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn silent_socket_is_not_an_agent() {
        // Something listens but never answers: the try gives up instead of hanging.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let held = tokio::spawn(async move {
            let (conn, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
            drop(conn);
        });
        tokio::time::pause();
        let e = first_answering(&[AgentEndpoint::UnixSocket(path)])
            .await
            .err()
            .expect("a silent socket is no agent");
        assert_eq!(e.kind, ErrorKind::Auth);
        held.abort();
    }
}
