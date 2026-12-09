#!/usr/bin/env bash
# Time josh-filter on a repo from fixtures/gen-large.py.
# Usage: scripts/josh-scale.sh <repo> <layer> [history-commits]
# Prints: mode, step, seconds. Works on a copy; the input repo is unchanged.
# Needs `josh-filter` (josh-cli 26.8.28) and `layer` on PATH.
set -euo pipefail

export LC_ALL=C
src=$1 layer=$2 extra=${3:-0}
work=$(mktemp -d "${TMPDIR:-/tmp}/josh-scale.XXXXXX")
trap 'rm -rf "$work"' EXIT

# gen <repo> <args...>: print the filter. Exit 1 (E6) is a warning; any
# other failure or an empty filter stops the script.
gen() {
  local out rc=0
  out=$(layer --repo "$@" 2>"$work/gen.err") || rc=$?
  if [ -z "$out" ] || [ "$rc" -gt 1 ]; then
    cat "$work/gen.err" >&2
    exit 1
  fi
  [ "$rc" -eq 0 ] || sed 's/^/warning: /' "$work/gen.err" >&2
  printf '%s' "$out"
}

# t <label> <cmd...>: run in $repo, print wall seconds.
t() {
  local label=$1 s e
  shift
  s=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
  (cd "$repo" && "$@" >/dev/null 2>&1)
  e=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
  printf '%s\t%s\t%.2f\n' "$mode" "$label" "$(echo "$e - $s" | bc)"
}

# commits <n>: append n commits, each changing one file of the layer.
commits() {
  local files count
  files=$(git -C "$repo" ls-tree -r --name-only main -- "$layer/" | grep -v '/\.layer/\|LAYER.toml' | awk 'NR <= 50')
  count=$(printf '%s\n' "$files" | grep -c .) || { echo "no files in $layer" >&2; exit 1; }
  {
    for i in $(seq 1 "$1"); do
      f=$(echo "$files" | sed -n "$((i % count + 1))p")
      data="edit $i of $f"
      printf 'commit refs/heads/main\ncommitter t <t@example.invalid> %d +0000\ndata 4\nedit\n' $((1767400000 + i))
      [ "$i" = 1 ] && printf 'from refs/heads/main^0\n'
      printf 'M 100644 inline %s\ndata %d\n%s\n' "$f" "${#data}" "$data"
    done
  } | git -C "$repo" fast-import --quiet
}

for mode in A B; do
  repo=$work/$mode
  git clone -q --bare "$src" "$repo"
  flag=""
  [ "$mode" = B ] && flag=--overlay
  filter=$(gen "$repo" josh-filter $flag "$layer")
  printf '%s\tfilter-bytes\t%d\n' "$mode" "${#filter}"
  [ "$extra" -gt 0 ] && commits "$extra"
  printf '%s\tcommits\t%d\n' "$mode" "$(git -C "$repo" rev-list --count main)"
  t first josh-filter "$filter" refs/heads/main --update refs/heads/filtered
  t again josh-filter "$filter" refs/heads/main --update refs/heads/filtered
  commits 1
  t "+1 commit" josh-filter "$filter" refs/heads/main --update refs/heads/filtered
  printf '%s\tfiltered-commits\t%d\n' "$mode" "$(git -C "$repo" rev-list --count refs/heads/filtered)"
  printf '%s\tfiltered-files\t%d\n' "$mode" "$(git -C "$repo" ls-tree -r refs/heads/filtered | wc -l | tr -d ' ')"
done

# End-to-end `josh clone` (model A) over file:// of copy A, which has the
# extra commits, and what lands on disk.
mono=$work/A
mode=clone repo=$work
filter=$(gen "$mono" josh-filter "$layer")
t "josh clone" josh clone "file://$mono" "$filter" "$work/clone"
printf 'clone\tclone-.git\t%s\n' "$(du -sh "$work/clone/.git" | cut -f1)"
printf 'clone\tmono-.git\t%s\n' "$(du -sh "$mono" | cut -f1)"
printf 'clone\tworktree-files\t%d\n' "$(git -C "$work/clone" ls-files | wc -l | tr -d ' ')"
