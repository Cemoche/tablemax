//! The one way this crate writes on stderr.
//!
//! `eprintln!` panics when the write fails, and it does fail when stderr is a closed pipe or
//! a closed descriptor (a desktop launcher or a service manager that started the app without
//! one). A startup message must never stop the app, so every line goes through [`notice`],
//! which drops the write error. A scan test ([`tests::no_raw_print_in_production_code`])
//! refuses `eprintln!` / `println!` anywhere else in `src/` outside test code.
//!
//! A Windows release build has no console: the line goes where the process's stderr was
//! redirected (the release smoke test), else nowhere.

use std::io::Write;

/// Writes one line on stderr, best effort: a write whose error is dropped does not panic.
pub fn notice(line: &str) {
    write_line(&mut std::io::stderr(), line);
}

/// Writes `line` and a newline on `out`, ignoring any error.
fn write_line(out: &mut impl Write, line: &str) {
    let _ = writeln!(out, "{line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer that fails every write, as a closed pipe does.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn a_failing_writer_does_not_panic() {
        write_line(&mut Broken, "tablemax: a line");
    }

    #[test]
    fn a_line_is_written_with_its_newline() {
        let mut out = Vec::new();
        write_line(&mut out, "tablemax: a line");
        assert_eq!(out, b"tablemax: a line\n");
    }

    #[cfg(unix)]
    const CHILD: &str = "TABLEMAX_STDERR_TEST_CHILD";

    /// Runs the test `name` again in a child process whose stderr `break_stderr` has broken,
    /// and checks it came through. The child is the same test binary, told by [`CHILD`].
    #[cfg(unix)]
    fn in_child(name: &str, break_stderr: fn()) {
        if std::env::var(CHILD).is_ok_and(|c| c == name) {
            break_stderr();
            // `eprintln!` would panic here; the helper must not.
            notice("tablemax: written on a broken stderr");
            println!("child-survived");
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([&format!("stderr::tests::{name}"), "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, name)
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("child-survived"),
            "child failed: {:?} {}",
            out.status,
            String::from_utf8_lossy(&out.stdout)
        );
    }

    #[cfg(unix)]
    #[test]
    fn closed_stderr_does_not_panic() {
        // SAFETY: closes the child process's own descriptor 2.
        in_child("closed_stderr_does_not_panic", || unsafe {
            assert_eq!(libc::close(2), 0);
        });
    }

    // `/dev/full` exists on Linux only (macOS has no such device).
    #[cfg(target_os = "linux")]
    #[test]
    fn full_stderr_does_not_panic() {
        // SAFETY: points the child process's own descriptor 2 at `/dev/full`, where every
        // write fails with ENOSPC.
        in_child("full_stderr_does_not_panic", || unsafe {
            let full = libc::open(c"/dev/full".as_ptr(), libc::O_WRONLY);
            assert!(full >= 0);
            assert!(libc::dup2(full, 2) >= 0);
        });
    }

    /// Every `eprintln!` / `println!` of the production code goes through [`notice`]: a raw
    /// one panics on a closed stderr (a closed stdout too). Test code (`#[cfg(test)] mod
    /// tests` onward, `tests/` folders) and comments are not read.
    #[test]
    fn no_raw_print_in_production_code() {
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
                let production = ["#[cfg(test)]\nmod tests", "#[cfg(test)]\npub(crate) mod tests"]
                    .iter()
                    .filter_map(|marker| src.find(marker))
                    .min()
                    .map_or(src.as_str(), |at| &src[..at]);
                files += 1;
                for (n, line) in production.lines().enumerate() {
                    let code = line.trim_start();
                    if !code.starts_with("//")
                        && ["eprintln!", "println!", "eprint!", "print!", "dbg!"].iter().any(|m| {
                            code.match_indices(m).any(|(i, _)| {
                                !code[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_')
                            })
                        })
                    {
                        found.push(format!("{}:{}", path.strip_prefix(&root).unwrap().display(), n + 1));
                    }
                }
            }
        }
        assert!(files > 50, "{files} source files read");
        assert!(found.is_empty(), "a raw print in production code (use `stderr::notice`): {found:?}");
    }
}
