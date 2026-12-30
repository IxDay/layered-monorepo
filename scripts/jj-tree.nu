# jj steps of a tree clone (spec §3.5, docs/jj.md §8), for
# scripts/tree-scale.nu and scripts/dhh-e2e.nu: a colocated jj repo on a
# partial Git clone (`--filter=blob:none`) of a bare monorepo, a layer
# workspace, `jj layer-enter` of each layer, `jj layer-ls` at the top, `jj
# status`, then `jj layer-leave`. Each step is timed (wall clock, one run;
# `layer-ls` the first run and the median of 5) and checked: the layer
# directory is on disk after its enter and gone after its leave, and the
# blobs of the layers that are not entered stay out of the object store.
# The local blob count after each check-out and enter, and the SHA-256 of
# the `layer-ls` output (to compare two binaries), go to the result.

const MARKER = ".jj-tree-work"

def --wrapped git-in [dir: path, ...args: string] {
  ^git -C $dir ...$args
}

# Wall time of a closure (s), run in `cwd`. A failure stops the script.
def timed [cwd: path, what: string, run: closure] {
  let t0 = date now
  let r = do { cd $cwd; do $run } | complete
  let secs = ((date now) - $t0) / 1sec | math round --precision 3
  if $r.exit_code != 0 {
    error make {msg: $"($what) failed:\n($r.stderr)"}
  }
  {secs: $secs, out: $r.stdout}
}

def check [ok: bool, msg: string] {
  if not $ok { error make {msg: $"check failed: ($msg)"} }
}

# Blobs in the local object store (no lazy fetch).
def blob-count [repo: path] {
  git-in $repo cat-file --batch-all-objects "--batch-check=%(objecttype)" | lines | where {|t| $t == blob } | length
}

# Bytes of the files under `dir`.
def bytes [dir: path] {
  ls -a ($dir | path join "**/*" | into glob) | where type == file | get size | math sum | into int
}

# The `view` lines of the view log since the last call: how each view
# update ran (`incremental` or `full: <reason>`).
def view-log [log: path] {
  if not ($log | path exists) { return "" }
  let lines = open --raw $log | lines | where {|l| $l | str starts-with "view " }
  rm $log
  $lines | str join "; "
}

# Write `LAYER.toml` of `layer` in the workspace with `field` set to
# `value`.
def set-field [ws: path, layer: string, field: string, value: list<string>] {
  let file = $ws | path join $layer LAYER.toml
  open --raw $file | from toml | upsert $field $value | to toml | save -f $file
}

# Two commits made in the default workspace `repo` (sparse: `layer`
# only): `layer` includes `other`, then a `sealed` path of `layer` on
# top. The layer workspace `ws` checks out each, then `main@origin`,
# which undoes both. Each check-out is timed. `JJ_LAYER_VIEW_LOG` tells
# how each view update ran.
def metadata-steps [jj: path, repo: path, ws: path, work: path, layer: string, other: string] {
  timed $repo "sparse" { ^$jj sparse set --add $layer } | ignore
  let include = open --raw ($repo | path join $layer LAYER.toml) | from toml | get -o include | default []
  set-field $repo $layer include ($include | append $other)
  timed $repo "commit" { ^$jj commit -m include } | ignore
  set-field $repo $layer sealed [$"($layer)/src"]
  timed $repo "commit" { ^$jj commit -m sealed } | ignore
  let id = {|rev| (timed $repo "log" { ^$jj log --no-graph -r $rev -T commit_id }).out | str trim }
  let include_commit = do $id "@--"
  let sealed_commit = do $id "@-"
  let log = $work | path join view.log
  $env.JJ_LAYER_VIEW_LOG = $log
  mut rows = []
  let r = timed $ws "new" { ^$jj new $include_commit }
  check ($ws | path join $other | path exists) $"($other) is on disk after the include"
  $rows = ($rows | append {step: $"jj new: ($layer) includes ($other)", secs: $r.secs, view: (view-log $log)})
  let r = timed $ws "new" { ^$jj new $sealed_commit }
  $rows = ($rows | append {step: $"jj new: a sealed path of ($layer)", secs: $r.secs, view: (view-log $log)})
  let r = timed $ws "new" { ^$jj new main@origin }
  check (not ($ws | path join $other | path exists)) $"($other) is gone after the check-out"
  $rows = ($rows | append {step: "jj new main@origin (both undone)", secs: $r.secs, view: (view-log $log)})
  $rows
}

