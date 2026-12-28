#!/usr/bin/env nu
# jj-server in the kind cluster of scripts/s3-env.nu (docs/s3.md §7): build
# the image (deploy/jj-server/Dockerfile), load it into kind, deploy the
# StatefulSet (jj-server, Litestream restore and sidecar), and test it from
# the host with the client side of scripts/jj-server-spike.nu.
#
# The gRPC port is on 127.0.0.1:18880 of the host (scripts/s3-env/kind.yaml).
# The script uses the kubeconfig of scripts/s3-env.nu and refuses a cluster
# without its marker. `undeploy` deletes the namespace only; `s3-down`
# deletes the cluster.
#
# Auth (docs/s3.md §8): `deploy` generates a random test token into
# .work.noindex/s3-env/jj-server-token (mode 0600) and puts it in the Secret
# jj-server-auth. The clients read the file through
# JJ_SERVER_CLIENT_AUTH_TOKEN_FILE. The script never prints the token.
# `s3-down` deletes the file with the cluster.

use jj-server-spike.nu [own-files biggest branch jj view-tree steps s3-keys s3-check new-client db-digest txid]

const CLUSTER = "layered-s3"
const IMAGE = "layered-jj-server:44ce9be"
const NS = "jj-server"
const POD = "jj-server-0"
const PVC = "data-jj-server-0"
const URL = "http://127.0.0.1:18880"
# In-pod Litestream config (the ConfigMap in deploy/jj-server/jj-server.yaml).
const POD_CFG = "/etc/litestream/litestream.yml"
const POD_DB = "/data/meta.sqlite"
# Replica path in the bucket; same as the ConfigMap.
const REPLICA_PATH = "jj-server-kind"
const MARKER = ".jj-server-env-work"

def repo [] { $env.FILE_PWD | path dirname }
def s3-state [] { repo | path join .work.noindex s3-env }
def kubeconfig [] { s3-state | path join kubeconfig }
def manifest [] { repo | path join deploy jj-server jj-server.yaml }
def token-file [] { s3-state | path join jj-server-token }

def --wrapped kc [...args] { ^kubectl --kubeconfig (kubeconfig) ...$args }

# A random test token (64 alphanumeric characters) in a new file with mode
# 0600. Only for the kind test cluster.
def new-token [file: path] {
  touch $file
  ^chmod 600 $file
  random chars --length 64 | save --force $file
}

# Make the namespace and the Secret jj-server-auth from the token file. The
# token goes to kubectl through a pipe, not through an argument or stdout.
def apply-auth-secret [] {
  if not (token-file | path exists) { new-token (token-file) }
  kc create namespace $NS --dry-run=client -o yaml | kc apply -f - | ignore
  kc -n $NS create secret generic jj-server-auth $"--from-file=tokens=(token-file)" --dry-run=client -o yaml | kc apply -f - | ignore
}

# Run `run` with no client credential, or with the token file `token`. It
# must fail with gRPC status Unauthenticated. Returns the error line.
def refused [client: string, run: closure, token?: path] {
  let r = do {
    hide-env -i JJ_SERVER_CLIENT_AUTH_TOKEN JJ_SERVER_CLIENT_AUTH_TOKEN_FILE
    if $token != null { $env.JJ_SERVER_CLIENT_AUTH_TOKEN_FILE = $token }
    do $run | complete
  }
  let line = $r.stdout + $r.stderr | lines | where ($it =~ "(?i)unauthenticated") | get -o 0
  if $r.exit_code == 0 or $line == null {
    error make {msg: $"($client): not refused \(exit ($r.exit_code)\): ($r.stderr | str trim)"}
  }
  {client: $client, exit_code: $r.exit_code, error: ($line | str trim)}
}

def now-secs [] { (date now | into int) / 1e9 }
def secs-since [t0: float] { (now-secs) - $t0 | math round --precision 2 }

# The cluster must exist and be the one that scripts/s3-env.nu created.
def need-cluster [] {
  let exists = ^kind get clusters | lines | any {|c| $c == $CLUSTER }
  if not $exists or not (s3-state | path join .s3-env | path exists) {
    error make {msg: $"no kind cluster ($CLUSTER) from scripts/s3-env.nu: run `mise run s3-up` first"}
  }
}

