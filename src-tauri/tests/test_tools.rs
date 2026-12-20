//! The native backup tools installed by `scripts/test-tools.sh` run and are the pinned versions.
//! They are launched the way the app will launch them: an empty environment.

mod common;

use std::process::Command;

fn version_of(folder: &std::path::Path, tool: &str) -> String {
    let path = folder.join(tool);
    let out = Command::new(&path)
        .arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap_or_else(|e| {
            panic!(
                "{} does not start ({e}): run `scripts/test-tools.sh`",
                path.display()
            )
        });
    assert!(
        out.status.success(),
        "{tool} --version failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn folders() -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let mut f = common::tool_folders().into_iter();
    (f.next().unwrap(), f.next().unwrap(), f.next().unwrap())
}

#[test]
fn tools_are_runnable() {
    let (pg, mysql, maria) = folders();
    let v = version_of(&pg, "pg_dump");
    assert!(v.contains("(PostgreSQL) 16."), "{v}");
    let v = version_of(&mysql, "mysqldump");
    assert!(v.contains("mysqldump") && v.contains("Ver 8.0."), "{v}");
    let v = version_of(&maria, "mariadb-dump");
    assert!(v.contains("mariadb-dump") && v.contains("10.11."), "{v}");
}

#[test]
fn restore_clients_present() {
    let (pg, mysql, maria) = folders();
    assert!(version_of(&pg, "pg_restore").contains("(PostgreSQL) 16."));
    assert!(version_of(&pg, "psql").contains("(PostgreSQL) 16."));
    assert!(version_of(&mysql, "mysql").contains("Ver 8.0."));
    assert!(version_of(&maria, "mariadb").contains("10.11."));
}

/// #977: MariaDB's own 11.4 build (Connector/C 3.4, linked in).
#[test]
fn mariadb_11_4_dump_is_runnable() {
    let folder = common::tools_dir().join("mariadb114").join("bin");
    let v = version_of(&folder, "mariadb-dump");
    assert!(v.contains("mariadb-dump") && v.contains("11.4."), "{v}");
}
