#!/usr/bin/env nu
# Tree clone and history depth (spec §7.5): the 1M-file tree of
# scripts/tree-scale.nu, then N synthetic commits on top, and for each N
# the size of a `layer clone` (commits, trees, blobs, pack files) and the
# times of clone, enter, `git status`, `git log`, fetch and merge. With
# --tree0, paired runs of `layer clone` with `--filter=tree:0` and with
# blob:none at each N, with the lazy fetches of each step (trace2).
# With --jj, the jj steps (scripts/jj-tree.nu) at the smallest and the
# largest N. Results: docs/scale.md, "Tree clone and history depth".
#
# History (seeded: each random number comes from a SHA-256 of the seed,
# the commit number and a counter):
#
#   files    98%: min of two uniform draws in 1..10, in one layer
#             2%: 50..500 files, each in its own layer draw (a wide change)
#   layer    80%: Zipf (s = 1) over a fixed permutation of the layers;
#            20%: uniform
#   file     75% modify an existing file, 15% add a new file, 10% delete
#   layers   1 commit in 1,000 also adds a new layer org/x<k>
#
# One linear branch, no merges. The history grows step by step in one
# upstream. After each step the upstream is repacked with bitmaps and a
# commit graph (`git repack -adfb --depth=50 --window=<--window>`, 2
# threads), as a server does. A smaller N than the upstream has gets its
# own upstream with only that prefix. At 10k, one clone before the
# repack shows the effect of the fast-import packs.
#
# Before each timed step: load 10 or more, wait; free disk under 55 GB,
# stop. A run during which the machine slept is discarded; with --tree0
# also a run with a load over 14 after one of its steps.
#
# The script makes its work folder (with a marker file), deletes each
# clone after its run, and the work folder at the end (unless --keep).
# --resume keeps the upstream of a stopped run and grows it from there.

use noindex.nu
use jj-tree.nu
use tree-scale.nu [generate]

const MARKER = ".tree-history-work"
const GB = 1_000_000_000
const U32 = 4294967296
const NO_MAINT = ["-c" "maintenance.auto=false" "-c" "gc.auto=0"]
# Start a timed step only under this 1-minute load; discard a run when
# the load after one of its steps is over LOAD_DISCARD.
const LOAD_START = 10.0
const LOAD_DISCARD = 14.0

def --wrapped git-in [dir: path, ...args: string] {
  ^git -C $dir ...$args
}

# `n` random integers (32 bit) for commit `k` and stream `s`.
def rand [seed: int, k: int, s: int, n: int] {
  0..<(($n + 7) // 8) | each {|j|
    let h = $"($seed):($k):($s):($j)" | hash sha256
    0..<8 | each {|i| "0x" + ($h | str substring ($i * 8)..($i * 8 + 7)) | into int }
  } | flatten | first $n
}

# The layers of the generated tree, in the order of `generate`, with the
# number of their `src` files.
def layers [repos: int, files: int] {
  let crate_repos = 0..<$repos | where {|i| $i mod 3 == 0 } | length
  let per = $files // (1 + $repos + 2 * $crate_repos)
  [{id: "org", kind: "org", n: 0}]
  | append (0..<$repos | each {|i|
    let r = [{id: $"org/r($i)", kind: "repo", n: ($per - 3)}]
    if $i mod 3 == 0 {
      $r | append [{id: $"org/r($i)/crates/c0", kind: "crate", n: ($per - 1)} {id: $"org/r($i)/crates/c1", kind: "crate", n: ($per - 1)}]
    } else { $r }
  }) | flatten
}

# A layer index: 80% Zipf (s = 1, inverse transform of the log-uniform
# approximation) over a fixed permutation, 20% uniform.
def pick-layer [count: int, a: int, b: int, c: int] {
  if ($b mod 10) < 8 {
    let rank = ((($count + 1) | math ln) * ($a / $U32) | math exp | math floor) - 1
    ($rank * 7919 + 17) mod $count
  } else {
    $c mod $count
  }
}

