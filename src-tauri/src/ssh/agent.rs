//! The SSH agent a tunnel authenticates with (spec distribution §5, decision 6).
//!
//! Where it is depends on the OS. On Unix (Linux; macOS, where launchd provides it) only
//! `SSH_AUTH_SOCK`. On Windows, `SSH_AUTH_SOCK` when it names a pipe (a Unix-style value
//! left by Git Bash or Cygwin is ignored), then the pipe of the OpenSSH agent of Windows
//! (the service, or an agent of the user that took its name: 1Password, Bitwarden,
//! KeePassXC), then Pageant's pipe. The first agent that answers a request for its
//! identities is used.
//!
//! On Windows a pipe is a name anyone may create first, so its server is checked before
//! anything is sent to it (#455, [`pipe_owner_rule`]): the owner of the pipe object, and the
//! user of the server process when this process may read it, must be the user,
//! Administrators or SYSTEM (only the user for Pageant's pipe). Another account squatting
//! the name is refused with an Auth error naming the pipe, and no other agent is tried
//! after it; a server that cannot be read is refused too. A process of the same user is
//! not a threat this guards against: it could read the user's keys anyway.
//!
//! Pageant (0.75 and later) is found by its pipe, whose per-user name is computed as PuTTY
//! does (`ssh::pageant`). Its old transport (a window message, shared memory) has no owner
//! to check and is never used: when only that Pageant runs, the "not available" error says
//! to update it.
//!
//! Each request to the agent is bounded in time ([`TRY_TIMEOUT`] here, the signature bound
//! of `ssh::tunnel`), and russh refuses a reply frame over 256 KiB before reading it
//! (`MAX_AGENT_FRAME_LEN`, the size OpenSSH's own client accepts; pinned by a test of
//! `ssh::tunnel`).
//!
//! Agent authentication only ever moves on to another agent: never to a password, a key
//! file or anything weaker. Nothing about the keys is logged or put in an error.
use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Duration;

use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};

#[cfg(any(windows, test))]
use super::acl::Trustee;
use crate::error::{AppError, AppResult, ErrorKind};

/// An agent client, whatever its transport (Unix socket, named pipe).
pub type DynAgent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

/// The pipe of the OpenSSH agent service of Windows 10 / 11.
const OPENSSH_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// A pipe of this machine (`SSH_AUTH_SOCK` on Windows must start with it).
const LOCAL_PIPE_PREFIX: &str = r"\\.\pipe\";

/// Each try (connect, then list the identities) gets this long: a busy pipe or a stuck
/// agent moves on to the next try instead of holding the connection. Also the bound of the
/// identities request a tunnel's authentication makes.
pub(crate) const TRY_TIMEOUT: Duration = Duration::from_secs(5);

/// The most the search for an agent takes: every place [`agent_endpoints`] can list (three
/// on Windows) tried for [`TRY_TIMEOUT`]. It comes before the handshake's own deadline, and
/// both fit in the manager's `SSH_OPEN_TIMEOUT` (#549).
pub(crate) const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);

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
    /// The pipe `SSH_AUTH_SOCK` names: the user chose it.
    NamedPipe(String),
    /// The well-known pipe of the OpenSSH agent, tried when nobody named it.
    OpenSshService,
    /// Pageant's pipe (its name is computed when it is tried).
    Pageant,
}

impl AgentEndpoint {
    /// How the "not available" error names this try.
    fn label(&self) -> &'static str {
        match self {
            AgentEndpoint::NamedPipe(name) if is_openssh_pipe(name) => "OpenSSH agent",
            AgentEndpoint::OpenSshService => "OpenSSH agent",
            AgentEndpoint::UnixSocket(_) | AgentEndpoint::NamedPipe(_) => "SSH_AUTH_SOCK",
            AgentEndpoint::Pageant => "Pageant",
        }
    }
}

