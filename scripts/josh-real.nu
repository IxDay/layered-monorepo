#!/usr/bin/env nu
# Josh filter cost on a real repo (docs/josh.md §10): the DHHwasRight
# monorepo (scripts/dhh-fixture.nu --history --interleaved) through
# josh-proxy, as a snapshot (1 commit) and with the real history of its 11
# repos, in two shapes: joined by merges ("history") and on one
# interleaved mainline ("interleaved"). Each step runs layer by layer, with
# the variants in turn, so that they see about the same machine load.
#
# Per variant and layer: the josh-filter CLI (cold, warm), a clone with an
# empty josh-proxy cache, a clone with a warm mirror and a new filter, a
# warm clone, a fetch after one upstream commit, and a push through the
# filter (with and without the pre-receive hook). Then, on the history
# variant, the cost of a new mapping: one include added to a layer.
#
# Tools: `mise install` (josh-proxy, josh-cli), `mise run release` (layer,
# examples/git-http). Each timing is the median of --runs runs. Before each
# run the script waits while the 1-minute load is over --max-load, and stops
# when the data volume has less than --min-free-gb free. A run whose wall
# time is more than 2 s longer than its monotonic time (a machine sleep)
# is discarded and run again.

use noindex.nu

const ORG = "DHHwasRight"
const CRATES = "DHHwasRight/brocanth/crates"

# Layers per kind. `jt` is a control with a short history of its own.
const LAYERS = [
  [kind layer];
  [org DHHwasRight]
  [repo DHHwasRight/jt]
  [repo DHHwasRight/brocanth]
  ["crate, many commits" DHHwasRight/brocanth/crates/brocanth-scaffold]
  ["crate, few commits" DHHwasRight/brocanth/crates/brocanth-bundle]
  [include-heavy DHHwasRight/brocanth/crates/brocanth-cli]
]

# The layer that gets new includes in the mapping step.
const MAPPED = "DHHwasRight/brocanth/crates/brocanth-scaffold"

def --wrapped git-in [dir: path, ...args: string] {
  ^git -C $dir ...$args
}

# Wait while the machine is busy; stop when the disk is nearly full.
def gate [max_load: float] {
  loop {
    let free = ^df -k /System/Volumes/Data | lines | last | split row -r '\s+' | get 3 | into int
    let min = $env.JOSH_REAL_MIN_FREE_GB | into int
    if $free < $min * 1024 * 1024 {
      error make {msg: $"less than ($min) GB free on /System/Volumes/Data: stop"}
    }
    let load = ^sysctl -n vm.loadavg | str trim -c '{' | str trim -c '}' | str trim | split row " " | first | into float
    if $load <= $max_load { return $load }
    print $"  load ($load) > ($max_load): wait 60 s"
    sleep 60sec
  }
}

# Time a closure: seconds (monotonic) and whether a machine sleep crossed it.
def timed [op: closure] {
  let w0 = date now
  let d = timeit $op
  let wall = (date now) - $w0
  {secs: ($d / 1sec), slept: (($wall - $d) > 2sec)}
}

# Run `body` until it gives `n` runs without a machine sleep. `body` gets
# the run number and returns a record of timings ({secs, slept} each).
def collect [n: int, max_load: float, body: closure] {
  mut got = []
  mut i = 0
  while ($got | length) < $n {
    let load = gate $max_load
    let r = do $body $i
    $i += 1
    let slept = $r | values | any {|v| ($v | describe) =~ '^record' and ($v.slept? | default false) }
    if $slept {
      print "  run crossed a machine sleep: discarded"
      continue
    }
    $got = $got | append ($r | insert load $load)
  }
  $got
}

# Median, min and max of a column of collected runs.
def stat [runs: list, col: string] {
  let v = $runs | get $col | get secs
  {median: ($v | math median | math round -p 2), min: ($v | math min | math round -p 2), max: ($v | math max | math round -p 2)}
}

def kib [dir: path] {
  if not ($dir | path exists) { return 0 }
  (du $dir | get 0.physical) / 1KiB | math round
}

# Wait until the proxy accepts HTTP. No git request: it must stay cold.
def wait-http [port: int] {
  for _ in 1..200 {
    let ok = try { http get --full --allow-errors $"http://127.0.0.1:($port)/" | ignore; true } catch { false }
    if $ok { return }
    sleep 100ms
  }
  error make {msg: $"port ($port) does not answer"}
}