def inline [path: string, data: string] {
  $"M 100644 inline ($path)\ndata ($data | str length)\n($data)\n"
}

# One file change in `layer` (r: 3 random integers).
def file-op [layer: record, k: int, j: int, r: list] {
  if $layer.kind == "org" {
    let p = if ($r.0 mod 2) == 0 { "org/README.md" } else { "org/.gitignore" }
    return (inline $p $"($p) rev ($k)\n")
  }
  let op = $r.1 mod 100
  if $op < 15 {
    let p = $"($layer.id)/src/d($r.0 mod 16)/a($k)_($j).rs"
    inline $p $"($p) rev ($k)\n"
  } else {
    let f = $r.0 mod $layer.n
    let p = $"($layer.id)/src/d($f mod 16)/f($f).rs"
    if $op < 25 { $"D ($p)\n" } else { inline $p $"($p) rev ($k)\n" }
  }
}

# The fast-import text of commit `k`.
def commit-text [seed: int, k: int, layers: list, from: bool] {
  let count = $layers | length
  let r = rand $seed $k 0 8
  let wide = ($r.3 mod 100) < 2
  let nfiles = if $wide { 50 + ($r.4 mod 451) } else { [(1 + $r.4 mod 10) (1 + $r.5 mod 10)] | math min }
  let first = $layers | get (pick-layer $count $r.0 $r.1 $r.2)
  let f = rand $seed $k 1 (6 * $nfiles)
  let ops = 0..<$nfiles | each {|j|
    let x = $f | skip (6 * $j) | first 6
    let layer = if $wide { $layers | get (pick-layer $count $x.3 $x.4 $x.5) } else { $first }
    file-op $layer $k $j $x
  } | str join
  let extra = if ($r.6 mod 1000) == 0 {
    let id = $"org/x($k)"
    (inline $"($id)/LAYER.toml" "include = []\n") + (inline $"($id)/README.md" $"($id)\n") + (0..<3 | each {|i| inline $"($id)/src/f($i).rs" $"($id) f($i)\n" } | str join)
  } else { "" }
  let what = if $wide { "many layers" } else { $first.id }
  let id = $r.7 | into string | fill -a r -c '0' -w 10
  let msg = $"Change ($nfiles) files in ($what)\n\nSynthetic commit ($k) of the history benchmark. Most commits change a few\nfiles of one layer, as in a monorepo.\n\nChange-Id: I($id)\n"
  let ts = 1767312000 + $k * 30
  let who = $"Dev ($k mod 97) <t@example.invalid> ($ts) +0000"
  let parent = if $from { "from refs/heads/main^0\n" } else { "" }
  $"commit refs/heads/main\nauthor ($who)\ncommitter ($who)\ndata ($msg | str length)\n($msg)($parent)($ops)($extra)\n"
}

# Add commits `from`..<`to` to `main` of `mono`, in batches.
def grow [mono: path, seed: int, layers: list, from: int, to: int] {
  mut k = $from
  while $k < $to {
    let start = $k
    let end = [($k + 5000) $to] | math min
    # Build the text first: an error in it must stop the script, not
    # end the stream early.
    let text = $start..<$end | each {|i| commit-text $seed $i $layers ($i == $start) } | str join
    $text | git-in $mono fast-import --quiet
    let count = git-in $mono rev-list --count refs/heads/main | into int
    if $count != $end + 1 {
      error make {msg: $"main has ($count) commits, want ($end + 1)"}
    }
    $k = $end
  }
}

