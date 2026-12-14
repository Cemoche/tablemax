#!/usr/bin/env bash
# Fail if content committed (or about to be) holds something that looks like a secret or the
# owner's personal data. Prints `path:line  rule` only, never the matched value.
#
# Rules (POSIX extended regexes, see RULES below): PEM and PuTTY private keys; GitHub,
# Anthropic, OpenAI-style `sk-`, AWS, Google, Slack, Stripe and npm tokens; JWTs; an AWS
# secret access key assignment; a URL with a password that is not a documented test value; a
# home directory other than a placeholder (/home/demo, /home/u…); a mail address that is not
# a reserved example, a no-reply address or a documented fake. A certificate is not a secret.
#
# Exceptions, both reviewed in pull requests (and bounded: the check exits 2 on a listed
# file outside src-tauri/tests/fixtures/ or tests/, or an allowed text under 20 characters):
#   scripts/check-no-secrets.allow  single known fake lines: <path><TAB><exact text on the line>
#   scripts/check-no-secrets.files  whole files that are fake by construction (encrypted
#                                   exports of fake connections, generated test keys…), pinned
#                                   by SHA-256: `<sha256>  <path>`. A listed file is not
#                                   scanned, but if its bytes change the check fails until
#                                   someone re-verifies it and updates the hash.
# Only the two lock files are never scanned (integrity hashes are random base64).
#
# Usage (from anywhere inside the repository):
#   bash scripts/check-no-secrets.sh                 tracked files of the working tree (CI)
#   bash scripts/check-no-secrets.sh --uncommitted   what the next commit can record: staged
#                                                    content, unstaged changes of tracked files
#                                                    and untracked files that are not ignored
#   bash scripts/check-no-secrets.sh --commits [--identity=block] <rev-list arguments…>
#       every commit of the range: its message, its file names and each file as that commit
#       left it, so a secret added then removed inside a branch is still found (e.g.
#       `origin/main..HEAD`, `HEAD --not --remotes`). A listed file passes when its hash is
#       listed in that commit's scripts/check-no-secrets.files or in the working tree's. An
#       author or committer mail that is not a no-reply or reserved address is a warning
#       (`::warning` on GitHub Actions), or a finding with --identity=block.
#   bash scripts/check-no-secrets.sh --text <label>  the lines of stdin (a commit message)
# --uncommitted also checks the identity the next commit will record (`git var`).
# File names and symbolic link targets are checked like content.
# Exit: 0 clean, 1 findings, 2 usage or git error.
set -euo pipefail
export LC_ALL=C

die() { echo "check-no-secrets: $*" >&2; exit 2; }

top="$(git rev-parse --show-toplevel 2>/dev/null)" || die "not inside a git repository"
cd "$top"

ALLOW_LINES="scripts/check-no-secrets.allow"
ALLOW_FILES="scripts/check-no-secrets.files"

# ---------------------------------------------------------------- rules
# rule <id> <regex> [<prefilter>]: POSIX extended regexes. The regex decides (bash `=~` on
# each candidate line); git grep only looks for the prefilter, a cheaper superset that
# starts with a literal (default: the regex itself). Both must also be valid PCRE: git grep
# uses -P when git has it (20 times faster here), -E otherwise.
rule_ids=()
rule_res=()
rule_pre=()
rule() { rule_ids+=("$1"); rule_res+=("$2"); rule_pre+=("${3:-$2}"); }