def wait-closed [port: int] {
  for _ in 1..200 {
    let up = try { http get --full --allow-errors $"http://127.0.0.1:($port)/" | ignore; true } catch { false }
    if not $up { return }
    sleep 100ms
  }
  error make {msg: $"port ($port) is still open"}
}

# Start josh-proxy on a new cache directory. Returns the job ID. The job
# kill in `stop-proxy` stops only this process.
def start-proxy [work: path, local: path, port: int, upport: int] {
  mkdir $local
  let log = $"($local).log"
  let id = job spawn {
    try { ^josh-proxy --remote $"http://127.0.0.1:($upport)" --local $local --port $port --no-background o+e> $log }
  }
  wait-http $port
  $id
}

def stop-proxy [id: int, port: int] {
  job kill $id
  wait-closed $port
}

# A fresh cache directory (removed only when this script made it).
def fresh-local [work: path, name: string] {
  let dir = $work | path join josh $name
  if ($dir | path exists) { rm -r $dir }
  mkdir ($work | path join josh)
  $dir
}

# The cache parts of a josh-proxy --local directory, in KiB.
def cache-size [local: path] {
  let parts = ls $local | where type == dir | each {|d| {part: ($d.name | path basename), kib: (kib $d.name)} }
  {cache_kib: (kib $local), cache_parts: ($parts | each {|p| $"($p.part)=($p.kib)" } | str join " ")}
}

def filter-of [repo: path, layer: string] {
  ^layer --repo $repo josh-filter $layer | str trim
}

# Workspace dependencies of each crate ([dependencies] and
# [build-dependencies]; dev-dependencies can form cycles).
def crate-deps [repo: path] {
  let crates = git-in $repo ls-tree --name-only $"main:($CRATES)/" | lines
  $crates | each {|c|
    let t = git-in $repo show $"main:($CRATES)/($c)/Cargo.toml" | from toml
    let d = ($t.dependencies? | default {} | columns) ++ ($t.build-dependencies? | default {} | columns)
    {crate: $c, deps: ($d | where {|x| $x in $crates } | uniq | sort)}
  }
}

# The bench-only commit on top of a variant: each crate includes its
# workspace dependencies (the real Cargo graph), and the org layer gets an
# owner so that LAYER.toml changes can pass the pre-receive hook.
def bench-commit [repo: path] {
  let files = crate-deps $repo | where {|c| $c.deps | is-not-empty } | each {|c|
    let inc = $c.deps | each {|d| $'"($CRATES)/($d)"' } | str join ", "
    {path: $"($CRATES)/($c.crate)/LAYER.toml", content: $"# Sub-layer brocanth/crates/($c.crate).\ninclude = [($inc)]\n"}
  } | append {path: $"($ORG)/LAYER.toml", content: "# The org layer: the root of the tree of repos.\ninclude = []\nowners = [\"@dhh\"]\n"}
  let ops = $files | each {|f|
    $"M 100644 inline ($f.path)\ndata ($f.content | encode utf8 | bytes length)\n($f.content)\n"
  } | str join
  let msg = "Bench: each crate includes its workspace deps\n"
  $"commit refs/heads/main\ncommitter t <t@example.invalid> 1798588800 +0000\ndata ($msg | str length)\n($msg)from refs/heads/main^0\n($ops)" | git-in $repo fast-import --quiet
  $files | length
}

# Clone metrics: filtered commits, files, tree, objects and pack size.
def clone-facts [dir: path] {
  let objs = git-in $dir count-objects -v | lines | parse "{k}: {v}" | transpose -r -d
  {
    commits: (git-in $dir rev-list --count HEAD | into int)
    merges: (git-in $dir rev-list --count --merges HEAD | into int)
    files: (git-in $dir ls-tree -r --name-only HEAD | lines | length)
    tree: (git-in $dir rev-parse "HEAD^{tree}" | str trim)
    objects: (($objs.count | into int) + ($objs.in-pack | into int))
    pack_kib: (($objs.size-pack | into int) + ($objs.size | into int))
  }
}