# `refs/bench/next`: one commit on `main` that changes 3 files of org/r7,
# outside refs/heads so that a clone does not fetch it. `refs/bench/next2`:
# one more commit on top of it that changes 3 files of org/r9.
def make-next [mono: path] {
  let ops = {|l| 0..<3 | each {|f| inline $"org/($l)/src/d($f)/f($f).rs" $"next ($f)\n" } | str join }
  let c1 = $"commit refs/bench/next\nmark :1\ncommitter Dev <t@example.invalid> 1900000000 +0000\ndata 5\nnext\nfrom refs/heads/main^0\n(do $ops r7)\n"
  let c2 = $"commit refs/bench/next2\ncommitter Dev <t@example.invalid> 1900000030 +0000\ndata 6\nnext2\nfrom :1\n(do $ops r9)\n"
  $c1 + $c2 | git-in $mono fast-import --quiet --force
}

def avail-bytes [] {
  (^df -k /System/Volumes/Data | lines | last | split row -r '\s+' | get 3 | into int) * 1024
}

def load1 [] {
  ^uptime | parse -r 'load averages?: (?<a>[\d.]+)' | get a.0 | into float
}

# Stop when the disk is short; wait while the load is 10 or more.
def preflight [] {
  if (avail-bytes) < 55 * $GB {
    error make {msg: $"disk: ((avail-bytes) / $GB | math round --precision 1) GB free, under 55 GB: stop"}
  }
  loop {
    let load = load1
    if $load < $LOAD_START { return $load }
    print $"load ($load), wait 60 s"
    sleep 60sec
  }
}

# The last wake from sleep (s since the epoch).
def waketime [] {
  ^sysctl -n kern.waketime | parse -r 'sec = (?<s>\d+)' | get s.0 | into int
}

# Wall time of a closure (s), run in `cwd`, after the load and disk check.
def timed [cwd: path, what: string, run: closure] {
  preflight | ignore
  let t0 = date now
  let r = do { cd $cwd; do $run } | complete
  let secs = ((date now) - $t0) / 1sec | math round --precision 3
  if $r.exit_code != 0 {
    error make {msg: $"($what) failed:\n($r.stderr)"}
  }
  {secs: $secs, out: $r.stdout, load: (load1)}
}

# Bytes of the files under `dir`.
def bytes [dir: path] {
  ls -a ($dir | path join "**/*" | into glob) | where type == file | get size | math sum | into int
}

def pack-dir [clone: path] { $clone | path join .git objects pack }
# Bytes of the object store: packs and loose objects.
def pack-bytes [clone: path] { bytes ($clone | path join .git objects) }

# Objects of a repo by type: count and bytes on disk.
def objects [repo: path] {
  git-in $repo cat-file --batch-all-objects "--batch-check=%(objecttype) %(objectsize:disk)"
  | lines | parse "{type} {size}" | into int size
  | group-by type | items {|t, rows| {type: $t, count: ($rows | length), bytes: ($rows | get size | math sum)} }
}

# Tree bytes on disk by level: the root, `org`, the trees of the layers
# below `org` (org/<x>), and the trees below them.
def tree-levels [repo: path] {
  let sizes = git-in $repo cat-file --batch-all-objects "--batch-check=%(objectname) %(objecttype) %(objectsize:disk)"
  | lines | parse "{oid} {type} {size}" | where type == tree | select oid size | into int size
  let paths = git-in $repo rev-list --objects --all --filter=blob:none | lines
  | each {|l| {oid: ($l | str substring 0..39), path: ($l | str substring 41..)} }
  let level = {|p| if $p == "" { "root" } else if $p == "org" { "org" } else if ($p | split row "/" | length) == 2 { "org/<x>" } else { "below" } }
  $sizes | join $paths oid | insert level {|r| do $level $r.path }
  | group-by level | items {|l, rows| {level: $l, count: ($rows | length), bytes: ($rows | get size | math sum)} }
}

