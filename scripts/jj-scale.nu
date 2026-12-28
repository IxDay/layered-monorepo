#!/usr/bin/env nu
# Time jj-layer on a repo from fixtures/gen-large.nu. Results: docs/jj.md §7
# and docs/scale.md. Needs the release build (`mise run release`) of this
# worktree. It prints an input line (commit, generator options, generated
# commit, layer, view size and view tree), so that runs can be compared.
#
# The script makes its work directory (with a marker file), generates the
# repo there, and deletes the directory at the end (unless --keep).

use watchman.nu

const MARKER = ".jj-scale-work"

# Run jj-layer in a directory. Return wall time (s), CPU time (user + sys, s)
# and max RSS (MB) from /usr/bin/time -l. A failure stops the script.
def --wrapped jj [cwd: path, ...args: string] {
  let r = do { cd $cwd; ^/usr/bin/time -l $env.JJ_LAYER_BIN ...$args } | complete
  if $r.exit_code != 0 {
    error make {msg: $"jj-layer ($args | str join ' ') failed in ($cwd):\n($r.stderr)"}
  }
  let lines = $r.stderr | lines
  # JJ_LAYER_CHECKOUT_PROFILE=1: the parallel check-out prints its times.
  $lines | where ($it | str starts-with "profile: ") | each { print $in } | ignore
  # "  1.23 real  0.90 user  0.20 sys"
  let t = $lines | where ($it | str ends-with " sys") | last | str trim | split row -r '\s+'
  let rss = $lines | where ($it | str contains "maximum resident set size") | last | str trim | split row -r '\s+' | first | into int
  # How the view updates ran (JJ_LAYER_VIEW_LOG; empty for an older binary).
  let log = $env.JJ_LAYER_VIEW_LOG
  let how = if ($log | path exists) { let l = open --raw $log | lines | uniq | str join "; "; rm $log; $l } else { "" }
  {
    secs: ($t.0 | into float)
    cpu: (($t.2 | into float) + ($t.4 | into float) | math round --precision 2)
    rss_mb: ($rss / 1048576 | math round)
    view: $how
  }
}

# Each own source file of the layer in its view, as view paths.
def own-files [repo: path, layer: string] {
  ^$env.LAYER_BIN --repo $repo view $layer
  | lines
  | parse "{path}\t{source}\t{kind}"
  | where kind == own and source == $layer and ($it.path | str contains "/src/")
  | get path
}

# The layer with the biggest view. A tie goes to the last layer ID in sort
# order, so the choice does not depend on the order of the list.
def biggest [repo: path] {
  ^git -C $repo ls-tree -r --name-only main
  | lines
  | where ($it | str ends-with "/LAYER.toml")
  | each {|f| $f | path dirname }
  | each {|l| {layer: $l, files: (^$env.LAYER_BIN --repo $repo view $l | lines | length)} }
  | sort-by files layer
  | last
  | get layer
}

def edit [ws: path, files: list<string>, tag: string] {
  for f in $files {
    $"(open --raw ($ws | path join $f))($tag)\n" | save --force ($ws | path join $f)
  }
}

# Each file of the layer's view: path, source layer, kind.
def view-rows [repo: path, layer: string] {
  ^$env.LAYER_BIN --repo $repo view $layer | lines | parse "{path}\t{source}\t{kind}"
}

# The include closure of a layer at `main`, from the LAYER.toml files.
def closure [repo: path, layer: string] {
  mut seen = []
  mut todo = [$layer]
  while ($todo | is-not-empty) {
    let id = $todo | first
    $todo = $todo | skip 1
    if $id in $seen { continue }
    $seen ++= [$id]
    $todo ++= (^git -C $repo show $"main:($id)/LAYER.toml" | from toml | get -o include | default [])
  }
  $seen
}

# Rewrite a LAYER.toml on disk with `change` applied to its parsed record.
def edit-toml [file: path, change: closure] {
  let r = open --raw $file | from toml
  do $change $r | to toml | save --force $file
}

# A branch `name` on top of main that changes the content of `paths`.
def branch [repo: path, name: string, paths: list<string>] {
  let msg = $"scale: ($name)"
  let head = $"commit refs/heads/($name)\ncommitter t <t@example.invalid> 1767398400 +0000\ndata ($msg | str length)\n($msg)\nfrom refs/heads/main\n"
  let body = $paths | each {|p|
    let data = $"($p)\nchanged\n"
    $"M 100644 inline ($p)\ndata ($data | encode utf8 | bytes length)\n($data)\n"
  } | str join
  $head + $body | ^git -C $repo fast-import --quiet
}