# A text file of the layer's own part in a clone, to edit.
def own-file [dir: path, layer: string] {
  let files = git-in $dir ls-tree -r --name-only HEAD -- $"($layer)/" | lines
    | where {|f| not ($f | str ends-with LAYER.toml) and ($f | path parse | get extension) in [md rs toml txt] }
  if ($files | is-empty) { error make {msg: $"no text file in ($layer)"} }
  $files | first
}

def append-line [dir: path, file: string, text: string] {
  let p = $dir | path join $file
  (open --raw $p) + $"\n($text)\n" | save --force --raw $p
}

def main [
  --work: path            # Work folder. Default: .work.noindex/josh-real
  --dhh: path             # DHH fixture folder. Default: .work.noindex/dhh
  --runs: int = 5         # Runs per timing (median)
  --port: int = 18790     # josh-proxy port; the upstream uses port + 1
  --bin: path             # Folder with layer and examples/git-http. Default: target/release
  --max-load: float = 12  # Wait while the 1-minute load is higher
  --min-free-gb: int = 50 # Stop when the data volume has less free space
  --variants: string = "snapshot,history,interleaved"     # Comma list
  --steps: string = "cli,base,clone,fetch,push,mapping"  # Comma list
  --layers: string        # Comma list of layer IDs. Default: all in LAYERS
] {
  let root = $env.FILE_PWD | path dirname
  let work = $work | default (noindex root $root | path join josh-real) | path expand
  let dhh = $dhh | default (noindex root $root | path join dhh) | path expand
  let bin = $bin | default ($root | path join target release) | path expand
  $env.PATH = $env.PATH | prepend [$bin ($bin | path join examples)]
  for tool in [layer git-http josh-proxy josh-filter] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `mise run release`"} }
  }
  if ($work | path exists) {
    if not ($work | path join .josh-real | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join .josh-real)

  # A clean git client: no user or system config.
  $env.GIT_CONFIG_GLOBAL = "/dev/null"
  $env.GIT_CONFIG_NOSYSTEM = "1"
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.LAYER_OWNERS = "@dhh"
  $env.JOSH_REAL_MIN_FREE_GB = $min_free_gb

  let sources = {snapshot: "mono.git", history: "mono-history.git", interleaved: "mono-interleaved.git"}
  let variants = $variants | split row "," | each {|v|
    let name = $sources | get -o $v
    if $name == null { error make {msg: $"unknown variant ($v): use ($sources | columns | str join ', ')"} }
    let src = $dhh | path join $name
    if not ($src | path exists) { error make {msg: $"($src) is missing: run `nu scripts/dhh-fixture.nu --history --interleaved`"} }
    {name: $v, src: $src}
  }
  let layers = if $layers == null { $LAYERS } else {
    $layers | split row "," | each {|l| $LAYERS | where layer == $l | first }
  }
  let steps = $steps | split row ","

  # Pristine upstreams: one pack, the bench commit, the hook.
  let pristine = $work | path join pristine
  mkdir $pristine
  for v in $variants {
    let p = $pristine | path join $"($v.name).git"
    ^git clone -q --bare --no-local $v.src $p
    let n = bench-commit $p
    git-in $p repack -q -a -d -b
    $"#!/bin/sh\nexec layer hook pre-receive\n" | save ($p | path join hooks pre-receive)
    chmod +x ($p | path join hooks pre-receive)
    print $"($v.name): (git-in $p rev-list --count main | str trim) commits, ($n) layer files in the bench commit"
  }

  let up = $work | path join up
  mkdir $up
  let upport = $port + 1
  let upstream = $"http://127.0.0.1:($upport)"
  let proxy = $"http://127.0.0.1:($port)"
  let gh = job spawn { try { ^git-http $up $upport o+e> ($work | path join git-http.log) } }
  wait-http $upport

  let ctx = {work: $work, up: $up, pristine: $pristine, port: $port, upport: $upport, upstream: $upstream, proxy: $proxy, runs: $runs, max_load: $max_load}
  mut rows = []
  mut facts = []
  try {
    # Layer by layer, each variant in turn, so that the variants of one
    # layer run under about the same machine load.
    if "cli" in $steps {
      for l in $layers {
        mut ids = {}
        for v in $variants {
          restore $ctx $v.name
          let r = cli-rows $ctx $v.name $l.layer
          $ids = $ids | insert $v.name $r.ids
          # Filtered commits with the same ID as in the merge-chain variant.
          let same = if $v.name != history and "history" in ($ids | columns) {
            let h = $ids | get history
            $r.ids | where {|x| $x in $h } | length
          } else { null }
          $rows = $rows | append ($r.rows | insert variant $v.name | insert kind $l.kind)
          $facts = $facts | append ($r.facts | insert variant $v.name | insert kind $l.kind | insert layer $l.layer | insert same_ids_as_history $same)
        }
      }
    }
    if "base" in $steps {
      for v in $variants {
        restore $ctx $v.name
        $rows = $rows | append (base-rows $ctx $v.name | insert variant $v.name | insert kind baseline)
      }
    }
    if ($steps | any {|s| $s in [clone fetch push] }) {
      for l in $layers {
        for v in $variants {
          print $"== ($v.name) ($l.layer)"
          restore $ctx $v.name
          let r = proxy-rows $ctx $v.name $l.layer $steps
          $rows = $rows | append ($r.rows | insert variant $v.name | insert kind $l.kind)
          $facts = $facts | append ($r.facts | insert variant $v.name | insert kind $l.kind | insert layer $l.layer)
        }
      }
    }
    if "mapping" in $steps {
      for v in ($variants | where name != snapshot) {
        print $"== ($v.name) mapping"
        restore $ctx $v.name
        let r = mapping $ctx $v.name $layers
        $rows = $rows | append ($r.rows | insert variant $v.name | insert kind mapping)
        $facts = $facts | append ($r.facts | insert variant $v.name | insert kind mapping)
      }
    }
  } catch {|e|
    job kill $gh
    error make {msg: $e.msg}
  }
  job kill $gh
  $rows | save -f ($work | path join rows.nuon)
  $facts | save -f ($work | path join facts.nuon)
  print ($rows | select variant layer step median min max | table -i false)
  print ($facts | to nuon)
}

