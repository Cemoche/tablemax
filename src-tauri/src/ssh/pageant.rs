//! Where Pageant (PuTTY's agent, 0.75 and later) listens: the named pipe
//! `\\.\pipe\pageant.<user>.<suffix>`, as PuTTY's `agent_named_pipe_name` builds it (#455).
//!
//! `<user>` is the user principal name up to its `@` (`GetUserNameEx(NameUserPrincipal)`),
//! or the account name when the machine has none (`GetUserName`). `<suffix>` is
//! `capi_obfuscate_string("Pageant")`: the text and its NUL, zero-padded to a multiple of
//! `CRYPTPROTECTMEMORY_BLOCK_SIZE`, passed through `CryptProtectMemory(…, CROSS_PROCESS)`
//! (the same key for every process of the user; left as it is when the call fails, as PuTTY
//! does), then SHA-256 over its length (32-bit big-endian) and the bytes, in lowercase hex.
//! The name is read as UTF-16 (`GetUserNameExW`): PuTTY's ANSI name is the same for every
//! user name the system code page can write.
//!
//! The pipe is then opened and checked like any agent pipe (`ssh::agent`): Pageant creates
//! it owned by the user. Pageant's older transport (a window message and shared memory)
//! has no owner to check and is never used; [`legacy_window_running`] only tells the user
//! that such a Pageant runs.

use sha2::{Digest, Sha256};

/// `CRYPTPROTECTMEMORY_BLOCK_SIZE`.
const BLOCK: usize = 16;

/// The text PuTTY obfuscates for Pageant's pipe.
const REAL_NAME: &str = "Pageant";

/// `real_name` and its NUL, zero-padded to a whole number of blocks: what
/// `CryptProtectMemory` is given.
pub(crate) fn obfuscation_input(real_name: &str) -> Vec<u8> {
    let len = (real_name.len() + 1).next_multiple_of(BLOCK);
    let mut data = vec![0u8; len];
    data[..real_name.len()].copy_from_slice(real_name.as_bytes());
    data
}

/// The hex suffix from the (protected) bytes: SHA-256 of their length, then of them.
pub(crate) fn suffix(protected: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update((protected.len() as u32).to_be_bytes());
    hash.update(protected);
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The pipe's name for `user` (a principal name is cut at its `@`) and `protected`.
pub(crate) fn pipe_name(user: &str, protected: &[u8]) -> String {
    let user = user.split_once('@').map_or(user, |(name, _)| name);
    format!(r"\\.\pipe\pageant.{user}.{}", suffix(protected))
}

/// The name of this user's Pageant pipe.
#[cfg(windows)]
pub(crate) fn local_pipe_name() -> std::io::Result<String> {
    let user = imp::user_name()?;
    let mut data = obfuscation_input(REAL_NAME);
    imp::protect(&mut data);
    Ok(pipe_name(&user, &data))
}

/// Whether an old Pageant runs: its window exists (nothing is sent to it).
#[cfg(windows)]
pub(crate) fn legacy_window_running() -> bool {
    imp::pageant_window()
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::ptr::null_mut;

    use windows_sys::Win32::Security::Authentication::Identity::{
        GetUserNameExW, NameUserPrincipal,
    };
    use windows_sys::Win32::Security::Cryptography::{
        CRYPTPROTECTMEMORY_CROSS_PROCESS, CryptProtectMemory,
    };
    use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

    /// UTF-16 up to the first NUL.
    fn text(buf: &[u16]) -> io::Result<String> {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16(&buf[..end]).map_err(|_| io::Error::other("user name is not UTF-16"))
    }

    /// The principal name, or the account name when there is none (as PuTTY's
    /// `get_username`).
    pub(super) fn user_name() -> io::Result<String> {
        let mut len = 0u32;
        // SAFETY: a size query: no buffer, the length comes back.
        unsafe { GetUserNameExW(NameUserPrincipal, null_mut(), &mut len) };
        if len > 0 {
            let mut buf = vec![0u16; len as usize + 1];
            // SAFETY: `buf` holds `len` characters and more.
            if unsafe { GetUserNameExW(NameUserPrincipal, buf.as_mut_ptr(), &mut len) } {
                return text(&buf);
            }
        }
        let mut len = 0u32;
        // SAFETY: a size query (fails with the length needed).
        unsafe { GetUserNameW(null_mut(), &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u16; len as usize + 1];
        // SAFETY: `buf` holds `len` characters and more.
        if unsafe { GetUserNameW(buf.as_mut_ptr(), &mut len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        text(&buf)
    }

    /// `CryptProtectMemory` in place, the same for every process of the user; a failure
    /// leaves the bytes as they are (PuTTY does the same).
    pub(super) fn protect(data: &mut [u8]) {
        // SAFETY: `data` is a whole number of blocks, writable, of the length given.
        unsafe {
            CryptProtectMemory(
                data.as_mut_ptr().cast(),
                data.len() as u32,
                CRYPTPROTECTMEMORY_CROSS_PROCESS,
            )
        };
    }

    /// A window of class and title "Pageant".
    pub(super) fn pageant_window() -> bool {
        let name: Vec<u16> = "Pageant".encode_utf16().chain([0]).collect();
        // SAFETY: two NUL-terminated strings; nothing is sent to the window.
        !unsafe { FindWindowW(name.as_ptr(), name.as_ptr()) }.is_null()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_is_the_name_and_its_nul_padded_to_a_block() {
        let data = obfuscation_input(REAL_NAME);
        assert_eq!(data.len(), 16);
        assert_eq!(&data[..7], b"Pageant");
        assert!(data[7..].iter().all(|&b| b == 0));
        assert_eq!(obfuscation_input("0123456789abcdef").len(), 32, "the NUL needs a block");
    }

    /// SHA-256 of `00 00 00 10` then the 16 unprotected bytes (what PuTTY gets when
    /// `CryptProtectMemory` is missing), computed apart.
    #[test]
    fn the_suffix_hashes_the_length_then_the_bytes() {
        assert_eq!(
            suffix(&obfuscation_input(REAL_NAME)),
            "2e9e7389b30cd8240bf15518e9a228d6537dc38d64b2070a189ca2fe5452d492"
        );
    }

    #[test]
    fn a_principal_name_is_cut_at_its_at_sign() {
        let data = obfuscation_input(REAL_NAME);
        let tail = suffix(&data);
        assert_eq!(
            pipe_name("ada@example.com", &data),
            format!(r"\\.\pipe\pageant.ada.{tail}")
        );
        assert_eq!(pipe_name("ada", &data), format!(r"\\.\pipe\pageant.ada.{tail}"));
    }

    /// The real name on Windows: a local pipe name the agent module accepts.
    #[cfg(windows)]
    #[test]
    fn the_local_name_is_a_pageant_pipe() {
        let name = local_pipe_name().unwrap();
        assert!(name.starts_with(r"\\.\pipe\pageant."), "{name}");
        assert_eq!(name.rsplit('.').next().unwrap().len(), 64);
    }
}
