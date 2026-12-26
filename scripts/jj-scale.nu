#!/usr/bin/env nu
# Time jj-layer on a repo from fixtures/gen-large.nu. Results: docs/jj.md §7
# and docs/scale.md. Needs the release build (`mise run release`).
#
# The script makes its work directory (with a marker file), generates the
# repo there, and deletes the directory at the end (unless --keep).

const MARKER = ".jj-scale-work"

# Run jj-layer in a directory. Return wall time (s), CPU time (user + sys, s)
# and max RSS (MB) from /usr/bin/time -l. A failure stops the script.
def --wrapped jj [cwd: path, ...args: string] {
  let r = do { cd $cwd; ^/usr/bin/time -l $env.JJ_LAYER_BIN ...$args } | complete
  if $r.exit_code != 0 {
    error make {msg: $"jj-layer ($args | str join ' ') failed in ($cwd):\n($r.stderr)"}
  }
  let lines = $r.stderr | lines
  # "  1.23 real  0.90 user  0.20 sys"
  let t = $lines | where ($it | str ends-with " sys") | last | str trim | split row -r '\s+'
  let rss = $lines | where ($it | str contains "maximum resident set size") | last | str trim | split row -r '\s+' | first | into int
  {
    secs: ($t.0 | into float)
    cpu: (($t.2 | into float) + ($t.4 | into float) | math round --precision 2)
    rss_mb: ($rss / 1048576 | math round)
  }
}

# Each own source file of the layer in its view, as view paths.
def own-files [repo: path, layer: string] {
  ^layer --repo $repo view $layer
  | lines
  | parse "{path}\t{source}\t{kind}"
  | where kind == own and source == $layer and ($it.path | str contains "/src/")
  | get path
}

# The layer with the biggest view.
def biggest [repo: path] {
  ^git -C $repo ls-tree -r --name-only main
  | lines
  | where ($it | str ends-with "/LAYER.toml")
  | each {|f| $f | path dirname }
  | each {|l| {layer: $l, files: (^layer --repo $repo view $l | lines | length)} }
  | sort-by files
  | last
  | get layer
}

def edit [ws: path, files: list<string>, tag: string] {
  for f in $files {
    $"(open --raw ($ws | path join $f))($tag)\n" | save --force ($ws | path join $f)
  }
}

def du-mb [dir: path] {
  ^du -sk $dir | split row "\t" | first | into int | $in / 1024 | math round
}

def main [
  --work: path # Work directory; must not exist. Default: .work/jj-scale
  --files: int = 100000 # Own files in the generated repo
  --layers: int = 50 # Layers in the generated repo
  --seed: int = 1
  --layer: string # Layer to measure. Default: the layer with the biggest view
  --keep # Keep the work directory
  --bin: path # Directory with jj-layer and layer. Default: <cargo target>/release
] {
  let root = $env.FILE_PWD | path dirname
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  let bin = $bin | default ($target | path join release) | path expand
  $env.PATH = $env.PATH | prepend $bin
  $env.JJ_LAYER_BIN = $bin | path join jj-layer
  if not ($env.JJ_LAYER_BIN | path exists) { error make {msg: "no release jj-layer; run `mise run release`"} }

  let work = $work | default ($root | path join .work jj-scale) | path expand
  if ($work | path exists) { error make {msg: $"($work) exists; remove it first"} }
  mkdir $work
  touch ($work | path join $MARKER)
  $env.JJ_CONFIG = $work | path join jj.toml
  "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n" | save $env.JJ_CONFIG

  try {
    let gen = $work | path join gen
    let secs_gen = (timeit { ^nu ($root | path join fixtures gen-large.nu) $gen --files $files --layers $layers --seed $seed }) / 1sec | math round
    let n = ^git -C $gen ls-tree -r main | lines | length
    let layer = $layer | default { biggest $gen }
    let own = own-files $gen $layer
    if ($own | length) < 100 { error make {msg: $"($layer) has fewer than 100 own files"} }
    let view_files = ^layer --repo $gen view $layer | lines | length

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
    let on_disk = glob $"($ws)/**/*" --no-dir --exclude [".jj/**"] | length
    $rows ++= [({step: "status, no edits"} | merge (jj $ws status))]
    $rows ++= [({step: "status, no edits (again)"} | merge (jj $ws status))]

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
    print $"repo: ($n) files, ($layers) layers; layer ($layer): view ($view_files) files, ($on_disk) on disk; generated in ($secs_gen) s"
    print $"disk: gen (du-mb $gen) MB, mono/.jj (du-mb ($mono | path join .jj)) MB, ws (du-mb $ws) MB"
    print ($rows | select step secs cpu rss_mb)
  } catch {|e|
    if not $keep and ($work | path join $MARKER | path exists) { rm -r $work }
    error make {msg: $e.msg}
  }
  if not $keep and ($work | path join $MARKER | path exists) { rm -r $work }
}
