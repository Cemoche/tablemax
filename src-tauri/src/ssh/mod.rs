pub mod acl;
pub mod agent;
pub mod config;
#[cfg(any(windows, test))]
pub(crate) mod pageant;
pub mod known_hosts;
pub mod socks;
pub mod target;
pub mod tunnel;

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use zeroize::Zeroizing;

/// Reads the text file `path` (a private key) through one handle, at most `max` bytes, as
/// [`read_bounded`] does; content that is not UTF-8 is an error.
///
/// The text is a secret: it is held in a [`Zeroizing`] buffer from the read on, sized from
/// the file's length so the buffer does not grow (a grown `Vec` leaves its old block
/// behind, unwiped), and wiped when dropped, on every path (the error ones too).
pub(crate) fn read_text_file(path: &Path, max: u64) -> io::Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new(Vec::new());
    read_bounded_into(path, max, |_, _| Ok(()), &mut bytes)?;
    // Moves the buffer, no copy; the emptied `Zeroizing<Vec>` left behind holds nothing.
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(e) => {
            drop(Zeroizing::new(e.into_bytes()));
            // The same error as `std::fs::read_to_string`.
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            ))
        }
    }
}

/// Reads the file `path` (a `known_hosts`, an ssh config) through one handle, at most
/// `max` bytes. Blocking: callers on the async runtime go through `spawn_blocking`.
///
/// The file is opened without blocking (Unix), so a FIFO put in its place is refused at
/// once instead of waiting for a writer; then checked on that handle to be a regular file
/// (not a FIFO, a directory or a device); a larger file is refused without being read
/// whole. Symbolic links are followed: `~/.ssh` is often a set of links. A missing file is
/// the open's `NotFound` error, for the caller to read as "nothing recorded" or not.
pub(crate) fn read_bounded(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read_bounded_into(path, max, |_, _| Ok(()), &mut bytes)?;
    Ok(bytes)
}

/// [`read_bounded`], with `check` run on the opened handle and its metadata (`fstat`: the
/// file a link points to) before anything is read; its error is returned as is. For
/// config text, which is not secret.
pub(crate) fn read_bounded_checked(
    path: &Path,
    max: u64,
    check: impl FnOnce(&File, &std::fs::Metadata) -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read_bounded_into(path, max, check, &mut bytes)?;
    Ok(bytes)
}

/// [`read_bounded_checked`] into `bytes` (empty), reserved from the file's length up
/// front. On an error `bytes` is cleared, not wiped: the caller that holds a secret
/// passes a [`Zeroizing`] one.
fn read_bounded_into(
    path: &Path,
    max: u64,
    check: impl FnOnce(&File, &std::fs::Metadata) -> io::Result<()>,
    bytes: &mut Vec<u8>,
) -> io::Result<()> {
    let mut file = open_nonblocking(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    check(&file, &meta)?;
    // One byte more than the file: `read_to_end` then sees the end without growing.
    let want = meta.len().min(max).saturating_add(1);
    bytes.reserve_exact(usize::try_from(want).unwrap_or(0));
    (&mut file).take(max + 1).read_to_end(bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("larger than {}", size_label(max)),
        ));
    }
    Ok(())
}

/// `max` as an error says it: whole MiB when it is one, bytes otherwise.
fn size_label(max: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if max >= MIB && max.is_multiple_of(MIB) {
        format!("{} MiB", max / MIB)
    } else {
        format!("{max} bytes")
    }
}

#[cfg(unix)]
fn open_nonblocking(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

/// Windows has no FIFO in the file system (named pipes live under `\\.\pipe\`, which a
/// path in `~/.ssh` does not reach), and opening a directory there fails.
#[cfg(not(unix))]
fn open_nonblocking(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_small_text_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "line 1\nline 2\n").unwrap();
        assert_eq!(read_text_file(&path, 64).unwrap().as_str(), "line 1\nline 2\n");
        // Exactly at the bound is fine.
        assert_eq!(read_text_file(&path, 14).unwrap().len(), 14);
    }

    #[test]
    fn a_missing_file_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let e = read_text_file(&dir.path().join("absent"), 64).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    /// A file of several hundred MiB is refused after reading `max` + 1 bytes of it (the
    /// file is sparse: nothing is written to disk).
    #[test]
    fn a_huge_file_is_refused_without_reading_it_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge");
        File::create(&path)
            .unwrap()
            .set_len(512 * 1024 * 1024)
            .unwrap();
        let e = read_text_file(&path, 1024 * 1024).unwrap_err();
        assert_eq!(e.to_string(), "larger than 1 MiB");
        let e = read_text_file(&path, 10).unwrap_err();
        assert_eq!(e.to_string(), "larger than 10 bytes");
    }

    #[test]
    fn a_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_text_file(dir.path(), 64).is_err());
    }

    #[test]
    fn binary_content_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bin");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let e = read_text_file(&path, 64).unwrap_err();
        assert_eq!(e.to_string(), "stream did not contain valid UTF-8");
    }

    /// A FIFO nobody writes to is refused at once: reading it would wait forever.
    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fifo");
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_text_file(&path, 64).map_err(|e| e.to_string()));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("reading a FIFO must not block");
        assert_eq!(got.unwrap_err(), "not a regular file");
    }

    /// A link to a file is read like the file (dotfiles managed with links).
    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::write(&real, "text").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(read_text_file(&link, 64).unwrap().as_str(), "text");
    }
}
