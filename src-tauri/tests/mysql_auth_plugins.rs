//! The authentication plugins a MySQL / MariaDB server can ask for (#520), against a fake
//! server (`common/fake_mysql.rs`) that sends what real servers cannot be made to send.
//! The server picks the plugin, so none may panic the driver: each one TableMax does not
//! follow is a readable error, and the password never reaches the server in clear.
//! No database needed.

#[path = "common/fake_mysql.rs"]
mod fake_mysql;

use std::sync::Arc;

use ed25519_dalek::hazmat::ExpandedSecretKey;
use ed25519_dalek::{Signature, VerifyingKey};
use fake_mysql::{FakeServer, Received, Step, auth_switch, err, nonce};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::tls::{SslConfig, SslMode, install_crypto_provider};
use tablemax_lib::driver::{ConnectParams, DriverKind};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};

const PASSWORD: &str = "fake-Secret-520";

fn no_tls() -> SslConfig {
    SslConfig {
        mode: SslMode::Disable,
        ..Default::default()
    }
}

fn params(server: &FakeServer) -> ConnectParams {
    install_crypto_provider();
    ConnectParams {
        kind: DriverKind::MySql,
        host: "127.0.0.1".into(),
        port: server.addr.port(),
        user: "someone".into(),
        password: Some(PASSWORD.into()),
        database: None,
        sqlite_path: None,
        ssl: no_tls(),
        tunnel: None,
        mongo: None,
        traffic: None,
    }
}

/// Connects to a fake server playing `script` (it never lets anyone in): the error, and
/// what the client sent. Neither holds the password.
async fn refused(script: Vec<Step>) -> (AppError, Received) {
    let server = FakeServer::start(script).await;
    let res = connect_mysql(&params(&server)).await.map(|_| ());
    let got = server.finish().await;
    let e = res.expect_err("the fake server lets nobody in");
    assert!(!e.message.contains(PASSWORD), "{}", e.message);
    assert!(
        !got.contains(PASSWORD.as_bytes()),
        "the password reached the server: {got:?}"
    );
    (e, got)
}

/// The error of a driver panic caught while connecting: TableMax's text, nothing of the
/// panic's (mysql_common's "feature is disabled", `unreachable!`, PEM parsing…).
fn assert_contained(e: &AppError) {
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    assert!(e.message.contains("cannot complete"), "{}", e.message);
    for driver_text in ["feature", "unreachable", "PEM", "mandatory", "panicked"] {
        assert!(!e.message.contains(driver_text), "{}", e.message);
    }
}

/// The packets the client sent after its handshake response, COM_QUIT (`[1]`) aside.
fn after_handshake(got: &Received) -> Vec<&Vec<u8>> {
    got.packets
        .iter()
        .skip(1)
        .filter(|p| p.as_slice() != [1])
        .collect()
}

/// A parsec ext-salt packet: algorithm `P`, iteration factor 0, 18 bytes of salt.
fn parsec_salt() -> Vec<u8> {
    let mut p = vec![b'P', 0];
    p.extend_from_slice(&nonce(18));
    p
}

/// Whether `sig` is the signature of `message` by the account whose password is
/// [`PASSWORD`], checked as MariaDB's `ed25519` plugin checks it: the key pair comes from
/// SHA-512 of the password, the signature is plain Ed25519 (RFC 8032).
fn signed_with_password(message: &[u8], sig: &[u8]) -> bool {
    let mut digest = [0u8; 64];
    digest.copy_from_slice(&Sha512::digest(PASSWORD.as_bytes()));
    let public = VerifyingKey::from(&ExpandedSecretKey::from_bytes(&digest));
    let Ok(sig) = <[u8; 64]>::try_from(sig) else {
        return false;
    };
    public
        .verify_strict(message, &Signature::from_bytes(&sig))
        .is_ok()
}

#[tokio::test]
async fn ed25519_switch_is_answered_with_a_signature() {
    let (e, got) = refused(vec![
        Step::Send(auth_switch(b"client_ed25519", &nonce(32))),
        Step::Recv,
        Step::Send(err(1045, "28000", "Access denied for user 'someone'")),
    ])
    .await;
    assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
    assert!(e.message.contains("Access denied"), "{}", e.message);
    // An EdDSA signature of the nonce, not the password.
    assert_eq!(got.packets[1].len(), 64, "{got:?}");
    assert!(signed_with_password(&nonce(32), &got.packets[1]), "{got:?}");
}

/// #794: MariaDB's ed25519 nonce is 32 random bytes sent as they are, with no terminator.
/// About one login in 256 gets a nonce whose last byte is zero: the client must sign all 32
/// bytes. mysql_common 0.37 dropped that byte as if it ended a C string, so the server
/// refused the right password (an account `VIA ed25519 OR mysql_native_password` then
/// switched to its next method, which ended the login with "unexpected reply").
#[tokio::test]
async fn ed25519_nonce_ending_in_zero_is_signed_whole() {
    for zeros in [1, 2] {
        let mut seed = nonce(32);
        seed[32 - zeros..].fill(0);
        let (e, got) = refused(vec![
            Step::Send(auth_switch(b"client_ed25519", &seed)),
            Step::Recv,
            Step::Send(err(1045, "28000", "Access denied for user 'someone'")),
        ])
        .await;
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(
            signed_with_password(&seed, &got.packets[1]),
            "{zeros} trailing zero byte(s): the signature is not of the whole nonce"
        );
    }
}