# The S3 test settings of scripts/s3-env.nu, as a record.
def s3-settings [] {
  ^nu (repo | path join scripts s3-env.nu) env | from nuon
}

def image-exists [] {
  (^docker image inspect $IMAGE | complete).exit_code == 0
}

# The pod as a record, or null if it does not exist.
def pod [] {
  let r = kc -n $NS get pod $POD -o json | complete
  if $r.exit_code != 0 { return null }
  $r.stdout | from json
}

def ready [p: any] {
  $p != null and ($p.status.conditions? | default [] | any {|c| $c.type == Ready and $c.status == "True" })
}

# Wait until a pod with a UID other than `old` is Ready. Returns seconds.
def wait-ready [old: string, --timeout: duration = 300sec] {
  let t0 = now-secs
  loop {
    let p = pod
    if $p != null and $p.metadata.uid != $old and (ready $p) { break }
    if (now-secs) - $t0 > ($timeout / 1sec) {
      error make {msg: $"($POD) not ready after ($timeout): (kc -n $NS describe pod $POD | complete | get stdout | lines | last 15 | str join "\n")"}
    }
    sleep 200ms
  }
  secs-since $t0
}

# Run the layer client in workspace `ws`, read-only. Its debug log counts
# the calls it retried (crates/jj-layer-server/src/retry.rs).
def layer-read [ws: path, args: list<string>] {
  let t0 = now-secs
  let r = with-env {JJ_LOG: "jj_layer_server=debug"} {
    do { cd $ws; ^$env.JJ_LAYER_BIN --ignore-working-copy ...$args } | complete
  }
  {
    start: $t0
    exit: $r.exit_code
    secs: (secs-since $t0)
    retries: ($r.stderr | lines | where $it =~ "; retrying" | length)
    error: (if $r.exit_code != 0 { $r.stderr | ansi strip | lines | where $it !~ "DEBUG|; retrying" | str join " | " | str substring 0..400 })
    stderr: (if $r.exit_code != 0 { $r.stderr | ansi strip })
  }
}

# The first client command after a restart. Pod Ready does not mean that
# the node port already routes to the new pod (docs/s3.md §8); the client
# must retry through that window itself, so the command must pass.
def first-read [ws: path] {
  let r = layer-read $ws [log --no-graph -r "@-" -T commit_id]
  if $r.exit == 0 {
    {first_read_secs: $r.secs, first_read_retries: $r.retries}
  } else {
    error make {msg: $"first read after the restart failed: ($r.error)"}
  }
}

# (e) `n` pod restarts while one client runs reads without a pause. No read
# may fail. Returns the restarts and the reads.
# The reads: op heads, operation and view (log), all trees (file list), the
# 100 edited files (diff --stat).
def restart-loop [ws: path, n: int, work: path] {
  let done = $work | path join restart-loop-done
  let hundred = 'description(exact:"hundred\n")'
  let reads = [
    [log --no-graph -r "@-" -T commit_id]
    [file list -r $hundred]
    [diff --stat -r $hundred]
  ]
  for args in $reads {
    let r = layer-read $ws $args
    if $r.exit != 0 { error make {msg: $"\(e\) read ($args) fails before the restarts: ($r.error)"} }
  }
  let out = [restarter reader] | par-each {|role|
    if $role == restarter {
      let rows = try {
        1..$n | each {|i|
          let uid = (pod).metadata.uid
          let deleted_at = now-secs
          kc -n $NS delete pod $POD --wait=false | ignore
          let ready = wait-ready $uid
          # Let some reads reach the new pod before the next restart.
          sleep 1sec
          {restart: $i, deleted_at: $deleted_at, ready_secs: $ready}
        }
      } catch {|e| touch $done; error make {msg: $e.msg} }
      touch $done
      {role: $role, rows: $rows}
    } else {
      mut rows = []
      mut k = 0
      let t0 = now-secs
      while not ($done | path exists) and (now-secs) - $t0 < 900 {
        $rows = $rows | append (layer-read $ws ($reads | get ($k mod ($reads | length))) | insert cmd ($reads | get ($k mod ($reads | length)) | first))
        $k += 1
      }
      {role: $role, rows: $rows}
    }
  }
  let restarts = $out | where role == restarter | get 0.rows
  let rows = $out | where role == reader | get 0.rows
  let failed = $rows | where exit != 0
  let summary = {
    restarts: ($restarts | length)
    ready_secs: $"($restarts | get ready_secs | math min) to ($restarts | get ready_secs | math max)"
    reads: ($rows | length)
    failed_reads: ($failed | length)
    reads_with_retries: ($rows | where retries > 0 | length)
    retries: ($rows | get retries | math sum)
    max_read_secs: ($rows | get secs | math max)
    max_read_secs_without_retry: ($rows | where retries == 0 | get secs | append 0 | math max)
  }
  if ($failed | is-not-empty) {
    # Outside the work directory, so that it stays after the cleanup.
    let log = repo | path join .work.noindex jj-server-env-failed-reads.nuon
    {summary: $summary, restarts: $restarts, failed: $failed} | to nuon | save --force $log
    error make {msg: $"\(e\) ($failed | length) of ($rows | length) reads failed: ($summary | to nuon)\n($failed | reject stderr | to md)\nFull log: ($log)"}
  }
  $summary
}

