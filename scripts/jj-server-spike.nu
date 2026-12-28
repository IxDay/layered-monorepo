#!/usr/bin/env nu
# jj-server as the store of jj-layer (docs/jj-vfs-eval.md §6): run the same
# layer workspace steps on the Git backend and on a local jj-server (SQLite
# and disk), and count what each step downloads and uploads.
#
# Needs `jj-layer-server` and its `count-proxy` example (the crate
# crates/jj-layer-server, outside the root workspace; `mise run
# jj-server-spike` builds both), `layer` (`mise run release`), and jj-server
# and the jj-server CLI (`jj`) built from the commit that
# crates/jj-layer-server/Cargo.toml pins, for example:
#   cargo install --locked --git https://github.com/jj-vcs/jj-server
#     --rev <rev> --root <dir> jj-server cli
# then pass --server-bin <dir>/bin.
#
# The client talks to count-proxy, which forwards to jj-server and counts
# bytes. jj-server's /metrics gives the read RPCs (one per object), and its
# SQLite database the trees and blobs it stores.
#
# The script makes its work directory (with a marker file), and deletes it
# at the end (unless --keep). It stops only the processes it started.

use noindex.nu

const MARKER = ".jj-server-spike-work"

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

# A branch `name` on top of main that changes the content of `paths`.
def branch [repo: path, name: string, paths: list<string>] {
  let msg = $"spike: ($name)"
  let head = $"commit refs/heads/($name)\ncommitter t <t@example.invalid> 1767398400 +0000\ndata ($msg | str length)\n($msg)\nfrom refs/heads/main\n"
  let body = $paths | each {|p|
    let data = $"($p)\nchanged\n"
    $"M 100644 inline ($p)\ndata ($data | encode utf8 | bytes length)\n($data)\n"
  } | str join
  $head + $body | ^git -C $repo fast-import --quiet
}

# Run jj-layer; return the wall time. A failure stops the script.
def --wrapped jj [cwd: path, ...args: string] {
  let t0 = date now
  let r = do { cd $cwd; ^$env.JJ_LAYER_BIN ...$args } | complete
  let secs = (date now) - $t0
  if $r.exit_code != 0 {
    error make {msg: $"jj-layer ($args | str join ' ') failed in ($cwd):\n($r.stderr)"}
  }
  $secs / 1sec | math round --precision 2
}

# A free 127.0.0.1 port in [start, end] on which nothing listens.
def free-port [start: int, end: int] {
  let p = port $start $end
  let l = ^lsof -nP $"-iTCP:($p)" -sTCP:LISTEN | complete
  if ($l.stdout | str trim | is-not-empty) { error make {msg: $"port ($p) is in use"} }
  $p
}

def wait-for [url: string] {
  for _ in 1..100 {
    let r = do { ^curl -s -o /dev/null -w "%{http_code}" $url } | complete
    if $r.stdout == "200" { return }
    sleep 100ms
  }
  error make {msg: $"($url) did not start"}
}

# Counters of the server side: bytes through the proxy, read RPCs by method,
# rows in the SQLite store.
def counters [s: record] {
  sleep 300ms # the proxy saves its totals every 100 ms
  let p = open --raw $s.proxy_stats | str trim | split row " " | each { into int }
  let m = http get $"http://127.0.0.1:($s.metrics)/metrics" | lines | where ($it | str starts-with "jj_server_rpc_requests_total{")
  let rpc = $m | each {|l|
    let method = $l | parse -r 'grpc_method="(?<m>[^"]+)"' | get m.0
    let n = $l | split row "} " | last | into float | into int
    {method: $method, n: $n}
  } | group-by method | transpose method rows | each {|g| {method: $g.method, n: ($g.rows.n | math sum)} }
  let db = open $s.db
  let trees = $db | query db "select count(*) as n from trees" | get n.0
  let blobs = $db | query db "select count(*) as n, coalesce(sum(content_size), 0) as b from blobs"
  {
    dump: (ls $s.dump | get size.0 | into int)
    up: $p.0, down: $p.1
    rpc: ($rpc | reduce -f {} {|r, acc| $acc | insert $r.method $r.n })
    trees: $trees, blobs: $blobs.n.0, blob_bytes: $blobs.b.0
  }
}

# Layer dirs (`group<g>/l<i>`) named in the requests that a step sent (path
# hints of reads and writes), outside the include closure.
def outside [s: record, a: record, b: record] {
  if $b.dump == $a.dump { return [] }
  let keep = $s.closure | each {|l| $l | split row "/" | first 2 | str join "/" }
  open --raw $s.dump | bytes at $a.dump..<$b.dump | decode utf-8
  | parse -r '(?<l>group\d+/l\d+)' | get l | uniq | where $it not-in $keep
}