# Put the pristine upstream of a variant in place (push and fetch steps
# change it).
def restore [ctx: record, variant: string] {
  let dst = $ctx.up | path join $"($variant).git"
  if ($dst | path exists) { rm -r $dst }
  ^cp -c -R ($ctx.pristine | path join $"($variant).git") $dst
}

def row [layer: string, step: string, runs: list, col: string] {
  {layer: $layer, step: $step} | merge (stat $runs $col) | insert n ($runs | length) | insert load ($runs | get load | math median | math round -p 1)
}

# josh-filter CLI on a fresh copy of the upstream: pure filter time.
def cli-rows [ctx: record, variant: string, layer: string] {
  let src = $ctx.pristine | path join $"($variant).git"
  let filter = filter-of $src $layer
  let tmp = $ctx.work | path join cli
  let runs = collect $ctx.runs $ctx.max_load {|i|
    if ($tmp | path exists) { rm -r $tmp }
    ^cp -c -R $src $tmp
    let run = {|| do { cd $tmp; ^josh-filter $filter refs/heads/main --update refs/heads/filtered o+e>| ignore } }
    let cold = timed $run
    let warm = timed $run
    {cold: $cold, warm: $warm}
  }
  let facts = {
    filter_bytes: ($filter | str length)
    parts: ($filter | split row "::" | length | $in - 1)
    filtered_commits: (git-in $tmp rev-list --count refs/heads/filtered | into int)
    filtered_merges: (git-in $tmp rev-list --count --merges refs/heads/filtered | into int)
    filtered_trees: (git-in $tmp log --format=%T refs/heads/filtered | lines | uniq | length)
    cli_tree: (git-in $tmp rev-parse "refs/heads/filtered^{tree}" | str trim)
    upstream_commits: (git-in $tmp rev-list --count main | into int)
  }
  let ids = git-in $tmp rev-list refs/heads/filtered | lines
  rm -r $tmp
  print $"  cli ($variant) ($layer): (stat $runs cold | get median) s cold, ($facts.filtered_commits) commits"
  {rows: [(row $layer "cli: first filter" $runs cold) (row $layer "cli: again" $runs warm)], facts: $facts, ids: $ids}
}