def pvc-uid [] {
  kc -n $NS get pvc $PVC -o jsonpath={.metadata.uid}
}

# The restore init container: run time (from its status, 1 s resolution),
# exit code and log.
def restore-info [p: record] {
  let s = $p.status.initContainerStatuses | where name == restore | first
  let t = $s.state.terminated
  {
    restore_container_secs: ((($t.finishedAt | into datetime) - ($t.startedAt | into datetime)) / 1sec)
    restore_exit: $t.exitCode
    restore_log: (kc -n $NS logs $POD -c restore | str trim)
  }
}

# Host-side Litestream config for the replica in the bucket (host endpoint).
# The database path is a name only: `ltx` and `restore -o` do not open it.
def host-ls-config [work: path, s3: record] {
  let cfg = $work | path join litestream-host.yml
  {
    dbs: [{
      path: ($work | path join replica meta.sqlite)
      replica: {
        type: s3
        bucket: $s3.S3_BUCKET
        path: $REPLICA_PATH
        endpoint: $s3.AWS_ENDPOINT_URL
        region: $s3.AWS_REGION
        force-path-style: true
      }
    }]
  } | to yaml | save --force $cfg
  {cfg: $cfg, db: ($work | path join replica meta.sqlite)}
}

# The highest TXID of an LTX file in the bucket.
def replica-txid [h: record] {
  ^litestream ltx -no-expand-env -config $h.cfg -level all -json $h.db | from json | get -o max_txid | default [] | each {|t| txid $t } | append 0 | math max
}

# The TXID of the last LTX file that the sidecar made from the WAL.
def local-txid [] {
  kc -n $NS exec $POD -c litestream -- litestream status -no-expand-env -config $POD_CFG -json $POD_DB | from json | get -o 0.local_txid | default "-" | txid $in
}

# Wait until the sidecar has all of the WAL in the bucket: the local TXID
# did not change for 3 s and the bucket has it. Returns seconds.
def drain [h: record] {
  let t0 = now-secs
  mut last = -1
  mut since = $t0
  loop {
    let l = local-txid
    let r = replica-txid $h
    let t = now-secs
    if $l != $last { $last = $l; $since = $t }
    if $t - $since >= 3 and $r >= $l and $l > 0 { break }
    if $t - $t0 > 120 { error make {msg: $"litestream did not drain in 120 s \(local ($l), replica ($r)\)"} }
    sleep 200ms
  }
  secs-since $t0
}

# Restore the replica from the bucket into a new file on the host.
def host-restore [h: record, out: path] {
  mkdir ($out | path dirname)
  let t0 = now-secs
  ^litestream restore -no-expand-env -config $h.cfg -integrity-check quick -o $out $h.db
  {secs: (secs-since $t0), db: $out}
}

# Row digests without Litestream's own tables.
def data-digest [db: path] {
  db-digest $db | where not ($it.table | str starts-with "_litestream")
}

