#!/usr/bin/env bash
# Time josh-filter on a repo from fixtures/gen-large.py.
# Usage: scripts/josh-scale.sh <repo> <layer> [history-commits]
# Prints: mode, step, seconds. Works on a copy; the input repo is unchanged.
# Needs `josh-filter` (josh-cli 26.8.28) and `layer` on PATH.
set -euo pipefail

src=$1 layer=$2 extra=${3:-0}
work=$(mktemp -d "${TMPDIR:-/tmp}/josh-scale.XXXXXX")
trap 'rm -rf "$work"' EXIT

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
  local files
  files=$(git -C "$repo" ls-tree -r --name-only main -- "$layer/" | grep -v '/\.layer/\|LAYER.toml' | awk 'NR <= 50')
  {
    for i in $(seq 1 "$1"); do
      f=$(echo "$files" | sed -n "$((i % 50 + 1))p")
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
  filter=$(layer --repo "$repo" josh-filter $flag "$layer" || true)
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

# End-to-end `josh clone` (model A) over file://, and what lands on disk.
mode=clone repo=$work
filter=$(layer --repo "$src" josh-filter "$layer")
t "josh clone" josh clone "file://$(cd "$src" && pwd)" "$filter" "$work/clone"
printf 'clone\tclone-.git\t%s\n' "$(du -sh "$work/clone/.git" | cut -f1)"
printf 'clone\tmono-.git\t%s\n' "$(du -sh "$(git -C "$src" rev-parse --absolute-git-dir)" | cut -f1)"
printf 'clone\tworktree-files\t%d\n' "$(git -C "$work/clone" ls-files | wc -l | tr -d ' ')"
