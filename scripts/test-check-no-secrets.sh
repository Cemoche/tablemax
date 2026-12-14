#!/usr/bin/env bash
# Tests for scripts/check-no-secrets.sh, in throwaway git repositories (no network).
# Usage: bash scripts/test-check-no-secrets.sh
#
# Every secret-shaped sample below is assembled at run time from harmless pieces: this file
# itself must hold nothing that a secret scanner (ours, gitleaks, GitHub push protection)
# would take for a real token, key, personal path or address.
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHECK="$ROOT/scripts/check-no-secrets.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failures=0

ok() { echo "ok   - $1"; }
fail() { echo "FAIL - $1"; failures=$((failures + 1)); }

# Harmless building blocks.
rep() { local s; s="$(printf "%${2}s" "")"; printf '%s' "${s// /$1}"; }       # rep X 3 → XXX
MIX='aB3dE5gH7jK9mN1pQ2rS4tU6vW8xY0zA1bC2dE3fG4hJ5kL6mN7pQ8rS9tU0vW1xY2zA3bC4dE5fG6hJ7kL8'
mix() { printf '%s' "${MIX:0:$1}"; }                                            # mixed case + digits
UP='Q7W2E9R4T6Y1U3I8O5PZ0X2C7V4B9N6M1L3K8J5H0G2F7D4S9A6'
up() { printf '%s' "${UP:0:$1}"; }                                              # upper case + digits
D5='-----'
BEGIN="${D5}BEGIN"
PK='PRIVATE'" KEY"
NAME='al''ice'          # a made-up person
CORP='acme-corp''.io'   # a made-up company
SL='\'                  # one backslash

# new_repo <dir>: an empty repository with this branch's check script.
new_repo() {
  rm -rf "$1"
  git init -q -b main "$1"
  git -C "$1" config user.email test@example.com
  git -C "$1" config user.name test
  mkdir -p "$1/scripts"
  cp "$CHECK" "$1/scripts/check-no-secrets.sh"
  git -C "$1" add scripts/check-no-secrets.sh
  git -C "$1" commit -q -m init
}

# run_check <repo> [args…] → $code, $out, $err (stdout and stderr of the check)
run_check() {
  local repo="$1"; shift
  (cd "$repo" && bash scripts/check-no-secrets.sh "$@") >"$TMP/out" 2>"$TMP/err"
  code=$?
  out="$(cat "$TMP/out")"
  err="$(cat "$TMP/err")"
}

# put <repo> <path> <content…>: write the file (one line per argument) and stage it.
put() {
  local repo="$1" path="$2"; shift 2
  mkdir -p "$(dirname "$repo/$path")"
  printf '%s\n' "$@" >"$repo/$path"
  git -C "$repo" add -- "$path"
}

# ---------------------------------------------------------------- rules (tree mode)

R="$TMP/rules"
new_repo "$R"
# expect_hit <file> <rule> <value>: the file must be reported for the rule, value not shown.
hits=()
expect_hit() { put "$R" "hit/$1" "x = \"$3\";"; hits+=("$1|$2|$3"); }
misses=()
expect_miss() { put "$R" "miss/$1" "x = \"$2\";"; misses+=("$1|$2"); }