# Replication lag in the cluster: `n` small writes (one bookmark each),
# each after the sidecar is idle. For each write: the time from its end
# until the first and the last new LTX file is in the bucket. The last
# one is known when the bucket TXID stays the same for 1.5 s; that wait
# is not in the times. Each bucket poll takes about 0.1 s.
def lag [h: record, ws: path, n: int] {
  1..$n | each {|i|
    drain $h | ignore
    let before = replica-txid $h
    jj $ws bookmark create $"lag-($i)" -r "@-" | ignore
    let t0 = now-secs
    mut last = $before
    mut t_first = 0.0
    mut t_last = 0.0
    loop {
      let r = replica-txid $h
      let t = now-secs
      if $r != $last { $last = $r; $t_last = $t; if $t_first == 0.0 { $t_first = $t } }
      if $t_last > 0.0 and $t - $t_last >= 1.5 { break }
      if $t - $t0 > 60 { error make {msg: $"lag sample ($i): nothing in the bucket after 60 s"} }
      sleep 50ms
    }
    let local = local-txid
    if $local > $last { error make {msg: $"lag sample ($i): local TXID ($local) > bucket TXID ($last)"} }
    {sample: $i, ltx_files: ($last - $before), first_secs: ($t_first - $t0 | math round --precision 2), last_secs: ($t_last - $t0 | math round --precision 2)}
  }
}

# Tree IDs of the commits `one` and `hundred` (bookmarks spike-one and
# spike-hundred), and the lag bookmarks, through `jj server export-git`.
def export-git [server_bin: path, out: path] {
  ^($server_bin | path join jj) server export-git --server $URL --repo-id spike --bare --git-dir $out
  {
    trees: {
      one: (^git -C $out rev-parse "spike-one^{tree}" | str trim)
      hundred: (^git -C $out rev-parse "spike-hundred^{tree}" | str trim)
    }
    lag_bookmarks: (^git -C $out for-each-ref --format "%(refname:short)" refs/heads | lines | where ($it | str starts-with "lag-") | length)
  }
}

# Local S3 + jj-server in kind. See docs/s3.md §7.
def main [] {
  print (help main)
}

# Build the image in Docker from the pinned sources.
def "main build" [
  --jobs: int = 2 # CARGO_BUILD_JOBS in the build
  --platform: string # For example linux/amd64. Default: the Docker host
] {
  let plat = if $platform != null { [--platform $platform] } else { [] }
  let t0 = now-secs
  ^docker build ...$plat --build-arg $"CARGO_BUILD_JOBS=($jobs)" -t $IMAGE (repo | path join deploy jj-server)
  let size = ^docker image inspect $IMAGE --format "{{.Size}}" | into int | into filesize
  print $"build: ($IMAGE), (secs-since $t0) s, ($size)"
}

# Build the image if it is missing, load it into kind, apply the
# manifests and wait until the pod is ready.
def "main deploy" [
  --jobs: int = 2 # CARGO_BUILD_JOBS if the image is built
] {
  need-cluster
  if not (image-exists) { main build --jobs $jobs }
  let t0 = now-secs
  ^kind load docker-image $IMAGE --name $CLUSTER
  let t1 = now-secs
  apply-auth-secret
  kc apply -f (manifest)
  kc -n $NS rollout status statefulset/jj-server --timeout 300s
  let t2 = now-secs
  print $"deploy: kind load (($t1 - $t0) | math round -p 1) s, ready (($t2 - $t1) | math round -p 1) s; gRPC at ($URL), token in (token-file)"
}

# Show the pod, the volume and the gRPC readiness.
def "main status" [] {
  need-cluster
  let p = pod
  {
    pod: (if $p != null { $p.status.phase })
    ready: (ready $p)
    pvc: (kc -n $NS get pvc $PVC -o jsonpath={.status.phase} | complete | get stdout)
    url: $URL
  }
}

# Delete the namespace (StatefulSet, volume, Secret). With --rmi, also
# remove the image from Docker. Objects in the bucket stay.
def "main undeploy" [
  --rmi # Also remove the image from Docker
] {
  need-cluster
  kc delete namespace $NS --ignore-not-found --wait --timeout 120s
  if $rmi and (image-exists) { ^docker rmi $IMAGE }
}