/// The answer of `mysql_native_password` to `seed`: SHA1(password) XOR
/// SHA1(seed, SHA1(SHA1(password))), as the server checks it.
fn native_answer(seed: &[u8]) -> Vec<u8> {
    let stage1 = Sha1::digest(PASSWORD.as_bytes());
    let stage2 = Sha1::digest(stage1);
    let mut h = Sha1::new();
    h.update(seed);
    h.update(stage2);
    stage1.iter().zip(h.finalize()).map(|(a, b)| a ^ b).collect()
}

/// The fast-auth answer of `caching_sha2_password` to `seed`: SHA256(password) XOR
/// SHA256(SHA256(SHA256(password)), seed).
fn caching_sha2_answer(seed: &[u8]) -> Vec<u8> {
    let stage1 = Sha256::digest(PASSWORD.as_bytes());
    let stage2 = Sha256::digest(stage1);
    let mut h = Sha256::new();
    h.update(stage2);
    h.update(seed);
    stage1.iter().zip(h.finalize()).map(|(a, b)| a ^ b).collect()
}

/// #794: real servers send the 20-byte scramble of these two plugins followed by a NUL
/// terminator. The client must answer over the 20 bytes: the backport in the vendored
/// mysql_common keeps trimming that terminator for the plugins that have one.
#[tokio::test]
async fn nul_terminated_scramble_is_trimmed_for_native_and_caching_sha2() {
    let seed = nonce(20);
    let mut terminated = seed.clone();
    terminated.push(0);
    for (plugin, expected) in [
        (&b"mysql_native_password"[..], native_answer(&seed)),
        (&b"caching_sha2_password"[..], caching_sha2_answer(&seed)),
    ] {
        let (e, got) = refused(vec![
            Step::Send(auth_switch(plugin, &terminated)),
            Step::Recv,
            Step::Send(err(1045, "28000", "Access denied for user 'someone'")),
        ])
        .await;
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert_eq!(
            got.packets[1],
            expected,
            "{}: the answer is not computed over the 20 bytes",
            String::from_utf8_lossy(plugin)
        );
    }
}

#[tokio::test]
async fn parsec_is_an_error_not_a_panic() {
    let (e, _) = refused(vec![
        Step::Send(auth_switch(b"parsec", &nonce(32))),
        Step::Recv,
        Step::Send(parsec_salt()),
        Step::Recv,
    ])
    .await;
    assert_contained(&e);
    assert!(e.message.contains("parsec"), "{}", e.message);
}

#[tokio::test]
async fn switch_after_parsec_is_an_error_not_a_panic() {
    // mysql_async follows a switch here without checking it already switched once.
    let (e, _) = refused(vec![
        Step::Send(auth_switch(b"parsec", &nonce(32))),
        Step::Recv,
        Step::Send(auth_switch(b"mysql_native_password", &nonce(20))),
        Step::Recv,
    ])
    .await;
    assert_contained(&e);
}

#[tokio::test]
async fn clear_password_is_never_answered() {
    let (e, got) = refused(vec![
        Step::Send(auth_switch(b"mysql_clear_password", b"")),
        Step::Recv,
    ])
    .await;
    assert_eq!(e.kind, ErrorKind::AuthUnsupported, "{}", e.message);
    assert!(e.message.contains("mysql_clear_password"), "{}", e.message);
    assert!(after_handshake(&got).is_empty(), "{got:?}");
}

#[tokio::test]
async fn old_password_is_never_answered() {
    let (e, got) = refused(vec![
        Step::Send(auth_switch(b"mysql_old_password", &nonce(8))),
        Step::Recv,
    ])
    .await;
    assert_eq!(e.kind, ErrorKind::AuthUnsupported, "{}", e.message);
    assert!(e.message.contains("mysql_old_password"), "{}", e.message);
    assert!(after_handshake(&got).is_empty(), "{got:?}");
}

#[tokio::test]
async fn unsupported_plugins_are_named_and_refused() {
    for name in [
        "dialog",
        "sha256_password",
        "auth_gssapi_client",
        "authentication_kerberos_client",
    ] {
        let (e, got) = refused(vec![
            Step::Send(auth_switch(name.as_bytes(), &nonce(20))),
            Step::Recv,
            Step::Recv,
        ])
        .await;
        assert_eq!(e.kind, ErrorKind::AuthUnsupported, "{name}: {}", e.message);
        assert!(
            e.message
                .contains(&format!("asks for {name} authentication")),
            "{name}: {}",
            e.message
        );
        // At most an empty answer: no password, no scramble of it.
        assert!(
            after_handshake(&got).iter().all(|p| p.is_empty()),
            "{name}: {got:?}"
        );
    }
}