rule private-key '-----BEGIN [A-Z0-9 ]*PRIVATE KEY'
rule private-key 'PuTTY-User-Key-File-[0-9]+:'
rule github-token 'gh[pousr]_[A-Za-z0-9]{36}'
rule github-token 'github_pat_[A-Za-z0-9_]{22,}'
rule anthropic-key 'sk-ant-[A-Za-z0-9_-]{20,}'
rule openai-key 'sk-[A-Za-z0-9_-]*T3BlbkFJ'
rule openai-key 'sk-(proj|svcacct|admin)-[A-Za-z0-9_-]{40,}'
rule sk-key '(^|[^A-Za-z0-9_-])sk-[A-Za-z0-9]{32,}' 'sk-[A-Za-z0-9]{32,}'
rule aws-access-key '(^|[^A-Za-z0-9])(AKIA|ASIA)[0-9A-Z]{16}([^A-Za-z0-9]|$)' '(AKIA|ASIA)[0-9A-Z]{16}'
rule aws-secret-key '(aws_secret_access_key|AWS_SECRET_ACCESS_KEY)[]["'"'"'[:space:]]*[:=][]["'"'"'[:space:]]*[A-Za-z0-9/+]{40}'
rule google-api-key 'AIza[0-9A-Za-z_-]{35}'
rule slack-token 'xox[baprs]-[0-9A-Za-z-]{10,}'
rule stripe-key '(sk|rk)_live_[0-9A-Za-z]{10,}'
rule jwt 'eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}'
rule npm-token 'npm_[A-Za-z0-9]{36}'
# scheme://user:password@ — the password is checked by fake_password below.
rule credential-url '[A-Za-z][A-Za-z0-9+.-]*://[^]/[:space:]:@"'"'"'`<>?#[]*:[^]/[:space:]"'"'"'`<>?#[]+@' \
  '://[^]/[:space:]:@"'"'"'`<>?#[]*:[^]/[:space:]"'"'"'`<>?#[]+@'
# NAME=value / NAME: value with an upper-case secret-like name; the value (8+ characters,
# ending at a quote, a space or the end of the line) is checked by fake_password below.
rule named-secret '[A-Z0-9_]*(PASSWORD|PASSWD|SECRET|TOKEN|API_KEY|ACCESS_KEY|PRIVATE_KEY)[A-Z0-9_]*[[:space:]]*[:=][[:space:]]*["'"'"']?[A-Za-z0-9_+/=.~!@#%^&*:-]{8,}(["'"'"'[:space:]]|$)' \
  '(PASSWORD|PASSWD|SECRET|TOKEN|API_KEY|ACCESS_KEY|PRIVATE_KEY)[A-Z0-9_]*[[:space:]]*[:=]'
# Home directories (Linux, macOS, Windows): the name is checked by fake_user below.
rule home-path '(^|[^A-Za-z0-9_.-])/home/[A-Za-z0-9_.-]+' '/home/[A-Za-z0-9_.-]'
rule home-path '(^|[^A-Za-z0-9_.-])/Users/[A-Za-z0-9_.-]+' '/Users/[A-Za-z0-9_.-]'
rule home-path '[A-Za-z]:[\\/]+Users[\\/]+[A-Za-z0-9_.-]+' ':[\\/]+Users[\\/]+[A-Za-z0-9_.-]'
# Any mail address (consumer or work), unless it is a reserved or documented fake: see
# fake_email. Not one inside a URL (`//user@host`, `:password@host`: credential-url's job).
rule personal-email '(^|mailto:|[^A-Za-z0-9._%+:/-])[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}' \
  '@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}'

# Documented fake passwords (CLAUDE.md, the TablePlus fixtures' README), compared lowercase
# with only letters and digits kept.
FAKE_PASSWORDS=" tablemax tunnelpass fixturepass tablemaxtest1 demopass sshdemopass keydemopass secret s3cret password pass "
# Home directory names that are placeholders or test accounts, never a person.
FAKE_USERS=" demo u me user username you tunnel runner runneradmin node ubuntu vscode linuxbrew shared public default "

