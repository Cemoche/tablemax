#!/usr/bin/env bash
# PreToolUse hook (Bash): before a `git commit` or `git push` in this repository, runs
# scripts/check-no-secrets.sh on what is about to be recorded or published, and blocks the
# command (exit 2, report on stderr for Claude) when it finds a secret or personal data:
#   git commit → --uncommitted: staged content, plus unstaged changes and untracked files
#                (in `git add x && git commit`, the add has not run yet when this hook runs)
#   git push   → --commits <pushed ref> --not --remotes: every commit not on the remote yet,
#                one by one, so a value added and then removed is still caught
# The report names the rule and path:line, never the value. The check used is the one next to
# this hook (a branch cut before it gets today's rules), run in the target worktree (whose
# allow lists apply). Anything it cannot check (no jq, another repository, an error of the
# check, more than MAX_COMMITS commits) is allowed with a warning: CI runs the same checks.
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
# run_check <dir> <what> <check arguments…>
run_check() {
  local dir="$1" what="$2" out status
  shift 2
  out="$(cd "$dir" && bash "$check" "$@" 2>&1 >/dev/null)"
  status=$?
  case $status in
    0) ;;
    1) blocked+="$what:"$'\n'"$out"$'\n' ;;
    *) warn "the check could not run before $what (exit $status), so it was allowed; CI still checks:"
       printf '%s\n' "$out" >&2 ;;
  esac
}

# push_refs <args after `push`>: the local refs a push sends (default HEAD).
push_refs() {
  local -a words refs=()
  local w positional=0 src
  read -r -a words <<<"$1"
  for w in "${words[@]}"; do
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

# git [-C <dir>] commit|push [args up to the next ; & | ) or backquote], anywhere in the line.
q="'"
re='(^|[;&|(`[:space:]])git([[:space:]]+-C[[:space:]]+("[^"]*"|'"$q"'[^'"$q"']*'"$q"'|[^[:space:]]+))?[[:space:]]+(commit|push)([[:space:]][^;&|)`]*)?'
rest="$cmd"
while [[ $rest =~ $re ]]; do
  match="${BASH_REMATCH[0]}"
  dir="${BASH_REMATCH[3]:-}"
  sub="${BASH_REMATCH[4]}"
  args="${BASH_REMATCH[5]:-}"
  rest="${rest#*"$match"}"
  dir="${dir#[\"\']}"; dir="${dir%[\"\']}"
  [[ -n $dir ]] || dir="$cwd"
  [[ $dir == /* ]] || dir="$cwd/$dir"
  [[ -d $dir && "$(common_dir "$dir")" == "$ours" ]] || continue
  if [[ $sub == commit ]]; then
    run_check "$dir" "git commit" --uncommitted
  else
    refs=()
    while IFS= read -r r; do refs+=("$r"); done < <(push_refs "$args" "$dir")
    count="$(git -C "$dir" rev-list --count "${refs[@]}" --not --remotes 2>/dev/null)" || count=0
    if [[ $count -gt $MAX_COMMITS ]]; then
      warn "$count commits to push, more than $MAX_COMMITS: not checked here; CI checks them."
      continue
    fi
    [[ $count -gt 0 ]] && run_check "$dir" "git push (commits not on the remote yet)" --commits "${refs[@]}" --not --remotes
  fi
done

[[ -n $blocked ]] || exit 0
cat >&2 <<EOF
TableMax: blocked, the secret check found something in what this command would commit or push.
$blocked
What to do: remove the value; if it was a real secret, rotate it now (treat it as leaked).
A commit that is not pushed yet can still be fixed locally (amend it, or
\`git reset --soft <last pushed commit>\` and commit again without the value).
Fake test material that must stay: see CONTRIBUTING.md, "Secrets". Never bypass this check.
EOF
exit 2