# The `.git` of a clone: total, pack files by kind, other files, and
# objects by type.
def sizes [clone: path] {
  let g = $clone | path join .git
  let packs = ls (pack-dir $clone) | insert kind {|f| $f.name | path parse | get extension }
  | group-by kind | items {|k, rows| {kind: $k, files: ($rows | length), bytes: ($rows | get size | math sum | into int)} }
  let misc = ["index" "layer-index" "objects/info/commit-graph" "objects/info/commit-graphs"]
  | each {|f| let p = $g | path join $f; if ($p | path exists) { {file: $f, bytes: (bytes-of $p)} } } | compact
  {git: (bytes $g), packs: $packs, misc: $misc, objects: (objects $clone)}
}

def bytes-of [p: path] {
  if ($p | path type) == dir { bytes $p } else { ls $p | get size.0 | into int }
}

def remove-dir [dir: path] {
  if ($dir | path exists) {
    if not ($dir | path join .git $MARKER | path exists) and not ($dir | path join $MARKER | path exists) {
      error make {msg: $"refusing to delete ($dir): this script did not create it"}
    }
    rm -r $dir
  }
}

# Point `main` of the upstream at `next`, run `fetch`, point it back.
def with-next [mono: path, tip: string, fetch: closure, --ref: string = "refs/bench/next"] {
  git-in $mono update-ref refs/heads/main $ref
  let r = try { do $fetch } catch {|e| git-in $mono update-ref refs/heads/main $tip; error make {msg: $e.msg} }
  git-in $mono update-ref refs/heads/main $tip
  $r
}

# One run of the Git steps on a blob:none tree clone. Returns the
# timings, or null when the run crossed a sleep.
def run-once [bin: path, mono: path, clone: path, tip: string] {
  let load = preflight
  let start = date now
  let wake = waketime
  let work = $clone | path dirname
  mut rows = {}
  let r = timed $work "clone" { ^$bin clone --no-fsmonitor $"file://($mono)" $clone }
  touch ($clone | path join .git $MARKER)
  $rows = ($rows | insert clone $r.secs)
  $rows = ($rows | insert enter_leaf (timed $clone "enter org/r1" { ^$bin --repo $clone enter ($clone | path join org r1) }).secs)
  $rows = ($rows | insert status_first (timed $clone "status" { ^git status --porcelain }).secs)
  $rows = ($rows | insert enter_middle (timed $clone "enter org/r3" { ^$bin --repo $clone enter ($clone | path join org r3) }).secs)
  timed $clone "status" { ^git status --porcelain } | ignore
  let st = timed $clone "status" { ^git status --porcelain }
  if ($st.out | str trim) != "" { error make {msg: $"git status is not clean:\n($st.out)"} }
  $rows = ($rows | insert status_warm $st.secs)
  $rows = ($rows | insert log1 (timed $clone "log -1" { ^git log -1 --format=%H }).secs)
  $rows = ($rows | insert log_path (timed $clone "log -3 -- org" { ^git log -3 --format=%H -- org }).secs)
  let before = pack-bytes $clone
  let f = with-next $mono $tip { timed $clone "fetch" { ^git ...$NO_MAINT fetch -q origin } }
  $rows = ($rows | insert fetch $f.secs | insert fetch_bytes ((pack-bytes $clone) - $before))
  $rows = ($rows | insert merge (timed $clone "merge" { ^git ...$NO_MAINT merge -q --ff-only origin/main }).secs)
  let end = date now
  remove-dir $clone
  if (waketime) != $wake {
    print "run crossed a sleep, discarded"
    return null
  }
  $rows | insert load $load | insert start ($start | format date "%H:%M:%S") | insert end ($end | format date "%H:%M:%S")
}

def summary [runs: list] {
  let keys = $runs.0 | columns | where {|c| $c not-in [load start end] }
  $keys | each {|k| {step: $k, median: ($runs | get $k | math median), min: ($runs | get $k | math min), max: ($runs | get $k | math max)} }
}

# `runs` good runs of `once` (a closure that returns null for a run that
# crossed a sleep).
def repeat [runs: int, once: closure] {
  mut done = []
  while ($done | length) < $runs {
    let r = do $once
    if $r != null { $done = ($done | append $r) }
  }
  $done
}

