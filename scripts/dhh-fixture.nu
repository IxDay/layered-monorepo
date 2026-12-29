#!/usr/bin/env nu
# Build the DHHwasRight tree fixture: one local monorepo from the pinned
# repos of the public GitHub org DHHwasRight (fixtures/dhh/repos.toml).
#
#   DHHwasRight/                     org layer (the root of the tree)
#   DHHwasRight/<repo>/              one layer per repo
#   DHHwasRight/brocanth/crates/<c>/ one sub-layer per crate
#
# Each repo is a snapshot: its tree at the pinned commit, with no history.
# The fetch cache (<work>/cache.git) keeps the pinned commits with depth 1,
# so a second run is offline. The monorepo is one commit with fixed dates,
# so the same pins give the same commit ID. It goes to <work>/mono.git, a
# bare repo that serves partial clones (uploadpack.allowFilter).

use noindex.nu

def --wrapped git-in [dir: path, ...args: string] {
  ^git -C $dir ...$args
}

# The tree entries of type tree directly below `rev:dir`.
def subdirs [cache: path, rev: string, dir: string] {
  git-in $cache ls-tree -z -d --name-only $"($rev):($dir)"
  | split row (char nul)
  | where {|d| $d != "" }
}

def main [
  --work: path    # Work folder. Default: .work.noindex/dhh at the repo top
  --pins: path    # Pin file. Default: fixtures/dhh/repos.toml
  --offline       # Fail if a pinned commit is not in the cache
] {
  let top = $env.FILE_PWD | path dirname
  let work = $work | default (noindex root $top | path join dhh) | path expand
  let pins = open ($pins | default ($top | path join fixtures dhh repos.toml))
  mkdir $work
  let cache = $work | path join cache.git
  if not ($cache | path exists) {
    ^git init -q --bare $cache
    touch ($cache | path join dhh-cache)
  }
  if not ($cache | path join dhh-cache | path exists) {
    error make {msg: $"($cache) exists and this script did not create it"}
  }

  # 1. Fetch each pinned commit that the cache does not have (depth 1).
  let repos = $pins.repos | transpose name sha
  for r in $repos {
    let have = (git-in $cache cat-file -e $"($r.sha)^{commit}" | complete).exit_code == 0
    if not $have {
      if $offline {
        error make {msg: $"($r.name) ($r.sha) is not in the cache: run without --offline"}
      }
      print $"fetch ($r.name) ($r.sha)"
      git-in $cache fetch -q --depth 1 --no-tags $"($pins.url)/($r.name).git" $r.sha
    }
    git-in $cache update-ref $"refs/dhh/pin-($r.name)" $r.sha
  }

  # 2. Build the monorepo tree in a temporary index of the cache.
  let index = $work | path join mono.index
  rm -f $index
  let org = $pins.org
  let layer_files = (
    [[path content];
     [$"($org)/LAYER.toml" $"# The org layer: the root of the tree of repos.\ninclude = []\n"]
     [$"($org)/README.md" $"# ($org)\n\nPublic repos of the GitHub org ($org), one layer each.\nPins: fixtures/dhh/repos.toml in layered-monorepo.\n"]]
    | append ($repos | each {|r|
      {path: $"($org)/($r.name)/LAYER.toml", content: $"# Repo ($r.name) at ($r.sha).\ninclude = []\n"}
    })
    | append ($pins.nested | each {|n|
      let repo = $n | path split | first
      let sha = $pins.repos | get $repo
      let rest = $n | path split | skip 1 | path join
      subdirs $cache $sha $rest | each {|d|
        {path: $"($org)/($n)/($d)/LAYER.toml", content: $"# Sub-layer ($n)/($d).\ninclude = []\n"}
      }
    } | flatten)
  )
  # read-tree and update-index want a work tree; they do not touch it.
  let empty = $work | path join empty-worktree
  mkdir $empty
  with-env {GIT_INDEX_FILE: $index, GIT_WORK_TREE: $empty} {
    for r in $repos {
      git-in $cache read-tree $"--prefix=($org)/($r.name)/" $"($r.sha)^{tree}"
    }
    for f in $layer_files {
      let oid = $f.content | git-in $cache hash-object -w --stdin | str trim
      git-in $cache update-index --add --cacheinfo $"100644,($oid),($f.path)"
    }
  }
  let tree = with-env {GIT_INDEX_FILE: $index} { git-in $cache write-tree | str trim }
  rm -f $index
  let msg = $"Import ($org) at the pins of fixtures/dhh/repos.toml\n\n($repos | each {|r| $'($r.name) ($r.sha)' } | str join "\n")\n"
  let commit = with-env {
    GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@example.invalid", GIT_AUTHOR_DATE: "2026-12-29T00:00:00Z"
    GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@example.invalid", GIT_COMMITTER_DATE: "2026-12-29T00:00:00Z"
  } { $msg | git-in $cache commit-tree $tree | str trim }
  git-in $cache update-ref refs/mono/main $commit

  # 3. The bare monorepo that clones read from. Rebuilt each run.
  let mono = $work | path join mono.git
  if ($mono | path exists) {
    if not ($mono | path join dhh-mono | path exists) {
      error make {msg: $"refusing to delete ($mono): this script did not create it"}
    }
    rm -r $mono
  }
  ^git init -q --bare -b main $mono
  touch ($mono | path join dhh-mono)
  git-in $mono config uploadpack.allowFilter "true"
  git-in $mono fetch -q $cache refs/mono/main:refs/heads/main

  let files = git-in $mono ls-tree -r --name-only main | lines | length
  print $"monorepo ($mono)"
  print $"commit ($commit), ($files) files, ($layer_files | where {|f| $f.path | str ends-with LAYER.toml } | length) layers"
}
