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
# With --s3, jj-server keeps file contents in an S3-compatible bucket
# instead of a disk directory (docs/s3.md). The S3 settings come from the
# environment (`scripts/s3-env.nu env`): AWS_ENDPOINT_URL, AWS_REGION,
# AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and S3_BUCKET. The script then
# checks that each blob of the server is an object in the bucket, restarts
# the server, and reads the state back with a second, new client.
#
# With --s3 --replicate, Litestream (mise.toml) also replicates the SQLite
# file of jj-server to the same bucket, under jj-server-spike/<random>/.
# The script measures the replication lag, then does a disaster test: stop
# the server, delete its data dir, restore the SQLite file from the bucket
# into a new dir, start a server on it, and read the state back with a
# third, new client (docs/s3.md §6).
#
# The script makes its work directory (with a marker file), and deletes it
# at the end (unless --keep). It stops only the processes it started. It
# does not delete objects in the bucket.
#
# scripts/jj-server-env.nu uses the exported client helpers.

use noindex.nu

const MARKER = ".jj-server-spike-work"

# Each own source file of the layer in its view, as view paths.
export def own-files [repo: path, layer: string] {
  ^layer --repo $repo view $layer
  | lines
  | parse "{path}\t{source}\t{kind}"
  | where kind == own and source == $layer and ($it.path | str contains "/src/")
  | get path
}

