# Fake SSH private keys for tests

Every key here was generated with `ssh-keygen` for TableMax's tests only and is used nowhere
else: it is test material, not a secret (like the fake passwords listed in `CLAUDE.md`). The
private-key check `scripts/check-no-secrets.sh` lets them through only because each private key
is listed with its SHA-256 in `scripts/check-no-secrets.files` (any change fails it). Each private
key file starts with a comment saying the same (the key loader ignores text before the `BEGIN`
line); the keys' comment is `tablemax-test-516-fake`.

| File | Key | Why |
|---|---|---|
| `ecdsa-p256-short-scalar` | ECDSA P-256, OpenSSH format, not encrypted | Its private scalar is written on 31 bytes (the mpint encoding drops a leading zero byte, about 1 key in 512): russh 0.64 refused it as "SshKey: length invalid" (#516). |
| `ecdsa-p256-short-scalar.pub` | Its public key | Authorized on the test sshd by `scripts/test-secrets.sh`, so `tests/ssh_tunnel.rs` logs in with both private keys. |
| `ecdsa-p256-short-scalar-enc` | The same key, encrypted with the fake passphrase `fixture-pass` | The same shape behind encryption: it used to be reported as "ssh passphrase required" even with the right passphrase. |

New keys for SSH integration tests are generated at each run into `.test-secrets/`
(`scripts/test-secrets.sh`); add a key here only for a shape that must be tested every time.
