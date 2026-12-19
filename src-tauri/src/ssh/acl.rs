//! OpenSSH for Windows' check of the files it reads (`check_secure_file_permission`, called
//! for the user config and every `Include`d file, #839): ACLs instead of modes. The file
//! must be owned by the user, the Administrators group or SYSTEM, and no other trustee may
//! be granted write access. The decision ([`decide`]) is plain data and runs, and is tested,
//! on every system; reading the owner and the DACL of an opened handle is Windows only.
//!
//! The rule is the one of the issue and of the OpenSSH for Windows documentation (the user
//! config "has similar restrictions as the user's private keys"); read access for others is
//! accepted, as `ssh` does for a config file (a key file is stricter). Only "allow" entries
//! count: a "deny" entry is not interpreted, so a write grant that a deny entry cancels is
//! still refused (the safe side).
//!
//! The same reading of SIDs tells who serves an SSH agent pipe (`pipe_server`, #455); the
//! rule for a pipe is `ssh::agent::pipe_owner_rule`.

#[cfg(any(windows, test))]
use std::io;

/// Who a SID is, as far as the rule goes.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trustee {
    /// The user running this process.
    User,
    /// The Administrators group (`BUILTIN\Administrators`).
    Administrators,
    /// `NT AUTHORITY\SYSTEM`.
    System,
    /// Anyone else: Everyone, Users, Authenticated Users, another account…
    Other,
}

/// One entry of a DACL.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ace {
    pub trustee: Trustee,
    /// The access mask granted.
    pub mask: u32,
}

/// Rights that change the file or its protection: write data, append, write extended
/// attributes, write attributes, delete, change the ACL, take ownership, and the generic
/// write / all rights (not yet mapped when an entry is stored with them).
#[cfg(any(windows, test))]
pub(crate) const WRITE_RIGHTS: u32 = 0x0000_0002 // FILE_WRITE_DATA
    | 0x0000_0004 // FILE_APPEND_DATA
    | 0x0000_0010 // FILE_WRITE_EA
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x0001_0000 // DELETE
    | 0x0004_0000 // WRITE_DAC
    | 0x0008_0000 // WRITE_OWNER
    | 0x4000_0000 // GENERIC_WRITE
    | 0x1000_0000; // GENERIC_ALL

/// Why a file is refused.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Owned by someone other than the user, Administrators or SYSTEM.
    Owner,
    /// No DACL at all: everybody has every right.
    NoDacl,
    /// A trustee other than the user, Administrators or SYSTEM may write.
    OthersCanWrite,
}

/// The rule: `owner` of the file and the allow entries of its DACL (`None`: no DACL).
#[cfg(any(windows, test))]
pub(crate) fn decide(owner: Trustee, allowed: Option<&[Ace]>) -> Result<(), Refusal> {
    if owner == Trustee::Other {
        return Err(Refusal::Owner);
    }
    let Some(allowed) = allowed else {
        return Err(Refusal::NoDacl);
    };
    if allowed
        .iter()
        .any(|a| a.trustee == Trustee::Other && a.mask & WRITE_RIGHTS != 0)
    {
        return Err(Refusal::OthersCanWrite);
    }
    Ok(())
}

/// The refusal as the error `resolve` reports (the caller names the file).
#[cfg(any(windows, test))]
fn refusal_error(r: Refusal) -> io::Error {
    let why = match r {
        Refusal::Owner => "it is not owned by you, Administrators or SYSTEM",
        Refusal::NoDacl => "it has no access list",
        Refusal::OthersCanWrite => "another account may write it",
    };
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("bad owner or permissions (OpenSSH for Windows refuses it too: {why})"),
    )
}

/// The check on the opened file `file`: its owner and DACL are read through the handle (so a
/// link is judged by its target), then [`decide`]d.
#[cfg(windows)]
pub(crate) fn check_file(file: &std::fs::File) -> io::Result<()> {
    let (owner, allowed) = imp::read(file)?;
    decide(owner, allowed.as_deref()).map_err(refusal_error)
}