# The layer with the biggest view.
export def biggest [repo: path] {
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
export def branch [repo: path, name: string, paths: list<string>] {
  let msg = $"spike: ($name)"
  let head = $"commit refs/heads/($name)\ncommitter t <t@example.invalid> 1767398400 +0000\ndata ($msg | str length)\n($msg)\nfrom refs/heads/main\n"
  let body = $paths | each {|p|
    let data = $"($p)\nchanged\n"
    $"M 100644 inline ($p)\ndata ($data | encode utf8 | bytes length)\n($data)\n"
  } | str join
  $head + $body | ^git -C $repo fast-import --quiet
}

# Run jj-layer; return the wall time. A failure stops the script.
export def --wrapped jj [cwd: path, ...args: string] {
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
export def view-tree [ws: path] {
  open --raw ($ws | path join .jj working_copy layer_state) | lines | where ($it | str starts-with "view ") | first | str substring 5..
}

# The layer workspace steps of scripts/jj-scale.nu, on one backend.
export def steps [s: record, mono: path, ws: path, layer: string, own: list<string>, big: string] {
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

# The S3 settings from the environment. The keys stay in the environment:
# jj-server reads AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY itself.
def s3-env [] {
  let need = [AWS_ENDPOINT_URL AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY S3_BUCKET]
  let missing = $need | where ($env | get -o $it | default "" | is-empty)
  if ($missing | is-not-empty) {
    error make {msg: $"--s3 needs ($missing | str join ', ') in the environment \(scripts/s3-env.nu env\)"}
  }
  {
    endpoint: ($env.AWS_ENDPOINT_URL | str trim --right --char "/")
    region: ($env.AWS_REGION? | default "us-east-1")
    bucket: $env.S3_BUCKET
  }
}

# The jj-server blob objects in the bucket (keys under blobs/, with size),
# by ListObjectsV2 with SigV4. curl reads the keys from stdin, not argv.
export def s3-keys [s3: record] {
  let auth = $"user = \"($env.AWS_ACCESS_KEY_ID):($env.AWS_SECRET_ACCESS_KEY)\"\n"
  mut keys = []
  mut token = ""
  loop {
    let q = {list-type: 2, prefix: "blobs/"} | if $token == "" { $in } else { $in | insert continuation-token $token }
    let url = $"($s3.endpoint)/($s3.bucket)?($q | url build-query)"
    let xml = $auth | ^curl -sS --fail-with-body -K - --aws-sigv4 $"aws:amz:($s3.region):s3" $url | from xml
    let tags = $xml.content
    let text = {|t| $tags | where tag == $t | get -o 0.content.0.content | default "" }
    $keys ++= ($tags | where tag == Contents | each {|c|
      let f = {|t| $c.content | where tag == $t | get 0.content.0.content }
      {key: (do $f Key), size: (do $f Size | into int)}
    })
    if (do $text IsTruncated) != "true" { break }
    $token = do $text NextContinuationToken
  }
  $keys
}

# Check that each blob that the server keeps outside SQLite is an object in
# the bucket (key blobs/<2 hex>/<2 hex>/<blob id>).
export def s3-check [s3: record, db: path, before: list] {
  let keys = s3-keys $s3
  let have = $keys | get key
  let blobs = open $db | query db "select lower(hex(blob_id)) as id from blobs where inline_content is null and content_size > 0"
  let missing = $blobs | where {|b| $"blobs/($b.id | str substring 0..<2)/($b.id | str substring 2..<4)/($b.id)" not-in $have }
  let new = $keys | where key not-in $before
  {
    server_blobs: ($blobs | length)
    missing_in_bucket: ($missing | length)
    bucket_objects: ($keys | length)
    new_objects: ($new | length)
    new_mb: (($new | get size | math sum | default 0) / 1024 / 1024 | math round --precision 1)
  }
}

# Start jj-server with SQLite in <work>/<dir>, and file contents in a disk
# directory there or, with `s3`, in that bucket. Put count-proxy in front of
# it, on free ports. Clients use `url`. A second call reuses the database.
def start-server [work: path, server_bin: path, s3: any = null, --dir: string = "server"] {
  let port = free-port 18100 18199
  let metrics = free-port 18200 18299
  let pport = free-port 18300 18399
  let srv = $work | path join $dir
  mkdir $srv
  let db = $srv | path join meta.sqlite
  let blob_args = if $s3 == null {
    mkdir ($srv | path join blobs)
    [--blob-store local --blob-path ($srv | path join blobs)]
  } else {
    # With an endpoint, jj-server uses path-style URLs.
    [--blob-store s3 --s3-bucket $s3.bucket --s3-endpoint $s3.endpoint --s3-region $s3.region]
  }
  job spawn {
    try {
      (^($server_bin | path join jj-server) --host 127.0.0.1 --port $port --store-type sqlite
        --sqlite-path $db ...$blob_args
        --metrics-listen $"127.0.0.1:($metrics)" o+e>> ($srv | path join server.log))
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

# With --s3: check the bucket, restart the server on the same database and
# bucket, and read the state back with a new client: a new `mono`
# workspace and a new layer workspace at commit `hundred`. Its view tree
# must equal `view` (the view of `hundred` in the first client), and its
# files must have the edits.
def second-client [work: path, server_bin: path, s3: record, before: list, db: path, layer: string, own: list<string>, view: string] {
  let bucket = s3-check $s3 $db $before
  if $bucket.missing_in_bucket > 0 {
    error make {msg: $"($bucket.missing_in_bucket) blobs of the server are missing in the bucket"}
  }
  stop-server $work
  sleep 500ms
  let started = start-server $work $server_bin $s3
  let c = new-client $work $server_bin $started.url second $layer $own $view
  $bucket | merge {second_client_checkout_secs: $c.secs, second_client_view_tree: "equal", second_client_edited_files: $c.edited}
}

# A new client on `url`: a new `mono` workspace (`mono-<name>`) and a new
# layer workspace (`ws-<name>`) at commit `hundred`. Its view tree must
# equal `view`, and the 100 edited files must have the edit.
export def new-client [work: path, server_bin: path, url: string, name: string, layer: string, own: list<string>, view: string] {
  let mono = $work | path join $"mono-($name)"
  ^($server_bin | path join jj) server init --server $url --repo-id spike --workspace-name $name --working-copy-type local $mono
  jj $mono sparse set --clear | ignore
  jj $mono new main | ignore
  jj $mono layer-add $"../ws-($name)" $layer | ignore
  let ws = $work | path join $"ws-($name)"
  let secs = jj $ws new 'description(exact:"hundred\n")'
  let got = view-tree $ws
  if $got != $view {
    error make {msg: $"($name) client: view tree ($got), expected ($view)"}
  }
  let want = $own | first 100
  let edited = $want | where {|f| open --raw ($ws | path join $f) | str contains "edit 100" } | length
  if $edited != ($want | length) {
    error make {msg: $"($name) client: ($edited) of ($want | length) edited files have the edit"}
  }
  {secs: $secs, edited: $edited}
}

# Write the Litestream config for `db` into the work dir. The replica is
# the bucket of the environment, under `prefix`. The config has no keys:
# Litestream reads AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY itself.
def litestream-config [work: path, db: path, s3: record, prefix: string] {
  let cfg = $work | path join litestream.yml
  {
    dbs: [{
      path: $db
      replica: {
        type: s3
        bucket: $s3.bucket
        path: $prefix
        endpoint: $s3.endpoint
        region: $s3.region
        force-path-style: true
      }
    }]
  } | to yaml | save --force $cfg
  $cfg
}

def start-litestream [work: path, cfg: path] {
  job spawn {
    try { ^litestream replicate -no-expand-env -config $cfg o+e>> ($work | path join litestream.log) }
  } | ignore
}

def stop-litestream [work: path] {
  ps --long | where name == litestream and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
}

export def txid [hex: string] { if $hex == "-" { 0 } else { $hex | into int --radix 16 } }

# The local TXID (the last LTX file that Litestream made from the WAL) and
# the replica TXID (the highest TXID of an LTX file in the bucket).
def ls-pos [cfg: path, db: path] {
  let local = ^litestream status -no-expand-env -config $cfg -json $db | from json | get -o 0.local_txid | default "-"
  let replica = ^litestream ltx -no-expand-env -config $cfg -level all -json $db | from json | get -o max_txid | default [] | each {|t| txid $t } | append 0 | math max
  {local: (txid $local), replica: $replica}
}

def now-secs [] { (date now | into int) / 1e9 }

# Replication lag: do `n` small writes (one bookmark each, through the
# client), each after Litestream is idle. For each write, the time from its
# end until Litestream has its last LTX file (local) and until that file is
# in the bucket (replica). A write can give more than one LTX file, so the
# last one is known only when the local TXID stays the same for 1.5 s
# (more than the 1 s monitor interval); that wait is not in the times.
def ls-lag [cfg: path, db: path, ws: path, n: int] {
  1..$n | each {|i|
    ls-drain $cfg $db | ignore
    let before = (ls-pos $cfg $db).local
    jj $ws bookmark create $"lag-($i)" -r "@-" | ignore
    let t0 = now-secs
    mut local = $before
    mut t_local = 0.0
    mut t_replica = 0.0
    loop {
      let p = ls-pos $cfg $db
      let t = now-secs
      if $p.local != $local { $local = $p.local; $t_local = $t; $t_replica = 0.0 }
      if $local > $before and $t_replica == 0.0 and $p.replica >= $local { $t_replica = $t }
      if $t_replica > 0.0 and $t - $t_local >= 1.5 { break }
      if $t - $t0 > 60 { error make {msg: $"lag sample ($i): no replica after 60 s \(($p)\)"} }
      sleep 50ms
    }
    {sample: $i, ltx_files: ($local - $before), local_secs: ($t_local - $t0 | math round --precision 2), replica_secs: ($t_replica - $t0 | math round --precision 2)}
  }
}

# Wait until Litestream has all of the WAL in the bucket: the local TXID
# did not change for 3 s and the replica has it. Returns the seconds.
def ls-drain [cfg: path, db: path] {
  let t0 = now-secs
  mut last = -1
  mut since = $t0
  loop {
    let p = ls-pos $cfg $db
    let t = now-secs
    if $p.local != $last { $last = $p.local; $since = $t }
    if $t - $since >= 3 and $p.replica >= $p.local and $p.local > 0 { break }
    if $t - $t0 > 120 { error make {msg: $"litestream did not drain in 120 s \(($p)\)"} }
    sleep 200ms
  }
  (now-secs) - $t0 | math round --precision 2
}

# Rows of each table of a SQLite file: count and a digest of the sorted
# rows. Two files with the same result hold the same data.
export def db-digest [db: path] {
  let conn = open $db
  $conn | query db "select name from sqlite_master where type = 'table' and name not like 'sqlite_%' order by name" | get name | each {|t|
    let rows = $conn | query db $"select * from \"($t)\""
    let digest = $rows | each { to nuon } | sort | str join "\n" | hash sha256 | str substring 0..<16
    {table: $t, rows: ($rows | length), sha256: $digest}
  }
}

# Disaster test: stop the server, wait for Litestream to drain, stop it,
# delete the server data dir, restore the SQLite file from the bucket into
# <work>/server-restored, start a server on it and read the state back
# with a new client. The restored data must equal the lost data, and the
# client must see the same commits, view tree and edits.
def disaster [work: path, server_bin: path, s3: record, cfg: path, db: path, before: list, layer: string, own: list<string>, view: string, trees: record] {
  stop-server $work
  let drain = ls-drain $cfg $db
  stop-litestream $work
  sleep 500ms
  let lost = db-digest $db
  let lost_mb = ^du -sk ($db | path dirname) | split row "\t" | first | into int | $in / 1024 | math round --precision 1
  let replica_kb = ^litestream ltx -no-expand-env -config $cfg -level all -json $db | from json | get size | math sum | $in / 1024 | math round
  # The server dir is inside the work dir, which has the marker.
  if not ($work | path join $MARKER | path exists) { error make {msg: $"($work) has no marker"} }
  rm -r ($db | path dirname)

  let fresh = $work | path join server-restored
  mkdir $fresh
  let out = $fresh | path join ($db | path basename)
  let t0 = now-secs
  ^litestream restore -no-expand-env -config $cfg -integrity-check quick -o $out $db
  let restore_secs = (now-secs) - $t0 | math round --precision 2
  let got = db-digest $out
  if $got != $lost {
    let diff = $lost | zip $got | where {|p| $p.0 != $p.1 } | each {|p| {lost: $p.0, restored: $p.1} }
    error make {msg: $"restored data differs from the lost data: ($diff | to nuon)"}
  }

  let t1 = now-secs
  let started = start-server $work $server_bin $s3 --dir server-restored
  let start_secs = (now-secs) - $t1 | math round --precision 2
  let c = new-client $work $server_bin $started.url third $layer $own $view
  let export = $work | path join export-restored.git
  ^($server_bin | path join jj) server export-git --server $started.url --repo-id spike --bare --git-dir $export
  let got_trees = {
    one: (^git -C $export rev-parse "spike-one^{tree}" | str trim)
    hundred: (^git -C $export rev-parse "spike-hundred^{tree}" | str trim)
  }
  if $got_trees != $trees {
    error make {msg: $"restored server: trees ($got_trees), expected ($trees)"}
  }
  let bucket = s3-check $s3 $out $before
  if $bucket.missing_in_bucket > 0 {
    error make {msg: $"restored server: ($bucket.missing_in_bucket) blobs missing in the bucket"}
  }
  {
    drain_secs: $drain
    lost_dir_mb: $lost_mb
    replica_ltx_kb: $replica_kb
    restore_secs: $restore_secs
    restored_tables: ($got | length)
    restored_rows: ($got | get rows | math sum)
    restored_data: "equal"
    server_start_secs: $start_secs
    third_client_checkout_secs: $c.secs
    third_client_view_tree: "equal"
    third_client_edited_files: $c.edited
    restored_trees: "equal"
    restored_blobs_missing_in_bucket: $bucket.missing_in_bucket
  }
}

# Run the jj-layer e2e tests against a local jj-server: the harness runs
# jj-layer-server (JJ_LAYER_TEST_BIN) and reads JJ_LAYER_TEST_SERVER.
def "main e2e" [
  --server-bin: path # Directory with jj-server and the jj-server CLI `jj`
  --client-bin: path # Directory with jj-layer-server and examples/count-proxy. Default: <crate target>/release
  --s3 # Keep file contents in the S3 bucket of the environment (docs/s3.md)
  ...filter: string # Test name filter, passed to the test binary
] {
  let root = $env.FILE_PWD | path dirname
  let client = client-bin $root $client_bin
  if $server_bin == null { error make {msg: "--server-bin is required"} }
  let server_bin = $server_bin | path expand
  $env.PATH = $env.PATH | prepend ($client | path join examples)
  let work = mktemp -d -p (noindex tmp $root) jj-server-e2e.XXXXXX
  touch ($work | path join $MARKER)
  let s3 = if $s3 { s3-env }
  let before = if $s3 != null { s3-keys $s3 | get key } else { [] }
  let started = start-server $work $server_bin $s3
  $env.JJ_LAYER_TEST_BIN = $client | path join jj-layer-server
  $env.JJ_LAYER_TEST_SERVER = $started.url
  $env.JJ_LAYER_TEST_SERVER_CLI = $server_bin | path join jj
  $env.JJ_SERVER_USE_DAEMON = "0"
  let r = do { cd $root; ^cargo test --locked -p jj-layer --test e2e -- ...$filter } | complete
  let check = if $s3 != null { s3-check $s3 $started.db $before }
  stop-server $work
  if ($work | path join $MARKER | path exists) { rm -r $work }
  print $r.stdout
  print --stderr $r.stderr
  if $check != null {
    print $"bucket: ($check)"
    if $check.missing_in_bucket > 0 { error make {msg: "blobs of the server are missing in the bucket"} }
  }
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
  --s3 # Keep file contents in the S3 bucket of the environment (docs/s3.md)
  --replicate # With --s3: replicate the SQLite file with Litestream, measure the lag, run the disaster test
  --lag-samples: int = 5 # With --replicate: number of writes for the lag measure
] {
  let root = $env.FILE_PWD | path dirname
  if $replicate and not $s3 { error make {msg: "--replicate needs --s3"} }
  if $replicate and (which litestream | is-empty) { error make {msg: "litestream not found: run through mise (mise.toml)"} }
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
    stop-litestream $work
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

    let s3 = if $s3 { s3-env }
    let before = if $s3 != null { s3-keys $s3 | get key } else { [] }
    let started = start-server $work $server_bin $s3
    let url = $started.url
    let s = {server: ($started | insert closure (closure $gen $layer))}
    let db = $started.db
    let srv = $started.dir
    # Litestream starts on the new, empty database, before the import.
    let ls_cfg = if $replicate {
      let cfg = litestream-config $work $db $s3 $"jj-server-spike/(random chars --length 8 | str lowercase)"
      start-litestream $work $cfg
      $cfg
    }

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
    # Before second-client: it restarts the server on new ports, and the
    # workspace ws-server knows the old URL only.
    let lag = if $replicate { ls-lag $ls_cfg $db $wss $lag_samples }
    let disk = {
      server_db_mb: (^du -sk $db | split row "\t" | first | into int | $in / 1024 | math round)
      server_blobs_mb: (if $s3 == null { ^du -sk ($srv | path join blobs) | split row "\t" | first | into int | $in / 1024 | math round })
      mono_jj_kb: (^du -sk ($monos | path join .jj) | split row "\t" | first | into int)
      ws_jj_kb: (^du -sk ($wss | path join .jj) | split row "\t" | first | into int)
      git_repo_mb: (^du -sk ($gen | path join .git) | split row "\t" | first | into int | $in / 1024 | math round)
    }
    let remote = if $s3 != null { second-client $work $server_bin $s3 $before $db $layer $own $r.views.1 }
    let dr = if $replicate { disaster $work $server_bin $s3 $ls_cfg $db $before $layer $own $r.views.1 $trees }

    print "\njj-server steps (daemon off; kB through the proxy; RPC counts; new rows in the server store):"
    print ($pre ++ $r.rows | to md)
    print "\nview trees on the server:"
    print ($stored | to md)
    print $"server disk: ($disk)"
    print $"trees on jj-server: ($trees)"
    if $remote != null {
      print $"\nS3 bucket and second client: ($remote)"
    }
    if $lag != null {
      print "\nLitestream lag (seconds from the end of a write; sync-interval 1 s):"
      print ($lag | to md)
      print $"replica_secs: min ($lag.replica_secs | math min), median ($lag.replica_secs | math median), max ($lag.replica_secs | math max)"
    }
    if $dr != null {
      print $"\ndisaster test: ($dr)"
    }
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