# Tests from the host on a fresh deploy: (a) a layer workspace on the
# in-cluster server, (f) duplicate writes, (d) the replication lag, (b) a
# pod restart, (e) pod restarts while a client reads, (c) the loss of the
# pod and its volume, restored from S3.
def "main test" [
  --server-bin: path # Directory with the jj-server CLI `jj` (host build)
  --client-bin: path # Directory with jj-layer-server. Default: <crate target>/release
  --bin: path # Directory with layer. Default: <cargo target>/release
  --work: path # Work directory; must not exist. Default: .work.noindex/jj-server-env
  --files: int = 2000 # Own files in the generated repo
  --layers: int = 10 # Layers in the generated repo
  --seed: int = 2
  --lag-samples: int = 5 # Writes for the lag measure
  --restarts: int = 10 # Pod restarts in (e); 0 skips (e)
  --verify # Set JJ_LAYER_VERIFY_VIEW=1
  --keep # Keep the work directory
] {
  need-cluster
  if not (ready (pod)) { error make {msg: $"($POD) is not ready: run `mise run jj-server-deploy` first"} }
  if (which litestream | is-empty) { error make {msg: "litestream not found: run through mise (mise.toml)"} }
  let root = repo
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  let bin = $bin | default ($target | path join release) | path expand
  let client = $client_bin | default ($env.CARGO_TARGET_DIR? | default ($root | path join crates jj-layer-server target) | path join release) | path expand
  if $server_bin == null { error make {msg: "--server-bin is required"} }
  let server_bin = $server_bin | path expand
  $env.PATH = $env.PATH | prepend $bin
  $env.JJ_LAYER_BIN = $client | path join jj-layer-server
  for f in [($bin | path join layer) $env.JJ_LAYER_BIN ($server_bin | path join jj) ($client | path join examples dup-write)] {
    if not ($f | path exists) { error make {msg: $"($f) not found"} }
  }
  if not (token-file | path exists) { error make {msg: $"(token-file) not found: run `mise run jj-server-deploy` first"} }
  # jj-server-lib (in jj-layer-server and in the jj-server CLI) sends the
  # token of this file as `authorization: Bearer`.
  $env.JJ_SERVER_CLIENT_AUTH_TOKEN_FILE = token-file
  hide-env -i JJ_SERVER_CLIENT_AUTH_TOKEN
  let s3 = s3-settings
  load-env $s3
  let s3r = {endpoint: $s3.AWS_ENDPOINT_URL, region: $s3.AWS_REGION, bucket: $s3.S3_BUCKET}

  let work = $work | default ($root | path join .work.noindex jj-server-env) | path expand
  if ($work | path exists) { error make {msg: $"($work) exists; remove it first"} }
  mkdir $work
  touch ($work | path join $MARKER)
  $env.JJ_CONFIG = $work | path join jj.toml
  "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n" | save $env.JJ_CONFIG
  if $verify { $env.JJ_LAYER_VERIFY_VIEW = "1" }
  $env.JJ_SERVER_USE_DAEMON = "0"
  let cleanup = {|| if not $keep and ($work | path join $MARKER | path exists) { rm -r $work } }

  try {
    let gen = $work | path join gen
    ^nu ($root | path join fixtures gen-large.nu) $gen --files $files --layers $layers --seed $seed
    let layer = biggest $gen
    let own = own-files $gen $layer
    let changeable = ^layer --repo $gen view $layer | lines | parse "{path}\t{source}\t{kind}" | where kind == own and ($it.path | str contains "/src/") | get path
    let big = "big5000"
    branch $gen $big ($changeable | first 5000)

    # Git backend: the reference tree IDs.
    ^git -C $gen symbolic-ref HEAD refs/heads/spike-unborn
    jj $work git init $"--git-repo=($gen)" mono-git | ignore
    let mono_git = $work | path join mono-git
    jj $mono_git sparse set --clear | ignore
    jj $mono_git new main | ignore
    steps {server: null} $mono_git ($work | path join ws-git) $layer $own $big | ignore
    let git_tree = {|rev|
      let id = do { cd ($work | path join ws-git); ^$env.JJ_LAYER_BIN log --no-graph -r $"description\(exact:\"($rev)\\n\"\)" -T commit_id }
      ^git -C $gen rev-parse $"($id)^{tree}" | str trim
    }
    let git_trees = {one: (do $git_tree one), hundred: (do $git_tree hundred)}

    # Auth: a client with no token and a client with a wrong token are
    # refused before the repo exists.
    let jjs = $server_bin | path join jj
    let wrong = $work | path join wrong-token
    new-token $wrong
    let export_x = {|n| $work | path join $"export-refused-($n).git" }
    let auth = [
      (refused "jj server export-git, no token" {|| ^$jjs server export-git --server $URL --repo-id spike --bare --git-dir (do $export_x 1) })
      (refused "jj server export-git, wrong token" {|| ^$jjs server export-git --server $URL --repo-id spike --bare --git-dir (do $export_x 2) } $wrong)
    ]

    # (a) The same steps on the in-cluster server.
    let before = s3-keys $s3r | get key
    let t0 = now-secs
    ^($server_bin | path join jj) server import-git --server $URL --create --repo-id spike --git-dir $gen
    let import_secs = secs-since $t0
    let mono = $work | path join mono-server
    ^($server_bin | path join jj) server init --server $URL --repo-id spike --working-copy-type local $mono
    jj $mono sparse set --clear | ignore
    jj $mono new main | ignore
    let ws = $work | path join ws-server
    let r = steps {server: null} $mono $ws $layer $own $big
    let view = $r.views.1
    jj $ws bookmark create spike-one -r 'description(exact:"one\n")' | ignore
    jj $ws bookmark create spike-hundred -r 'description(exact:"hundred\n")' | ignore
    let ex_a = export-git $server_bin ($work | path join export-a.git)
    if $ex_a.trees != $git_trees { error make {msg: $"\(a\) trees ($ex_a.trees), Git backend ($git_trees)"} }
    let h = host-ls-config $work $s3
    let drain_a = drain $h
    let rest_a = host-restore $h ($work | path join restore-a meta.sqlite)
    let bucket = s3-check $s3r $rest_a.db $before
    if $bucket.missing_in_bucket > 0 { error make {msg: $"\(a\) ($bucket.missing_in_bucket) blobs missing in the bucket"} }
    # View trees stay in the workspace's local view store: none may reach
    # the server (a copy of its database, restored from the bucket).
    let on_server = $r.views | where {|v|
      (open $rest_a.db | query db $"select count\(*\) as n from trees where hex\(tree_id\) = '($v | str uppercase)'" | get n.0) > 0
    }
    if ($on_server | is-not-empty) { error make {msg: $"\(a\) view trees on the server: ($on_server)"} }
    let a = {
      import_secs: $import_secs
      checkout_secs: ($r.rows | where step == "new main (first check-out)" | get secs.0)
      trees: $ex_a.trees
      trees_vs_git: "equal"
      view_trees_on_server: 0
    } | merge $bucket | merge {drain_secs: $drain_a, host_restore_secs: $rest_a.secs}
    # The layer client itself: the same workspace without the token.
    let auth = $auth | append (refused "jj-layer-server log, no token" {|| cd $ws; ^$env.JJ_LAYER_BIN log --no-graph -r "@-" -T commit_id })
    print "\nauth: clients without the right token (the token of the deploy passes all steps below):"
    print ($auth | to md)
    print $"\n\(a\) layer workspace on the in-cluster server: ($a)"

    # (f) The client retries content-addressed writes: a second write of an
    # object that exists must pass and give the same ID. Batched (the
    # default) and one RPC per write.
    let dup = $client | path join examples dup-write
    for batch in ["1" "0"] {
      let r = with-env {JJ_SERVER_BATCH_WRITES: $batch} { ^$dup ($mono | path join .jj repo) | complete }
      print $"\n\(f\) duplicate writes, JJ_SERVER_BATCH_WRITES=($batch):\n($r.stdout)($r.stderr)"
      if $r.exit_code != 0 { error make {msg: $"\(f\) a duplicate write failed or changed its ID \(JJ_SERVER_BATCH_WRITES=($batch)\)"} }
    }

    # (d) Replication lag.
    let d = lag $h $ws $lag_samples
    print "\n(d) replication lag in the cluster (seconds from the end of a write until the bucket has it):"
    print ($d | to md)

    # (b) Pod restart: the new pod keeps the volume.
    let p0 = pod
    let pvc0 = pvc-uid
    kc -n $NS delete pod $POD --wait=false | ignore
    let ready_b = wait-ready $p0.metadata.uid
    let p1 = pod
    let pvc1 = pvc-uid
    if $pvc1 != $pvc0 { error make {msg: "(b) the new pod has a new volume"} }
    let serve_b = first-read $ws
    let c2 = new-client $work $server_bin $URL second $layer $own $view
    let ex_b = export-git $server_bin ($work | path join export-b.git)
    if $ex_b.trees != $git_trees { error make {msg: $"\(b\) trees ($ex_b.trees)"} }
    let b = {
      ready_secs: $ready_b
    } | merge $serve_b | merge {
      same_pvc: true
      checkout_secs: $c2.secs
      view_tree: "equal"
      edited_files: $c2.edited
      trees: "equal"
      lag_bookmarks: $ex_b.lag_bookmarks
    } | merge (restore-info $p1)
    print $"\n\(b\) pod restart: ($b)"

    # (e) Pod restarts while a client reads.
    if $restarts > 0 {
      let e = restart-loop $ws $restarts $work
      print $"\n\(e\) ($restarts) pod restarts while a client reads: ($e)"
    }

    # (c) Disaster: the pod and its volume are lost.
    let drain_c = drain $h
    let lost = data-digest (host-restore $h ($work | path join restore-c0 meta.sqlite)).db
    kc -n $NS scale statefulset/jj-server --replicas 0 | ignore
    kc -n $NS wait --for=delete $"pod/($POD)" --timeout 120s | ignore
    kc -n $NS delete pvc $PVC --wait --timeout 120s | ignore
    let t_c = now-secs
    kc -n $NS scale statefulset/jj-server --replicas 1 | ignore
    let ready_c = wait-ready $p1.metadata.uid
    let p2 = pod
    if (pvc-uid) == $pvc0 { error make {msg: "(c) the volume was not replaced"} }
    let info_c = restore-info $p2
    # The restarted sidecar replicates the restored file again; a restore
    # from the bucket must still give the same data.
    let drain_c2 = drain $h
    let again = data-digest (host-restore $h ($work | path join restore-c1 meta.sqlite)).db
    if $again != $lost {
      error make {msg: $"\(c\) data in the bucket differs after the restore: ($lost | zip $again | where {|p| $p.0 != $p.1 } | to nuon)"}
    }
    let serve_c = first-read $ws
    let c3 = new-client $work $server_bin $URL third $layer $own $view
    let ex_c = export-git $server_bin ($work | path join export-c.git)
    if $ex_c.trees != $git_trees { error make {msg: $"\(c\) trees ($ex_c.trees)"} }
    if $ex_c.lag_bookmarks != $lag_samples { error make {msg: $"\(c\) ($ex_c.lag_bookmarks) lag bookmarks, want ($lag_samples)"} }
    # Replication goes on after the restore.
    let rb = replica-txid $h
    jj $ws bookmark create after-restore -r "@-" | ignore
    let t_r = now-secs
    loop {
      if (replica-txid $h) > $rb { break }
      if (now-secs) - $t_r > 30 { error make {msg: "(c) no replication after the restore"} }
      sleep 50ms
    }
    let resume_secs = secs-since $t_r
    let c = {
      drain_secs: $drain_c
      ready_secs: $ready_c
      new_pvc: true
    } | merge $info_c | merge $serve_c | merge {
      restored_tables: ($lost | length)
      restored_rows: ($lost | get rows | math sum)
      data_after_restore: "equal"
      drain_after_restore_secs: $drain_c2
      checkout_secs: $c3.secs
      view_tree: "equal"
      edited_files: $c3.edited
      trees: "equal"
      lag_bookmarks: $ex_c.lag_bookmarks
      replication_resumes_secs: $resume_secs
    }
    print $"\n\(c\) disaster \(pod and volume lost\): ($c)"
  } catch {|e|
    print --stderr $e.rendered
    do $cleanup
    error make {msg: $e.msg}
  }
  do $cleanup
}