# Stop unless `bin` was built from the sources of `root`, after their last
# change. Cargo's `<bin>.d` file lists the sources of the binary. A shared
# target dir can hold a binary of another worktree.
def check-bin [bin: path, root: path] {
  let dep = $"($bin).d"
  if not ($bin | path exists) or not ($dep | path exists) {
    error make {msg: $"no ($bin) or ($dep); run `mise run release`"}
  }
  let srcs = open --raw $dep | str trim | split row -r ':\s' | get 1 | split row -r '(?<!\\)\s+' | str replace --all '\ ' ' '
  let other = $srcs | where not ($it | str starts-with $"($root)/")
  if ($other | is-not-empty) {
    error make {msg: $"($bin) is built from another tree \(($other | first)\); set CARGO_TARGET_DIR or --bin to a target dir of ($root)"}
  }
  let built = ls -l $bin | get 0.modified
  let newer = $srcs | where {|p| not ($p | path exists) or (ls -l $p | get 0.modified) > $built }
  if ($newer | is-not-empty) { error make {msg: $"($bin) is older than ($newer | first); run `mise run release`"} }
}

def du-mb [dir: path] {
  ^du -sk $dir | split row "\t" | first | into int | $in / 1024 | math round
}

def main [
  --work: path # Work directory; must not exist. Default: .work.noindex/jj-scale
  --files: int = 100000 # Own files in the generated repo
  --layers: int = 50 # Layers in the generated repo
  --seed: int = 1
  --layer: string # Layer to measure. Default: the layer with the biggest view (tie: last layer ID)
  --keep # Keep the work directory
  --bin: path # Directory with jj-layer and layer. Default: <cargo target>/release
  --switch: string = "5000,20000" # Changed view files of the switch steps, comma-separated
  --fsmonitor # Use watchman (fsmonitor.backend) through a private daemon
  --clone-from # Also time `layer-add ws2 --from ws` (APFS clone) after the first check-out
  --first-checkout: string # Thread counts, comma-separated: time the first check-out of a new workspace with each (1: jj's own path)
  --checkout-only # Stop after the first check-out steps
] {
  let switch = $switch | split row "," | each { into int }
  let root = $env.FILE_PWD | path dirname
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  let bin = $bin | default ($target | path join release) | path expand
  $env.JJ_LAYER_BIN = $bin | path join jj-layer
  $env.LAYER_BIN = $bin | path join layer
  check-bin $env.JJ_LAYER_BIN $root
  check-bin $env.LAYER_BIN $root
  let head = ^git -C $root rev-parse --short=12 HEAD | str trim
  let dirty = if (^git -C $root status --porcelain --untracked-files=no | is-empty) { "" } else { "+dirty" }
  let layer_note = if $layer == null { "default: biggest view" } else { "from --layer" }

  let work = $work | default ($root | path join .work.noindex jj-scale) | path expand
  if ($work | path exists) { error make {msg: $"($work) exists; remove it first"} }
  mkdir $work
  touch ($work | path join $MARKER)
  $env.JJ_CONFIG = $work | path join jj.toml
  $env.JJ_LAYER_VIEW_LOG = $work | path join view.log
  "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n" | save $env.JJ_CONFIG
  let wm = if $fsmonitor {
    "[fsmonitor]\nbackend = \"watchman\"\n" | save --append $env.JJ_CONFIG
    # Watch root: the closest directory with a .watchmanconfig or a .git.
    # Without this file, it is the checkout of this repo.
    "{}" | save ($work | path join .watchmanconfig)
    watchman start
  }
  let cleanup = {||
    if $wm != null { watchman stop $wm }
    if not $keep and ($work | path join $MARKER | path exists) { rm -r $work }
  }

  try {
    let gen = $work | path join gen
    let secs_gen = (timeit { ^nu ($root | path join fixtures gen-large.nu) $gen --files $files --layers $layers --seed $seed }) / 1sec | math round
    let n = ^git -C $gen ls-tree -r main | lines | length
    let gen_commit = ^git -C $gen rev-parse --short=12 main | str trim
    let layer = $layer | default { biggest $gen }
    let own = own-files $gen $layer
    if ($own | length) < 100 { error make {msg: $"($layer) has fewer than 100 own files"} }
    let rows_view = view-rows $gen $layer
    let view_files = $rows_view | length

    # An unborn HEAD: `jj git init` then checks out nothing in `mono`. Its
    # sparse patterns are empty, so `new main` writes no files there.
    ^git -C $gen symbolic-ref HEAD refs/heads/jj-scale-unborn
    let mono = $work | path join mono
    let ws = $work | path join ws
    mut rows = []
    $rows ++= [({step: "jj git init --git-repo (import)"} | merge (jj $work git init $"--git-repo=($gen)" mono))]
    jj $mono sparse set --clear | ignore
    jj $mono new main | ignore
    $rows ++= [({step: "baseline: status, default ws, no files"} | merge (jj $mono status))]
    $rows ++= [({step: $"layer-add ws ($layer)"} | merge (jj $mono layer-add ../ws $layer))]
    $rows ++= [({step: "new main (initial check-out)"} | merge (jj $ws new main))]
    # The view tree of main, from the layer state of the workspace.
    let view_tree = open --raw ($ws | path join .jj working_copy layer_state) | lines | where ($it | str starts-with "view ") | first | str substring 5..16
    let input = $"input: worktree ($head)($dirty); gen --files ($files) --layers ($layers) --seed ($seed) -> main ($gen_commit), ($n) files; layer ($layer) \(($layer_note)\); view ($view_files) files, tree ($view_tree)"
    print $input
    let on_disk = glob $"($ws)/**/*" --no-dir --exclude [".jj/**"] | length
    $rows ++= [({step: "status, no edits"} | merge (jj $ws status))]
    $rows ++= [({step: "status, no edits (again)"} | merge (jj $ws status))]
    if $clone_from {
      # A second workspace of the layer, cloned from the clean `ws`.
      let ws2 = $work | path join ws2
      $rows ++= [({step: "layer-add ws2 --from ws (clone)"} | merge (jj $ws layer-add ../ws2 --from .))]
      let st = do { cd $ws2; ^$env.JJ_LAYER_BIN status } | complete
      if not ($st.stdout | str contains "The working copy has no changes") { error make {msg: $"ws2 shows changes:\n($st.stdout)($st.stderr)"} }
      $rows ++= [({step: "status in ws2, no edits"} | merge (jj $ws2 status))]
      let same = {|w| do { cd $w; ^$env.JJ_LAYER_BIN log --no-graph -r "@-" -T commit_id } }
      if (do $same $ws) != (do $same $ws2) { error make {msg: "ws2 is not on the parent of ws"} }
    }
    if $first_checkout != null {
      # One new workspace per thread count, one at a time. Each must be
      # clean, and its disk must give the same Git tree (modes, symlinks).
      mut disk_trees = []
      for t in ($first_checkout | split row "," | each { into int }) {
        let name = $"wsc($t)"
        let w = $work | path join $name
        jj $mono layer-add $"../($name)" $layer | ignore
        let r = with-env {JJ_LAYER_CHECKOUT_THREADS: ($t | into string)} { jj $w new main }
        $rows ++= [({step: $"first check-out, ($t) threads"} | merge $r)]
        let st = do { cd $w; ^$env.JJ_LAYER_BIN status } | complete
        if not ($st.stdout | str contains "The working copy has no changes") { error make {msg: $"($name) shows changes:\n($st.stdout)($st.stderr)"} }
        $rows ++= [({step: $"status after it, ($t) threads"} | merge (jj $w status))]
        let git_dir = ^git -C $gen rev-parse --absolute-git-dir | str trim
        let tree = with-env {GIT_INDEX_FILE: ($work | path join $"($name).index")} {
          do { cd $w; ^git --git-dir $git_dir --work-tree . add -A -- . ":(exclude).jj" }
          ^git --git-dir $git_dir write-tree | str trim
        }
        $disk_trees ++= [{threads: $t, disk_tree: $tree}]
        jj $mono workspace forget $name | ignore
        rm -r $w
      }
      print $input
      print ($disk_trees | table)
      print ($rows | select step secs cpu rss_mb view)
      if ($disk_trees | get disk_tree | uniq | length) != 1 { error make {msg: "the disk trees differ"} }
      if $checkout_only {
        do $cleanup
        return
      }
    }

    edit $ws ($own | first 1) "edit 1"
    $rows ++= [({step: "status, 1 file edited (snapshot)"} | merge (jj $ws status))]
    $rows ++= [({step: "commit -m one"} | merge (jj $ws commit -m one))]
    edit $ws ($own | first 100) "edit 100"
    $rows ++= [({step: "status, 100 files edited (snapshot)"} | merge (jj $ws status))]
    $rows ++= [({step: "commit -m hundred"} | merge (jj $ws commit -m hundred))]

    $rows ++= [({step: "new (same tree)"} | merge (jj $ws new))]
    $rows ++= [({step: "new main- (check-out, other tree)"} | merge (jj $ws new "main-"))]
    $rows ++= [({step: "edit one (2 commits that touch the layer)"} | merge (jj $ws edit 'description(exact:"one\n")'))]
    $rows ++= [({step: "edit hundred"} | merge (jj $ws edit 'description(exact:"hundred\n")'))]
    $rows ++= [({step: "edit one (again)"} | merge (jj $ws edit 'description(exact:"one\n")'))]

    # The edits landed: 1 and 100 repo paths, and the disk is the view of `one`.
    let changed = {|rev| do { cd $ws; ^$env.JJ_LAYER_BIN diff --summary -r $"description\(exact:\"($rev)\\n\"\)" } | lines | length }
    if (do $changed one) != 1 or (do $changed hundred) != 100 { error make {msg: "edits did not land as expected"} }
    let f = $ws | path join ($own | first)
    if not (open --raw $f | str ends-with "edit 1\n") or (open --raw $f | str contains "edit 100") { error make {msg: "disk is not the view of `one`"} }

    # Git tree IDs of the scripted commits: equal outputs before and after
    # a change of jj-layer give equal IDs (same seed, same edits).
    let tree_of = {|rev|
      let id = do { cd $ws; ^$env.JJ_LAYER_BIN log --no-graph -r $"description\(exact:\"($rev)\\n\"\)" -T commit_id }
      ^git -C $gen rev-parse $"($id)^{tree}" | str trim
    }
    print $"trees: one (do $tree_of one), hundred (do $tree_of hundred)"

    # Metadata changes. A and B are lower files (own files of an included
    # layer, no contribution yet).
    let lower = $rows_view | where kind == own and source != $layer and ($it.path | str contains "/src/") | get path
    let a = $lower | first
    let b = $lower | get 1
    jj $ws new | ignore
    $rows ++= [({step: "layer-override A (contrib.toml)"} | merge (jj $ws layer-override $a))]
    $rows ++= [({step: "layer-whiteout B (contrib.toml)"} | merge (jj $ws layer-whiteout $b))]
    jj $ws commit -m meta1 | ignore
    rm ($ws | path join $a)
    $rows ++= [({step: "status after delete of A (removes the override)"} | merge (jj $ws status))]
    jj $ws commit -m meta2 | ignore
    let toml = $ws | path join $layer LAYER.toml
    edit-toml $toml {|r| $r | upsert owners (($r.owners? | default []) ++ ["@scale"]) }
    $rows ++= [({step: "status after LAYER.toml: owners"} | merge (jj $ws status))]
    jj $ws commit -m owners | ignore
    let own0 = $own | first
    edit-toml $toml {|r| $r | upsert sealed (($r.sealed? | default []) ++ [$own0]) }
    $rows ++= [({step: "status after LAYER.toml: sealed"} | merge (jj $ws status))]
    jj $ws commit -m sealed | ignore
    # Include a layer that is in the closure already: same view, new include.
    let direct = ^git -C $gen show $"main:($layer)/LAYER.toml" | from toml | get -o include | default []
    let deep = closure $gen $layer | where $it != $layer and $it not-in $direct
    if ($deep | is-not-empty) {
      edit-toml $toml {|r| $r | upsert include ($direct ++ [($deep | first)]) }
      $rows ++= [({step: "status after LAYER.toml: include"} | merge (jj $ws status))]
      jj $ws commit -m include | ignore
    }
    let metas = [meta1 meta2 owners sealed] ++ (if ($deep | is-not-empty) { [include] } else { [] })
    print $"trees: ($metas | each {|m| $'($m) (do $tree_of $m)' } | str join ', ')"
    $rows ++= [({step: "new main (back over the metadata changes)"} | merge (jj $ws new main))]

    # Switches between main and a branch that changes N view files. With
    # JJ_LAYER_PATCH_LIMIT (if the binary reads it), force each way.
    let changeable = $rows_view | where kind == own and ($it.path | str contains "/src/") | get path
    for k in $switch {
      if ($changeable | length) < $k { print $"skip switch ($k): ($changeable | length) files"; continue }
      branch $gen $"big($k)" ($changeable | first $k)
    }
    jj $mono git import | ignore
    for k in ($switch | where $it <= ($changeable | length)) {
      for mode in [[name limit]; [default ""] [incremental "100000000"] [full "0"]] {
        # Empty: the default limit.
        $env.JJ_LAYER_PATCH_LIMIT = $mode.limit
        $rows ++= [({step: $"new big($k) \(switch, ($k) paths, ($mode.name)\)"} | merge (jj $ws new $"big($k)"))]
        $rows ++= [({step: $"new main \(switch, ($k) paths, ($mode.name)\)"} | merge (jj $ws new main))]
      }
    }
    print $input
    print $"repo: ($n) files, ($layers) layers; layer ($layer): view ($view_files) files, ($on_disk) on disk; generated in ($secs_gen) s"
    print $"disk: gen (du-mb $gen) MB, mono/.jj (du-mb ($mono | path join .jj)) MB, ws (du-mb $ws) MB"
    if $wm != null {
      let u = watchman usage $wm
      print $"watchman daemon: CPU ($u.cpu) s, RSS ($u.rss_mb) MB"
    }
    print ($rows | insert fsmonitor $fsmonitor | select step secs cpu rss_mb fsmonitor view)
  } catch {|e|
    do $cleanup
    error make {msg: $e.msg}
  }
  do $cleanup
}
