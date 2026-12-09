#!/usr/bin/env bash
# PreToolUse hook (Bash): before a `git commit` or `git push` in this repository, runs
# scripts/check-no-secrets.sh on what is about to be recorded or published, and blocks the
# command (exit 2, report on stderr for Claude) when it finds a secret or personal data:
#   git commit → --uncommitted: the identity the commit will record, staged content, unstaged
#                changes and untracked files (in `git add x && git commit`, the add has not
#                run yet when this hook runs); plus --text on the message given in the
#                command (-m, --message, a heredoc)
#   git push   → --commits --identity=block <pushed ref> --not --remotes: every commit not on
#                the remote yet, one by one (identity, message, files), so a value added and
#                then removed is still caught
# Any `git` is found: after a separator, a quote (`bash -c "git commit"`) or a path
# (/usr/bin/git), with global options before the subcommand (-c k=v, -C dir, --no-pager,
# --git-dir=…). The repository is the one of `git -C`, else of the last `cd`/`pushd` before
# it, else the session's cwd; when a `cd` cannot be resolved ($VAR, ~user, `cd -`) the command
# is blocked with "use git -C <dir>".
# The report names the rule and path:line, never the value. The check used is the one next to
# this hook (a branch cut before it gets today's rules), run in the target worktree (whose
# allow lists apply). When it cannot check (no jq, an error of the check, more than
# MAX_COMMITS commits) the command is allowed with a warning: CI runs the same checks.
set -u

MAX_COMMITS=100

input="$(cat)" # always drain stdin, so Claude Code never gets a broken pipe
warn() { echo "TableMax secret check: $*" >&2; }
if ! command -v jq >/dev/null 2>&1; then
  warn "jq is not installed, so commits and pushes are not checked here (sudo apt install jq); CI still checks them."
  exit 0
fi
field() { printf '%s' "$input" | jq -r "$1 // empty" 2>/dev/null; }
[[ "$(field .tool_name)" == Bash ]] || exit 0
cmd="$(field .tool_input.command)"
[[ $cmd == *git* && ( $cmd == *commit* || $cmd == *push* ) ]] || exit 0
cwd="$(field .cwd)"
[[ -n $cwd ]] || cwd="${CLAUDE_PROJECT_DIR:-$PWD}"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
check="$here/../../scripts/check-no-secrets.sh"
[[ -f $check ]] || { warn "$check is missing; not checked here, CI still checks."; exit 0; }
common_dir() { git -C "$1" rev-parse --path-format=absolute --git-common-dir 2>/dev/null; }
ours="$(common_dir "$here")" || exit 0

blocked=""
# run_check <dir> <what> <stdin file or ""> <check arguments…>
run_check() {
  local dir="$1" what="$2" in="${3:-/dev/null}" out status
  shift 3
  out="$(cd "$dir" && bash "$check" "$@" 2>&1 >/dev/null <"$in")"
  status=$?
  case $status in
    0) [[ -z $out ]] || printf '%s\n' "$out" >&2 ;; # warnings
    1) blocked+="$what:"$'\n'"$out"$'\n' ;;
    *) warn "the check could not run before $what (exit $status), so it was allowed; CI still checks:"
       printf '%s\n' "$out" >&2 ;;
  esac
}

