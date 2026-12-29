#!/usr/bin/env nu
# End-to-end test of the tree clone (spec §3.5) on the DHHwasRight fixture
# (scripts/dhh-fixture.nu): a partial clone over file:// that shows the
# empty directory of each layer, then `layer enter` of a repo (leaf), of
# brocanth (middle) and of one brocanth crate (third level). Each step
# checks the files on disk and the local blobs, and prints the time.
# Offline when the fetch cache has all pins.

use noindex.nu

def --wrapped git-in [dir: path, ...args: string] {
  ^git -C $dir ...$args
}

# Blob IDs in the local object store (no lazy fetch).
def local-blobs [repo: path] {
  git-in $repo cat-file --batch-all-objects "--batch-check=%(objecttype) %(objectname)" | complete | get stdout
  | lines
  | parse "{type} {oid}"
  | where type == blob
  | get oid
}

# Tracked files that are in the work tree (not skip-worktree).
def present [repo: path] {
  git-in $repo ls-files -t | lines | where {|l| $l | str starts-with "H " } | length
}

# The deepest layer directory at or above `path`.
def owner [path: string, layers: list<string>] {
  $layers | where {|l| $path | str starts-with $"($l)/" } | sort-by {|l| $l | str length } | last
}

# The blobs (path, oid, layer) of the monorepo tree.
def tree-files [mono: path] {
  let files = (
    git-in $mono ls-tree -r -z --full-tree main
    | split row (char nul)
    | where {|e| $e != "" }
    | parse "{mode} {type} {oid}\t{path}"
    | where type == blob
  )
  let layers = $files | where {|f| $f.path | str ends-with "/LAYER.toml" } | get path | each {|p| $p | path dirname }
  $files | insert layer {|f| owner $f.path $layers } | select path oid layer
}

def check [ok: bool, msg: string] {
  if not $ok { error make {msg: $"check failed: ($msg)"} }
}