expect_hit pem-plain.txt private-key "$BEGIN $PK$D5"
expect_hit pem-rsa.txt private-key "$BEGIN RSA $PK$D5"
expect_hit pem-ec.txt private-key "$BEGIN EC $PK$D5"
expect_hit pem-dsa.txt private-key "$BEGIN DSA $PK$D5"
expect_hit pem-openssh.txt private-key "$BEGIN OPENSSH $PK$D5"
expect_hit pem-encrypted.txt private-key "$BEGIN ENCRYPTED $PK$D5"
expect_hit pem-pgp.txt private-key "$BEGIN PGP $PK BLOCK$D5"
expect_hit putty.txt private-key "PuTTY-User-Key-File-""3: ssh-ed25519"
for p in p o u s r; do expect_hit "github-gh$p.txt" github-token "gh${p}_$(mix 36)"; done
expect_hit github-pat.txt github-token "github_""pat_$(mix 22)_$(mix 59)"
expect_hit anthropic.txt anthropic-key "sk-""ant-api03-$(mix 60)"
expect_hit openai-project.txt openai-key "sk-""proj-$(mix 60)"
expect_hit openai-legacy.txt openai-key "sk-$(mix 20)T3Blbk""FJ$(mix 20)"
expect_hit sk-long.txt sk-key "sk-$(mix 48)"
expect_hit aws-akia.txt aws-access-key "AK""IA$(up 16)"
expect_hit aws-asia.txt aws-access-key "AS""IA$(up 16)"
expect_hit aws-secret-lower.txt aws-secret-key "aws_secret_""access_key = $(mix 40)"
expect_hit aws-secret-upper.txt aws-secret-key "AWS_SECRET_""ACCESS_KEY=$(mix 40)"
expect_hit google.txt google-api-key "AI""za$(mix 35)"
for p in b a p r s; do expect_hit "slack-$p.txt" slack-token "xo""x$p-$(rep 7 12)-$(mix 24)"; done
expect_hit stripe-sk.txt stripe-key "sk_""live_$(mix 24)"
expect_hit stripe-rk.txt stripe-key "rk_""live_$(mix 24)"
expect_hit jwt.txt jwt "ey""J$(mix 20).ey""J$(mix 30).$(mix 43)"
expect_hit npm.txt npm-token "np""m_$(mix 36)"
expect_hit url-real.txt credential-url "postgres://app:$(mix 14)@db.example.com/shop"
expect_hit url-encoded.txt credential-url "mysql://app:p%40$(mix 10)@127.0.0.1/x"
expect_hit url-no-user.txt credential-url "redis://:$(mix 12)@cache.example.com"
# Real-looking passwords that only resemble the exceptions (each built from pieces).
PW1='Pa$$''w0rdProd2026'; PW2='Summer''fake2026'; PW3='Winter''s3cret77x'; PW4='Xk82@''hdPq9Lm'
PW5='Pr0d*K3y''{2026}x'
for i in 1 2 3 4 5; do v="PW$i"; expect_hit "url-close-$i.txt" credential-url "mysql://root:${!v}@db.example.com/x"; done
expect_hit named-env.txt named-secret "DB_PASSWORD=$(mix 16)"
expect_hit named-yaml.txt named-secret "GITHUB_TOKEN: \"$(mix 20)\""
expect_hit named-export.txt named-secret "export API_KEY='$(mix 24)'"
expect_hit home-linux.txt home-path "/home/$NAME/projects/x"
expect_hit home-file-url.txt home-path "file:///home/$NAME/notes.txt"
expect_hit home-macos.txt home-path "/Users/$NAME/Library"
expect_hit home-windows.txt home-path "C:${SL}Users${SL}${NAME}${SL}AppData"
expect_hit home-windows-escaped.txt home-path "C:${SL}${SL}Users${SL}${SL}${NAME}${SL}${SL}x"
for host in "gmail.com" "outlook.fr" "hotmail.com" "yahoo.fr" "proton.me" "icloud.com" "$CORP"; do
  expect_hit "mail-${host%%.*}.txt" personal-email "$NAME.martin@$host"
done
expect_hit mail-mailto.txt personal-email "<a href=\"mailto:$NAME@$CORP\">"

expect_miss certificate.txt "$BEGIN CERTIFICATE$D5"
expect_miss public-key.txt "$BEGIN PUBLIC KEY$D5"
expect_miss kebab.txt "desk-$(mix 40)"
expect_miss aws-mention.txt "set aws_secret_""access_key in ~/.aws/credentials"
expect_miss aws-in-word.txt "X$(rep A 4)IA$(up 16)"
for pw in tablemax tunnel-pass fixture-pass Tablemax-test-1 demo-pass secret s3cret password \
  typed-s3cret s3cretPW pw-fake 's3%63ret' '${PASSWORD}' '{FAKE_PASSWORD}' '$DB_PASSWORD' '<password>' \
  '***' '...' pw x; do
  expect_miss "url-fake-$(printf '%s' "$pw" | tr -c 'A-Za-z0-9-' '_').txt" "postgres://app:$pw@db.example.com/shop"