# A password (in a URL or a NAME=value) is a test value when it starts as a placeholder
# (${…}, {…}, $VAR, <…>, ***, %s, ...), is a documented fake (compared lowercase, letters and
# digits only, percent-decoded), starts with `s3cret` or `fake` or has one after a separator
# (`typed-s3cret`, `pw-fake`: the markers of the test suites), or has fewer than five letters
# and digits.
PLACEHOLDER='^([$]?[{][^}]*[}]|[$][A-Za-z_][A-Za-z0-9_]*|<[^>]*>|[*]+|%s|[.][.][.])'
MARKER='(^|[^A-Za-z0-9])(s3cret|fake)'
fake_password() {
  local pw="$1" decoded alnum status=1
  [[ $pw =~ $PLACEHOLDER ]] && return 0
  printf -v decoded '%b' "${pw//%/\\x}" 2>/dev/null || decoded="$pw"
  alnum="${decoded//[^A-Za-z0-9]/}"
  [[ ${#alnum} -lt 5 ]] && return 0
  shopt -s nocasematch
  if [[ $FAKE_PASSWORDS == *" $alnum "* || $decoded =~ $MARKER ]]; then status=0; fi
  shopt -u nocasematch
  return "$status"
}

fake_user() {
  shopt -s nocasematch
  [[ $FAKE_USERS == *" $1 "* ]] && { shopt -u nocasematch; return 0; }
  shopt -u nocasematch
  return 1
}

# A mail address is not personal when its domain is reserved for examples and tests
# (RFC 2606/6761: example.*, *.example, *.test, *.invalid, *.localhost; plus *.internal and
# *.local), it is a no-reply address (GitHub's users.noreply.github.com…), it is the `git@`
# account of an SSH remote, or it is an image name (`icon@2x.png`).
reserved_mail() { # $1 = address: a no-reply address or a reserved domain
  local status=1
  shopt -s nocasematch
  case ${1#*@} in
    example.com|example.net|example.org|*.example.com|*.example.net|*.example.org) status=0 ;;
    *.example|*.test|*.invalid|*.localhost|*.internal|*.local) status=0 ;;
    *noreply*|*no-reply*) status=0 ;;
  esac
  case ${1%%@*} in noreply|no-reply|*+noreply) status=0 ;; esac
  shopt -u nocasematch
  return "$status"
}

fake_email() {
  local m="$1" local_part domain status=1
  m="${m##*[!A-Za-z0-9._%+@-]}"
  local_part="${m%%@*}"
  domain="${m#*@}"
  reserved_mail "$m" && return 0
  shopt -s nocasematch
  case $domain in
    *.png|*.jpg|*.jpeg|*.gif|*.svg|*.webp|*.ico|*.icns) status=0 ;;
  esac
  [[ $local_part == git ]] && status=0
  shopt -u nocasematch
  return "$status"
}

# Does this match of rule $1 count? $2 = the matched text.
counts() {
  local id="$1" m="$2"
  case $id in
    credential-url)
      m="${m%@}"
      m="${m#*://}"
      fake_password "${m#*:}" && return 1
      ;;
    named-secret)
      m="${m#*[:=]}"
      m="${m#"${m%%[![:space:]]*}"}"
      m="${m#[\"\']}"
      m="${m%[\"\'[:space:]]}"
      fake_password "$m" && return 1
      ;;
    home-path)
      m="${m%/}"
      m="${m##*[\\/]}"
      fake_user "$m" && return 1
      ;;
    personal-email)
      fake_email "$m" && return 1
      ;;
  esac
  return 0
}