# push_refs <args after `push`> <dir>: the local refs a push sends (default HEAD).
push_refs() {
  local -a words refs=()
  local w positional=0 src
  read -r -a words <<<"$1"
  for w in "${words[@]}"; do
    w="${w%[\"\']}"
    case $w in
      --all|--mirror|--branches) refs+=(--branches); continue ;;
      -*) continue ;;
    esac
    positional=$((positional + 1))
    [[ $positional -ge 2 ]] || continue # the first one is the remote
    src="${w#+}"
    src="${src%%:*}"
    [[ -n $src ]] || continue # `:branch` deletes, sends nothing
    git -C "$2" rev-parse -q --verify "$src^{commit}" >/dev/null && refs+=("$src")
  done
  [[ ${#refs[@]} -gt 0 ]] || refs=(HEAD)
  printf '%s\n' "${refs[@]}"
}

q="'"
dq='"'
bq='`'
# A word: "…", '…' or unquoted up to a separator.
word="(\"[^\"]*\"|$q[^$q]*$q|[^[:space:];&|()$bq$dq$q]+)"
unquote() { local w="$1"; w="${w#[\"\']}"; printf '%s' "${w%[\"\']}"; }

# dir_of <text before the git command>: prints the directory the last cd/pushd leads to
# (from cwd); fails when one cannot be resolved.
dir_of() {
  local s="$1" d="$cwd" arg cdre
  cdre="(^|[;&|($bq$dq$q[:space:]])(cd|pushd)([[:space:]]+$word)?([[:space:];&|)$bq$dq$q]|\$)"
  while [[ $s =~ $cdre ]]; do
    arg="$(unquote "${BASH_REMATCH[4]:-}")"
    s="${s#*"${BASH_REMATCH[0]}"}"
    case $arg in
      ""|"~") d="$HOME" ;;
      "~/"*) d="$HOME/${arg#\~/}" ;;
      -*|*'$'*|"~"*|*"$bq"*) return 1 ;;
      /*) d="$arg" ;;
      *) d="$d/$arg" ;;
    esac
  done
  printf '%s' "$d"
}

# The message given in a commit command: -m/--message values and a heredoc body.
message_of() {
  local s="$1" msg="" mre hre tag body
  mre="(^|[[:space:]])(-[A-Za-z]*m|--message)(=|[[:space:]]+)?(\"([^\"\\\\]|\\\\.)*\"|$q[^$q]*$q|[^[:space:];&|]+)"
  while [[ $s =~ $mre ]]; do
    msg+="${BASH_REMATCH[4]}"$'\n'
    s="${s#*"${BASH_REMATCH[0]}"}"
  done
  hre="<<-?[[:space:]]*[$q$dq]?([A-Za-z_][A-Za-z0-9_]*)[$q$dq]?"
  if [[ $1 =~ $hre ]]; then
    tag="${BASH_REMATCH[1]}"
    body="${1#*"${BASH_REMATCH[0]}"}"
    body="${body#*$'\n'}"
    msg+="${body%%$'\n'"$tag"*}"
  fi
  printf '%s' "$msg"
}

# `git` after a separator, a quote or a path, then its global options and the subcommand.
gre="(^|[;&|($bq$dq$q[:space:]])([^[:space:];&|$bq$dq$q]*/)?git[[:space:]]+"
opt_dir="^-C[[:space:]]+$word[[:space:]]*"
opt_value="^(-c|--git-dir|--work-tree|--namespace|--exec-path)[[:space:]]+$word[[:space:]]*"
opt_flag="^(--[A-Za-z][A-Za-z-]*(=[^[:space:]]*)?|-[pP])[[:space:]]+"
subre="^(commit|push)([[:space:];&|)$bq$dq$q]|\$)"
rest="$cmd"
seen=""
tmpmsg="$(mktemp)"
trap 'rm -f "$tmpmsg"' EXIT
while [[ $rest =~ $gre ]]; do
  m="${BASH_REMATCH[0]}"
  before="$seen${rest%%"$m"*}"
  rest="${rest#*"$m"}"
  seen="$before$m"
  s="$rest"
  cdirs=()
  while :; do
    if [[ $s =~ $opt_dir ]]; then
      cdirs+=("$(unquote "${BASH_REMATCH[1]}")")
    elif [[ $s =~ $opt_value || $s =~ $opt_flag ]]; then
      :
    else
      break
    fi
    s="${s:${#BASH_REMATCH[0]}}"
  done
  [[ $s =~ $subre ]] || continue
  sub="${BASH_REMATCH[1]}"
  after="${s#"$sub"}"
  if ! dir="$(dir_of "$before")"; then
    blocked+="git $sub: cannot tell which repository it runs in (a cd to \$VAR, ~user or -)."$'\n'
    blocked+="  Use git -C <plain path> $sub … instead."$'\n'
    continue
  fi
  for c in ${cdirs[@]+"${cdirs[@]}"}; do
    case $c in /*) dir="$c" ;; *) dir="$dir/$c" ;; esac
  done
  [[ -d $dir ]] || dir="$cwd" # a folder the command creates, or text that only looked like a cd
  [[ "$(common_dir "$dir")" == "$ours" ]] || continue
  if [[ $sub == commit ]]; then
    run_check "$dir" "git commit" "" --uncommitted
    message_of "$after" >"$tmpmsg"
    [[ -s $tmpmsg ]] && run_check "$dir" "git commit message" "$tmpmsg" --text "commit message"
  else
    args="${after%%[;&|)]*}"
    refs=()
    while IFS= read -r r; do refs+=("$r"); done < <(push_refs "$args" "$dir")
    count="$(git -C "$dir" rev-list --count "${refs[@]}" --not --remotes 2>/dev/null)" || count=0
    if [[ $count -gt $MAX_COMMITS ]]; then
      warn "$count commits to push, more than $MAX_COMMITS: not checked here; CI checks them."
      continue
    fi
    [[ $count -gt 0 ]] && run_check "$dir" "git push (commits not on the remote yet)" "" \
      --commits --identity=block "${refs[@]}" --not --remotes
  fi
done

[[ -n $blocked ]] || exit 0
untracked=""
if [[ $blocked == *"(untracked"* ]]; then
  untracked="An UNTRACKED file is reported: it is not in the commit yet, but \`git add\` would add it.
Delete it, move it out of the repository, or gitignore it."
fi
cat >&2 <<EOF
TableMax: blocked, the secret check found something in what this command would commit or push.
$blocked$untracked
What to do: remove the value; if it was a real secret, rotate it now (treat it as leaked).
A commit that is not pushed yet can still be fixed locally (amend it, or
\`git reset --soft <last pushed commit>\` and commit again without the value).
A commit identity: \`git config user.email <your GitHub no-reply address>\` in this repository.
Fake test material that must stay: see CONTRIBUTING.md, "Secrets". Never bypass this check.
EOF
exit 2
