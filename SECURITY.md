# Security policy

## Reporting a vulnerability

Please report security problems **privately**, not in a public issue, pull request or
discussion:

1. Open the repository's **Security** tab on GitHub.
2. Click **Report a vulnerability** (GitHub's private vulnerability reporting).
3. Describe the problem: the affected version or commit, the steps to reproduce it, what an
   attacker gains, and any idea of a fix.

Only the maintainers see the report. We answer in the advisory thread, fix the problem in a
private fork when needed, and publish an advisory with the fixed release, crediting you unless
you ask us not to.

The same applies if you find a secret in this repository (a token, a password, a private key,
personal data) in a file, a commit of the history, an issue or a comment: report it privately
so it can be revoked before anything else.

## Supported versions

TableMax is in beta: only the latest release (and `main`) receive security fixes.

## Scope

In scope: the TableMax desktop app (frontend, Rust backend, Tauri configuration and
capabilities), its release artifacts and workflows, and this repository's own tooling.
Out of scope: vulnerabilities of the database servers TableMax connects to, and of third-party
dependencies already reported upstream (tell us if TableMax needs an update for one).