# All measures of a blob:none tree clone at the current upstream.
def measure [bin: path, mono: path, work: path, n: int, runs: int] {
  let tip = git-in $mono rev-parse refs/heads/main | str trim
  make-next $mono
  let clone = $work | path join clone
  let done = repeat $runs { run-once $bin $mono $clone $tip }
  # Sizes, once (they do not change between runs).
  ^$bin clone --no-fsmonitor $"file://($mono)" $clone
  touch ($clone | path join .git $MARKER)
  let cloned = sizes $clone
  let levels = tree-levels $clone
  git-in $clone -c pack.threads=2 repack -adq
  let repacked = sizes $clone
  remove-dir $clone
  {n: $n, tip: $tip, runs: $done, times: (summary $done), cloned: $cloned, repacked: $repacked, levels: $levels}
}

# Fetches of missing objects in the trace2 events of one step: `fetches`
# (by Git or by layer), `lazy` (the ones Git started itself), and `git`,
# the number of top-level Git commands.
def trace-counts [file: path] {
  if not ($file | path exists) { return {fetches: 0, lazy: 0, git: 0} }
  let ev = open --raw $file | lines | each {|l| $l | from json }
  rm $file
  let fetch = $ev | where {|e| $e.argv? | default [] | any {|a| $a == "fetch.negotiationAlgorithm=noop" } }
  {
    fetches: ($fetch | where event == "start" | length)
    lazy: ($fetch | where event == "child_start" | length)
    git: ($ev | where event == "start" | where {|e| not ($e.sid | str contains "/") } | length)
  }
}

# A timed step with its trace2 counts and the bytes it adds to the
# object store of `clone`.
def step [cwd: path, clone: path, what: string, run: closure] {
  let tf = $clone | path dirname | path join "trace2.json"
  let before = if ($clone | path join .git objects | path exists) { pack-bytes $clone } else { 0 }
  let t = with-env {GIT_TRACE2_EVENT: $tf} { timed $cwd $what $run }
  {secs: $t.secs, load: $t.load, bytes: ((pack-bytes $clone) - $before)} | merge (trace-counts $tf)
}

# A `git` for `layer clone` that swaps `--filter=blob:none` of `git clone`
# for `--filter=$BENCH_FILTER`. Both filters go through it, so both pay
# its start time.
def write-shim [dir: path] {
  let real = which -a git | where type == external | get path.0
  mkdir $dir
  let body = [
    $"#!($nu.current-exe)"
    "def --wrapped main [...args] {"
    "  let f = $env.BENCH_FILTER"
    "  let a = if (\"clone\" in $args) { $args | each {|x| if $x == \"--filter=blob:none\" { $\"--filter=\($f\)\" } else { $x } } } else { $args }"
    $"  exec ($real) ...$a"
    "}"
  ] | str join "\n"
  $body + "\n" | save -f ($dir | path join git)
  chmod +x ($dir | path join git)
}

