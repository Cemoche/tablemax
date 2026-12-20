# Release notes

One file per release, `docs/release-notes/<version>.md` (`0.2.0-beta.1.md`, no `v`), written
by hand in the version PR (README "Cutting a release", `/release`). The Release workflow
publishes it as the "What's new" part of the GitHub Release, after the install and checksum
text (`scripts/release-notes.sh body <version>` prints the whole body). A tag whose version
has no notes file, or an empty one, fails the workflow in its first minute, before anything
is built or published (`scripts/release-notes.sh check`).

## What goes in

- Plain Markdown, in English, for users: what they can now do, what was fixed, what is
  safer, and the known limits. Not commit titles, PR numbers or internal work (CI, tests,
  refactors, plans, agent tooling).
- Sections: `## What's new`, `## Fixed`, `## Security`, and for a pre-release
  `## Known limits of this beta`. Skip a section that would be empty. No `## Install`: the
  workflow writes it.
- Every line is true of the **default build** of that version: what someone who installs the
  package sees without setting anything (no `TABLEMAX_EXPERIMENTAL`, no developer setting).
  Check each item against `git log <last tag>..<commit to tag>` and the code.

## The rule: announce what the default build shows

A feature is announced in the release whose default build **first shows** it. While it is
switched off (an experimental flag, a capability that is `false` for every engine, a hidden
entry point), it is not announced, not even as "coming soon", however much of it is merged.
When it is switched on, the version PR of the next release announces it and removes it from
the list below.

## Do not announce (hidden in the default build, as of 0.2.0-beta.1)

- Redis and SQL Server connections (experimental engines). MongoDB (read only) is in the
  default build since #76. ClickHouse (step 1) is in it since #367: the version PR of the next
  release announces it (read the limits in the README's ClickHouse section first).
- The ClickHouse parts that are not wired: writing from the grid, import, exporting a SQL tab's
  result, the process list, structure editing.
- ER diagrams.
- Metrics boards.
- The process list.
- Users and privileges.
- Structure editing (the Structure view is read-only).
- Multiple windows.

Keep this list up to date: a PR that switches one of these on in the default build removes
its line, and a PR that merges a new hidden feature adds one.