# Baselines: a clone straight from the upstream, the upstream fetch that
# josh-proxy runs per request (unfiltered ls-remote), an unfiltered clone.
def base-rows [ctx: record, variant: string] {
  let url = $"($ctx.upstream)/($variant).git"
  let purl = $"($ctx.proxy)/($variant).git"
  let c = $ctx.work | path join base-clone
  let direct = collect $ctx.runs $ctx.max_load {|i|
    if ($c | path exists) { rm -r $c }
    {t: (timed {|| ^git clone -q --no-checkout $url $c })}
  }
  let local = fresh-local $ctx.work $"base-($variant)"
  let id = start-proxy $ctx.work $local $ctx.port $ctx.upport
  ^git ls-remote $purl | ignore
  if ($c | path exists) { rm -r $c }
  ^git clone -q --no-checkout $purl $c
  let lsr = collect $ctx.runs $ctx.max_load {|i| {t: (timed {|| ^git ls-remote $purl | ignore })} }
  let unf = collect $ctx.runs $ctx.max_load {|i|
    if ($c | path exists) { rm -r $c }
    {t: (timed {|| ^git clone -q --no-checkout $purl $c })}
  }
  stop-proxy $id $ctx.port
  rm -r $c
  [
    (row "" "clone from upstream, no proxy" $direct t)
    (row "" "proxy: ls-remote, no filter (upstream fetch)" $lsr t)
    (row "" "proxy: warm clone, no filter" $unf t)
  ]
}

def proxy-rows [ctx: record, variant: string, layer: string, steps: list] {
  let up = $ctx.up | path join $"($variant).git"
  let filter = filter-of $up $layer
  let url = $"($ctx.proxy)/($variant).git($filter).git"
  let purl = $"($ctx.proxy)/($variant).git"
  let c = $ctx.work | path join clone
  mut rows = []
  mut facts = {}
  if "clone" in $steps {
    # Empty cache: new process and --local, the mirror fetch included.
    let cold = collect $ctx.runs $ctx.max_load {|i|
      let local = fresh-local $ctx.work cold
      let id = start-proxy $ctx.work $local $ctx.port $ctx.upport
      if ($c | path exists) { rm -r $c }
      let t = timed {|| ^git clone -q --no-checkout $url $c }
      let co = timed {|| git-in $c checkout -q -f HEAD }
      stop-proxy $id $ctx.port
      {clone: $t, checkout: $co}
    }
    # Warm mirror, new filter: the mirror is fetched first, untimed.
    let newf = collect $ctx.runs $ctx.max_load {|i|
      let local = fresh-local $ctx.work newf
      let id = start-proxy $ctx.work $local $ctx.port $ctx.upport
      ^git ls-remote $purl | ignore
      let lsr = timed {|| ^git ls-remote $url | ignore }
      if ($c | path exists) { rm -r $c }
      let cl = timed {|| ^git clone -q --no-checkout $url $c }
      stop-proxy $id $ctx.port
      {lsr: $lsr, clone: $cl}
    }
    # Warm: the same filter again on one process.
    let local = fresh-local $ctx.work warm
    let id = start-proxy $ctx.work $local $ctx.port $ctx.upport
    if ($c | path exists) { rm -r $c }
    ^git clone -q --no-checkout $url $c
    let warm = collect $ctx.runs $ctx.max_load {|i|
      if ($c | path exists) { rm -r $c }
      {clone: (timed {|| ^git clone -q --no-checkout $url $c }), lsr: (timed {|| ^git ls-remote $url | ignore })}
    }
    stop-proxy $id $ctx.port
    $facts = (clone-facts $c) | merge (cache-size $local) | insert filter_bytes ($filter | str length)
    $rows = $rows | append [
      (row $layer "proxy-cold clone (empty cache)" $cold clone)
      (row $layer "checkout after clone" $cold checkout)
      (row $layer "new filter, warm mirror: ls-remote" $newf lsr)
      (row $layer "new filter, warm mirror: clone after it" $newf clone)
      (row $layer "warm clone" $warm clone)
      (row $layer "warm ls-remote" $warm lsr)
    ]
  }
  if ($steps | any {|s| $s in [fetch push] }) {
    let local = fresh-local $ctx.work fp
    let id = start-proxy $ctx.work $local $ctx.port $ctx.upport
    if ($c | path exists) { rm -r $c }
    ^git clone -q $url $c
    let file = own-file $c $layer
    # A direct clone of the upstream: the "other client".
    let other = $ctx.work | path join other
    if ($other | path exists) { rm -r $other }
    ^git clone -q $"($ctx.upstream)/($variant).git" $other
    if "fetch" in $steps {
      let fetch = collect $ctx.runs $ctx.max_load {|i|
        git-in $other pull -q --ff-only
        append-line $other $file $"upstream edit ($i)"
        git-in $other commit -qam $"upstream edit ($i)"
        git-in $other push -q origin HEAD:main
        {fetch: (timed {|| git-in $c fetch -q origin })}
      }
      $rows = $rows | append (row $layer "fetch after 1 upstream commit" $fetch fetch)
    }
    if "push" in $steps {
      let hook = $up | path join hooks pre-receive
      let push = {|tag: string|
        collect $ctx.runs $ctx.max_load {|i|
          git-in $c fetch -q origin
          git-in $c reset -q --hard origin/main
          append-line $c $file $"($tag) ($i)"
          git-in $c commit -qam $"($tag) ($i)"
          let t = timed {|| git-in $c push -q origin HEAD:main o+e>| ignore }
          let landed = git-in $up log -1 --format=%s main | str trim
          if $landed != $"($tag) ($i)" { error make {msg: $"push ($tag) ($i) did not land: ($landed)"} }
          {push: $t}
        }
      }
      let with_hook = do $push "push with hook"
      mv $hook $"($hook).off"
      let no_hook = do $push "push without hook"
      mv $"($hook).off" $hook
      $rows = $rows | append [
        (row $layer "push 1 commit, with hook" $with_hook push)
        (row $layer "push 1 commit, no hook" $no_hook push)
      ]
    }
    stop-proxy $id $ctx.port
    rm -r $other
  }
  if ($c | path exists) { rm -r $c }
  {rows: $rows, facts: $facts}
}