# One run of `layer clone` with `filter` (blob:none or tree:0) through
# the shim, then the daily steps. `fetch`: a fetch of one upstream commit
# with the clone's filter, then its merge. `fetch_bl`: the same with
# `--filter=blob:none`. `log_walk` walks `walk` commits that do not
# change `layer`; `log_full` (blob:none only) finds its last change.
# Returns null when the run crossed a sleep or a load over LOAD_DISCARD.
def compare-once [bin: path, mono: path, clone: path, tip: string, filter: string, shim: path, walk: int, layer: string] {
  let start = date now
  let wake = waketime
  let work = $clone | path dirname
  mut rows = {}
  let r = with-env {PATH: ($env.PATH | prepend $shim), BENCH_FILTER: $filter} {
    step $work $clone "clone" { ^$bin clone --no-fsmonitor $"file://($mono)" $clone }
  }
  touch ($clone | path join .git $MARKER)
  let got = git-in $clone config remote.origin.partialclonefilter | str trim
  if $got != $filter { error make {msg: $"the clone has filter ($got), want ($filter)"} }
  $rows = ($rows | insert clone $r | insert git_bytes (bytes ($clone | path join .git)))
  $rows = ($rows | insert enter_leaf (step $clone $clone "enter org/r1" { ^$bin --repo $clone enter ($clone | path join org r1) }))
  $rows = ($rows | insert status_first (step $clone $clone "status" { ^git status --porcelain }))
  $rows = ($rows | insert enter_middle (step $clone $clone "enter org/r3" { ^$bin --repo $clone enter ($clone | path join org r3) }))
  timed $clone "status" { ^git status --porcelain } | ignore
  let st = timed $clone "status" { ^git status --porcelain }
  if ($st.out | str trim) != "" { error make {msg: $"git status is not clean:\n($st.out)"} }
  $rows = ($rows | insert status_warm (step $clone $clone "status" { ^git status --porcelain }))
  $rows = ($rows | insert fetch (with-next $mono $tip { step $clone $clone "fetch" { ^git ...$NO_MAINT fetch -q origin } }))
  $rows = ($rows | insert merge (step $clone $clone "merge" { ^git ...$NO_MAINT merge -q --ff-only origin/main }))
  $rows = ($rows | insert fetch_bl (with-next --ref refs/bench/next2 $mono $tip { step $clone $clone "fetch --filter=blob:none" { ^git ...$NO_MAINT fetch -q --filter=blob:none origin } }))
  $rows = ($rows | insert merge_bl (step $clone $clone "merge" { ^git ...$NO_MAINT merge -q --ff-only origin/main }))
  let head = git-in $clone rev-parse HEAD | str trim
  let want = git-in $mono rev-parse refs/bench/next2 | str trim
  if $head != $want { error make {msg: $"HEAD is ($head), want next2 ($want)"} }
  $rows = ($rows | insert log_head (step $clone $clone "log -1 -- org/r9" { ^git log -1 --format=%H -- org/r9 }))
  $rows = ($rows | insert log_walk (step $clone $clone $"log -1 HEAD~($walk)..HEAD -- ($layer)" { ^git log -1 --format=%H $"HEAD~($walk)..HEAD" -- $layer }))
  if $filter == "blob:none" {
    $rows = ($rows | insert log_full (step $clone $clone $"log -1 -- ($layer)" { ^git log -1 --format=%H -- $layer }))
  }
  let end = date now
  remove-dir $clone
  let r = $rows
  let max_load = $r | columns | where {|c| ($r | get $c | describe) starts-with "record" } | each {|c| $r | get $c | get load } | math max
  let times = $"($start | format date '%H:%M:%S')-($end | format date '%H:%M:%S')"
  if (waketime) != $wake { print $"($filter) run ($times) crossed a sleep, discarded"; return null }
  if $max_load > $LOAD_DISCARD { print $"($filter) run ($times): load ($max_load), discarded"; return null }
  $r | insert filter $filter | insert start ($start | format date "%Y-%m-%d %H:%M:%S") | insert end ($end | format date "%H:%M:%S") | insert max_load $max_load
}

const STEPS = [clone enter_leaf status_first enter_middle status_warm fetch merge fetch_bl merge_bl log_head log_walk log_full]

def compare-summary [runs: list] {
  $runs | group-by filter | items {|f, rs|
    $STEPS | where {|s| $s in ($rs.0 | columns) } | each {|s|
      let xs = $rs | get $s
      {filter: $f, step: $s, median: ($xs.secs | math median), min: ($xs.secs | math min), max: ($xs.secs | math max), fetches: ($xs.fetches | math median), lazy: ($xs.lazy | math median), git: ($xs.git | math median), bytes: ($xs.bytes | math median)}
    }
  } | flatten
}

