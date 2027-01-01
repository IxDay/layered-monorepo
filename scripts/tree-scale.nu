#!/usr/bin/env nu
# Scale test of the tree clone (spec §3.5): a generated monorepo with one
# org layer, many repo layers and crate layers in some repos, then `layer
# clone`, `layer enter` of a leaf repo, a middle repo and a crate, `layer
# ls` (or the cd hook of an older binary), `git status` and `layer leave`,
# each timed (wall clock, one run), and the index size after the clone
# and after the enters. With --before, the same steps with a second binary
# (for example the build of origin/main) on the same repo, and the two
# checkouts are compared. With --jj, the same enters in a jj layer
# workspace on a partial clone (scripts/jj-tree.nu).
# Results: docs/scale.md, "Tree clone" and "jj tree clone".
#
# Layout (seeded by the arguments, no randomness):
#
#   org/                       org layer: README.md, .gitignore
#   org/r<i>/                  repo layer: README.md, Cargo.toml, .gitignore,
#                              src/d<k>/f<n>.rs; every 5th includes the repo
#                              before it read-only
#   org/r<i>/crates/c<j>/      2 crate layers in every 3rd repo; c1 includes c0
#
# The script makes its work directory (with a marker file) and deletes each
# clone after its run, and the monorepo at the end (unless --keep).

use noindex.nu
use jj-tree.nu

const MARKER = ".tree-scale-work"

def --wrapped git-in [dir: path, ...args: string] {
  ^git -C $dir ...$args
}

def entry [path: string] {
  let data = $"($path)\n"
  $"M 100644 inline ($path)\ndata ($data | str length)\n($data)\n"
}

def layer-toml [include: list<string>, readonly: list<string>] {
  let list = {|xs| $xs | each {|x| $'"($x)"' } | str join ", " }
  $"include = [(do $list $include)]\nreadonly = [(do $list $readonly)]\n"
}

# The fast-import entries of one layer: its LAYER.toml and `n` own files.
def layer-entries [id: string, toml: string, n: int, kind: string] {
  let head = $"M 100644 inline ($id)/LAYER.toml\ndata ($toml | str length)\n($toml)\n"
  let top = if $kind == "repo" {
    [(entry $"($id)/README.md") (entry $"($id)/Cargo.toml") (entry $"($id)/.gitignore")]
  } else {
    [(entry $"($id)/Cargo.toml")]
  }
  let own = 0..<([0 ($n - ($top | length))] | math max) | each {|f| entry $"($id)/src/d($f mod 16)/f($f).rs" }
  [$head] | append $top | append $own | str join
}

