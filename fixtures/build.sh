#!/usr/bin/env bash
# Build the Phase 0 fixture repo (spec/layers.md). Deterministic: same
# content, dates and author give the same blob and commit IDs each run.
#
#   core            base layer: slot, drop-in dir, sealed file
#   platform        includes core (read-only), overrides core/config.yaml
#   platform/web    nested layer, includes platform
#   product         includes platform/web: slot fill, drop-in, whiteout
#
# Commit 2 changes core/config.yaml, so the platform override is stale (W1).
set -euo pipefail

out=${1:-"$(cd "$(dirname "$0")/.." && pwd)/.work/fixture"}
rm -rf "$out"
mkdir -p "$out"
cd "$out"

export GIT_AUTHOR_NAME=fixture GIT_AUTHOR_EMAIL=fixture@example.invalid
export GIT_COMMITTER_NAME=fixture GIT_COMMITTER_EMAIL=fixture@example.invalid
export GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z
git init -q -b main
git config commit.gpgsign false

put() { mkdir -p "$(dirname "$1")"; printf '%s\n' "$2" >"$1"; }

# core
put core/LAYER.toml 'include  = []
readonly = []
owners   = ["@core-team"]
slots    = ["core/branding/logo.txt"]
dropins  = ["core/conf.d"]
sealed   = ["core/LICENSE"]'
put core/LICENSE 'core license'
put core/config.yaml 'log: text
workers: 4
port: 8080'
put core/legacy.txt 'old feature'
put core/branding/logo.txt 'default logo'
put core/conf.d/10-core.conf 'core=1'

# platform
put platform/LAYER.toml 'include  = ["core"]
readonly = ["core"]
owners   = ["@platform-team"]'
put platform/server.txt 'platform server'
put platform/.layer/tree/core/config.yaml 'log: json
workers: 4
port: 8080'
put platform/.layer/contrib.toml "[[override]]
path = \"core/config.yaml\"
base = \"$(git hash-object core/config.yaml)\""

# platform/web (nested)
put platform/web/LAYER.toml 'include  = ["platform"]
owners   = ["@web-team"]'
put platform/web/app.txt 'web app'

# product
put product/LAYER.toml 'include  = ["platform/web"]
owners   = ["@product-team"]'
put product/main.txt 'product main'
put product/.layer/tree/core/branding/logo.txt 'product logo'
put product/.layer/tree/core/conf.d/20-product.conf 'product=1'
put product/.layer/contrib.toml "[[whiteout]]
path = \"core/legacy.txt\"
base = \"$(git hash-object core/legacy.txt)\""

git add -A
git commit -q -m "fixture: initial layers"

# Commit 2: core changes the overridden file -> platform override is stale.
export GIT_AUTHOR_DATE=2026-01-02T00:00:00Z GIT_COMMITTER_DATE=2026-01-02T00:00:00Z
put core/config.yaml 'log: text
workers: 4
port: 9090'
git commit -q -am "core: change port"

echo "$out"
