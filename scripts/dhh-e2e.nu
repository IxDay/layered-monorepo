#!/usr/bin/env nu
# End-to-end test of the tree clone (spec §3.5) on the DHHwasRight fixture
# (scripts/dhh-fixture.nu): a partial clone over file:// with the sparse
# index and no layer directory on disk, `layer ls`, then `layer enter` of
# a repo (leaf), of brocanth (middle) and of one brocanth crate (third
# level) by a path that is not on disk yet. Each step checks the files on
# disk, the local blobs and that the index stays sparse, and prints the
# time.
# Offline when the fetch cache has all pins.

use noindex.nu
use jj-tree.nu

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
  git-in $repo ls-files --sparse -t | lines | where {|l| $l | str starts-with "H " } | length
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

# The directories above a path, from the top ("" is the top directory).
def ancestors [path: string] {
  let parts = $path | path split | drop 1
  [""] | append (0..<($parts | length) | each {|i| $parts | first ($i + 1) | path join })
}

# `layer ls` of a path: one record per line.
def layer-ls [bin: path, clone: path, path: string] {
  ^$bin --repo $clone ls ($clone | path join $path) | lines | parse "{state}\t{layer}"
}

# The sparse directory entries of the index: none if Git expanded it.
def sparse-dirs [repo: path] {
  git-in $repo ls-files --sparse | lines | where {|l| $l | str ends-with "/" } | length
}

def main [
  --work: path    # Work folder. Default: .work.noindex/dhh at the repo top
  --bin: path     # The layer binary. Default: $CARGO_TARGET_DIR/release/layer, else target/release/layer
  --jj: path      # Also run the jj steps (scripts/jj-tree.nu) with this jj-layer binary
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
  let layers = 1 + $pins_count + ($crates | length)

  mut steps = []
  mut entered = []
  let actions = [
    [name layer];
    ["clone" ""]
    ["enter jt (leaf)" $"($org)/jt"]
    ["layer ls at the top" ""]
    ["enter brocanth (middle)" $"($org)/brocanth"]
    ["enter one crate" $crate]
  ]
  for a in $actions {
    let t0 = date now
    if $a.name == "clone" {
      ^$bin clone --no-fsmonitor $"file://($mono)" $clone
    } else if ($a.name | str starts-with "layer ls") {
      let ls = layer-ls $bin $clone ""
      check (($ls | length) == $layers) $"layer ls: ($ls | length) layers, want ($layers)"
      check (($ls | where state == entered | get layer) == $entered) $"layer ls: entered ($ls | where state == entered | get layer)"
    } else {
      # The layer directory is not on disk yet: enter it by path.
      let out = ^$bin --repo $clone enter ($clone | path join $a.layer) | complete
      check ($out.exit_code == 0) $"enter ($a.layer): ($out.stderr)"
      check ($out.stdout | lines | any {|l| $l == $a.layer }) $"enter ($a.layer) prints it: ($out.stdout)"
      $entered = ($entered | append $a.layer | uniq)
    }
    let secs = ((date now) - $t0) / 1sec
    if $a.name == "clone" {
      touch ($clone | path join .git dhh-e2e)
      # No layer directory on disk; `layer ls` lists all layers as out.
      check (not ($clone | path join $org | path exists)) "no org directory after clone"
      let ls = layer-ls $bin $clone ""
      check (($ls | length) == $layers and ($ls | all {|l| $l.state == out })) $"layer ls after clone: ($ls | length) layers"
      print $"clone: no layer directory on disk; layer ls lists ($ls | length) layers, all out"
    }

    # The files of the entered layers and the direct files of the
    # directories above them (cone mode), and nothing else: on disk and in
    # the object store. The index stays sparse.
    let parents = [""] | append ($entered | each {|l| ancestors $l } | flatten) | uniq
    let want = $files | where {|f| $f.layer in $entered or ($f.path | path dirname) in $parents }
    let want_blobs = $want | get oid | uniq | sort
    let blobs = local-blobs $clone
    let n = present $clone
    let sparse = sparse-dirs $clone
    check ($n == ($want | length)) $"($a.name): ($n) files on disk, want ($want | length)"
    check (($blobs | sort) == $want_blobs) $"($a.name): ($blobs | length) local blobs, want ($want_blobs | length)"
    check ((git-in $clone status --porcelain | str trim) == "") $"($a.name): git status is not clean"
    check ($sparse > 0) $"($a.name): the index is not sparse"
    $steps = ($steps | append {step: $a.name, seconds: ($secs | math round --precision 3), files: $n, blobs: ($blobs | length), "sparse dirs": $sparse})
  }

  # Middle layer: its own files yes, the other crates no.
  let crate_dirs = ls ($clone | path join $org brocanth crates) | where type == dir | get name | each {|d| $d | path basename }
  check ($crate_dirs == [($crate | path basename)]) $"crate directories on disk: ($crate_dirs)"
  check (($clone | path join $org brocanth Cargo.toml | path exists)) "brocanth/Cargo.toml is checked out"
  let ls = layer-ls $bin $clone $"($org)/brocanth"
  check (($ls | first) == {state: entered, layer: $"($org)/brocanth"}) $"layer ls brocanth: ($ls | first)"
  check (($ls | where state == out | length) == ($crates | length) - 1) "layer ls: the other crates are out"
  check ((layer-ls $bin $clone $org | first) == {state: out, layer: $org}) "the org layer is not entered"

  # Leave the crate: its files and its directory go.
  let t0 = date now
  let out = ^$bin --repo $clone leave ($clone | path join $crate) | complete
  let secs = ((date now) - $t0) / 1sec
  check ($out.exit_code == 0 and ($out.stdout | str trim) == $crate) $"leave: ($out)"
  check (not ($clone | path join $crate | path exists)) "the crate directory is gone after leave"
  check ((git-in $clone status --porcelain | str trim) == "") "git status is clean after leave"
  $steps = ($steps | append {step: "leave the crate", seconds: ($secs | math round --precision 3), files: (present $clone), blobs: (local-blobs $clone | length), "sparse dirs": (sparse-dirs $clone)})

  print $"tree: ($files | length) files, ($layers) layers \(1 org, ($pins_count) repos, ($crates | length) crates); crate: ($crate)"
  print $"index: (ls ($clone | path join .git index) | get size.0 | into int) bytes, (git-in $clone ls-files --sparse | lines | length) entries"
  print ($steps | table --index false)
  if $jj != null {
    let r = jj-tree steps ($jj | path expand) $mono ($work | path join jj-e2e) $"($org)/jt" [$"($org)/brocanth" $crate] $crate $layers --top $org --include [$"($org)/jt" $crate]
    print $"jj: ($r.files) files in the workspace, working-copy state ($r.state_bytes) bytes \(tree_state ($r.tree_state_bytes)), ($r.blobs) local blobs, layer-ls output sha256 ($r.ls_sha256)"
    print ($r.rows | table --index false)
  }
}