done
expect_miss named-compose.txt "POSTGRES_PASSWORD: tablemax"
expect_miss named-sqlserver.txt "MSSQL_SA_PASSWORD: \"Tablemax-test-1\""
expect_miss named-type.txt "PASSWORD_MODES: PasswordMode[] = [];"
expect_miss named-placeholder.txt "API_TOKEN=\${API_TOKEN} SECRET=short"
expect_miss url-no-password.txt "ssh://deploy@bastion.example.test:22"
expect_miss url-port.txt "redis://cache:6379?ssh=me@bastion.example.test"
for user in demo u me runner; do expect_miss "home-$user.txt" "/home/$user/.ssh/id_ed25519"; done
expect_miss home-in-url.txt "https://example.com/home/$NAME"
expect_miss home-shared.txt "/Users/Shared/x"
expect_miss home-placeholder.txt "/home/<user>/x and C:${SL}Users${SL}%USERNAME%${SL}x"
expect_miss mail-example.txt "$NAME@example.com, $NAME@mail.example.org, $NAME@h.example, ops@db.test"
expect_miss mail-noreply.txt "123+$NAME@users.noreply.github.com and noreply@$CORP"
expect_miss mail-not-mail.txt "git@github.com:o/r.git icons/128x128@2x.png u@db.internal"
expect_miss mail-in-url.txt "https://u:p@h.com/v1 and ssh://deploy@bastion.$CORP:22"
# A file NAME and a symbolic link target are checked too.
put "$R" "names/AK""IA$(up 16).txt" "nothing here"
ln -s "/home/$NAME/notes" "$R/names/link"
git -C "$R" add names/link
git -C "$R" commit -q -m samples

