#!/usr/bin/env nu
# Build the Phase 0 fixture repo (spec/layers.md). Deterministic: same
# content, dates and author give the same blob and commit IDs each run.
#
#   core            base layer: slot, drop-in dir, sealed file
#   platform        includes core (read-only), overrides core/config.yaml
#   platform/web    nested layer, includes platform
#   product         includes platform/web: slot fill, drop-in, whiteout
#   vault           secret (readers), includes core, overrides core/legacy.txt
#
# Commit 2 changes core/config.yaml, so the platform override is stale (W1).

# Write each file of a path -> content record; each file ends with a newline.
def put [files: record] {
  $files | transpose path content | each {|f|
    mkdir ($f.path | path dirname)
    $"($f.content)\n" | save --force $f.path
  } | ignore
}

def blob [path: string] {
  ^git hash-object $path | str trim
}

def main [
  out?: path # Output directory. Default: .work.noindex/fixture
] {
  let out = $out | default ($env.FILE_PWD | path join .. .work.noindex fixture) | path expand
  if ($out | path exists) {
    if not ($out | path join .git fixture | path exists) {
      error make {msg: $"refusing to delete ($out): this script did not create it"}
    }
    rm -r $out
  }
  mkdir $out
  cd $out

  $env.GIT_AUTHOR_NAME = "fixture"
  $env.GIT_AUTHOR_EMAIL = "fixture@example.invalid"
  $env.GIT_COMMITTER_NAME = "fixture"
  $env.GIT_COMMITTER_EMAIL = "fixture@example.invalid"
  $env.GIT_AUTHOR_DATE = "2026-01-01T00:00:00Z"
  $env.GIT_COMMITTER_DATE = "2026-01-01T00:00:00Z"
  ^git init -q -b main
  ^git config commit.gpgsign false
  touch .git/fixture

  put {
    core/LAYER.toml: 'include  = []
readonly = []
owners   = ["@core-team"]
slots    = ["core/branding/logo.txt"]
dropins  = ["core/conf.d"]
sealed   = ["core/LICENSE"]'
    core/LICENSE: 'core license'
    core/config.yaml: "log: text\nworkers: 4\nport: 8080"
    core/legacy.txt: 'old feature'
    core/branding/logo.txt: 'default logo'
    core/conf.d/10-core.conf: 'core=1'
  }

  put {
    platform/LAYER.toml: 'include  = ["core"]
readonly = ["core"]
owners   = ["@platform-team"]'
    platform/server.txt: 'platform server'
    platform/.layer/tree/core/config.yaml: "log: json\nworkers: 4\nport: 8080"
    platform/.layer/contrib.toml: $"[[override]]\npath = \"core/config.yaml\"\nbase = \"(blob core/config.yaml)\""
    platform/web/LAYER.toml: 'include  = ["platform"]
owners   = ["@web-team"]'
    platform/web/app.txt: 'web app'
  }

  put {
    product/LAYER.toml: 'include  = ["platform/web"]
owners   = ["@product-team"]'
    product/main.txt: 'product main'
    product/.layer/tree/core/branding/logo.txt: 'product logo'
    product/.layer/tree/core/conf.d/20-product.conf: 'product=1'
    product/.layer/contrib.toml: $"[[whiteout]]\npath = \"core/legacy.txt\"\nbase = \"(blob core/legacy.txt)\""
  }

  put {
    vault/LAYER.toml: 'include  = ["core"]
owners   = ["@vault-team"]
readers  = ["@vault-team"]'
    vault/keys.txt: 'vault keys'
    vault/.layer/tree/core/legacy.txt: 'vault legacy'
    vault/.layer/contrib.toml: $"[[override]]\npath = \"core/legacy.txt\"\nfrom = \"core\"\nbase = \"(blob core/legacy.txt)\""
  }

  ^git add -A
  ^git commit -q -m "fixture: initial layers"

  # Commit 2: core changes the overridden file -> platform override is stale.
  $env.GIT_AUTHOR_DATE = "2026-01-02T00:00:00Z"
  $env.GIT_COMMITTER_DATE = "2026-01-02T00:00:00Z"
  put {core/config.yaml: "log: text\nworkers: 4\nport: 9090"}
  ^git commit -q -am "core: change port"

  print $out
}