/// Who may serve an agent pipe.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipeServer {
    /// An SSH agent pipe (`SSH_AUTH_SOCK`, the OpenSSH one): the user's own agent, an
    /// elevated one, or the OpenSSH service (SYSTEM; what SYSTEM or an elevated process
    /// creates may be owned by Administrators).
    Agent,
    /// Pageant's pipe: Pageant runs as the user and makes the user its owner.
    Pageant,
}

/// The rule for one SID seen on a pipe's server (owner of the pipe object, user of the
/// server process).
#[cfg(any(windows, test))]
fn trusted(who: Trustee, server: PipeServer) -> bool {
    match who {
        Trustee::User => true,
        Trustee::System | Trustee::Administrators => server == PipeServer::Agent,
        Trustee::Other => false,
    }
}

/// Whether the pipe `name`, whose object is owned by `owner` and whose server process
/// runs as `process` (`None`: this process may not read it, as for a service), may be
/// sent agent requests. A refusal is the Auth error that names the pipe.
#[cfg(any(windows, test))]
pub(crate) fn pipe_owner_rule(
    name: &str,
    server: PipeServer,
    owner: Trustee,
    process: Option<Trustee>,
) -> AppResult<()> {
    if trusted(owner, server) && process.is_none_or(|p| trusted(p, server)) {
        return Ok(());
    }
    let message = match server {
        PipeServer::Agent => format!(
            "ssh agent refused: the pipe {name} is not served by you, Administrators or SYSTEM"
        ),
        PipeServer::Pageant => format!("ssh agent refused: the pipe {name} is not served by you"),
    };
    Err(AppError::new(ErrorKind::Auth, message))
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
                endpoints.push(AgentEndpoint::OpenSshService);
            }
            endpoints.push(AgentEndpoint::Pageant);
            endpoints
        }
    }
}

/// The error when no agent answered, naming what was tried (nothing when `SSH_AUTH_SOCK`
/// is unset on Unix); `old_pageant`: a Pageant runs that only has its old transport.
fn unavailable(tried: &[AgentEndpoint], old_pageant: bool) -> AppError {
    let mut message = if tried.is_empty() {
        "ssh agent not available".to_owned()
    } else {
        let labels: Vec<&str> = tried.iter().map(AgentEndpoint::label).collect();
        format!("ssh agent not available (tried: {})", labels.join(", "))
    };
    if old_pageant {
        message.push_str(
            "; Pageant is running but only answers through its old window-message transport, \
             which cannot be checked and is not used: update it to Pageant 0.75 or later",
        );
    }
    AppError::new(ErrorKind::Auth, message)
}

/// A client on `endpoint`, if something accepts the connection there (`Ok(None)`: nothing
/// does). A pipe whose server fails [`pipe_owner_rule`] is an error: nothing was sent to
/// it. An endpoint of the other system is never listed for this one.
async fn open(endpoint: &AgentEndpoint) -> AppResult<Option<DynAgent>> {
    match endpoint {
        #[cfg(unix)]
        AgentEndpoint::UnixSocket(path) => {
            Ok(AgentClient::connect_uds(path).await.ok().map(AgentClient::dynamic))
        }
        #[cfg(windows)]
        AgentEndpoint::NamedPipe(name) => open_pipe(name, PipeServer::Agent).await,
        #[cfg(windows)]
        AgentEndpoint::OpenSshService => open_pipe(OPENSSH_PIPE, PipeServer::Agent).await,
        #[cfg(windows)]
        AgentEndpoint::Pageant => match super::pageant::local_pipe_name() {
            Ok(name) => open_pipe(&name, PipeServer::Pageant).await,
            Err(_) => Ok(None),
        },
        _ => Ok(None),
    }
}