# Sets `hits` to the ids of the rules a line breaks (space-separated, each once).
classify() {
  local content="$1" i re rest m
  hits=" "
  for i in "${!rule_res[@]}"; do
    [[ $hits == *" ${rule_ids[$i]} "* ]] && continue
    # A literal each rule needs: skips most regexes on most lines.
    case ${rule_ids[$i]} in
      private-key) [[ $content == *BEGIN* || $content == *PuTTY* ]] ;;
      github-token) [[ $content == *gh* || $content == *github_pat_* ]] ;;
      anthropic-key|openai-key|sk-key) [[ $content == *sk-* ]] ;;
      aws-access-key) [[ $content == *AKIA* || $content == *ASIA* ]] ;;
      aws-secret-key) [[ $content == *_SECRET_* || $content == *_secret_* ]] ;;
      google-api-key) [[ $content == *AIza* ]] ;;
      slack-token) [[ $content == *xox* ]] ;;
      stripe-key) [[ $content == *_live_* ]] ;;
      jwt) [[ $content == *eyJ* ]] ;;
      npm-token) [[ $content == *npm_* ]] ;;
      credential-url) [[ $content == *://* ]] ;;
      named-secret) [[ $content == *PASSW* || $content == *SECRET* || $content == *TOKEN* || $content == *_KEY* ]] ;;
      home-path) [[ $content == */home/* || $content == *Users* ]] ;;
      personal-email) [[ $content == *@* ]] ;;
    esac || continue
    re="${rule_res[$i]}"
    rest="$content"
    while [[ -n $rest && $rest =~ $re ]]; do
      m="${BASH_REMATCH[0]}"
      if counts "${rule_ids[$i]}" "$m"; then hits+="${rule_ids[$i]} "; break; fi
      rest="${rest#*"$m"}"
    done
  done
}

# ---------------------------------------------------------------- exceptions
allow_paths=()
allow_texts=()
if [[ -f $ALLOW_LINES ]]; then
  while IFS=$'\t' read -r apath atext || [[ -n $apath ]]; do
    [[ -z $apath || $apath == \#* || -z ${atext:-} ]] && continue
    [[ ${#atext} -ge 20 ]] || die "$ALLOW_LINES: the text for $apath is shorter than 20 characters (too broad)"
    allow_paths+=("$apath")
    allow_texts+=("$atext")
  done <"$ALLOW_LINES"
fi

line_allowed() { # $1 = path, $2 = line content
  local i
  for i in ${allow_paths[@]+"${!allow_paths[@]}"}; do
    [[ $1 == "${allow_paths[$i]}" && $2 == *"${allow_texts[$i]}"* ]] && return 0
  done
  return 1
}

# The `<sha256> <path>` lines of a list (stdin), comments and blank lines dropped. Only test
# fixtures may be listed.
list_entries() {
  local sum path
  while read -r sum path _; do
    [[ -n $path && $sum != \#* ]] || continue
    case $path in
      src-tauri/tests/fixtures/*|tests/*) printf '%s %s\n' "$sum" "$path" ;;
      *) echo "check-no-secrets: $ALLOW_FILES lists $path: only files under src-tauri/tests/fixtures/ or tests/ may be listed" >&2
         return 2 ;;
    esac
  done
}

worktree_list=""
if [[ -f $ALLOW_FILES ]]; then worktree_list="$(list_entries <"$ALLOW_FILES")" || exit 2; fi
listed_paths="$(printf '%s\n' "$worktree_list" | awk 'NF { print $2 }')"

is_listed() { [[ $'\n'"$listed_paths"$'\n' == *$'\n'"$1"$'\n'* ]]; }
# in_list <entries> <path>: the path has a line in that list.
in_list() { [[ $'\n'"$1"$'\n' == *" $2"$'\n'* ]]; }

sha256() { # stdin → hex digest
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1
  else shasum -a 256 | cut -d' ' -f1; fi
}

# ---------------------------------------------------------------- scanning
findings=()
changed=()
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

grep_args=(-n -a -E)
# CHECK_NO_SECRETS_NO_PCRE=1 forces -E (the tests run both).
if [[ ${CHECK_NO_SECRETS_NO_PCRE:-} != 1 ]] \
   && { git grep -q -P -e x -- ':(literal)check-no-secrets-probe' 2>/dev/null; [[ $? -le 1 ]]; }; then
  grep_args=(-n -a -P)
fi
for re in "${rule_pre[@]}"; do grep_args+=(-e "$re"); done
never=(':(exclude,literal)pnpm-lock.yaml' ':(exclude,literal)src-tauri/Cargo.lock'
       ":(exclude,literal)$ALLOW_LINES")

# scan <prefix to strip> <label> <git grep source arguments…> -- <pathspecs…>
scan() {
  local prefix="$1" label="$2" status=0 line path rest lineno content id hits
  shift 2
  git grep "${grep_args[@]}" "$@" >"$tmp" || status=$?
  [[ $status -le 1 ]] || die "git grep failed (exit $status)"
  [[ $status -eq 0 ]] || return 0
  while IFS= read -r line; do
    line="${line#"$prefix"}"
    path="${line%%:*}"
    rest="${line#*:}"
    lineno="${rest%%:*}"
    content="${rest#*:}"
    line_allowed "$path" "$content" && continue
    classify "$content"
    for id in $hits; do findings+=("$path:$lineno${label:+ ($label)}  $id"); done
  done < <(tr -d '\000' <"$tmp")
}

# check_listed <path> <sha256 of the content> <label> [extra list]: a listed file must keep
# a listed hash.
check_listed() {
  local path="$1" sum="$2" label="$3" extra="${4:-}"
  if printf '%s\n%s\n' "$worktree_list" "$extra" | grep -qxF -- "$sum $path"; then return 0; fi
  changed+=("$path${label:+ ($label)}")
}

# Lines of stdin (text that is not a file: a commit message…) → findings labelled $1. Feed
# scan_text and scan_names by redirection, never by a pipe (a pipe runs them in a subshell
# and their findings are lost).
scan_text() {
  local label="$1" line n id hits
  while IFS= read -r line; do
    n="${line%%:*}"
    classify "${line#*:}"
    for id in $hits; do findings+=("$label:$n  $id"); done
  done < <(tr -d '\000' | grep -n -E "${name_args[@]}" || true)
}

# Paths (stdin, one per line): a file NAME can leak too (a token, a mail address).
scan_names() {
  local label="$1" path id hits dir
  while IFS= read -r path; do
    [[ -n $path ]] || continue
    classify "$path"
    # The name itself would show the value: only its folder is printed.
    dir="${path%/*}"; [[ $dir != "$path" ]] || dir=.
    for id in $hits; do findings+=("$dir/<name not shown> ($label)  $id"); done
  done < <(grep -E "${name_args[@]}" || true)
}
name_args=()
for re in "${rule_pre[@]}"; do name_args+=(-e "$re"); done

# The mail of an identity line (`Name <mail> …`) must be a no-reply or reserved address.
check_ident() { # $1 = what, $2 = mail, $3 = block|warn
  reserved_mail "$2" && return 0
  local msg="$1: the mail is not a no-reply or reserved address (set user.email to your GitHub no-reply address)"
  if [[ $3 == block ]]; then findings+=("$msg  identity")
  elif [[ ${GITHUB_ACTIONS:-} == true ]]; then echo "::warning title=Commit identity::$msg"
  else echo "warning: $msg" >&2; fi
}

mode="${1:-}"
case $mode in
  "")
    # Listed files: still tracked, same bytes. The index copy is hashed when the working
    # tree file has no change (so a Windows checkout's line endings do not matter).
    while read -r sum path; do
      [[ -n $path ]] || continue
      if ! git ls-files --error-unmatch -- ":(literal)$path" >/dev/null 2>&1; then
        changed+=("$path (listed but not tracked: remove its line)")
        continue
      fi
      if git diff --quiet -- ":(literal)$path"; then got="$(git cat-file blob ":$path" | sha256)"
      else got="$(sha256 <"$path")"; fi
      [[ $got == "$sum" ]] || changed+=("$path")
    done <<<"$worktree_list"
    excludes=()
    while read -r path; do
      [[ -n $path ]] && excludes+=(":(exclude,literal)$path")
    done <<<"$listed_paths"
    scan "" "" -- . "${never[@]}" ${excludes[@]+"${excludes[@]}"}
    scan_names "file name" < <(git ls-files)
    # Symbolic links: the target path is the content.
    while read -r path; do
      scan_text "$path (link target)" < <(git cat-file blob ":$path"; echo)
    done < <(git ls-files -s | awk '$1 == "120000" { sub(/^[^\t]*\t/, ""); print }')
    ;;
  --uncommitted)
    [[ $# -eq 1 ]] || die "--uncommitted takes no argument"
    # Who the next commit will name.
    for who in AUTHOR COMMITTER; do
      ident="$(git var "GIT_${who}_IDENT" 2>/dev/null)" || continue
      mail="${ident#*<}"; mail="${mail%%>*}"
      check_ident "commit $(printf '%s' "$who" | tr 'A-Z' 'a-z')" "$mail" block
    done
    # Staged content (the index), for every path that differs from HEAD.
    if git rev-parse -q --verify HEAD >/dev/null; then
      staged="$(git diff --cached --name-only --diff-filter=d --no-renames)"
    else
      staged="$(git ls-files)"
    fi
    paths=()
    while IFS= read -r path; do
      [[ -n $path ]] || continue
      if is_listed "$path"; then
        check_listed "$path" "$(git cat-file blob ":$path" | sha256)" staged
      else paths+=("$path"); fi
    done <<<"$staged"
    if [[ ${#paths[@]} -gt 0 ]]; then
      specs=()
      for p in "${paths[@]}"; do specs+=(":(literal)$p"); done
      scan "" staged --cached -- "${specs[@]}" "${never[@]}"
    fi
    scan_names "staged file name" <<<"$staged"
    # Unstaged changes of tracked files, then untracked files: `git add … && git commit`
    # records them before this check could see them in the index.
    for kind in modified others; do
      label="not staged"; [[ $kind == others ]] && label=untracked
      paths=()
      while IFS= read -r path; do
        [[ -n $path && -f $path ]] || continue
        if is_listed "$path"; then
          check_listed "$path" "$(sha256 <"$path")" "$label"
        else paths+=("$path"); fi
      done < <(git ls-files "--$kind" --exclude-standard)
      if [[ ${#paths[@]} -gt 0 ]]; then
        specs=()
        for p in "${paths[@]}"; do specs+=(":(literal)$p"); done
        scan "" "$label" --untracked -- "${specs[@]}" "${never[@]}"
        scan_names "$label file name" < <(printf '%s\n' "${paths[@]}")
      fi
    done
    ;;
  --text)
    # stdin is text about to be recorded (a commit message): $2 names it in the report.
    [[ $# -eq 2 ]] || die "--text takes one argument: a label"
    scan_text "$2"
    ;;
  --commits)
    shift
    identity=warn
    if [[ ${1:-} == --identity=block ]]; then identity=block; shift; fi
    [[ $# -gt 0 ]] || die "--commits needs a revision range (e.g. origin/main..HEAD)"
    commits="$(git rev-list --reverse --parents "$@")" || die "bad revision range: $*"
    while read -r c parents; do
      [[ -n $c ]] || continue
      short="${c:0:10}"
      # Author and committer, then the message: both are published with the commit.
      meta="$(git log -1 --format='%ae%n%ce%n%B' "$c")"
      author="${meta%%$'\n'*}"; meta="${meta#*$'\n'}"
      check_ident "commit $short author" "$author" "$identity"
      check_ident "commit $short committer" "${meta%%$'\n'*}" "$identity"
      scan_text "message of commit $short" <<<"${meta#*$'\n'}"
      # Files as the commit left them: added or modified (a merge: only what the merge
      # itself changed, i.e. its conflict resolutions).
      if [[ $parents == *" "* ]]; then
        files="$(git diff-tree -r --cc --name-only --no-commit-id "$c")"
      else
        files="$(git diff-tree -r --root --name-only --no-commit-id --no-renames --diff-filter=d "$c")"
      fi
      [[ -n $files ]] || continue
      scan_names "file name, commit $short" <<<"$files"
      commit_list=""
      if git cat-file -e "$c:$ALLOW_FILES" 2>/dev/null; then
        commit_list="$(git cat-file blob "$c:$ALLOW_FILES" | list_entries)" || exit 2
      fi
      specs=()
      while IFS= read -r path; do
        [[ -n $path ]] || continue
        if is_listed "$path" || in_list "$commit_list" "$path"; then
          sum="$(git cat-file blob "$c:$path" 2>/dev/null | sha256)" || continue
          check_listed "$path" "$sum" "commit $short" "$commit_list"
        else specs+=(":(literal)$path"); fi
      done <<<"$files"
      if [[ ${#specs[@]} -gt 0 ]]; then
        scan "$c:" "commit $short" "$c" -- "${specs[@]}" "${never[@]}"
      fi
    done <<<"$commits"
    ;;
  -h|--help) sed -n '2,36p' "$0"; exit 0 ;;
  *) die "unknown option: $mode (see --help)" ;;
esac

status=0
if [[ ${#findings[@]} -gt 0 ]]; then
  echo "Possible secrets or personal data (values not shown):" >&2
  printf '  %s\n' "${findings[@]}" >&2
  echo "Remove them (and rotate any real secret); test material goes to .test-secrets/ or is" >&2
  echo "built at run time. A fake value that must stay: $ALLOW_LINES (see CONTRIBUTING.md)." >&2
  status=1
fi
if [[ ${#changed[@]} -gt 0 ]]; then
  echo "Listed fixture changed: re-verify it is still fake and update its hash in $ALLOW_FILES:" >&2
  printf '  %s\n' "${changed[@]}" >&2
  status=1
fi
[[ $status -eq 0 ]] && echo "No secrets found."
exit "$status"