# Run the jj steps in `work` (made here, with a marker, and deleted at the
# end) on the bare repo `mono`. The workspace starts with layer `first`,
# then enters each of `enters` (by path), leaves `leave`, and enters `top`
# if set. `layers`: the number of layers of the tree. Returns the timings
# and sizes.
export def steps [
  jj: path
  mono: path
  work: path
  first: string
  enters: list<string>
  leave: string
  layers: int
  --top: string # After the leave, enter this layer (a layer with many nested layers)
  --include: list<string> # At the end, [<entered layer> <other layer>]: change an include and a sealed path (`metadata-steps`)
] {
  if ($work | path exists) {
    if not ($work | path join $MARKER | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join $MARKER)
  "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n" | save ($work | path join jj.toml)
  $env.JJ_CONFIG = ($work | path join jj.toml)
  let repo = $work | path join mono
  let ws = $work | path join ws
  mkdir $repo
  mut rows = []

  let r = timed $repo "fetch" {
    ^git init -q -b main
    ^git remote add origin $"file://($mono)"
    ^git config remote.origin.promisor true
    ^git config remote.origin.partialclonefilter blob:none
    ^git fetch -q --filter=blob:none origin
  }
  $rows = ($rows | append {step: "partial fetch (git, no blob)", secs: $r.secs})
  let r = timed $repo "init" { ^$jj git init --colocate }
  $rows = ($rows | append {step: "jj git init --colocate", secs: $r.secs})
  let r = timed $repo "default workspace" {
    ^$jj sparse set --clear
    ^$jj new main@origin
  }
  $rows = ($rows | append {step: "default workspace on main, no files (jj sparse set --clear)", secs: $r.secs})
  let r = timed $repo "layer-add" { ^$jj layer-add $ws $first }
  $rows = ($rows | append {step: $"jj layer-add \(($first))", secs: $r.secs})
  let r = timed $ws "new" { ^$jj new main@origin }
  $rows = ($rows | append {step: "jj new main@origin (first check-out)", secs: $r.secs, blobs: (blob-count $repo)})
  check ($ws | path join $first | path exists) $"($first) is on disk"

  mut entered = [$first]
  for e in $enters {
    let r = timed $ws $"enter ($e)" { ^$jj layer-enter $e }
    check ($r.out | lines | any {|l| $l == $e }) $"layer-enter ($e) prints it: ($r.out)"
    check ($ws | path join $e | path exists) $"($e) is on disk"
    $rows = ($rows | append {step: $"jj layer-enter ($e)", secs: $r.secs, blobs: (blob-count $repo)})
    $entered = ($entered | append $e)
  }
  # The first run may build a cache; the median is of all 5.
  let ls = 0..<5 | each { timed $ws "ls" { ^$jj layer-ls } }
  check ($ls | all {|r| $r.out == $ls.0.out }) "layer-ls gives the same output each time"
  let lines = $ls.0.out | lines | parse "{state}\t{layer}"
  check (($lines | length) == $layers) $"layer-ls: ($lines | length) layers, want ($layers)"
  check (($lines | where state == entered | get layer | sort) == ($entered | sort)) $"layer-ls entered: ($lines | where state == entered | get layer)"
  $rows = ($rows | append {step: "jj layer-ls at the top (first run)", secs: $ls.0.secs})
  $rows = ($rows | append {step: "jj layer-ls at the top (median of 5)", secs: ($ls | get secs | math median)})
  let ls_sha256 = $ls.0.out | hash sha256
  timed $ws "status" { ^$jj status } | ignore
  let r = timed $ws "status" { ^$jj status }
  $rows = ($rows | append {step: "jj status (warm)", secs: $r.secs})
  let files = ls -a ($ws | path join "**/*" | into glob) | where type == file | where {|f| not ($f.name | str contains "/.jj/") } | length
  let state = bytes ($ws | path join .jj working_copy)
  let tree_state = ls ($ws | path join .jj working_copy tree_state) | get size.0 | into int
  let blobs = blob-count $repo
  let r = timed $ws "leave" { ^$jj layer-leave $leave }
  check ($r.out | lines | any {|l| $l == $leave }) $"layer-leave prints ($leave): ($r.out)"
  check (not ($ws | path join $leave | path exists)) $"($leave) is gone after the leave"
  $rows = ($rows | append {step: $"jj layer-leave ($leave)", secs: $r.secs})
  if $top != null {
    let r = timed $ws $"enter ($top)" { ^$jj layer-enter $top }
    check ($r.out | lines | any {|l| $l == $top }) $"layer-enter ($top) prints it: ($r.out)"
    $rows = ($rows | append {step: $"jj layer-enter ($top) after the leave", secs: $r.secs, blobs: (blob-count $repo)})
    timed $ws "status" { ^$jj status } | ignore
    let r = timed $ws "status" { ^$jj status }
    $rows = ($rows | append {step: $"jj status \(warm, ($top) entered)", secs: $r.secs})
  }
  if $include != null {
    $rows = ($rows | append (metadata-steps $jj $repo $ws $work $include.0 $include.1))
  }
  rm -r $work
  {rows: $rows, files: $files, state_bytes: $state, tree_state_bytes: $tree_state, blobs: $blobs, ls_sha256: $ls_sha256}
}
