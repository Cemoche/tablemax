# Contributing to TableMax

[Français](#français) · [English](#english)

Rules for Claude agents: [`CLAUDE.md`](CLAUDE.md) (plus `src/CLAUDE.md` and `src-tauri/CLAUDE.md`).
Design: [`docs/superpowers/specs/2026-10-16-tablemax-design.md`](docs/superpowers/specs/2026-10-16-tablemax-design.md).

---

## Français

### Prérequis (Ubuntu)

- Paquets système Tauri et outils des tests :
  ```bash
  sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev \
    libssl-dev libayatana-appindicator3-dev librsvg2-dev jq openssl openssh-client sqlite3
  ```
  `libfuse2t64` (`libfuse2` avant Ubuntu 24.04) sert aussi à construire l'AppImage
  (`pnpm build:app`) : les outils linuxdeploy épinglés sont eux-mêmes des AppImage. Pour la
  construction seulement ; lancer l'AppImage terminée demande `fuse3` ou `fuse`, pas libfuse2.
- Node 22 (22.22 or newer), pnpm 10 (`npm install -g pnpm@10`; CI uses 10, and the pnpm settings live in `pnpm-workspace.yaml`, which pnpm 11 and later read too), Rust ≥ 1.96 (via [rustup](https://rustup.rs),
  puis `rustup update stable`), Docker avec `docker compose` v2,
  [`gh`](https://github.com/cli/cli#installation), Claude Code (`claude`).
- Contrôle : `node --version; pnpm --version; rustc --version; docker compose version; jq --version; gh --version`.
- Les tests SQL Server sont à la demande (`TABLEMAX_TEST_SQLSERVER=1`) : les demander démarre
  l'image SQL Server de Microsoft, édition Developer, donc accepte ses conditions de licence
  sur votre machine. Voir « Test databases » dans le [README](README.md#test-databases).

### Installation (une fois)

```bash
gh auth login                       # votre propre compte GitHub
gh repo clone Cemoche/tablemax && cd tablemax
pnpm install
claude plugin install superpowers@claude-plugins-official --scope project
pnpm test && pnpm lint && pnpm test:rust   # tout doit être vert
```

Le plugin `superpowers` est activé par `.claude/settings.json` (versionné) mais chacun doit
l'installer une fois. Au premier lancement de `claude` dans le dépôt, acceptez de faire
confiance au dossier : les réglages, hooks et skills du projet s'appliquent alors. Réglages
personnels non versionnés : `CLAUDE.local.md`, `.claude/settings.local.json`.

### Flux de travail

Dans Claude Code, des skills font chaque étape ; les commandes `gh`/`git` équivalentes sont
dans `CLAUDE.md` (section Workflow) pour travailler sans Claude.

1. **`/pick-issue`** (ou `/pick-issue <n>`, `/pick-issue area:frontend`) : choisit une issue
   `status:ready` **sans assigné**, vous l'assigne, passe le label à `status:in-progress`,
   vérifie qu'un coéquipier ne l'a pas prise au même moment (sinon se retire) et poste un court
   commentaire « Taking this — plan: … ».
2. Ouvrir une session dans le worktree de l'issue : `claude --worktree issue-<n>` (ou
   `git fetch origin && git worktree add -b issue-<n>-<slug> .worktrees/issue-<n> origin/main`
   puis `claude` dans ce dossier). Le hook du projet refuse toute édition sur `main`.
3. **`/work-issue <n>`** : relit l'issue et ses commentaires, met la branche au nom
   `issue-<n>-<slug>`, lit le plan ou la spec liés, travaille (Superpowers ou TDD), commente
   l'issue aux étapes clés (plan écrit, tests verts, bloqué) et finit par
   `pnpm test && pnpm lint` (+ `pnpm test:rust` si le backend change).
4. **`/ship`** : relance les vérifications, pousse la branche (Claude demande confirmation),
   ouvre ou met à jour la PR vers `main` avec `Closes #<n>`, passe l'issue en `status:review`
   et y met le lien de la PR. Il ne merge jamais.
5. Un coéquipier relit la PR ; **le propriétaire du dépôt merge**.
6. Après le merge : `git worktree remove .worktrees/issue-<n>` (ou fermer la session
   `claude --worktree`).

Pour un message à l'équipe sur une issue : **`/issue-comment <n> <texte>`**.

Deux worktrees qui lancent `pnpm test:rust` en même temps : voir « Two worktrees side by
side » dans le [README](README.md#two-worktrees-side-by-side).

### Licence

TableMax est publié sous GPL-3.0-or-later (voir [LICENSE](LICENSE)). Toute contribution est
acceptée sous cette même licence.

### Ce qu'on ne fait jamais

- Pousser ou committer sur `main` (tout passe par une PR).
- Prendre une issue déjà assignée, ou pousser sur la branche d'un autre.
- `git push --force`, sur quelque branche que ce soit (refusé par les réglages) : une branche
  déjà poussée se met à jour avec `git merge origin/main`, pas par rebase ; merger une PR
  (c'est le propriétaire qui merge).
- Committer un secret (jeton, mot de passe réel, clé privée).

Côté GitHub : un ruleset sur `main` (modifications seulement par pull request, squash merge
seulement, ni force push ni suppression ; aucune approbation ni check obligatoire), le secret
scanning avec push protection, les alertes Dependabot, le signalement privé de vulnérabilités
([`SECURITY.md`](SECURITY.md)) et l'approbation par un mainteneur de chaque exécution de
workflow d'un contributeur extérieur. Côté Claude Code : un hook qui refuse l'édition et les
commits sur `main`, un hook qui bloque un commit ou un push contenant un secret, des
permissions qui demandent avant `git push` et les écritures GitHub et refusent `--force` et
les pushs sur `main`. La CI signale (les checks ne sont pas obligatoires) : le propriétaire
ne merge qu'une PR verte.

### Secrets

Ce qui est vérifié, avec les mêmes règles à chaque étape (`scripts/check-no-secrets.sh`) :
clés privées (PEM, OpenSSH, PGP, PuTTY), jetons GitHub, Anthropic, OpenAI, AWS, Google,
Slack, Stripe, npm, JWT, URL ou `NOM=valeur` (`DB_PASSWORD=…`) avec un mot de passe qui n'est
pas une valeur de test documentée, chemins de dossier personnel (`/home/<nom>`, `/Users/<nom>`, `C:\Users\<nom>`,
sauf `/home/demo/` et autres noms génériques) et adresses e-mail (sauf `example.com`, `.test`,
no-reply). Dans le contenu des fichiers (binaires compris ; seuls les deux fichiers de lock
sont ignorés), les noms de fichiers, les cibles de liens symboliques et les messages de
commit ; l'adresse de l'auteur d'un commit doit être une adresse no-reply (bloquant dans le
hook, simple avertissement en CI).

Ce que la garde ne voit PAS : le texte des issues, PR et commentaires (seul le secret
scanning de GitHub y cherche les jetons des fournisseurs) ; le contenu d'un fichier listé
ou d'une ligne autorisée ; les fichiers UTF-16 ; une valeur encodée en base64 ou découpée ;
un secret d'une forme qu'aucune règle ne connaît. Les exceptions sont bornées : fichiers
listés seulement sous `src-tauri/tests/fixtures/` ou `tests/`, textes autorisés d'au moins
20 caractères ; une PR qui modifie la garde demande l'accord explicite du propriétaire.

- **Avant un commit ou un push** (agents Claude) : le hook `.claude/hooks/check-secrets.sh`
  vérifie ce qui va être commité (indexé, modifié, non suivi) ou poussé (chaque commit pas
  encore sur le serveur) et bloque en nommant la règle et `fichier:ligne`, jamais la valeur.
  À la main : `bash scripts/check-no-secrets.sh --uncommitted` puis
  `bash scripts/check-no-secrets.sh --commits HEAD --not --remotes`.
- **En CI** (job Hygiene) : l'arbre, puis chaque commit de la PR (ou du push sur `main`)
  avec ces règles et avec [gitleaks](https://github.com/gitleaks/gitleaks) (version et
  SHA-256 épinglés, `.gitleaks.toml`). Une valeur ajoutée puis retirée dans la même PR fait
  échouer la PR : elle reste dans l'historique public.
- **Sur GitHub** : la push protection refuse un push contenant un jeton d'un fournisseur connu.

Ajouter un fichier de test faux par construction (clé générée pour un test, export
chiffré d'une connexion fictive) : d'abord, le générer à l'exécution si possible
(`scripts/test-secrets.sh` → `.test-secrets/`). Sinon, l'ajouter avec sa ligne
`<sha256>  <chemin>` (`sha256sum <chemin>`) et un commentaire qui dit pourquoi il est faux
dans `scripts/check-no-secrets.files`, dans le même commit ; s'il est en texte et que
gitleaks le signale, une entrée dans `.gitleaks.toml` (une règle, le chemin exact, la valeur
exacte). Une seule ligne fausse : `scripts/check-no-secrets.allow`. Toute exception se relit
dans la PR.

Si le hook, la CI ou la push protection refuse : retirer la valeur ; si elle était réelle,
la révoquer et la remplacer tout de suite (elle est compromise). Un commit pas encore poussé
se corrige localement (amend, ou `git reset --soft <dernier commit poussé>` puis un nouveau
commit). Un commit déjà poussé ne se répare pas par un nouveau commit : prévenir le
propriétaire. Ne jamais contourner (pas de bypass de la push protection, pas de chaîne
découpée, pas d'exception pour passer).

### Ajouter une issue

Le plus simple : décrire le problème, le correctif ou la feature à Claude, en français ou en
anglais, en une phrase ou en vrac (« crée une issue : quand je ferme un onglet avec des
modifs en attente, rien ne me prévient »), ou **`/new-issue <description>`**. Claude classe la
demande (bug, tâche, chore, epic), repère les fichiers concernés, cherche les doublons, rédige
l'issue en anglais avec les sections du formulaire, choisit labels et taille, **montre un
aperçu**, puis la crée après ton accord et l'ajoute au board (colonne Triage ou Ready).

À la main : **New issue** sur GitHub (ou `gh issue create --web`) et le formulaire **Task**
(labels `type:task`, `status:ready`) ou **Bug** (`type:bug`, `status:triage`). Pour un plan
entier : `/plan-to-issues docs/superpowers/plans/<plan>.md --dry-run`, puis sans `--dry-run`
(une issue par `### Task N`, les issues existantes sont ignorées).

---

## English

### Prerequisites (Ubuntu)

- Tauri system packages and test tools:
  ```bash
  sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev \
    libssl-dev libayatana-appindicator3-dev librsvg2-dev jq openssl openssh-client sqlite3
  ```
  `libfuse2t64` (`libfuse2` before Ubuntu 24.04) is also needed to build the AppImage
  (`pnpm build:app`): the pinned linuxdeploy tools are AppImages themselves. Building only;
  running the finished AppImage needs `fuse3` or `fuse`, not libfuse2.
- Node 22 (22.22 or newer), pnpm 10 (`npm install -g pnpm@10`; CI uses 10, and the pnpm settings live in `pnpm-workspace.yaml`, which pnpm 11 and later read too), Rust ≥ 1.96 (via [rustup](https://rustup.rs),
  then `rustup update stable`), Docker with `docker compose` v2,
  [`gh`](https://github.com/cli/cli#installation), Claude Code (`claude`).
- Check: `node --version; pnpm --version; rustc --version; docker compose version; jq --version; gh --version`.
- The SQL Server tests are opt-in (`TABLEMAX_TEST_SQLSERVER=1`): opting in starts Microsoft's
  SQL Server image, Developer edition, which means accepting its licence terms on your
  machine. See "Test databases" in the [README](README.md#test-databases).

### Setup (once)

```bash
gh auth login                       # your own GitHub account
gh repo clone Cemoche/tablemax && cd tablemax
pnpm install
claude plugin install superpowers@claude-plugins-official --scope project
pnpm test && pnpm lint && pnpm test:rust   # all green
```

The `superpowers` plugin is enabled by the tracked `.claude/settings.json`, but each developer
installs it once. The first time you run `claude` in the repo, trust the folder: the project
settings, hooks and skills then apply. Personal, untracked settings: `CLAUDE.local.md`,
`.claude/settings.local.json`.

### Workflow

In Claude Code, skills do each step; the matching `gh`/`git` commands are in `CLAUDE.md`
(Workflow section) for working without Claude.

1. **`/pick-issue`** (or `/pick-issue <n>`, `/pick-issue area:frontend`): picks a
   `status:ready` issue **with no assignee**, assigns it to you, sets `status:in-progress`,
   checks no teammate took it at the same moment (backs off if so) and posts a short
   "Taking this — plan: …" comment.
2. Open a session in the issue's worktree: `claude --worktree issue-<n>` (or
   `git fetch origin && git worktree add -b issue-<n>-<slug> .worktrees/issue-<n> origin/main`
   then `claude` in that folder). The project hook refuses edits on `main`.
3. **`/work-issue <n>`**: reads the issue and its comments, names the branch
   `issue-<n>-<slug>`, reads the linked plan or spec, does the work (Superpowers or TDD),
   comments on the issue at milestones (plan written, tests green, blocked) and ends with
   `pnpm test && pnpm lint` (+ `pnpm test:rust` when the backend changes).
4. **`/ship`**: re-runs the checks, pushes the branch (Claude asks first), opens or updates
   the PR to `main` with `Closes #<n>`, sets the issue to `status:review` and links the PR on
   it. It never merges.
5. A teammate reviews the PR; **the repository owner merges**.
6. After the merge: `git worktree remove .worktrees/issue-<n>` (or close the
   `claude --worktree` session).

To tell the team something on an issue: **`/issue-comment <n> <text>`**.

Two worktrees running `pnpm test:rust` at the same time: see "Two worktrees side by side"
in the [README](README.md#two-worktrees-side-by-side).

### License

TableMax is released under GPL-3.0-or-later (see [LICENSE](LICENSE)). Contributions are
accepted under the same license.

### Never

- Push or commit to `main` (everything goes through a PR).
- Take an issue that already has an assignee, or push to someone else's branch.
- `git push --force` any branch (denied by the settings): update a pushed branch with
  `git merge origin/main`, not a rebase; merge a PR (the owner merges).
- Commit a secret (token, real password, private key).

On GitHub: a ruleset on `main` (changes only through a pull request, squash merge only, no
force push, no deletion; no required approval and no required check), secret scanning with
push protection, Dependabot alerts, private vulnerability reporting ([`SECURITY.md`](SECURITY.md))
and a maintainer's approval of every workflow run of an outside contributor. In Claude Code:
a hook refusing edits and commits on `main`, a hook blocking a commit or push that holds a
secret, permissions that ask before `git push` and GitHub writes and deny `--force` and
pushes to `main`. CI reports (its checks are not required): the owner merges green PRs only.

### Secrets

What is checked, with the same rules at every step (`scripts/check-no-secrets.sh`): private
keys (PEM, OpenSSH, PGP, PuTTY), GitHub, Anthropic, OpenAI, AWS, Google, Slack, Stripe and npm
tokens, JWTs, URLs or `NAME=value` (`DB_PASSWORD=…`) with a password that is not a documented
test value, home directory paths
(`/home/<name>`, `/Users/<name>`, `C:\Users\<name>`, except `/home/demo/` and other generic
names) and mail addresses (except `example.com`, `.test`, no-reply). In file contents (binary
files too; only the two lock files are skipped), file names, symbolic link targets and commit
messages; a commit's author mail must be a no-reply address (blocking in the hook, a warning
in CI).

What the guard does NOT see: issue, PR and comment text (only GitHub's secret scanning looks
there, for provider tokens); the content of a listed file or of an allowed line; UTF-16
files; a base64-encoded or split value; a secret in a shape no rule knows. Exceptions are
bounded: listed files only under `src-tauri/tests/fixtures/` or `tests/`, allowed texts of at
least 20 characters; a PR that changes the guard needs the owner's explicit OK.

- **Before a commit or push** (Claude agents): the `.claude/hooks/check-secrets.sh` hook checks
  what is about to be committed (staged, modified, untracked) or pushed (every commit not on
  the server yet) and blocks, naming the rule and `file:line`, never the value. By hand:
  `bash scripts/check-no-secrets.sh --uncommitted`, then
  `bash scripts/check-no-secrets.sh --commits HEAD --not --remotes`.
- **In CI** (Hygiene job): the tree, then every commit of the PR (or of the push to `main`)
  with these rules and with [gitleaks](https://github.com/gitleaks/gitleaks) (version and
  SHA-256 pinned, `.gitleaks.toml`). A value added then removed in the same PR fails the PR:
  it stays in the public history.
- **On GitHub**: push protection refuses a push holding a known provider's token.

Adding a test file that is fake by construction (a key generated for a test, an encrypted
export of a made-up connection): first, generate it at run time if you can
(`scripts/test-secrets.sh` → `.test-secrets/`). Otherwise add it with its `<sha256>  <path>`
line (`sha256sum <path>`) and a comment saying why it is fake in
`scripts/check-no-secrets.files`, in the same commit; if it is text and gitleaks flags it,
an entry in `.gitleaks.toml` (one rule, the exact path, the exact value). A single fake line:
`scripts/check-no-secrets.allow`. Every exception is reviewed in the PR.

When the hook, CI or push protection refuses: remove the value; if it was real, revoke and
replace it at once (it is compromised). A commit not pushed yet can be fixed locally (amend,
or `git reset --soft <last pushed commit>` and commit again). A commit already pushed is not
fixed by a new commit: tell the owner. Never work around it (no push protection bypass, no
split string, no exception just to get through).

### Adding an issue

The easiest way: describe the problem, the fix or the feature to Claude, in French or
English, in one sentence or loosely ("file an issue: closing a tab with pending edits gives
no warning"), or run **`/new-issue <description>`**. Claude classifies it (bug, task, chore,
epic), finds the files involved, checks for duplicates, writes the issue in English with the
form's sections, picks labels and size, **shows a preview**, then creates it once you agree
and adds it to the board (Triage or Ready).

By hand: **New issue** on GitHub (or `gh issue create --web`) and the **Task** form (labels
`type:task`, `status:ready`) or the **Bug** form (`type:bug`, `status:triage`). For a whole
plan: `/plan-to-issues docs/superpowers/plans/<plan>.md --dry-run`, then without `--dry-run`
(one issue per `### Task N`; existing issues are skipped).