/// Who serves the named pipe of the client handle `pipe`: the owner of the pipe object
/// (set by the process that created its first instance), and the user of the server
/// process when this process may read its token (`None` otherwise, as for a service
/// running as SYSTEM).
#[cfg(windows)]
pub(crate) fn pipe_server(
    pipe: std::os::windows::io::RawHandle,
) -> io::Result<(Trustee, Option<Trustee>)> {
    imp::pipe_server(pipe)
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{addr_of, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        GetSecurityInfo, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, CreateWellKnownSid, DACL_SECURITY_INFORMATION,
        EqualSid, GetAce, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY,
        TOKEN_USER, TokenUser, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid,
        WinLocalSystemSid,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::{Ace, Trustee};

    /// `ACCESS_ALLOWED_ACE_TYPE`.
    const ACCESS_ALLOWED: u8 = 0;

    /// A SID and the buffer it lives in (aligned for pointers; the heap block does not move
    /// when this value does).
    struct SidBuf {
        _buf: Vec<u64>,
        sid: PSID,
    }

    impl SidBuf {
        fn psid(&self) -> PSID {
            self.sid
        }
    }

    /// A well-known SID (SYSTEM, Administrators).
    fn well_known(kind: WELL_KNOWN_SID_TYPE) -> io::Result<SidBuf> {
        // SECURITY_MAX_SID_SIZE is 68 bytes: 128 are room enough.
        let mut buf = vec![0u64; 16];
        let mut size = 128u32;
        let sid: PSID = buf.as_mut_ptr().cast();
        // SAFETY: `buf` has `size` bytes; the domain SID is not needed for these two.
        let ok = unsafe { CreateWellKnownSid(kind, null_mut(), sid, &mut size) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(SidBuf { _buf: buf, sid })
    }

    /// Reads the user of the token `token` into a buffer.
    fn token_user(token: HANDLE) -> io::Result<SidBuf> {
        let mut len = 0u32;
        // SAFETY: a size query: no buffer, the length comes back (and the call fails).
        unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buf` holds at least `len` bytes.
        let ok = unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful call wrote a `TOKEN_USER` at the start of `buf`; its SID
        // points into the same block.
        let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        if sid.is_null() {
            return Err(io::Error::other("no user SID"));
        }
        Ok(SidBuf { _buf: buf, sid })
    }

    /// The SID of the user of this process.
    fn current_user() -> io::Result<SidBuf> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the pseudo handle of this process; `token` is only read on success.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let user = token_user(token);
        // SAFETY: `token` was opened above and is closed once.
        unsafe { CloseHandle(token) };
        user
    }

    /// Frees a security descriptor returned by `GetSecurityInfo`.
    struct Descriptor(*mut c_void);

    impl Drop for Descriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: allocated by `GetSecurityInfo`, to be freed with `LocalFree`.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    /// The SIDs the rule knows by name.
    struct Known {
        user: SidBuf,
        admins: SidBuf,
        system: SidBuf,
    }

    impl Known {
        fn load() -> io::Result<Self> {
            Ok(Known {
                user: current_user()?,
                admins: well_known(WinBuiltinAdministratorsSid)?,
                system: well_known(WinLocalSystemSid)?,
            })
        }

        /// `sid` must point to a valid SID.
        fn who(&self, sid: PSID) -> Trustee {
            // SAFETY: `sid` is valid (the caller's contract); the others are our own buffers.
            let is = |other: &SidBuf| unsafe { EqualSid(sid, other.psid()) } != 0;
            if is(&self.user) {
                Trustee::User
            } else if is(&self.admins) {
                Trustee::Administrators
            } else if is(&self.system) {
                Trustee::System
            } else {
                Trustee::Other
            }
        }
    }

    /// The user of the process `pid`, if this process may open it and read its token.
    fn process_user(pid: u32) -> io::Result<SidBuf> {
        // SAFETY: plain call; a null handle is the failure.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut token: HANDLE = null_mut();
        // SAFETY: `process` is open; `token` is only read on success.
        let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        let error = io::Error::last_os_error();
        // SAFETY: `process` was opened above and is closed once.
        unsafe { CloseHandle(process) };
        if opened == 0 {
            return Err(error);
        }
        let user = token_user(token);
        // SAFETY: `token` was opened above and is closed once.
        unsafe { CloseHandle(token) };
        user
    }

    pub(super) fn pipe_server(pipe: HANDLE) -> io::Result<(Trustee, Option<Trustee>)> {
        let known = Known::load()?;
        let mut owner: PSID = null_mut();
        let mut descriptor: *mut c_void = null_mut();
        // SAFETY: the handle of an open pipe (opened for reading, so with READ_CONTROL);
        // every out pointer is valid for its write.
        let rc = unsafe {
            GetSecurityInfo(
                pipe,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        // The owner points into this block: it lives to the end of the function.
        let _descriptor = Descriptor(descriptor);
        let owner = if owner.is_null() {
            Trustee::Other
        } else {
            known.who(owner)
        };
        let mut pid = 0u32;
        // SAFETY: `pipe` is the client end of a named pipe; `pid` is written on success.
        let process = if unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) } != 0 {
            process_user(pid).ok().map(|sid| known.who(sid.psid()))
        } else {
            None
        };
        Ok((owner, process))
    }

    /// The owner of `file` and the trustees of the allow entries of its DACL (`None` when
    /// it has none).
    pub(super) fn read(file: &File) -> io::Result<(Trustee, Option<Vec<Ace>>)> {
        let known = Known::load()?;
        let who = |sid: PSID| known.who(sid);

        let mut owner: PSID = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: *mut c_void = null_mut();
        // SAFETY: the handle of an open file; every out pointer is valid for its write.
        let rc = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        // Owner, DACL and entries point into this block: it lives to the end of the function.
        let _descriptor = Descriptor(descriptor);
        if owner.is_null() {
            return Ok((Trustee::Other, None));
        }
        let owner = who(owner);
        if dacl.is_null() {
            return Ok((owner, None));
        }
        let mut aces = Vec::new();
        // SAFETY: `dacl` is a valid ACL.
        let count = u32::from(unsafe { (*dacl).AceCount });
        for index in 0..count {
            let mut ace: *mut c_void = null_mut();
            // SAFETY: `index` is below the entry count; `ace` receives a pointer into the ACL.
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: every entry starts with an `ACE_HEADER`.
            if unsafe { (*(ace as *const ACE_HEADER)).AceType } != ACCESS_ALLOWED {
                continue;
            }
            let ace = ace as *const ACCESS_ALLOWED_ACE;
            // SAFETY: an `ACCESS_ALLOWED_ACE`: mask, then the SID from `SidStart` on.
            let (mask, sid) = unsafe { ((*ace).Mask, addr_of!((*ace).SidStart) as PSID) };
            aces.push(Ace {
                trustee: who(sid),
                mask,
            });
        }
        Ok((owner, Some(aces)))
    }
}

#[cfg(test)]
mod tests {
    use super::Trustee::*;
    use super::*;

    const READ: u32 = 0x0012_0089; // FILE_GENERIC_READ
    const FULL: u32 = 0x001F_01FF; // FILE_ALL_ACCESS
    const MODIFY: u32 = 0x0013_01BF; // FILE_GENERIC_WRITE | READ | EXECUTE | DELETE

    fn ace(trustee: Trustee, mask: u32) -> Ace {
        Ace { trustee, mask }
    }

    /// What a profile file has by default: the user, Administrators and SYSTEM, full control.
    #[test]
    fn the_default_acl_of_a_profile_file_is_accepted() {
        let acl = [ace(System, FULL), ace(Administrators, FULL), ace(User, FULL)];
        assert_eq!(decide(User, Some(&acl)), Ok(()));
        assert_eq!(decide(Administrators, Some(&acl)), Ok(()));
        assert_eq!(decide(System, Some(&acl)), Ok(()));
    }

    #[test]
    fn another_owner_is_refused() {
        let acl = [ace(User, FULL)];
        assert_eq!(decide(Other, Some(&acl)), Err(Refusal::Owner));
    }

    #[test]
    fn a_missing_dacl_is_refused() {
        assert_eq!(decide(User, None), Err(Refusal::NoDacl));
    }

    /// Every write right of another trustee refuses the file, the rights alone as well as
    /// the combined ones.
    #[test]
    fn a_write_right_for_another_trustee_is_refused() {
        for (name, mask) in [
            ("full control", FULL),
            ("modify", MODIFY),
            ("write data", 0x2),
            ("append data", 0x4),
            ("write extended attributes", 0x10),
            ("write attributes", 0x100),
            ("delete", 0x1_0000),
            ("change the permissions", 0x4_0000),
            ("take ownership", 0x8_0000),
            ("generic write", 0x4000_0000),
            ("generic all", 0x1000_0000),
        ] {
            let acl = [ace(User, FULL), ace(Other, mask)];
            assert_eq!(decide(User, Some(&acl)), Err(Refusal::OthersCanWrite), "{name}");
        }
    }

    /// Read access for others is accepted for a config file.
    #[test]
    fn read_access_for_another_trustee_is_accepted() {
        let acl = [ace(User, FULL), ace(Other, READ), ace(Other, 0x1_20000 /* READ_CONTROL | SYNCHRONIZE */)];
        assert_eq!(decide(User, Some(&acl)), Ok(()));
    }

    /// The first entry that grants write is enough, wherever it is.
    #[test]
    fn one_write_entry_among_many_is_found() {
        let acl = [
            ace(System, FULL),
            ace(Other, READ),
            ace(Administrators, FULL),
            ace(Other, 0x2),
            ace(User, FULL),
        ];
        assert_eq!(decide(User, Some(&acl)), Err(Refusal::OthersCanWrite));
    }

    #[test]
    fn the_refusal_reads_like_the_unix_one() {
        for r in [Refusal::Owner, Refusal::NoDacl, Refusal::OthersCanWrite] {
            let e = refusal_error(r);
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            assert!(e.to_string().starts_with("bad owner or permissions"), "{e}");
        }
    }

    /// The real files (CI's "Rust tests on Windows" job).
    #[cfg(windows)]
    mod files {
        use std::process::Command;

        use super::super::check_file;

        fn icacls(args: &[&str]) {
            let out = Command::new("icacls").args(args).output().unwrap();
            assert!(out.status.success(), "icacls {args:?}: {}", String::from_utf8_lossy(&out.stdout));
        }

        /// A file the way an editor creates it in the profile is accepted.
        #[test]
        fn a_default_file_is_accepted() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config");
            std::fs::write(&path, "Host h\n").unwrap();
            check_file(&std::fs::File::open(&path).unwrap()).unwrap();
        }

        /// An extra `Everyone:(W)` entry (`*S-1-1-0`, whatever the language of the system)
        /// is refused; read access for Everyone is not.
        #[test]
        fn a_file_writable_by_everyone_is_refused() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config");
            std::fs::write(&path, "Host h\n").unwrap();
            let p = path.to_str().unwrap();
            icacls(&[p, "/grant", "*S-1-1-0:(R)"]);
            check_file(&std::fs::File::open(&path).unwrap()).unwrap();
            icacls(&[p, "/grant", "*S-1-1-0:(W)"]);
            let e = check_file(&std::fs::File::open(&path).unwrap()).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(e.to_string().starts_with("bad owner or permissions"), "{e}");
        }
    }
}
