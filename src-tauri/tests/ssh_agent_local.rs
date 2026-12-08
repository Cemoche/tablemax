//! The SSH agent of the machine, found the way a tunnel finds it (`ssh::agent`): on
//! Windows the OpenSSH agent service, on macOS `SSH_AUTH_SOCK`. Run in CI (plan
//! distribution-01, Task 4) by the SSH agent workflow on Windows and by the
//! `rust-tests-macos` job of the Portability workflow on macOS, after they added a fresh key
//! whose comment is `TABLEMAX_TEST_AGENT_KEY_COMMENT`; ignored elsewhere, since it needs
//! such an agent (on Linux, `tests/ssh_tunnel.rs` starts its own for a real login).
//!
//! By hand on Linux or macOS: `eval "$(ssh-agent -s)"`, `ssh-keygen -t ed25519 -N "" -C
//! tablemax-ci -f /tmp/k`, `ssh-add /tmp/k`, then
//! `TABLEMAX_TEST_AGENT_KEY_COMMENT=tablemax-ci cargo test --test ssh_agent_local -- --ignored`.
use russh::keys::agent::AgentIdentity;
use russh::keys::signature::Verifier;
use tablemax_lib::error::AppError;
use tablemax_lib::ssh::agent::{agent_identity_comments, connect_agent};

fn expected_comment() -> String {
    std::env::var("TABLEMAX_TEST_AGENT_KEY_COMMENT").expect(
        "set TABLEMAX_TEST_AGENT_KEY_COMMENT to the comment of a key added to the running agent",
    )
}

fn fail<T>(e: AppError) -> T {
    panic!("{:?}: {}", e.kind, e.message)
}

#[tokio::test]
#[ignore = "needs a running SSH agent holding the TABLEMAX_TEST_AGENT_KEY_COMMENT key (Portability, job ssh-agent)"]
async fn local_agent_lists_identities() {
    let expected = expected_comment();
    let comments = agent_identity_comments().await.unwrap_or_else(fail);
    // On failure, only how many keys the agent holds: their comments stay out of the log.
    assert!(
        comments.contains(&expected),
        "{expected:?} not among the agent's {} key(s)",
        comments.len()
    );
}

/// Logging in with the agent is a signature by the agent: ask for one over the same
/// transport and check it with the public key.
#[tokio::test]
#[ignore = "needs a running SSH agent holding the TABLEMAX_TEST_AGENT_KEY_COMMENT key (Portability, job ssh-agent)"]
async fn local_agent_signs_with_its_key() {
    let expected = expected_comment();
    let mut agent = connect_agent().await.unwrap_or_else(fail);
    let identities = agent.request_identities().await.expect("identities");
    let key = identities
        .into_iter()
        .find_map(|id| match id {
            AgentIdentity::PublicKey { key, comment } if comment == expected => Some(key),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no plain key {expected:?} in the agent"));
    let data = b"tablemax agent signature check";
    let signature = agent
        .sign_request_signature(&key, None, data)
        .await
        .expect("the agent signs with its key");
    Verifier::verify(&key, data, &signature)
        .expect("the agent's signature checks out with its public key");
}