# Paired runs of both filters at the current upstream, interleaved.
def compare [bin: path, mono: path, work: path, n: int, runs: int, shim: path, walk: int] {
  # HEAD~walk must exist: HEAD is next2, two commits above the tip.
  let walk = [$walk ($n + 2)] | math min
  let tip = git-in $mono rev-parse refs/heads/main | str trim
  make-next $mono
  let layer = "org/r1"
  let last = git-in $mono log -1 --format=%H refs/heads/main -- $layer | str trim
  let depth = git-in $mono rev-list --count $"($last)..refs/bench/next2" | into int
  let clone = $work | path join clone
  mut done = []
  while ($done | length) < 2 * $runs {
    for f in ["blob:none" "tree:0"] {
      if ($done | where filter == $f | length) < $runs {
        let r = compare-once $bin $mono $clone $tip $f $shim $walk $layer
        if $r != null {
          print $"N=($n) ($f) ($r.start)-($r.end) load <= ($r.max_load)"
          $done = ($done | append $r)
        }
      }
    }
  }
  {n: $n, tip: $tip, layer: $layer, depth: $depth, walk: $walk, runs: $done, summary: (compare-summary $done)}
}

# Repack an upstream as a server does: one pack with bitmaps, and a
# commit graph. 2 threads, when the load is low.
def repack-upstream [repo: path, window: int] {
  preflight | ignore
  git-in $repo -c pack.threads=2 repack -adfbq --depth=50 $"--window=($window)"
  git-in $repo commit-graph write --reachable
}

# A bare upstream with `main` at commit `rev` of `mono` and only the
# objects it reaches, repacked as after a growth step.
def prefix [mono: path, dir: path, rev: string, window: int] {
  ^git init -q --bare -b main $dir
  touch ($dir | path join $MARKER)
  git-in $dir config uploadpack.allowFilter "true"
  git-in $dir config pack.threads "2"
  git-in $mono push -q $dir $"($rev):refs/heads/main"
  repack-upstream $dir $window
}

# The jj steps, again when a run crosses a sleep.
def jj-steps [jj: path, mono: path, work: path] {
  let count = git-in $mono ls-tree -r --name-only main | lines | where {|p| $p | str ends-with "/LAYER.toml" } | length
  loop {
    preflight | ignore
    let wake = waketime
    let r = jj-tree steps $jj $mono ($work | path join jj) "org/r1" ["org/r3"] "org/r3" $count
    if (waketime) == $wake { return $r }
    print "jj run crossed a sleep, discarded"
  }
}