for mode in PCRE ERE; do
  if [[ $mode == ERE ]]; then export CHECK_NO_SECRETS_NO_PCRE=1; fi
  run_check "$R"
  [[ $code -eq 1 ]] && ok "rules ($mode): exit 1 when something is found" || fail "rules ($mode): exit code $code"
  missing=()
  leaked=()
  for h in "${hits[@]}"; do
    IFS='|' read -r file id value <<<"$h"
    [[ $err == *"hit/$file:1  $id"* ]] || missing+=("$file ($id)")
    [[ $err != *"$value"* ]] || leaked+=("$file")
  done
  [[ ${#missing[@]} -eq 0 ]] && ok "rules ($mode): every sample is reported with its rule (${#hits[@]} samples)" \
    || fail "rules ($mode): not reported: ${missing[*]}"
  [[ ${#leaked[@]} -eq 0 ]] && ok "rules ($mode): no matched value is printed" || fail "rules ($mode): values printed for ${leaked[*]}"
  extra=()
  for m in "${misses[@]}"; do
    file="${m%%|*}"
    [[ $err != *"miss/$file:"* ]] || extra+=("$file")
  done
  [[ $err == *"names/<name not shown> (file name)  aws-access-key"* && $err == *"names/link (link target):1  home-path"* ]] \
    && ok "rules ($mode): file names and symbolic link targets are checked" || fail "rules ($mode): names/links (err=$err)"
  [[ ${#extra[@]} -eq 0 ]] && ok "rules ($mode): certificates, public keys, fake passwords and placeholders pass (${#misses[@]} samples)" \
    || fail "rules ($mode): wrongly reported: ${extra[*]}"
  unset CHECK_NO_SECRETS_NO_PCRE
done

# ---------------------------------------------------------------- exceptions (tree mode)

E="$TMP/exceptions"
new_repo "$E"
FAKE_BLOCK="$BEGIN OPENSSH $PK$D5"
put "$E" src/tls.rs "let bad = \"$FAKE_BLOCK\\nTOPSECRET\\n\";"
run_check "$E"
[[ $code -eq 1 && $err == *"src/tls.rs:1  private-key"* ]] && ok "allow: an unlisted fake line is reported" \
  || fail "allow: unlisted line (code=$code err=$err)"
printf '# why\nsrc/tls.rs\t%s\n' "\"$FAKE_BLOCK\\nTOPSECRET" >"$E/scripts/check-no-secrets.allow"
git -C "$E" add scripts/check-no-secrets.allow
run_check "$E"
[[ $code -eq 0 ]] && ok "allow: a line listed in check-no-secrets.allow (path + exact text) passes" \
  || fail "allow: listed line (code=$code err=$err)"
git -C "$E" commit -q -m allow

printf '# too broad\nsrc/tls.rs\t"\n' >>"$E/scripts/check-no-secrets.allow"
run_check "$E"
[[ $code -eq 2 && $err == *"shorter than 20 characters"* ]] && ok "allow: an allowed text under 20 characters is refused (exit 2)" \
  || fail "allow: short text (code=$code err=$err)"
git -C "$E" checkout -q -- scripts/check-no-secrets.allow

# A private key dropped under tests/fixtures/ fails (no directory is skipped any more).
put "$E" src-tauri/tests/fixtures/ssh-keys/id_test "$FAKE_BLOCK" "$(mix 70)" "$BEGIN"
run_check "$E"
[[ $code -eq 1 && $err == *"src-tauri/tests/fixtures/ssh-keys/id_test:1  private-key"* ]] \
  && ok "files: an unlisted key under tests/fixtures/ fails" || fail "files: unlisted fixture key (code=$code err=$err)"

sum="$(sha256sum "$E/src-tauri/tests/fixtures/ssh-keys/id_test" | cut -d' ' -f1)"
printf '# fake key, generated for the tests\n%s  %s\n' "$sum" src-tauri/tests/fixtures/ssh-keys/id_test \
  >"$E/scripts/check-no-secrets.files"
git -C "$E" add scripts/check-no-secrets.files
run_check "$E"
[[ $code -eq 0 ]] && ok "files: a fixture listed with its SHA-256 passes" || fail "files: listed fixture (code=$code err=$err)"
git -C "$E" commit -q -m "fake key fixture"

printf '%s\n' "$(mix 10)" >>"$E/src-tauri/tests/fixtures/ssh-keys/id_test"
run_check "$E"
[[ $code -eq 1 && $err == *"Listed fixture changed: re-verify it is still fake and update its hash"* \
   && $err == *"src-tauri/tests/fixtures/ssh-keys/id_test"* ]] \
  && ok "files: a listed fixture whose bytes changed fails" || fail "files: changed fixture (code=$code err=$err)"
git -C "$E" checkout -q -- src-tauri/tests/fixtures/ssh-keys/id_test

printf '%s  %s\n' "$sum" src/leak.ts >>"$E/scripts/check-no-secrets.files"
run_check "$E"
[[ $code -eq 2 && $err == *"lists src/leak.ts: only files under src-tauri/tests/fixtures/ or tests/"* ]] \
  && ok "files: a listed path outside the fixture folders is refused (exit 2)" || fail "files: outside path (code=$code err=$err)"
git -C "$E" checkout -q -- scripts/check-no-secrets.files

printf '%s  %s\n' "$sum" src-tauri/tests/fixtures/gone.bin >>"$E/scripts/check-no-secrets.files"
run_check "$E"
[[ $code -eq 1 && $err == *"gone.bin (listed but not tracked"* ]] && ok "files: a listed file that is not tracked fails" \
  || fail "files: stale entry (code=$code err=$err)"
git -C "$E" checkout -q -- scripts/check-no-secrets.files

printf 'PK\003\004\000\001\002%s\n\000\377' "$BEGIN RSA $PK$D5" >"$E/blob.bin"
git -C "$E" add blob.bin
run_check "$E"
[[ $code -eq 1 && $err == *"blob.bin:1  private-key"* ]] && ok "binary: a key inside a binary file is found" \
  || fail "binary file (code=$code err=$err)"
git -C "$E" rm -q --cached blob.bin && rm "$E/blob.bin"

put "$E" pnpm-lock.yaml "integrity: AI""za$(mix 35)"
run_check "$E"
[[ $code -eq 0 ]] && ok "lock files are not scanned (random integrity hashes)" || fail "lock file (code=$code err=$err)"
git -C "$E" rm -q --cached pnpm-lock.yaml && rm "$E/pnpm-lock.yaml"

# ---------------------------------------------------------------- --uncommitted

git -C "$E" config user.email "$NAME@$CORP"
run_check "$E" --uncommitted
[[ $code -eq 1 && $err == *"commit author: the mail is not a no-reply"*"identity"* && $err != *"$CORP"* ]] \
  && ok "uncommitted: a personal commit identity is refused, without printing it" || fail "uncommitted: identity (code=$code err=$err)"
git -C "$E" config user.email test@example.com

printf 'fix: x\nsee /home/%s/y\n' "$NAME" >"$TMP/msg"
(cd "$E" && bash scripts/check-no-secrets.sh --text "commit message" <"$TMP/msg") >/dev/null 2>"$TMP/err"; code=$?
[[ $code -eq 1 && "$(cat "$TMP/err")" == *"commit message:2  home-path"* ]] && ok "text: a commit message is checked line by line" \
  || fail "text: message (code=$code err=$(cat "$TMP/err"))"

run_check "$E" --uncommitted
[[ $code -eq 0 ]] && ok "uncommitted: nothing pending passes" || fail "uncommitted: clean (code=$code err=$err)"

put "$E" src/staged.ts "const t = \"gh""p_$(mix 36)\";"
run_check "$E" --uncommitted
[[ $code -eq 1 && $err == *"src/staged.ts:1 (staged)  github-token"* ]] && ok "uncommitted: staged content is scanned" \
  || fail "uncommitted: staged (code=$code err=$err)"
git -C "$E" rm -q --cached src/staged.ts

# Not staged yet: `git add x && git commit` in one command is checked before `git add` runs.
run_check "$E" --uncommitted
[[ $code -eq 1 && $err == *"src/staged.ts:1 (untracked)  github-token"* ]] \
  && ok "uncommitted: an untracked file is scanned (git add && git commit)" || fail "uncommitted: untracked (code=$code err=$err)"
echo "src/staged.ts" >"$E/.gitignore"
run_check "$E" --uncommitted
[[ $code -eq 0 ]] && ok "uncommitted: an ignored file is not scanned" || fail "uncommitted: ignored (code=$code err=$err)"
rm "$E/.gitignore" "$E/src/staged.ts"

echo "/home/$NAME/x" >>"$E/src/tls.rs"
run_check "$E" --uncommitted
[[ $code -eq 1 && $err == *"src/tls.rs:2 (not staged)  home-path"* ]] \
  && ok "uncommitted: an unstaged change of a tracked file is scanned" || fail "uncommitted: unstaged (code=$code err=$err)"
git -C "$E" checkout -q -- src/tls.rs

printf '%s\n' "$(mix 10)" >>"$E/src-tauri/tests/fixtures/ssh-keys/id_test"
git -C "$E" add src-tauri/tests/fixtures/ssh-keys/id_test
run_check "$E" --uncommitted
[[ $code -eq 1 && $err == *"src-tauri/tests/fixtures/ssh-keys/id_test (staged)"* && $err == *"Listed fixture changed"* ]] \
  && ok "uncommitted: a staged change of a listed fixture fails" || fail "uncommitted: listed fixture (code=$code err=$err)"
git -C "$E" reset -q -- src-tauri/tests/fixtures/ssh-keys/id_test
git -C "$E" checkout -q -- src-tauri/tests/fixtures/ssh-keys/id_test

# ---------------------------------------------------------------- --commits

base="$(git -C "$E" rev-parse HEAD)"
put "$E" src/config.ts "export const key = \"AK""IA$(up 16)\";"
git -C "$E" commit -q -m "add a key"
added="$(git -C "$E" rev-parse --short=10 HEAD)"
put "$E" src/config.ts "export const key = process.env.KEY;"
git -C "$E" commit -q -m "remove the key"
run_check "$E"
[[ $code -eq 0 ]] && ok "commits: the final tree is clean (tree mode does not see history)" \
  || fail "commits: tree after removal (code=$code err=$err)"
run_check "$E" --commits "$base..HEAD"
[[ $code -eq 1 && $err == *"src/config.ts:1 (commit $added)  aws-access-key"* ]] \
  && ok "commits: a key added then removed inside the range is found, with its commit" \
  || fail "commits: history (code=$code err=$err)"

base="$(git -C "$E" rev-parse HEAD)"
F=src-tauri/tests/fixtures/ssh-keys/id_test
printf '%s\n' "$(mix 12)" >>"$E/$F"
sum="$(sha256sum "$E/$F" | cut -d' ' -f1)"
printf '# fake key, generated for the tests\n%s  %s\n' "$sum" "$F" >"$E/scripts/check-no-secrets.files"
git -C "$E" add "$F" scripts/check-no-secrets.files
git -C "$E" commit -q -m "fixture and its hash together"
run_check "$E" --commits "$base..HEAD"
[[ $code -eq 0 ]] && ok "commits: a fixture changed with its hash in the same commit passes" \
  || fail "commits: fixture + hash (code=$code err=$err)"

base="$(git -C "$E" rev-parse HEAD)"
printf '%s\n' "$(mix 14)" >>"$E/$F"
git -C "$E" add "$F"
git -C "$E" commit -q -m "fixture changed, hash forgotten"
changed_at="$(git -C "$E" rev-parse --short=10 HEAD)"
git -C "$E" checkout -q HEAD~1 -- "$F"
git -C "$E" commit -q -m "fixture back"
run_check "$E" --commits "$base..HEAD"
[[ $code -eq 1 && $err == *"$F (commit $changed_at)"* ]] \
  && ok "commits: an intermediate fixture version with no listed hash fails" || fail "commits: fixture history (code=$code err=$err)"

base="$(git -C "$E" rev-parse HEAD)"
git -C "$E" commit -q --allow-empty -m "fix: token gh""p_$(mix 36) in the message"
msg_at="$(git -C "$E" rev-parse --short=10 HEAD)"
run_check "$E" --commits "$base..HEAD"
[[ $code -eq 1 && $err == *"message of commit $msg_at:1  github-token"* ]] && ok "commits: commit messages are checked" \
  || fail "commits: message (code=$code err=$err)"

base="$(git -C "$E" rev-parse HEAD)"
git -C "$E" -c user.email="$NAME@$CORP" commit -q --allow-empty -m "chore: personal identity"
GITHUB_ACTIONS=false run_check "$E" --commits "$base..HEAD"
[[ $code -eq 0 && $err == *"author: the mail is not a no-reply"* && $err != *"$CORP"* ]] \
  && ok "commits: a personal identity is a warning by default (CI)" || fail "commits: identity warn (code=$code err=$err)"
GITHUB_ACTIONS=true run_check "$E" --commits "$base..HEAD"
[[ $code -eq 0 && $out == *"::warning title=Commit identity::"* ]] && ok "commits: on GitHub Actions the warning is an annotation" \
  || fail "commits: identity annotation (code=$code out=$out)"
run_check "$E" --commits --identity=block "$base..HEAD"
[[ $code -eq 1 && $err == *"author: the mail is not a no-reply"*"identity"* ]] \
  && ok "commits: --identity=block refuses it (push hook)" || fail "commits: identity block (code=$code err=$err)"

run_check "$E" --commits
[[ $code -eq 2 ]] && ok "usage: --commits without a range exits 2" || fail "usage: --commits (code=$code)"
run_check "$E" --bogus
[[ $code -eq 2 ]] && ok "usage: an unknown option exits 2" || fail "usage: unknown option (code=$code)"

echo
if [[ $failures -gt 0 ]]; then
  echo "$failures secret check test(s) failed"
  exit 1
fi
echo "all secret check tests passed"