# A new mapping on a variant with history: the layer MAPPED gets one more
# include per run, pushed through its own (old) filter. Each run then
# clones the new filter, never seen by the warm proxy.
def mapping [ctx: record, variant: string, layers: list] {
  let up = $ctx.up | path join $"($variant).git"
  let local = fresh-local $ctx.work $"mapping-($variant)"
  let id = start-proxy $ctx.work $local $ctx.port $ctx.upport
  # Warm the proxy with the filters of all measured layers.
  for l in $layers {
    ^git ls-remote $"($ctx.proxy)/($variant).git(filter-of $up $l.layer).git" | ignore
  }
  let all = git-in $up ls-tree -r --name-only main | lines | where {|f| $f | str ends-with "/LAYER.toml" } | each {|f| $f | path dirname }
  let before = $all | each {|l| {layer: $l, filter: (filter-of $up $l)} }
  let tips = {|| $layers | each {|l| {layer: $l.layer, tip: (^git ls-remote $"($ctx.proxy)/($variant).git(filter-of $up $l.layer).git" HEAD | str trim)} } }
  let tips_before = do $tips
  # New includes: crates that include nothing and are not MAPPED.
  let leaves = crate-deps $up | where {|c| ($c.deps | is-empty) and $"($CRATES)/($c.crate)" != $MAPPED } | get crate | first ($ctx.runs + 5)

  let old_url = $"($ctx.proxy)/($variant).git(filter-of $up $MAPPED).git"
  let c = $ctx.work | path join mapped
  if ($c | path exists) { rm -r $c }
  ^git clone -q $old_url $c
  # An old clone with one local commit that is not pushed.
  let old = $ctx.work | path join old-clone
  if ($old | path exists) { rm -r $old }
  ^git clone -q $old_url $old
  let file = own-file $old $MAPPED
  append-line $old $file "local work"
  git-in $old commit -qam "local work"
  let old_tip = git-in $old rev-parse origin/main | str trim

  let n = clone-facts $c | get commits
  mut incs = []
  mut runs = []
  mut i = 0
  while ($runs | length) < $ctx.runs {
    let load = gate $ctx.max_load
    $incs = $incs | append ($leaves | get $i)
    $i += 1
    # The LAYER.toml edit goes through the old filter, like any change.
    git-in $c fetch -q origin
    git-in $c reset -q --hard origin/main
    let inc = $incs | each {|d| $'"($CRATES)/($d)"' } | str join ", "
    $"# Sub-layer brocanth/crates/brocanth-scaffold.\ninclude = [($inc)]\n" | save -f ($c | path join $MAPPED LAYER.toml)
    git-in $c commit -qam $"mapping ($i)"
    let pushed = timed {|| git-in $c push -q origin HEAD:main o+e>| ignore }
    let landed = git-in $up log -1 --format=%s main | str trim
    if $landed != $"mapping ($i)" { error make {msg: $"mapping push ($i) did not land: ($landed)"} }
    let new_url = $"($ctx.proxy)/($variant).git(filter-of $up $MAPPED).git"
    let nc = $ctx.work | path join new-clone
    if ($nc | path exists) { rm -r $nc }
    let cl = timed {|| ^git clone -q --no-checkout $new_url $nc }
    # Pure filter time of the new filter on a fresh copy.
    let tmp = $ctx.work | path join cli
    if ($tmp | path exists) { rm -r $tmp }
    ^cp -c -R $up $tmp
    let f = filter-of $up $MAPPED
    let cli = timed {|| do { cd $tmp; ^josh-filter $f refs/heads/main --update refs/heads/filtered o+e>| ignore } }
    rm -r $tmp
    let r = {push: $pushed, clone: $cl, cli: $cli, load: $load}
    if $pushed.slept or $cl.slept or $cli.slept { print "  run crossed a machine sleep: discarded"; continue }
    $runs = $runs | append $r
  }
  let nc = $ctx.work | path join new-clone
  let new_facts = clone-facts $nc
  let after = $all | each {|l| {layer: $l, filter: (filter-of $up $l)} }
  let changed = $before | zip $after | where {|p| $p.0.filter != $p.1.filter } | each {|p| $p.0.layer }
  let kept = $tips_before | zip (do $tips) | where {|p| $p.0.layer not-in $changed }
  let same = $kept | where {|p| $p.0.tip == $p.1.tip } | length

  # The old clone: the old filter still serves it, and it can still push.
  git-in $old fetch -q origin
  git-in $old rebase -q origin/main
  let old_push = git-in $old push -q origin HEAD:main | complete
  let old_landed = git-in $up log -1 --format=%s main | str trim
  # Switch the old clone to the new filter: new commit IDs.
  append-line $old $file "more local work"
  git-in $old commit -qam "more local work"
  let base = git-in $old rev-parse origin/main | str trim
  let new_url = $"($ctx.proxy)/($variant).git(filter-of $up $MAPPED).git"
  git-in $old remote set-url origin $new_url
  let sw = timed {|| git-in $old fetch -q origin }
  let shared = git-in $old rev-list --count origin/main $"^($base)" | into int
  let rb = timed {|| git-in $old rebase -q --onto origin/main $base }
  let new_push = git-in $old push -q origin HEAD:main | complete
  let new_landed = git-in $up log -1 --format=%s main | str trim
  stop-proxy $id $ctx.port
  rm -r $c $old $nc

  let facts = {
    layer: $MAPPED
    includes_added: ($incs | str join ",")
    old_filter_commits: $n
    new_filter_commits: $new_facts.commits
    new_filter_files: $new_facts.files
    layers_with_changed_filter: ($changed | length)
    layers: ($all | length)
    unchanged_filters_same_tip: $"($same) of ($kept | length) measured layers"
    changed: ($changed | str join ",")
    old_clone_push_after_mapping: $"exit ($old_push.exit_code), landed: ($old_landed)"
    switch_fetch_secs: ($sw.secs | math round -p 2)
    commits_new_after_switch: $shared
    rebase_secs: ($rb.secs | math round -p 2)
    push_after_switch: $"exit ($new_push.exit_code), landed: ($new_landed)"
  }
  {
    rows: [
      (row $MAPPED "mapping: push LAYER.toml edit (old filter)" $runs push)
      (row $MAPPED "mapping: first clone of the new filter (warm proxy)" $runs clone)
      (row $MAPPED "mapping: cli first filter of the new filter" $runs cli)
    ]
    facts: $facts
  }
}