#[tokio::test]
async fn a_hostile_plugin_name_is_not_shown() {
    let long = "a".repeat(200);
    let names: [&[u8]; 3] = [
        b"\xc3\x28<b>please re-enter your password</b>",
        long.as_bytes(),
        b"Dialog",
    ];
    for name in names {
        let (e, _) = refused(vec![
            Step::Send(auth_switch(name, &nonce(20))),
            Step::Recv,
            Step::Recv,
        ])
        .await;
        assert_eq!(e.kind, ErrorKind::AuthUnsupported, "{}", e.message);
        assert!(
            e.message.contains("an unknown authentication method"),
            "{}",
            e.message
        );
        assert!(
            !e.message.contains("please") && !e.message.contains("aaaa"),
            "{}",
            e.message
        );
    }
}

#[tokio::test]
async fn caching_sha2_without_tls_never_sends_the_password_in_clear() {
    // Full authentication over a plain connection: the client asks for the server's RSA
    // key (0x02) instead of sending the password; a malformed key panics mysql_common.
    let (e, got) = refused(vec![
        Step::Send(auth_switch(b"caching_sha2_password", &nonce(20))),
        Step::Recv,
        Step::Send(vec![0x01, 0x04]),
        Step::Recv,
        Step::Send(b"\x01not a public key".to_vec()),
        Step::Recv,
    ])
    .await;
    assert_contained(&e);
    assert_eq!(got.packets[1].len(), 32, "a SHA-256 scramble: {got:?}");
    assert_eq!(got.packets[2], [0x02], "{got:?}");
}

#[tokio::test]
async fn a_second_switch_is_refused() {
    let (e, _) = refused(vec![
        Step::Send(auth_switch(b"mysql_native_password", &nonce(20))),
        Step::Recv,
        Step::Send(auth_switch(b"mysql_native_password", &nonce(20))),
        Step::Recv,
    ])
    .await;
    assert_eq!(e.kind, ErrorKind::AuthUnsupported, "{}", e.message);
    assert!(e.message.contains("unexpected reply"), "{}", e.message);
}

/// The manager's Test and Open answer (an error) when the driver panics while
/// connecting, and leave nothing open: a Tauri command whose future panics never answers.
#[tokio::test]
async fn manager_answers_when_the_login_panics() {
    let parsec = || {
        vec![
            Step::Send(auth_switch(b"parsec", &nonce(32))),
            Step::Recv,
            Step::Send(parsec_salt()),
            Step::Recv,
        ]
    };
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let mgr = SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    );
    let server = FakeServer::start(parsec()).await;
    let p = params(&server);
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "fake".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind: DriverKind::MySql,
        host: p.host.clone(),
        port: p.port,
        user: p.user.clone(),
        database: None,
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: no_tls(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    let tested = mgr
        .test_connection(&cfg, Some(PASSWORD.into()), None, None)
        .await;
    server.finish().await;
    assert_contained(&tested.unwrap_err());

    let server = FakeServer::start(parsec()).await;
    let cfg = ConnectionConfig {
        port: server.addr.port(),
        ..cfg
    };
    let saved = mgr
        .save_connection(cfg, Some(PASSWORD.into()), None)
        .await
        .unwrap();
    let opened = mgr.open_workspace(&saved.id, None, None, None).await;
    server.finish().await;
    assert_contained(&opened.expect_err("nothing to open"));
}

/// #714: what a server refuses while connecting is told by its number, in the server's own
/// words (here in French: `lc_messages`), and none of them asks for a password. The global
/// `max_connections` cannot be lowered safely on the shared test servers (every other test
/// connects to them), so this fake server stands for 1040 and the others; the real
/// servers refuse a user over `max_user_connections` in `mysql_driver.rs`.
#[tokio::test]
async fn a_server_refusal_while_connecting_is_a_connection_error() {
    let refusals = [
        (1040u16, "08004", "Trop de connexions"),
        (1129, "HY000", "Hôte bloqué à cause d'erreurs de connexion"),
        (1130, "HY000", "L'hôte n'est pas autorisé à se connecter"),
        (1203, "42000", "Trop de connexions pour l'utilisateur"),
        (1226, "42000", "Limite de ressource dépassée"),
        (1053, "08S01", "Arrêt du serveur en cours"),
    ];
    for (code, state, text) in refusals {
        let (e, _) = refused(vec![Step::Send(err(code, state, text))]).await;
        assert_eq!(e.kind, ErrorKind::Connection, "{code}: {}", e.message);
        assert_eq!(e.message, text, "{code}");
        assert_eq!(e.code, Some(code));
    }
    // A wrong password stays an authentication error (the prompt of the password).
    let (e, _) = refused(vec![Step::Send(err(1045, "28000", "Accès refusé"))]).await;
    assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
}