def delta [s: record, a: record, b: record] {
  let r = {|m| ($b.rpc | get -o $m | default 0) - ($a.rpc | get -o $m | default 0) }
  let reads = [ReadTree ReadFile ReadCommit ReadSymlink ListCommits]
  let other = $b.rpc | columns | where $it not-in $reads | each {|m| {m: $m, n: (do $r $m)} } | where n > 0
  {
    down_kb: (($b.down - $a.down) / 1024 | math round)
    up_kb: (($b.up - $a.up) / 1024 | math round)
    read_tree: (do $r ReadTree)
    read_file: (do $r ReadFile)
    read_commit: (do $r ReadCommit)
    list_commits: (do $r ListCommits)
    new_trees: ($b.trees - $a.trees)
    new_blobs: ($b.blobs - $a.blobs)
    outside_closure: (outside $s $a $b | length)
    other_rpcs: ($other | each {|o| $"($o.m) ($o.n)" } | str join ", ")
  }
}

# Run a step; on the server, add the counter deltas.
def --wrapped step [s: record, name: string, cwd: path, ...args: string] {
  if $s.server == null {
    return {step: $name, secs: (jj $cwd ...$args)}
  }
  let a = counters $s.server
  let secs = jj $cwd ...$args
  let b = counters $s.server
  {step: $name, secs: $secs} | merge (delta $s.server $a $b)
}

# The view tree ID in the layer state of a workspace.
def view-tree [ws: path] {
  open --raw ($ws | path join .jj working_copy layer_state) | lines | where ($it | str starts-with "view ") | first | str substring 5..
}

# The layer workspace steps of scripts/jj-scale.nu, on one backend.
def steps [s: record, mono: path, ws: path, layer: string, own: list<string>, big: string] {
  mut rows = []
  $rows ++= [(step $s "layer-add ws <layer>" $mono layer-add $"../($ws | path basename)" $layer)]
  $rows ++= [(step $s "new main (first check-out)" $ws new main)]
  let view1 = view-tree $ws
  $rows ++= [(step $s "status, no edits" $ws status)]
  edit $ws ($own | first 1) "edit 1"
  $rows ++= [(step $s "status, 1 file edited (snapshot)" $ws status)]
  $rows ++= [(step $s "commit -m one" $ws commit -m one)]
  edit $ws ($own | first 100) "edit 100"
  $rows ++= [(step $s "status, 100 files edited (snapshot)" $ws status)]
  $rows ++= [(step $s "commit -m hundred" $ws commit -m hundred)]
  let view2 = view-tree $ws
  $rows ++= [(step $s "new main- (switch, other tree)" $ws new "main-")]
  $rows ++= [(step $s "edit one (switch, 100 files differ)" $ws edit 'description(exact:"one\n")')]
  $rows ++= [(step $s "edit hundred" $ws edit 'description(exact:"hundred\n")')]
  $rows ++= [(step $s $"new ($big) \(switch, 5000 paths\)" $ws new $big)]
  $rows ++= [(step $s "new main (switch back)" $ws new main)]
  {rows: $rows, views: [$view1 $view2]}
}

# Start jj-server with SQLite and a disk blob store in <work>/server, and
# count-proxy in front of it, on free ports. Clients use `url`.
def start-server [work: path, server_bin: path] {
  let port = free-port 18100 18199
  let metrics = free-port 18200 18299
  let pport = free-port 18300 18399
  let srv = $work | path join server
  mkdir ($srv | path join blobs)
  let db = $srv | path join meta.sqlite
  job spawn {
    try {
      (^($server_bin | path join jj-server) --host 127.0.0.1 --port $port --store-type sqlite
        --sqlite-path $db --blob-store local --blob-path ($srv | path join blobs)
        --metrics-listen $"127.0.0.1:($metrics)" o+e> ($srv | path join server.log))
    }
  } | ignore
  let proxy_stats = $srv | path join proxy.stats
  # The requests, to find the paths that each step reads.
  let dump = $srv | path join requests.bin
  job spawn { try { ^count-proxy $pport $port $proxy_stats $dump o+e> ($srv | path join proxy.log) } } | ignore
  wait-for $"http://127.0.0.1:($metrics)/healthz"
  sleep 300ms
  {url: $"http://127.0.0.1:($pport)", dir: $srv, proxy_stats: $proxy_stats, dump: $dump, metrics: $metrics, db: $db}
}

