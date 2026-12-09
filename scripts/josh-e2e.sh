#!/usr/bin/env bash
# Phase 2 experiments: Josh clone/push of layer views on the fixture repo.
# Needs `josh` and `josh-filter` (josh-cli 26.8.28) and `layer` on PATH.
# Usage: scripts/josh-e2e.sh [work-dir]   (default .work/josh-e2e)
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
work=${1:-"$root/.work/josh-e2e"}
if [ -e "$work" ] && [ ! -e "$work/.josh-e2e" ]; then
  echo "refusing to delete $work: this script did not create it" >&2
  exit 1
fi
rm -rf "$work"
mkdir -p "$work"
work=$(cd "$work" && pwd)
touch "$work/.josh-e2e"
cd "$work"
log=$work/josh.log
trap 'echo "failed at line $LINENO; Josh output: $log" >&2' ERR
"$root/fixtures/build.sh" "$work/fixture" >/dev/null
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid
export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=commit.gpgsign GIT_CONFIG_VALUE_0=false

n=0
# fresh <layer> [--overlay] | fresh -f <filter>: new bare monorepo + Josh clone.
fresh() {
  n=$((n + 1))
  case=$work/c$n
  git clone -q --bare "$work/fixture" "$case/mono.git"
  if [ "$1" = -f ]; then filter=$2; else filter=$(layer --repo "$case/mono.git" josh-filter "$@"); fi
  josh clone "file://$case/mono.git" "$filter" "$case/clone" >>"$log" 2>&1
  cd "$case/clone"
}
push() {
  git add -A
  git commit -qm "$1"
  josh push origin main >"$work/push.out" 2>&1 || echo "  push: exit $?"
  sed 's/^/  push: /' "$work/push.out"
}
checked() {
  local out
  out=$(layer --repo "$case/mono.git" check || true)
  grep '^E' <<<"$out" || echo "check: no errors"
}
landed() { git -C "$case/mono.git" show --format='mono: %s' --stat main | grep -v '^$'; }
tsv() { git -C "$1" ls-tree -r "${2:-HEAD}" | awk '{print $3 "\t" $4}'; }
title() { printf '\n### %s\n' "$*"; }

title "A1 clone platform: files and history"
fresh platform
git ls-files
git log --format='%h %s'
title "A2 edit a writable file"
echo 'platform server v2' >platform/server.txt
push "platform: v2"
landed
title "A3 one commit over three layers (from platform/web)"
fresh platform/web
echo 'web v2' >platform/web/app.txt
echo 'server v2' >platform/server.txt
echo 'license v2' >core/LICENSE
push "web+platform+core"
landed

title "A4 push from a stale clone, then fetch + rebase"
fresh platform
full=$case/full
git clone -q "$case/mono.git" "$full"
echo 'server from elsewhere' >"$full/platform/server.txt"
git -C "$full" commit -qam "platform: from elsewhere"
git -C "$full" push -q
echo 'license v3' >core/LICENSE
push "stale edit"
josh fetch >>"$log" 2>&1
git rebase -q origin/main
josh push origin main >>"$log" 2>&1 && echo "push after rebase: ok"
landed

title "A5 pre-commit hook in a model A clone (needs .git/layer)"
fresh platform
echo 'license v2' >core/LICENSE
git add -A
layer hook pre-commit && echo "no .git/layer: hook passes"
echo platform >.git/layer
layer hook pre-commit || echo "exit $?"
ls platform/.layer

title "B0 overlay clone of product == layer view product"
fresh product --overlay
layer --repo "$case/mono.git" view product --out "$case/view" >/dev/null
(cd "$case/view" && git init -q && git add -A && git commit -qm v)
diff <(tsv "$case/view") <(tsv .) && echo "same tree"
git log --format='%h %s'

for c in \
  "B1 override|core/config.yaml|edit" \
  "B2 slot fill|core/branding/logo.txt|edit" \
  "B3 drop-in|core/conf.d/20-product.conf|edit" \
  "B4 plain lower file (no contribution)|core/conf.d/10-core.conf|edit" \
  "B5 new file in drop-in dir|core/conf.d/30-new.conf|edit" \
  "B6 re-create whited-out file|core/legacy.txt|edit" \
  "B7 delete overridden file|core/config.yaml|rm" \
  "B8 delete slot fill|core/branding/logo.txt|rm"; do
  IFS='|' read -r name path op <<<"$c"
  title "$name: $op $path"
  fresh product --overlay
  if [ "$op" = rm ]; then git rm -q "$path"; else echo "edited in clone" >"$path"; fi
  push "$name"
  landed
  checked
  git -C "$case/mono.git" ls-tree -r main | awk '{print $4}' | grep -F "${path#core/}" || true
  echo "clone after fetch:"
  josh fetch >>"$log" 2>&1
  git ls-tree -r origin/main --name-only | grep -F "${path#core/}" || echo "(gone)"
done

title "B9 lower file changes upstream (override becomes stale)"
fresh product --overlay
git log --format='%h %s' -- core/config.yaml
echo "clone sees core/config.yaml:"; cat core/config.yaml