def main [
  --work: path           # Work folder. Default: .work.noindex/tree-history at the repo top
  --bin: path            # The layer binary. Default: $CARGO_TARGET_DIR/release/layer, else target/release/layer
  --steps: string = "0,1000,3000,10000,30000,100000" # History sizes (commits on top of the generated commit), comma-separated
  --repos: int = 3000    # Repo layers under org (tree-scale.nu)
  --files: int = 1000000 # About this many files in total (tree-scale.nu)
  --seed: int = 1
  --out: path            # Write the results (nuon) here after each step
  --jj: path             # Also run the jj steps at the smallest and the largest N
  --tree0                # Compare `layer clone` with --filter=tree:0 and blob:none at each N, instead of the blob:none measures
  --walk: int = 10       # With --tree0: commits that the bounded `git log -- <layer>` walks
  --window: int = 10     # Delta window of the upstream repack (the recorded run used 250)
  --resume               # Keep the upstream of an earlier run of this script and grow it from its size
  --keep                 # Keep the work folder
] {
  let top = $env.FILE_PWD | path dirname
  let work = $work | default (noindex root $top | path join tree-history) | path expand
  let target = $env.CARGO_TARGET_DIR? | default ($top | path join target)
  let bin = $bin | default ($target | path join release layer) | path expand
  let mono = $work | path join mono.git
  if ($work | path exists) and not ($work | path join $MARKER | path exists) {
    error make {msg: $"refusing to use ($work): this script did not create it"}
  }
  let resumed = $resume and ($mono | path exists)
  if not $resumed {
    if ($work | path exists) { rm -r $work }
    mkdir $work
    touch ($work | path join $MARKER)
    let t = date now
    let g = generate $mono $repos $files
    print $"generated ($g.files) files, ($g.layers) layers in (((date now) - $t) / 1sec | math round)s"
  }
  # upload-pack packs for each clone and fetch: 2 threads, not all cores.
  git-in $mono config pack.threads "2"
  let layers = layers $repos $files
  if $tree0 { write-shim ($work | path join shim) }
  # Commits on top of the generated commit (one linear branch).
  mut have = (git-in $mono rev-list --count refs/heads/main | into int) - 1
  if $resumed { print $"resume: the upstream has ($have) commits of history" }
  let save = {|r| if $out != null { $r | to nuon | save -f $out } }
  let steps = $steps | split row "," | each { into int } | sort
  let largest = $steps | math max
  mut results = []
  # Bytes per commit of upstream + one clone, to estimate the next step.
  mut per_commit = 3000
  for n in $steps {
    let need = ([0 ($n - $have)] | math max) * $per_commit * 2 + 3 * (bytes $mono)
    if (avail-bytes) - $need < 55 * $GB {
      print $"N=($n): about ($need / $GB | math round --precision 1) GB more would cross 55 GB free, skip"
      break
    }
    mut grow_s = 0
    let src = if $n < $have {
      # A smaller history than the upstream has: a separate upstream of
      # that prefix, so the packs hold only its objects.
      let dir = $work | path join $"up-($n)"
      let rev = git-in $mono rev-parse $"refs/heads/main~($have - $n)" | str trim
      prefix $mono $dir $rev $window
      $dir
    } else {
      let t = date now
      grow $mono $seed $layers $have $n
      $grow_s = ((date now) - $t) / 1sec | math round
      if $n == 10000 and $have < $n and not $tree0 {
        let c = $work | path join raw
        ^git clone -q --filter=blob:none --no-checkout $"file://($mono)" $c
        touch ($c | path join .git $MARKER)
        $results = ($results | append {n: $n, raw_clone: (sizes $c)})
        remove-dir $c
      }
      # A resumed upstream at this size is packed already.
      if not ($resumed and $n == $have) {
        repack-upstream $mono $window
      }
      $have = $n
      $mono
    }
    let up = bytes $src
    if $n > 0 and $src == $mono { $per_commit = ([3000 ($up // $n)] | math max) }
    print $"N=($n): grow ($grow_s) s, upstream ($up | into filesize)"
    let runs = if $n >= 30000 { 3 } else { 5 }
    if $tree0 {
      let c = compare $bin $src $work $n $runs ($work | path join shim) $walk | insert grow_s $grow_s | insert upstream $up
      print $"N=($n) tip ($c.tip), ($c.layer) last changed ($c.depth) commits before HEAD"
      print ($c.summary | table --index false)
      print ($c.runs | select filter git_bytes | table --index false)
      $results = ($results | append $c)
    } else {
      let m = measure $bin $src $work $n $runs | insert grow_s $grow_s | insert upstream $up
      print $"N=($n) tip ($m.tip)"
      print ($m.times | table --index false)
      print ($m.cloned.objects | table --index false)
      print ($m.levels | table --index false)
      $results = ($results | append $m)
    }
    do $save $results
    if $jj != null and ($n == ($steps | math min) or $n == $largest) {
      let r = jj-steps ($jj | path expand) $src $work
      print ($r.rows | table --index false)
      $results = ($results | append {n: $n, jj: $r.rows})
      do $save $results
    }
    if $src != $mono { remove-dir $src }
  }
  if not $keep { rm -r $work }
}