# Stop the processes that start-server started (matched by the work dir).
def stop-server [work: path] {
  ps --long | where name in [jj-server count-proxy] and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
}

# The release directory of crates/jj-layer-server (its own workspace, so
# its own target directory unless CARGO_TARGET_DIR is set).
def client-bin [root: path, dir: any] {
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join crates jj-layer-server target)
  $dir | default ($target | path join release) | path expand
}

# Run the jj-layer e2e tests against a local jj-server: the harness runs
# jj-layer-server (JJ_LAYER_TEST_BIN) and reads JJ_LAYER_TEST_SERVER.
def "main e2e" [
  --server-bin: path # Directory with jj-server and the jj-server CLI `jj`
  --client-bin: path # Directory with jj-layer-server and examples/count-proxy. Default: <crate target>/release
  ...filter: string # Test name filter, passed to the test binary
] {
  let root = $env.FILE_PWD | path dirname
  let client = client-bin $root $client_bin
  if $server_bin == null { error make {msg: "--server-bin is required"} }
  let server_bin = $server_bin | path expand
  $env.PATH = $env.PATH | prepend ($client | path join examples)
  let work = mktemp -d -p (noindex tmp $root) jj-server-e2e.XXXXXX
  touch ($work | path join $MARKER)
  let started = start-server $work $server_bin
  $env.JJ_LAYER_TEST_BIN = $client | path join jj-layer-server
  $env.JJ_LAYER_TEST_SERVER = $started.url
  $env.JJ_LAYER_TEST_SERVER_CLI = $server_bin | path join jj
  $env.JJ_SERVER_USE_DAEMON = "0"
  let r = do { cd $root; ^cargo test --locked -p jj-layer --test e2e -- ...$filter } | complete
  stop-server $work
  if ($work | path join $MARKER | path exists) { rm -r $work }
  print $r.stdout
  print --stderr $r.stderr
  if $r.exit_code != 0 { error make {msg: "e2e tests failed on jj-server"} }
}