title "B10 new override added in the monorepo, old filter"
fresh product --overlay
old=$filter
full=$case/full
git clone -q "$case/mono.git" "$full"
layer --repo "$full" override --layer product core/conf.d/10-core.conf >/dev/null
echo 'core=product' >"$full/product/.layer/tree/core/conf.d/10-core.conf"
git -C "$full" add -A
git -C "$full" commit -qm "product: override 10-core.conf"
git -C "$full" push -q
josh fetch >>"$log" 2>&1
echo "old filter, clone sees:"; git show origin/main:core/conf.d/10-core.conf
new=$(layer --repo "$case/mono.git" josh-filter --overlay product)
[ "$old" != "$new" ] && echo "filter changed"
(cd "$case/mono.git" && command josh-filter "$old" refs/heads/main --update refs/old >>"$log" 2>&1 &&
  command josh-filter "$new" refs/heads/main --update refs/new >>"$log" 2>&1)
echo "old vs new filtered history (commit IDs):"
paste <(git -C "$case/mono.git" log --format='%h %s' refs/old) <(git -C "$case/mono.git" log --format='%h' refs/new)

title "B11 unordered contributions (E6)"
fresh product --overlay
full=$case/full
git clone -q "$case/mono.git" "$full"
mkdir -p "$full/extra"
echo 'include = ["core"]' >"$full/extra/LAYER.toml"
echo 'include = ["platform/web", "extra"]' >"$full/product/LAYER.toml"
git -C "$full" add -A
git -C "$full" commit -qm "extra layer, unordered with platform"
layer --repo "$full" override --layer extra core/config.yaml >/dev/null
echo 'extra config' >"$full/extra/.layer/tree/core/config.yaml"
git -C "$full" add -A
git -C "$full" commit -qm "extra: override core/config.yaml"
git -C "$full" push -q
layer --repo "$case/mono.git" josh-filter --overlay product | tr ',' '\n' | grep config || true
layer --repo "$case/mono.git" josh-filter --overlay product >/dev/null || echo "exit $?"
echo "hand-made filter with both contributions, in both orders:"
p='::core/config.yaml=platform/.layer/tree/core/config.yaml'
e='::core/config.yaml=extra/.layer/tree/core/config.yaml'
for f in ":[$p,$e]" ":[$e,$p]"; do
  (cd "$case/mono.git" && josh-filter "$f" refs/heads/main --update refs/both >>"$log" 2>&1)
  echo "$f -> $(git -C "$case/mono.git" show refs/both:core/config.yaml | head -1)"
done

title "B12 pre-commit hook in an overlay clone"
fresh product --overlay
echo product >.git/layer
echo 'edited' >core/config.yaml
git add -A
layer hook pre-commit || echo "exit $?"

title "B13 stored filter: product/.layer/view.josh, read per commit"
n=$((n + 1)); case=$work/c$n
git clone -q --bare "$work/fixture" "$case/mono.git"
full=$case/full
git clone -q "$case/mono.git" "$full"
layer --repo "$full" josh-filter --overlay product >"$full/product/.layer/view.josh"
git -C "$full" add -A
git -C "$full" commit -qm "product: store view filter"
git -C "$full" push -q
josh clone "file://$case/mono.git" ":+product/.layer/view" "$case/clone" >>"$log" 2>&1
cd "$case/clone"
git log --format='%h %s'
layer --repo "$full" override --layer product core/conf.d/10-core.conf >/dev/null
echo 'core=product' >"$full/product/.layer/tree/core/conf.d/10-core.conf"
git -C "$full" add -A
git -C "$full" commit -qm "product: override 10-core.conf"
layer --repo "$full" josh-filter --overlay product >"$full/product/.layer/view.josh"
git -C "$full" commit -qam "product: regenerate view filter" && git -C "$full" push -q
josh fetch >>"$log" 2>&1
git merge -q --ff-only origin/main
echo "after the new override (old commit IDs unchanged?):"
git log --format='%h %s'
echo "core/conf.d/10-core.conf: $(cat core/conf.d/10-core.conf)"
echo 'core=product2' >core/conf.d/10-core.conf
push "edit the new override"
landed

title "N1 naive overlay: contributions last, targets not cut out of core"
own='::core/:exclude[::core/.layer/,::core/legacy.txt],::platform/:exclude[::platform/.layer/,::platform/web/],::platform/web/:exclude[::platform/web/.layer/],::product/:exclude[::product/.layer/]'
con='::core/branding/logo.txt=product/.layer/tree/core/branding/logo.txt,::core/conf.d/20-product.conf=product/.layer/tree/core/conf.d/20-product.conf,::core/config.yaml=platform/.layer/tree/core/config.yaml'
fresh -f ":[$own,$con]"
layer --repo "$case/mono.git" view product --out "$work/view" >/dev/null
(cd "$work/view" && git init -q && git add -A && git commit -qm v)
diff <(tsv "$work/view") <(tsv .) && echo "same tree"
echo "edited in clone" >core/config.yaml
push "N1 edit override"
landed

title "N2 naive overlay, contributions first"
fresh -f ":[$con,$own]"
diff <(tsv "$work/view") <(tsv .) || true