/// Opens the pipe `name` (waiting while every instance is busy, within the caller's
/// bound), then checks its server before handing it over.
#[cfg(windows)]
async fn open_pipe(name: &str, server: PipeServer) -> AppResult<Option<DynAgent>> {
    use std::os::windows::io::AsRawHandle;
    use tokio::net::windows::named_pipe::ClientOptions;

    /// `ERROR_PIPE_BUSY`.
    const PIPE_BUSY: i32 = 231;
    let pipe = loop {
        match ClientOptions::new().open(name) {
            Ok(pipe) => break pipe,
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(_) => return Ok(None),
        }
    };
    check_pipe(name, server, pipe.as_raw_handle())?;
    Ok(Some(AgentClient::connect(pipe).dynamic()))
}

/// [`pipe_owner_rule`] on the opened pipe `handle`. A server that cannot be read is refused.
#[cfg(windows)]
pub(crate) fn check_pipe(
    name: &str,
    server: PipeServer,
    handle: std::os::windows::io::RawHandle,
) -> AppResult<()> {
    let (owner, process) = super::acl::pipe_server(handle).map_err(|_| {
        AppError::new(
            ErrorKind::Auth,
            format!("ssh agent refused: cannot tell who serves the pipe {name}"),
        )
    })?;
    pipe_owner_rule(name, server, owner, process)
}

/// The agent at `endpoint`, if it lists its identities within [`TRY_TIMEOUT`] (a refused
/// pipe is an error). Connecting is not enough: something may accept and never answer.
async fn answering(endpoint: &AgentEndpoint) -> AppResult<Option<DynAgent>> {
    let probe = async {
        let Some(mut agent) = open(endpoint).await? else {
            return Ok(None);
        };
        Ok(agent.request_identities().await.ok().map(|_| agent))
    };
    tokio::time::timeout(TRY_TIMEOUT, probe)
        .await
        .unwrap_or(Ok(None))
}

/// The first of `endpoints` whose agent answers. A refused pipe stops the search: its
/// refusal is what the user must see, not another agent's absence.
async fn first_answering(endpoints: &[AgentEndpoint]) -> AppResult<DynAgent> {
    for endpoint in endpoints {
        if let Some(agent) = answering(endpoint).await? {
            return Ok(agent);
        }
    }
    Err(unavailable(endpoints, old_pageant(endpoints)))
}

/// Whether Pageant was tried and a Pageant runs that has only its old transport.
fn old_pageant(tried: &[AgentEndpoint]) -> bool {
    #[cfg(windows)]
    if tried.contains(&AgentEndpoint::Pageant) {
        return super::pageant::legacy_window_running();
    }
    let _ = tried;
    false
}

/// The first agent that answers, in the order of [`agent_endpoints`] for this system.
pub async fn connect_agent() -> AppResult<DynAgent> {
    let sock = std::env::var_os("SSH_AUTH_SOCK");
    let endpoints = agent_endpoints(AgentOs::current(), sock.as_deref());
    // Each try is bounded already; this keeps the whole search within what the opening's
    // budgets count on.
    tokio::time::timeout(SEARCH_TIMEOUT, first_answering(&endpoints))
        .await
        .unwrap_or_else(|_| Err(unavailable(&endpoints, false)))
}