def main [
  --work: path # Work directory; must not exist. Default: .work.noindex/jj-server-spike
  --files: int = 100000 # Own files in the generated repo
  --layers: int = 50 # Layers in the generated repo
  --seed: int = 1
  --layer: string # Layer to measure. Default: the layer with the biggest view
  --keep # Keep the work directory
  --bin: path # Directory with layer. Default: <cargo target>/release
  --client-bin: path # Directory with jj-layer-server and examples/count-proxy. Default: <crate target>/release
  --server-bin: path # Directory with jj-server and the jj-server CLI `jj`
  --skip-git # Run the jj-server steps only
  --verify # Set JJ_LAYER_VERIFY_VIEW=1
] {
  let root = $env.FILE_PWD | path dirname
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  let bin = $bin | default ($target | path join release) | path expand
  let client = client-bin $root $client_bin
  if $server_bin == null { error make {msg: "--server-bin is required"} }
  let server_bin = $server_bin | path expand
  $env.PATH = $env.PATH | prepend [$bin ($client | path join examples)]
  # jj-layer-server runs both the Git backend and the jj-server steps.
  $env.JJ_LAYER_BIN = $client | path join jj-layer-server
  for f in [($bin | path join layer) $env.JJ_LAYER_BIN ($client | path join examples count-proxy) ($server_bin | path join jj-server) ($server_bin | path join jj)] {
    if not ($f | path exists) { error make {msg: $"($f) not found"} }
  }

  let work = $work | default ($root | path join .work.noindex jj-server-spike) | path expand
  if ($work | path exists) { error make {msg: $"($work) exists; remove it first"} }
  mkdir $work
  touch ($work | path join $MARKER)
  $env.JJ_CONFIG = $work | path join jj.toml
  "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n" | save $env.JJ_CONFIG
  # With --verify, each incremental view is checked against a full build
  # (this reads the whole closure, so the counters grow).
  if $verify { $env.JJ_LAYER_VERIFY_VIEW = "1" }
  # No caching daemon: each command reads from the server, so the counters
  # show what the command needs. Its state would also go to the home dir.
  $env.JJ_SERVER_USE_DAEMON = "0"

  let cleanup = {||
    stop-server $work
    if not $keep and ($work | path join $MARKER | path exists) { rm -r $work }
  }

  try {
    let gen = $work | path join gen
    ^nu ($root | path join fixtures gen-large.nu) $gen --files $files --layers $layers --seed $seed
    let n = ^git -C $gen ls-tree -r main | lines | length
    let layer = $layer | default { biggest $gen }
    let own = own-files $gen $layer
    let view_files = ^layer --repo $gen view $layer | lines | length
    let changeable = ^layer --repo $gen view $layer | lines | parse "{path}\t{source}\t{kind}" | where kind == own and ($it.path | str contains "/src/") | get path
    let big = "big5000"
    branch $gen $big ($changeable | first 5000)
    print $"repo: ($n) files, ($layers) layers; layer ($layer): view ($view_files) files"

    # Git backend, as in jj-scale.
    let git_run = if not $skip_git {
      ^git -C $gen symbolic-ref HEAD refs/heads/spike-unborn
      let s = {server: null}
      jj $work git init $"--git-repo=($gen)" mono-git | ignore
      let mono = $work | path join mono-git
      jj $mono sparse set --clear | ignore
      jj $mono new main | ignore
      let r = steps $s $mono ($work | path join ws-git) $layer $own $big
      let tree = {|rev|
        let id = do { cd ($work | path join ws-git); ^$env.JJ_LAYER_BIN log --no-graph -r $"description\(exact:\"($rev)\\n\"\)" -T commit_id }
        ^git -C $gen rev-parse $"($id)^{tree}" | str trim
      }
      $r | insert trees {one: (do $tree one), hundred: (do $tree hundred)}
    }

    let started = start-server $work $server_bin
    let url = $started.url
    let s = {server: ($started | insert closure (closure $gen $layer))}
    let db = $started.db
    let srv = $started.dir

    let c0 = counters $s.server
    let t0 = date now
    ^($server_bin | path join jj) server import-git --server $url --create --repo-id spike --git-dir $gen
    let import = {step: "server import-git", secs: (((date now) - $t0) / 1sec | math round --precision 2)} | merge (delta $s.server $c0 (counters $s.server))
    let monos = $work | path join mono-server
    ^($server_bin | path join jj) server init --server $url --repo-id spike --working-copy-type local $monos
    let pre = [
      $import
      (step $s "sparse set --clear (mono)" $monos sparse set --clear)
      (step $s "new main (mono, no files)" $monos new main)
    ]
    let r = steps $s $monos ($work | path join ws-server) $layer $own $big
    # Are the view trees (no commit names them) on the server?
    let stored = $r.views | each {|v|
      let n = open $db | query db $"select count\(*\) as n from trees where hex\(tree_id\) = '($v | str uppercase)'" | get n.0
      {view_tree: $v, on_server: ($n > 0)}
    }
    # Tree IDs: export the two commits to Git through bookmarks.
    let wss = $work | path join ws-server
    jj $wss bookmark create spike-one -r 'description(exact:"one\n")' | ignore
    jj $wss bookmark create spike-hundred -r 'description(exact:"hundred\n")' | ignore
    let export = $work | path join export.git
    ^($server_bin | path join jj) server export-git --server $url --repo-id spike --bare --git-dir $export
    let trees = {
      one: (^git -C $export rev-parse "spike-one^{tree}" | str trim)
      hundred: (^git -C $export rev-parse "spike-hundred^{tree}" | str trim)
    }
    let disk = {
      server_db_mb: (^du -sk $db | split row "\t" | first | into int | $in / 1024 | math round)
      server_blobs_mb: (^du -sk ($srv | path join blobs) | split row "\t" | first | into int | $in / 1024 | math round)
      mono_jj_kb: (^du -sk ($monos | path join .jj) | split row "\t" | first | into int)
      ws_jj_kb: (^du -sk ($wss | path join .jj) | split row "\t" | first | into int)
      git_repo_mb: (^du -sk ($gen | path join .git) | split row "\t" | first | into int | $in / 1024 | math round)
    }

    print "\njj-server steps (daemon off; kB through the proxy; RPC counts; new rows in the server store):"
    print ($pre ++ $r.rows | to md)
    print "\nview trees on the server:"
    print ($stored | to md)
    print $"server disk: ($disk)"
    print $"trees on jj-server: ($trees)"
    if $git_run != null {
      print "\nGit backend steps:"
      let both = $git_run.rows | zip ($r.rows) | each {|p| {step: $p.0.step, git_secs: $p.0.secs, server_secs: $p.1.secs} }
      print ($both | to md)
      print $"trees on Git: ($git_run.trees)"
      if $git_run.trees != $trees { error make {msg: "tree IDs differ between the Git backend and jj-server"} }
      print "tree IDs: equal"
    }
  } catch {|e|
    do $cleanup
    error make {msg: $e.msg}
  }
  do $cleanup
}