# Generate the bare monorepo `mono` (one commit).
export def generate [mono: path, repos: int, files: int] {
  let crate_repos = 0..<$repos | where {|i| $i mod 3 == 0 } | length
  let layers = 1 + $repos + 2 * $crate_repos
  let per = $files // $layers
  ^git init -q --bare -b main $mono
  touch ($mono | path join tree-scale-mono)
  git-in $mono config uploadpack.allowFilter "true"
  let header = "commit refs/heads/main\ncommitter gen <t@example.invalid> 1767225600 +0000\ndata 9\ngenerate\n"
  let org = (entry "org/README.md") + (entry "org/.gitignore") + $"M 100644 inline org/LAYER.toml\ndata 0\n\n"
  [$header $org]
  | append (0..<$repos | each {|i|
    let id = $"org/r($i)"
    let inc = if $i > 0 and $i mod 5 == 0 { [$"org/r($i - 1)"] } else { [] }
    let repo = layer-entries $id (layer-toml $inc $inc) $per "repo"
    if $i mod 3 == 0 {
      let c0 = layer-entries $"($id)/crates/c0" (layer-toml [] []) $per "crate"
      let c1 = layer-entries $"($id)/crates/c1" (layer-toml [$"($id)/crates/c0"] []) $per "crate"
      $repo + $c0 + $c1
    } else {
      $repo
    }
  })
  | str join
  | git-in $mono fast-import --quiet
  {layers: $layers, files: (git-in $mono ls-tree -r --name-only main | lines | length)}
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

# The checked-out files of a clone (not skip-worktree).
def present [clone: path] {
  git-in $clone ls-files --sparse -t | lines | where {|l| $l | str starts-with "H " } | each {|l| $l | str substring 2.. }
}

# The index of a clone: its size in bytes and its entries (`ls-files
# --sparse`: one entry per sparse directory, not one per file in it).
def index-size [clone: path, point: string] {
  let bytes = ls ($clone | path join .git index) | get size.0 | into int
  let entries = git-in $clone ls-files --sparse | lines | length
  {point: $point, bytes: $bytes, entries: $entries}
}

# Run the steps with one binary. Returns the timings, the index sizes and
# the checkout. A step that the binary does not have (`layer ls`, `enter
# --if-stub`) is left out.
def run-steps [bin: path, mono: path, clone: path] {
  let has_ls = (^$bin --help | lines | any {|l| $l | str trim | str starts-with "ls " })
  let has_hook = (^$bin enter --help | str contains "if-stub")
  let new = (^$bin clone --help | str contains "no-fsmonitor")
  let flags = if $new { ["--no-fsmonitor"] } else { [] }
  let work = $clone | path dirname
  mut rows = []
  mut index = []
  let r = timed $work "clone" { ^$bin clone ...$flags $"file://($mono)" $clone }
  $rows = ($rows | append {step: "layer clone", secs: $r.secs})
  touch ($clone | path join .git $MARKER)
  $index = ($index | append (index-size $clone "after clone"))
  for s in [
    ["enter a leaf repo (org/r1)" "org/r1"]
    ["enter a middle repo (org/r3)" "org/r3"]
    ["enter a crate (org/r3/crates/c1)" "org/r3/crates/c1"]
  ] {
    let r = timed $clone $s.0 { ^$bin --repo $clone enter ($clone | path join $s.1) }
    $rows = ($rows | append {step: $s.0, secs: $r.secs})
    if $s.1 == "org/r1" {
      $index = ($index | append (index-size $clone "after enter org/r1"))
      let st = timed $clone "status" { ^git status --porcelain }
      $rows = ($rows | append {step: "`git status` (first after an enter)", secs: $st.secs})
    }
  }
  if $has_ls {
    let ls = 0..<5 | each { (timed $clone "ls" { ^$bin --repo $clone ls $clone }).secs } | math median
    $rows = ($rows | append {step: "`layer ls` at the top (median of 5)", secs: $ls})
  }
  if $has_hook {
    let hook = 0..<5 | each { (timed ($clone | path join org r1) "hook" { ^$bin enter --if-stub }).secs } | math median
    $rows = ($rows | append {step: "cd hook no-op (`enter --if-stub`, median of 5)", secs: $hook})
  }
  timed $clone "status" { ^git status --porcelain } | ignore
  let st = timed $clone "status" { ^git status --porcelain }
  if ($st.out | str trim) != "" { error make {msg: $"git status is not clean:\n($st.out)"} }
  $rows = ($rows | append {step: "`git status` (warm)", secs: $st.secs})
  # The same with the other value of Git's check for files outside the
  # cone on disk (`layer clone` of main sets true; Git's default is false).
  let flip = ["-c" "sparse.expectFilesOutsideOfPatterns=true" "status" "--porcelain"]
  timed $clone "status" { ^git ...$flip } | ignore
  let st = timed $clone "status" { ^git ...$flip }
  $rows = ($rows | append {step: "`git status` (warm, expectFilesOutsideOfPatterns=true)", secs: $st.secs})
  $index = ($index | append (index-size $clone "after 3 enters"))
  let checkout = present $clone
  let r = timed $clone "leave" { ^$bin --repo $clone leave ($clone | path join org r3 crates c1) }
  $rows = ($rows | append {step: "leave the crate", secs: $r.secs})
  {rows: $rows, index: $index, checkout: $checkout}
}

def remove-clone [clone: path] {
  if ($clone | path exists) {
    if not ($clone | path join .git $MARKER | path exists) {
      error make {msg: $"refusing to delete ($clone): this script did not create it"}
    }
    rm -r $clone
  }
}

def main [
  --work: path          # Work folder. Default: .work.noindex/tree-scale at the repo top
  --repos: int = 3000   # Repo layers under org
  --files: int = 1000000 # About this many files in total
  --bin: path           # The layer binary. Default: $CARGO_TARGET_DIR/release/layer, else target/release/layer
  --before: path        # A second layer binary to time on the same repo
  --keep                # Keep the work folder
  --jj: path            # Also time the jj steps (scripts/jj-tree.nu) with this jj-layer binary
] {
  let top = $env.FILE_PWD | path dirname
  let work = $work | default (noindex root $top | path join tree-scale) | path expand
  let target = $env.CARGO_TARGET_DIR? | default ($top | path join target)
  let bin = $bin | default ($target | path join release layer) | path expand
  if ($work | path exists) {
    if not ($work | path join $MARKER | path exists) {
      error make {msg: $"refusing to use ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join $MARKER)
  let mono = $work | path join mono.git
  let t0 = date now
  let g = generate $mono $repos $files
  print $"generated ($g.files) files, ($g.layers) layers in (((date now) - $t0) / 1sec | math round)s"

  let after = run-steps $bin $mono ($work | path join clone-after)
  remove-clone ($work | path join clone-after)
  mut table = $after.rows | rename step after
  mut index = $after.index | rename point after_bytes after_entries
  if $before != null {
    let b = run-steps ($before | path expand) $mono ($work | path join clone-before)
    remove-clone ($work | path join clone-before)
    $table = ($b.rows | rename step before | join --outer $table step | select step before after)
    $index = ($b.index | rename point before_bytes before_entries | join $index point)
    let extra = $after.checkout | where {|p| $p not-in $b.checkout }
    let missing = $b.checkout | where {|p| $p not-in $after.checkout }
    print $"checkout: before ($b.checkout | length) files, after ($after.checkout | length) files"
    print $"only after: ($extra | str join ', ')"
    if ($missing | is-not-empty) {
      error make {msg: $"files missing after: ($missing | first 20 | str join ', ')"}
    }
  }
  print ($index | table --index false)
  print ($table | table --index false)
  if $jj != null {
    let r = jj-tree steps ($jj | path expand) $mono ($work | path join jj) "org/r1" ["org/r3" "org/r3/crates/c1"] "org/r3/crates/c1" $g.layers --top org --include ["org/r1" "org/r2"]
    print $"jj: ($r.files) files in the workspace, working-copy state ($r.state_bytes) bytes \(tree_state ($r.tree_state_bytes)), ($r.blobs) local blobs, layer-ls output sha256 ($r.ls_sha256)"
    print ($r.rows | table --index false)
  }
  if not $keep { rm -r $work }
}