/// The comments of the keys the agent holds (for the CI test and a future interface).
pub async fn agent_identity_comments() -> AppResult<Vec<String>> {
    let mut agent = connect_agent().await?;
    let identities = agent
        .request_identities()
        .await
        .map_err(|_| unavailable(&[], false))?;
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

    use AgentEndpoint::OpenSshService as Service;

    /// [`SEARCH_TIMEOUT`] covers the longest list of places to look in.
    #[test]
    fn the_search_bound_covers_every_endpoint() {
        let lists = [
            agent_endpoints(AgentOs::Unix, Some(OsStr::new("/tmp/a"))),
            agent_endpoints(AgentOs::Windows, None),
            agent_endpoints(AgentOs::Windows, Some(OsStr::new(r"\\.\pipe\my-agent"))),
        ];
        let most = lists.iter().map(Vec::len).max().unwrap() as u32;
        assert!(TRY_TIMEOUT * most <= SEARCH_TIMEOUT);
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
            vec![pipe(r"\\.\pipe\my-agent"), Service, AgentEndpoint::Pageant]
        );
        assert_eq!(
            agent_endpoints(AgentOs::Windows, None),
            vec![Service, AgentEndpoint::Pageant]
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
                vec![Service, AgentEndpoint::Pageant],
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
                vec![Service, AgentEndpoint::Pageant],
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
        let windows = unavailable(
            &agent_endpoints(AgentOs::Windows, Some(OsStr::new(r"\\.\pipe\my-agent"))),
            false,
        );
        assert_eq!(windows.kind, ErrorKind::Auth);
        assert_eq!(
            windows.message,
            "ssh agent not available (tried: SSH_AUTH_SOCK, OpenSSH agent, Pageant)"
        );
        // Only what was tried: no SSH_AUTH_SOCK when it did not name a pipe.
        let windows = unavailable(&agent_endpoints(AgentOs::Windows, None), false);
        assert_eq!(
            windows.message,
            "ssh agent not available (tried: OpenSSH agent, Pageant)"
        );
        // The socket path itself is not repeated.
        let unix = unavailable(
            &agent_endpoints(AgentOs::Unix, Some(OsStr::new("/tmp/ssh-x/agent.1"))),
            false,
        );
        assert_eq!(unix.kind, ErrorKind::Auth);
        assert_eq!(unix.message, "ssh agent not available (tried: SSH_AUTH_SOCK)");
        // Nothing tried: the plain message (checked by tests/ssh_tunnel.rs on Linux).
        let unix = unavailable(&agent_endpoints(AgentOs::Unix, None), false);
        assert_eq!(unix.kind, ErrorKind::Auth);
        assert_eq!(unix.message, "ssh agent not available");
    }

    /// Only an old Pageant runs (window-message transport): the error says to update it.
    #[test]
    fn an_old_pageant_is_named_in_the_error() {
        let e = unavailable(&agent_endpoints(AgentOs::Windows, None), true);
        assert_eq!(e.kind, ErrorKind::Auth);
        assert_eq!(
            e.message,
            "ssh agent not available (tried: OpenSSH agent, Pageant); Pageant is running but \
             only answers through its old window-message transport, which cannot be checked \
             and is not used: update it to Pageant 0.75 or later"
        );
    }

    #[test]
    fn no_old_pageant_without_a_pageant_try() {
        assert!(!old_pageant(&[]));
        assert!(!old_pageant(&[AgentEndpoint::OpenSshService]));
    }

    // ---- Who may serve an agent pipe (#455) ----

    const NAMED: &str = r"\\.\pipe\my-agent";

    fn rule(server: PipeServer, owner: Trustee, process: Option<Trustee>) -> AppResult<()> {
        pipe_owner_rule(NAMED, server, owner, process)
    }

    /// An agent pipe (named in SSH_AUTH_SOCK, or the well-known OpenSSH one): served by the
    /// user (their own agent: 1Password, Bitwarden, KeePassXC take the OpenSSH name), an
    /// elevated process or SYSTEM (the service).
    #[test]
    fn an_agent_pipe_of_the_user_or_the_system_is_accepted() {
        use Trustee::*;
        for owner in [User, Administrators, System] {
            for process in [None, Some(User), Some(Administrators), Some(System)] {
                assert!(rule(PipeServer::Agent, owner, process).is_ok(), "{owner:?} {process:?}");
            }
        }
    }

    /// Pageant's pipe: the user only (Pageant makes the user its owner).
    #[test]
    fn pageant_must_be_the_user() {
        use Trustee::*;
        for process in [None, Some(User)] {
            assert!(rule(PipeServer::Pageant, User, process).is_ok(), "{process:?}");
        }
        for (owner, process) in [
            (Administrators, None),
            (System, None),
            (User, Some(System)),
            (User, Some(Administrators)),
            (Other, None),
            (User, Some(Other)),
        ] {
            let e = rule(PipeServer::Pageant, owner, process).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Auth);
            assert_eq!(
                e.message,
                format!("ssh agent refused: the pipe {NAMED} is not served by you"),
                "{owner:?} {process:?}"
            );
        }
    }

    /// Another account (another user squatting the name, a service of another account),
    /// as the owner of the pipe or as its server process, is refused with an Auth error
    /// naming the pipe.
    #[test]
    fn another_account_is_refused_and_named() {
        use Trustee::*;
        for server in [PipeServer::Agent, PipeServer::Pageant] {
            for (owner, process) in [
                (Other, None),
                (Other, Some(User)),
                (Other, Some(System)),
                (User, Some(Other)),
                (System, Some(Other)),
                (Administrators, Some(Other)),
            ] {
                let e = rule(server, owner, process).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Auth, "{server:?} {owner:?} {process:?}");
                assert!(e.message.contains(NAMED), "{}", e.message);
            }
        }
        assert_eq!(
            rule(PipeServer::Agent, Other, None).unwrap_err().message,
            format!(
                "ssh agent refused: the pipe {NAMED} is not served by you, Administrators or SYSTEM"
            )
        );
    }

    /// Real pipes created by this process (CI's "Rust tests on Windows" job): the check
    /// reads the pipe's server before anything is sent.
    #[cfg(windows)]
    mod pipes {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::process::Command;
        use std::ptr::null_mut;

        use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

        use super::super::*;

        fn unique_name() -> String {
            format!(r"\\.\pipe\tablemax-test-{}", uuid::Uuid::new_v4())
        }

        /// The SID of the user running the tests, as text.
        fn user_sid() -> String {
            let out = Command::new("whoami").args(["/user", "/fo", "csv", "/nh"]).output().unwrap();
            let line = String::from_utf8(out.stdout).unwrap();
            let sid = line.trim().rsplit(',').next().unwrap().trim_matches('"').to_owned();
            assert!(sid.starts_with("S-1-"), "{line}");
            sid
        }

        /// A pipe whose object is owned by the user (as a squatter running as the user
        /// makes it, elevated or not), the user alone allowed on it.
        fn user_owned_pipe(name: &str) -> NamedPipeServer {
            let sid = user_sid();
            let sddl: Vec<u16> = std::ffi::OsStr::new(&format!("O:{sid}D:P(A;;GA;;;{sid})"))
                .encode_wide()
                .chain([0])
                .collect();
            let mut sd: *mut c_void = null_mut();
            // SAFETY: a NUL-terminated SDDL string; `sd` is written on success.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, null_mut())
            };
            assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
            let mut attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            // SAFETY: `attrs` is a valid SECURITY_ATTRIBUTES for the call.
            let server = unsafe {
                ServerOptions::new()
                    .first_pipe_instance(true)
                    .create_with_security_attributes_raw(name, (&raw mut attrs).cast())
            }
            .unwrap();
            // SAFETY: allocated by the conversion above, freed once.
            unsafe { LocalFree(sd) };
            server
        }

        /// A pipe of the user (their own agent on the OpenSSH name, Pageant): accepted,
        /// the owner and the server process read through the opened handle.
        #[tokio::test]
        async fn a_user_owned_pipe_is_accepted() {
            for server in [PipeServer::Agent, PipeServer::Pageant] {
                let name = unique_name();
                let _server = user_owned_pipe(&name);
                let agent = open_pipe(&name, server).await.expect("accepted");
                assert!(agent.is_some(), "{server:?}");
            }
        }

        /// A pipe made with the default security (owned by the user, or by Administrators
        /// when the tests run elevated) is an acceptable agent pipe.
        #[tokio::test]
        async fn a_default_pipe_of_this_process_is_an_agent_pipe() {
            let name = unique_name();
            let _server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
            assert!(open_pipe(&name, PipeServer::Agent).await.unwrap().is_some());
        }

        /// No pipe: nothing to refuse, the next agent is tried.
        #[tokio::test]
        async fn a_missing_pipe_is_no_agent() {
            assert!(open_pipe(&unique_name(), PipeServer::Agent).await.unwrap().is_none());
        }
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