def main [
  --work: path    # Work folder. Default: .work.noindex/dhh at the repo top
  --bin: path     # The layer binary. Default: $CARGO_TARGET_DIR/release/layer, else target/release/layer
] {
  let top = $env.FILE_PWD | path dirname
  let work = $work | default (noindex root $top | path join dhh) | path expand
  let target = $env.CARGO_TARGET_DIR? | default ($top | path join target)
  let bin = $bin | default ($target | path join release layer) | path expand
  nu ($top | path join scripts dhh-fixture.nu) --work $work
  let mono = $work | path join mono.git
  let clone = $work | path join e2e-clone
  if ($clone | path exists) {
    if not ($clone | path join .git dhh-e2e | path exists) {
      error make {msg: $"refusing to delete ($clone): this script did not create it"}
    }
    rm -r $clone
  }
  let files = tree-files $mono
  let pins = open ($top | path join fixtures dhh repos.toml)
  let org = $pins.org
  let pins_count = $pins.repos | columns | length
  let crates = $files | where {|f| $f.path =~ $'^($org)/brocanth/crates/[^/]+/LAYER.toml$' } | get layer
  let crate = $crates | first
  # `git status` reads the .gitignore of each directory above a layer
  # directory, so the clone fetches these blobs too (spec §3.5).
  let layer_dirs = $files | where {|f| $f.path | str ends-with "/LAYER.toml" } | get layer
  let above = $layer_dirs | each {|d| $d | path split | drop 1 | reduce --fold [] {|p, acc| $acc | append ($acc | last 1 | append $p | path join) } } | flatten | uniq
  let ignores = $files | where {|f| ($f.path | path basename) == ".gitignore" and ($f.path | path dirname) in $above } | get oid

  mut steps = []
  mut entered = []
  let actions = [
    [name layer];
    ["clone" ""]
    ["enter jt (leaf)" $"($org)/jt"]
    ["hook no-op in jt" $"($org)/jt"]
    ["enter brocanth (middle)" $"($org)/brocanth"]
    ["enter one crate" $crate]
  ]
  for a in $actions {
    let t0 = date now
    if $a.name == "clone" {
      ^$bin clone $"file://($mono)" $clone
    } else if ($a.name | str starts-with "hook") {
      let out = do { cd ($clone | path join $a.layer); ^$bin enter --if-stub | complete }
      check ($out.exit_code == 0 and $out.stdout == "" and $out.stderr == "") $"hook no-op: ($out)"
    } else {
      let out = do { cd ($clone | path join $a.layer); ^$bin enter --if-stub | complete }
      check ($out.exit_code == 0) $"enter ($a.layer): ($out.stderr)"
      check ($out.stdout | lines | any {|l| $l == $a.layer }) $"enter ($a.layer) prints it: ($out.stdout)"
      $entered = ($entered | append $a.layer | uniq)
    }
    let secs = ((date now) - $t0) / 1sec
    if $a.name == "clone" {
      touch ($clone | path join .git dhh-e2e)
      # The skeleton: the directory of each repo and each crate, empty.
      let repo_dirs = ls -a ($clone | path join $org) | where type == dir | length
      let crate_dirs = ls ($clone | path join $org brocanth crates) | where type == dir
      let empty = $crate_dirs | where {|d| (ls -a $d.name | length) == 0 } | length
      check ($repo_dirs == ($pins_count)) $"($repo_dirs) repo directories, want ($pins_count)"
      check (($crate_dirs | length) == ($crates | length)) $"($crate_dirs | length) crate directories"
      check ($empty == ($crates | length)) $"($empty) empty crate directories"
      print $"skeleton: ($repo_dirs) repo directories, ($crate_dirs | length) crate directories, all empty"
    }

    # The files of the entered layers, and nothing else: on disk and in
    # the object store (plus the .gitignore blobs above layer directories).
    let want = $files | where {|f| $f.layer in $entered }
    let want_blobs = $want | get oid | append $ignores | uniq | sort
    let blobs = local-blobs $clone
    let n = present $clone
    check ($n == ($want | length)) $"($a.name): ($n) files on disk, want ($want | length)"
    check (($blobs | sort) == $want_blobs) $"($a.name): ($blobs | length) local blobs, want ($want_blobs | length)"
    check ((git-in $clone status --porcelain | str trim) == "") $"($a.name): git status is not clean"
    $steps = ($steps | append {step: $a.name, seconds: ($secs | math round --precision 3), files: $n, blobs: ($blobs | length)})
  }

  # Middle layer: its own files yes, the other crates no.
  let crate_dirs = ls ($clone | path join $org brocanth crates) | where type == dir
  let empty = $crate_dirs | where {|d| (ls -a $d.name | length) == 0 } | length
  check ($empty == ($crates | length) - 1) $"($empty) empty crate directories"
  check (($clone | path join $org brocanth Cargo.toml | path exists)) "brocanth/Cargo.toml is checked out"
  check (not ($clone | path join $org README.md | path exists)) "the org layer is not entered"

  # Leave the crate: its files go, its directory stays.
  let t0 = date now
  let out = ^$bin --repo $clone leave ($clone | path join $crate) | complete
  let secs = ((date now) - $t0) / 1sec
  check ($out.exit_code == 0 and ($out.stdout | str trim) == $crate) $"leave: ($out)"
  check ((ls -a ($clone | path join $crate) | length) == 0) "the crate directory is empty after leave"
  check ((git-in $clone status --porcelain | str trim) == "") "git status is clean after leave"
  $steps = ($steps | append {step: "leave the crate", seconds: ($secs | math round --precision 3), files: (present $clone), blobs: (local-blobs $clone | length)})

  print $"tree: ($files | length) files, (($crates | length) + $pins_count + 1) layers \(1 org, ($pins_count) repos, ($crates | length) crates); crate: ($crate)"
  print $"blobs above layer directories \(.gitignore): ($ignores | uniq | length)"
  print ($steps | table --index false)
}
