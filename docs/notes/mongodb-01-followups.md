# MongoDB step 1 « Lecture » — follow-ups

Plan: `docs/superpowers/plans/2026-10-19-tablemax-mongodb-01-read.md`; epic #7. MongoDB left
the experimental flag with #76 (in the default build of the first public beta). The issues
below were open when that PR was written (`gh issue list --search "MongoDB in:title" --state
open`); the issue is the source of truth for each, this list only says why it matters for
step 1.

## Security (land before or with the beta)

- #619 — a deeply nested server reply can abort the process (non-cursor replies decoded
  recursively). Fix in PR #673 (bounded BSON nesting). #76 merges after it.
- #672 — a server decides how large a reply the driver accepts (up to 2 GiB). In progress.
  #76 merges after its fix.
- #671 — drop the vendored `bson` copy once upstream's nesting limit is released (the copy
  is the #619 fix until then).
- #651 — URI field: a password typed before its `@` shows in clear until the `@` is typed
  (PR #710). #721: the follow-ups of that PR's reviews (stale Database value, test model,
  checks on a real window).
- #741 — tree view: a plain document shaped like an Extended JSON wrapper is shown as the
  wrapped type; `$timestamp` text is not sanitised.

## Correctness and behaviour

- #451 — "Filter by this value" on a nested value: `$getField` paths skip arrays, and `null`
  does not match a missing field (blocked).
- #707 — give each collection read its own cancel scope (explain, count, other tabs): today a
  cancel of a collection's reads stops every read of that collection.
- #616 — tree view: cost grows with depth × size; unchecked JSON reader; path copy ambiguity.

## Interface

- #738 — a keyboard shortcut for the Table / JSON / Tree switch.

## Not issues (decided in step 1)

- Writes (insert, update, delete, indexes, validation) are step 2: no write API is called in
  step 1, and source-scan tests keep it so (`the_read_path_calls_no_write_api`,
  `sends_only_fixed_reads`, explain `method_calls`).
- Through SSH, MongoDB keeps a loopback port (SOCKS5, protected by a per-tunnel secret) open
  for the life of the tunnel; the secret crosses loopback in clear text
  (`src-tauri/CLAUDE.md`, "Loopback listeners").
- Certificates are checked against the Mozilla roots built into the app, not the system
  store: a company CA is given with **CA…** (README, "MongoDB (read only)").
