#!/usr/bin/env nu
# jj-server in the kind cluster of scripts/s3-env.nu: build the image
# (deploy/jj-server/Dockerfile), load it into kind, deploy jj-server in one
# of two modes, and test it from the host with the client side of
# scripts/jj-server-spike.nu.
#
# Modes (`deploy --mode`; `test` and `status` find the deployed mode):
# - postgres (docs/s3.md §9): a Deployment with 2 replicas, metadata in a
#   PostgreSQL StatefulSet (deploy/jj-server/postgres.yaml), blobs in S3.
# - sqlite (docs/s3.md §7): one StatefulSet pod, SQLite on its volume,
#   Litestream restore and sidecar, blobs in S3.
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
# In postgres mode, `deploy` also generates a random test password into
# .work.noindex/s3-env/jj-server-pg-password (mode 0600) and puts it, and
# the connection URL, in the Secret jj-server-postgres. `s3-down` deletes
# both files with the cluster.
#
# TokenReview and TLS (postgres mode, docs/s3.md §8): jj-server also accepts
# Kubernetes ServiceAccount tokens with the audience jj-server from the
# allowlisted ServiceAccount jj-sandbox/sandbox. `deploy` makes a test CA
# and a server certificate with openssl (system tool) in
# .work.noindex/s3-env/tls, and runs the Envoy TLS proxy of
# deploy/jj-server/tls-proxy.yaml. `test-auth` builds the client image
# (deploy/jj-server/client.Dockerfile) if it is missing, starts the pods of
# deploy/jj-server/sandbox.yaml and runs the client in them.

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
# Postgres mode (deploy/jj-server/postgres.yaml).
const PG_POD = "postgres-0"
const PG_URL_HOST = "postgres.jj-server.svc.cluster.local:5432"
# Host ports of `kubectl port-forward` to one jj-server pod each, in (d).
const PF_PORTS = [18881 18882]
# TokenReview and TLS (deploy/jj-server/tls-proxy.yaml, sandbox.yaml).
const CLIENT_IMAGE = "layered-jj-layer-client:local"
const SANDBOX_NS = "jj-sandbox"
const TLS_HOST = "jj-server-tls.jj-server.svc.cluster.local"
const TLS_URL = "https://jj-server-tls.jj-server.svc.cluster.local"
# Paths in the client pods.
const POD_REPO = "/work/mono"
const POD_TOKEN = "/var/run/secrets/jj-server/token"

def repo [] { $env.FILE_PWD | path dirname }
def s3-state [] { repo | path join .work.noindex s3-env }
def kubeconfig [] { s3-state | path join kubeconfig }
def manifest [mode: string] {
  let name = if $mode == postgres { "jj-server-postgres.yaml" } else { "jj-server.yaml" }
  repo | path join deploy jj-server $name
}
def pg-manifest [] { repo | path join deploy jj-server postgres.yaml }
def token-file [] { s3-state | path join jj-server-token }
def pg-password-file [] { s3-state | path join jj-server-pg-password }
def deploy-file [name: string] { repo | path join deploy jj-server $name }
def tls-dir [] { s3-state | path join tls }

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

# Make the Secret jj-server-postgres from the password file: the password
# (for the PostgreSQL pod) and the connection URL (for jj-server). The
# Secret goes to kubectl through a pipe, not through an argument or stdout.
# No TLS: the test database is inside the cluster (docs/s3.md §9).
def apply-pg-secret [] {
  if not (pg-password-file | path exists) { new-token (pg-password-file) }
  let pw = open --raw (pg-password-file) | str trim
  {
    apiVersion: v1
    kind: Secret
    metadata: {name: jj-server-postgres, namespace: $NS}
    type: Opaque
    stringData: {
      password: $pw
      url: $"postgres://jj:($pw)@($PG_URL_HOST)/jj?sslmode=disable"
    }
  } | to yaml | kc apply -f - | ignore
}

# A test CA and a server certificate for the TLS proxy, made once per
# cluster with openssl (a system tool, as curl and docker). ECDSA P-256,
# valid 7 days. The keys are mode 0600 and never leave
# .work.noindex/s3-env/tls (s3-down deletes it) except in the Secret
# jj-server-tls. Only for the kind test cluster.
def test-ca [] {
  let d = tls-dir
  let f = {ca_key: ($d | path join ca.key), ca: ($d | path join ca.crt), key: ($d | path join tls.key), csr: ($d | path join tls.csr), crt: ($d | path join tls.crt), cnf: ($d | path join openssl.cnf)}
  if ($f.crt | path exists) { return $f }
  mkdir $d
  [
    "[req]" "distinguished_name = dn" "prompt = no" "[dn]" "CN = unused"
    "[ca]" "basicConstraints = critical, CA:TRUE" "keyUsage = critical, keyCertSign, cRLSign" "subjectKeyIdentifier = hash"
    "[server]" "basicConstraints = critical, CA:FALSE" "keyUsage = critical, digitalSignature" "extendedKeyUsage = serverAuth"
    $"subjectAltName = DNS:($TLS_HOST), DNS:jj-server-tls.jj-server.svc"
    "subjectKeyIdentifier = hash" "authorityKeyIdentifier = keyid"
  ] | str join "\n" | save --force $f.cnf
  # openssl writes into the existing files, so they keep mode 0600.
  for k in [$f.ca_key $f.key] { touch $k; ^chmod 600 $k }
  let ec = [-newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc]
  ^openssl req -x509 -new ...$ec -keyout $f.ca_key -out $f.ca -days 7 -subj "/CN=layered-monorepo test CA" -config $f.cnf -extensions ca
  ^openssl req -new ...$ec -keyout $f.key -out $f.csr -subj $"/CN=($TLS_HOST)" -config $f.cnf
  ^openssl x509 -req -in $f.csr -CA $f.ca -CAkey $f.ca_key -set_serial (random int 1..2147483647) -days 7 -extfile $f.cnf -extensions server -out $f.crt
  $f
}

# Make the Secret jj-server-tls for the TLS proxy. The key goes to kubectl
# as a file path; the script does not print it.
def apply-tls-secret [] {
  let f = test-ca
  kc -n $NS create secret tls jj-server-tls $"--cert=($f.crt)" $"--key=($f.key)" --dry-run=client -o yaml | kc apply -f - | ignore
}

# The deployed mode: postgres (Deployment jj-server), sqlite (StatefulSet
# jj-server) or null.
def deployed-mode [] {
  if (kc -n $NS get deployment jj-server -o name | complete).exit_code == 0 { return postgres }
  if (kc -n $NS get statefulset jj-server -o name | complete).exit_code == 0 { return sqlite }
  null
}

# psql in the PostgreSQL pod over its local socket (trusted in the image).
# The SQL comes from stdin. Unaligned output, tab-separated, no headers.
def psql [] {
  kc -n $NS exec -i $PG_POD -c postgres -- psql -X -q -U jj -d jj -v ON_ERROR_STOP=1 -tA -F "\t"
}

# A one-value query.
def pg-value [sql: string] { $sql | psql | str trim }

# Row count and a digest of the rows of each table.
def pg-digest [] {
  let tables = "select table_name from information_schema.tables where table_schema = current_schema() and table_type = 'BASE TABLE' order by 1;" | psql | lines | where $it != ""
  let one = r#'select 'TABLE', count(*), md5(coalesce(string_agg(x::text, E'\n' order by x::text), '')) from "TABLE" x'#
  $tables | each {|t| $one | str replace --all TABLE $t } | str join " union all " | $in + ";" | psql | lines | where $it != "" | each {|l|
    let f = $l | split row "\t"
    {table: $f.0, rows: ($f.1 | into int), md5: ($f.2 | str substring 0..<16)}
  } | sort-by table
}

# The PostgreSQL pod, or null.
def pg-pod [] {
  let r = kc -n $NS get pod $PG_POD -o json | complete
  if $r.exit_code != 0 { return null }
  $r.stdout | from json
}

# Wait until a PostgreSQL pod with a UID other than `old` is Ready.
def wait-pg-ready [old: string, --timeout: duration = 300sec] {
  let t0 = now-secs
  loop {
    let p = pg-pod
    if $p != null and $p.metadata.uid != $old and (ready $p) { break }
    if (now-secs) - $t0 > ($timeout / 1sec) { error make {msg: $"($PG_POD) not ready after ($timeout)"} }
    sleep 200ms
  }
  secs-since $t0
}

# The jj-server pods of the Deployment, also the terminating ones.
def jj-pods [] {
  kc -n $NS get pods -l app=jj-server -o json | from json | get items
}

def live-pods [] {
  jj-pods | where ($it.metadata.deletionTimestamp? == null)
}

# The container restarts of the live jj-server pods, by pod name.
def pod-restarts [] {
  live-pods | each {|p| {pod: $p.metadata.name, restarts: ($p.status.containerStatuses? | default [] | get restartCount | math sum)} }
}

# All replicas of the Deployment are updated and ready, and no old pod is
# left (also no terminating one).
def deploy-ready [] {
  let r = kc -n $NS get deployment jj-server -o json | complete
  if $r.exit_code != 0 { return false }
  let d = $r.stdout | from json
  let want = $d.spec.replicas
  let s = $d.status
  let pods = jj-pods
  (($s.observedGeneration? | default 0) >= $d.metadata.generation
    and ($s.updatedReplicas? | default 0) == $want
    and ($s.readyReplicas? | default 0) == $want
    and ($s.replicas? | default 0) == $want
    and ($pods | length) == $want
    and ($pods | all {|p| $p.metadata.deletionTimestamp? == null and (ready $p) }))
}

# Wait until deploy-ready. Returns seconds.
def wait-deploy [--timeout: duration = 300sec] {
  let t0 = now-secs
  loop {
    if (deploy-ready) { break }
    if (now-secs) - $t0 > ($timeout / 1sec) {
      error make {msg: $"deployment jj-server not ready after ($timeout): (kc -n $NS get pods -o wide | complete | get stdout)"}
    }
    sleep 200ms
  }
  secs-since $t0
}

# `kubectl port-forward` from 127.0.0.1:<port> to port 8080 of one pod, as
# a background job. Returns the URL.
def port-forward [pod: string, port: int, log: path] {
  let cfg = kubeconfig
  job spawn { try { ^kubectl --kubeconfig $cfg -n $NS port-forward $"pod/($pod)" $"($port):8080" o+e> $log } } | ignore
  let t0 = now-secs
  loop {
    if ($log | path exists) and (open --raw $log | str contains "Forwarding from") { break }
    if (now-secs) - $t0 > 30 { error make {msg: $"port-forward to ($pod) did not start: (open --raw $log)"} }
    sleep 200ms
  }
  $"http://127.0.0.1:($port)"
}

# Stop the port-forward processes of this script (matched by its kubeconfig).
def stop-port-forwards [] {
  let cfg = kubeconfig
  ps --long | where name == kubectl and ($it.command | str contains "port-forward") and ($it.command | str contains $cfg) | each {|p| kill $p.pid } | ignore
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

# A write by the layer client. A failed write must fail cleanly: the
# script runs it again, at most 5 times, 1 s apart; one run must pass.
# `bookmark set` is idempotent, so a rerun after a lost answer passes too.
def write-cmd [ws: path, args: list<string>] {
  let first = layer-read $ws $args
  mut last = $first
  mut n = 0
  while $last.exit != 0 and $n < 5 {
    sleep 1sec
    $last = layer-read $ws $args
    $n += 1
  }
  $first | insert reruns $n | insert final_exit $last.exit
}

# The bookmark names that start with `<prefix>-`, through the layer client.
def bookmarks [ws: path, prefix: string] {
  let r = do { cd $ws; ^$env.JJ_LAYER_BIN --ignore-working-copy bookmark list -T 'name ++ "\n"' } | complete
  if $r.exit_code != 0 { error make {msg: $"bookmark list failed: ($r.stderr)"} }
  $r.stdout | lines | where ($it | str starts-with $"($prefix)-")
}

# The ID of the head operation that the client in `ws` sees.
def op-head [ws: path] {
  do { cd $ws; ^$env.JJ_LAYER_BIN --ignore-working-copy op log --no-graph --limit 1 -T 'id ++ "\n"' } | str trim
}

# Run `action` while one client in `ws` runs commands with no pause:
# reads of the restart loop and, unless --no-writes, every third command a
# write (`bookmark set <tag>-<k> -r @-`). Returns {action, rows}: the
# result of `action` and one row per client command.
def during [ws: path, work: path, tag: string, action: closure, --no-writes] {
  let done = $work | path join $"($tag)-done"
  let hundred = 'description(exact:"hundred\n")'
  let reads = [
    [log --no-graph -r "@-" -T commit_id]
    [file list -r $hundred]
    [diff --stat -r $hundred]
  ]
  let writes = not $no_writes
  let out = [actor client] | par-each {|role|
    if $role == actor {
      let res = try { do $action } catch {|e| touch $done; error make {msg: $e.msg} }
      touch $done
      {role: $role, res: $res}
    } else {
      mut rows = []
      mut k = 0
      mut nr = 0
      let t0 = now-secs
      while not ($done | path exists) and (now-secs) - $t0 < 900 {
        if $writes and ($k mod 3) == 2 {
          let name = $"($tag)-($k)"
          $rows = $rows | append (write-cmd $ws [bookmark set $name -r "@-"] | insert cmd write | insert name $name)
        } else {
          let args = $reads | get ($nr mod ($reads | length))
          let r = layer-read $ws $args
          $rows = $rows | append ($r | insert reruns 0 | insert final_exit $r.exit | insert cmd ($args | first) | insert name "")
          $nr += 1
        }
        $k += 1
      }
      {role: $role, res: $rows}
    }
  }
  {action: ($out | where role == actor | get 0.res), rows: ($out | where role == client | get 0.res)}
}

# Summary of the client commands of `during`.
def loop-summary [rows: list] {
  let reads = $rows | where cmd != write
  let writes = $rows | where cmd == write
  {
    reads: ($reads | length)
    failed_reads: ($reads | where exit != 0 | length)
    reads_with_retries: ($reads | where retries > 0 | length)
    writes: ($writes | length)
    writes_failed_first_run: ($writes | where exit != 0 | length)
    writes_failed_after_reruns: ($writes | where final_exit != 0 | length)
    retries: ($rows | get retries | append 0 | math sum)
    max_cmd_secs: ($rows | get secs | append 0 | math max)
  }
}

# Check the client commands of `during`: no failed read (unless
# --allow-failed-reads), each write passed at the latest on a rerun, and
# each write's bookmark exists. On a failure, the rows go to a log file
# outside the work directory.
def check-loop [label: string, res: record, ws: path, tag: string, --allow-failed-reads] {
  let s = loop-summary $res.rows
  let names = $res.rows | where cmd == write | get name
  let have = bookmarks $ws $tag
  let lost = $names | where $it not-in $have
  let bad_reads = $s.failed_reads > 0 and not $allow_failed_reads
  if $bad_reads or $s.writes_failed_after_reruns > 0 or ($lost | is-not-empty) {
    let log = repo | path join .work.noindex $"jj-server-env-failed-($tag).nuon"
    {summary: $s, action: $res.action, lost: $lost, failed: ($res.rows | where exit != 0)} | to nuon | save --force $log
    error make {msg: $"($label): ($s | to nuon); lost writes: ($lost)\n($res.rows | where exit != 0 | reject stderr | to md)\nFull log: ($log)"}
  }
  if $s.failed_reads > 0 or $s.writes_failed_first_run > 0 {
    let log = repo | path join .work.noindex $"jj-server-env-failed-($tag).nuon"
    {summary: $s, action: $res.action, failed: ($res.rows | where exit != 0)} | to nuon | save --force $log
    print $"($label): failed client commands logged to ($log)"
  }
  $s | insert bookmarks_present $"($have | length) of ($names | length)"
}

# The blob IDs in PostgreSQL that are not inline and not empty.
def pg-blob-ids [] {
  "select encode(blob_id, 'hex') from blobs where inline_content is null and content_size > 0;" | psql | lines | where $it != ""
}

# Each blob ID must be an object in the bucket (key blobs/<2 hex>/<2 hex>/<id>).
def bucket-check [s3: record, ids: list<string>, before: list] {
  let keys = s3-keys $s3
  let have = $keys | get key
  let missing = $ids | where {|id| $"blobs/($id | str substring 0..<2)/($id | str substring 2..<4)/($id)" not-in $have }
  let new = $keys | where key not-in $before
  {
    server_blobs: ($ids | length)
    missing_in_bucket: ($missing | length)
    bucket_objects: ($keys | length)
    new_objects: ($new | length)
  }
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

# Local S3 + jj-server in kind. See docs/s3.md §7 (sqlite) and §9 (postgres).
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
# manifests and wait until the pods are ready.
def "main deploy" [
  --mode: string = "postgres" # postgres (Deployment, 2 replicas, docs/s3.md §9) or sqlite (StatefulSet, Litestream, §7)
  --jobs: int = 2 # CARGO_BUILD_JOBS if the image is built
] {
  if $mode not-in [postgres sqlite] { error make {msg: $"--mode ($mode): use postgres or sqlite"} }
  need-cluster
  let other = deployed-mode
  if $other != null and $other != $mode {
    error make {msg: $"jj-server is deployed in ($other) mode: run `mise run jj-server-undeploy` first"}
  }
  if not (image-exists) { main build --jobs $jobs }
  let t0 = now-secs
  ^kind load docker-image $IMAGE --name $CLUSTER
  let t1 = now-secs
  apply-auth-secret
  if $mode == postgres {
    apply-pg-secret
    kc apply -f (pg-manifest)
    kc -n $NS rollout status statefulset/postgres --timeout 300s
    kc apply -f (manifest $mode)
    kc -n $NS rollout status deployment/jj-server --timeout 300s
    apply-tls-secret
    kc apply -f (deploy-file tls-proxy.yaml)
    kc -n $NS rollout status deployment/jj-server-tls --timeout 300s
  } else {
    kc apply -f (manifest $mode)
    kc -n $NS rollout status statefulset/jj-server --timeout 300s
  }
  let t2 = now-secs
  print $"deploy \(($mode)\): kind load (($t1 - $t0) | math round -p 1) s, ready (($t2 - $t1) | math round -p 1) s; gRPC at ($URL), token in (token-file)"
}

# Show the deployed mode, the pods and the volumes.
def "main status" [] {
  need-cluster
  let mode = deployed-mode
  if $mode == postgres {
    {
      mode: $mode
      ready: (deploy-ready)
      pods: (live-pods | each {|p| {pod: $p.metadata.name, ready: (ready $p)} })
      postgres: (ready (pg-pod))
      url: $URL
    }
  } else if $mode == sqlite {
    let p = pod
    {
      mode: $mode
      pod: (if $p != null { $p.status.phase })
      ready: (ready $p)
      pvc: (kc -n $NS get pvc $PVC -o jsonpath={.status.phase} | complete | get stdout)
      url: $URL
    }
  } else {
    {mode: null}
  }
}

# Delete the namespaces (workloads, volumes, Secrets, the test pods of
# test-auth) and the TokenReview ClusterRole and binding. With --rmi, also
# remove the images from Docker. Objects in the bucket stay.
def "main undeploy" [
  --rmi # Also remove the server and client images from Docker
] {
  need-cluster
  kc delete namespace $SANDBOX_NS $NS --ignore-not-found --wait --timeout 120s
  kc delete clusterrolebinding,clusterrole jj-server-tokenreview --ignore-not-found
  if $rmi {
    for i in [$IMAGE $CLIENT_IMAGE] {
      if (^docker image inspect $i | complete).exit_code == 0 { ^docker rmi $i }
    }
  }
}

# Build the test client image (jj-layer-server and dup-write for Linux) in
# Docker from the repo sources.
def "main build-client" [
  --jobs: int = 2 # CARGO_BUILD_JOBS in the build
  --platform: string # For example linux/amd64. Default: the Docker host
] {
  let plat = if $platform != null { [--platform $platform] } else { [] }
  let t0 = now-secs
  ^docker build ...$plat -f (deploy-file client.Dockerfile) --build-arg $"CARGO_BUILD_JOBS=($jobs)" -t $CLIENT_IMAGE (repo)
  let size = ^docker image inspect $CLIENT_IMAGE --format "{{.Size}}" | into int | into filesize
  print $"build-client: ($CLIENT_IMAGE), (secs-since $t0) s, ($size)"
}

# The steps that both modes share: generate the repo, the Git backend
# reference, the auth checks, and (a) the layer workspace steps on the
# in-cluster server, with the tree IDs of `export-git`.
def prepare [work: path, root: path, server_bin: path, files: int, layers: int, seed: int, s3r: record] {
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
  ^$jjs server import-git --server $URL --create --repo-id spike --git-dir $gen
  let import_secs = secs-since $t0
  let mono = $work | path join mono-server
  ^$jjs server init --server $URL --repo-id spike --working-copy-type local $mono
  jj $mono sparse set --clear | ignore
  jj $mono new main | ignore
  let ws = $work | path join ws-server
  let r = steps {server: null} $mono $ws $layer $own $big
  jj $ws bookmark create spike-one -r 'description(exact:"one\n")' | ignore
  jj $ws bookmark create spike-hundred -r 'description(exact:"hundred\n")' | ignore
  let ex_a = export-git $server_bin ($work | path join export-a.git)
  if $ex_a.trees != $git_trees { error make {msg: $"\(a\) trees ($ex_a.trees), Git backend ($git_trees)"} }
  # The layer client itself: the same workspace without the token.
  let auth = $auth | append (refused "jj-layer-server log, no token" {|| cd $ws; ^$env.JJ_LAYER_BIN log --no-graph -r "@-" -T commit_id })
  print "\nauth: clients without the right token (the token of the deploy passes all steps below):"
  print ($auth | to md)
  {
    work: $work, server_bin: $server_bin, gen: $gen, layer: $layer, own: $own
    git_trees: $git_trees, mono: $mono, ws: $ws, views: $r.views, view: $r.views.1
    before: $before
    a: {
      import_secs: $import_secs
      checkout_secs: ($r.rows | where step == "new main (first check-out)" | get secs.0)
      trees: $ex_a.trees
      trees_vs_git: "equal"
    }
  }
}

# (f) The client retries content-addressed writes: a second write of an
# object that exists must pass and give the same ID. Batched (the
# default) and one RPC per write.
def dup-write-check [client: path, mono: path] {
  let dup = $client | path join examples dup-write
  for batch in ["1" "0"] {
    let r = with-env {JJ_SERVER_BATCH_WRITES: $batch} { ^$dup ($mono | path join .jj repo) | complete }
    print $"\n\(f\) duplicate writes, JJ_SERVER_BATCH_WRITES=($batch):\n($r.stdout)($r.stderr)"
    if $r.exit_code != 0 { error make {msg: $"\(f\) a duplicate write failed or changed its ID \(JJ_SERVER_BATCH_WRITES=($batch)\)"} }
  }
}

# Tests from the host on a fresh deploy, in the deployed mode.
#
# Both modes: the auth checks, (a) a layer workspace on the in-cluster
# server, (f) duplicate writes.
# sqlite (docs/s3.md §7): (d) the replication lag, (b) a pod restart,
# (e) pod restarts while a client reads, (c) the loss of the pod and its
# volume, restored from S3.
# postgres (docs/s3.md §9): (b) replica kills, (c) rolling restarts, while
# a client reads and writes; (d) concurrent writers through two pods;
# (e) a PostgreSQL pod restart while a client reads.
def "main test" [
  --server-bin: path # Directory with the jj-server CLI `jj` (host build)
  --client-bin: path # Directory with jj-layer-server. Default: <crate target>/release
  --bin: path # Directory with layer. Default: <cargo target>/release
  --work: path # Work directory; must not exist. Default: .work.noindex/jj-server-env
  --files: int = 2000 # Own files in the generated repo
  --layers: int = 10 # Layers in the generated repo
  --seed: int = 2
  --lag-samples: int = 5 # sqlite: writes for the lag measure
  --restarts: int = 10 # sqlite: pod restarts in (e); 0 skips (e)
  --kills: int = 3 # postgres: replica kills in (b), each graceful and forced
  --rollouts: int = 3 # postgres: rolling restarts in (c)
  --writes: int = 20 # postgres: writes per client in (d)
  --verify # Set JJ_LAYER_VERIFY_VIEW=1
  --keep # Keep the work directory
] {
  need-cluster
  let mode = deployed-mode
  if $mode == null { error make {msg: "jj-server is not deployed: run `mise run jj-server-deploy` first"} }
  if $mode == sqlite {
    if not (ready (pod)) { error make {msg: $"($POD) is not ready"} }
    if (which litestream | is-empty) { error make {msg: "litestream not found: run through mise (mise.toml)"} }
  } else {
    if not (deploy-ready) { error make {msg: "deployment jj-server is not ready"} }
    if not (ready (pg-pod)) { error make {msg: $"($PG_POD) is not ready"} }
  }
  let h = host-env $server_bin $client_bin $bin $work $verify
  let cleanup = {||
    stop-port-forwards
    if not $keep and ($h.work | path join $MARKER | path exists) { rm -r $h.work }
  }

  try {
    let ctx = prepare $h.work $h.root $h.server_bin $files $layers $seed $h.s3r
    if $mode == sqlite {
      test-sqlite $ctx $h.client $h.s3 $h.s3r $lag_samples $restarts
    } else {
      test-postgres $ctx $h.client $h.s3r $kills $rollouts $writes
    }
  } catch {|e|
    print --stderr $e.rendered
    do $cleanup
    error make {msg: $e.msg}
  }
  do $cleanup
}

# The host side of `test` and `test-auth`: the binaries, the client
# environment (static token, S3 settings, jj config) and a new work
# directory with the marker. Returns the paths.
def --env host-env [server_bin: any, client_bin: any, bin: any, work: any, verify: bool] {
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
  {root: $root, bin: $bin, client: $client, server_bin: $server_bin, s3: $s3, s3r: $s3r, work: $work}
}

# The sqlite mode tests after `prepare` (docs/s3.md §7, §8).
def test-sqlite [ctx: record, client: path, s3: record, s3r: record, lag_samples: int, restarts: int] {
  let work = $ctx.work
  let server_bin = $ctx.server_bin
  let ws = $ctx.ws
  let layer = $ctx.layer
  let own = $ctx.own
  let view = $ctx.view
  let git_trees = $ctx.git_trees

  # (a) Blobs in the bucket; no view tree in a copy of the server
  # database, restored from the bucket.
  let h = host-ls-config $work $s3
  let drain_a = drain $h
  let rest_a = host-restore $h ($work | path join restore-a meta.sqlite)
  let bucket = s3-check $s3r $rest_a.db $ctx.before
  if $bucket.missing_in_bucket > 0 { error make {msg: $"\(a\) ($bucket.missing_in_bucket) blobs missing in the bucket"} }
  # View trees stay in the workspace's local view store: none may reach
  # the server.
  let on_server = $ctx.views | where {|v|
    (open $rest_a.db | query db $"select count\(*\) as n from trees where hex\(tree_id\) = '($v | str uppercase)'" | get n.0) > 0
  }
  if ($on_server | is-not-empty) { error make {msg: $"\(a\) view trees on the server: ($on_server)"} }
  let a = $ctx.a | merge {view_trees_on_server: 0} | merge $bucket | merge {drain_secs: $drain_a, host_restore_secs: $rest_a.secs}
  print $"\n\(a\) layer workspace on the in-cluster server: ($a)"

  dup-write-check $client $ctx.mono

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
}

# Kill one live jj-server pod `n` times (graceful delete, or --force:
# grace period 0), each after the Deployment is whole again.
def kill-replicas [n: int, --force] {
  1..$n | each {|i|
    let victim = live-pods | first | get metadata.name
    let t0 = now-secs
    if $force {
      kc -n $NS delete pod $victim --grace-period=0 --force --wait=false | complete | ignore
    } else {
      kc -n $NS delete pod $victim --wait=false | ignore
    }
    wait-deploy | ignore
    # Let some commands reach the new pod before the next kill.
    sleep 1sec
    {kill: $i, pod: $victim, whole_again_secs: (secs-since $t0)}
  }
}

# The postgres mode tests after `prepare` (docs/s3.md §9).
def test-postgres [ctx: record, client: path, s3r: record, kills: int, rollouts: int, writes: int] {
  let work = $ctx.work
  let server_bin = $ctx.server_bin
  let ws = $ctx.ws
  let jjs = $server_bin | path join jj

  # (a) Blobs in the bucket; no view tree in PostgreSQL.
  let bucket = bucket-check $s3r (pg-blob-ids) $ctx.before
  if $bucket.missing_in_bucket > 0 { error make {msg: $"\(a\) ($bucket.missing_in_bucket) blobs missing in the bucket"} }
  let on_server = $ctx.views | where {|v| (pg-value $"select count\(*\) from trees where tree_id = decode\('($v)', 'hex'\);" | into int) > 0 }
  if ($on_server | is-not-empty) { error make {msg: $"\(a\) view trees on the server: ($on_server)"} }
  let a = $ctx.a | merge {view_trees_on_server: 0} | merge $bucket
  print $"\n\(a\) layer workspace on the in-cluster server \(2 replicas\): ($a)"

  dup-write-check $client $ctx.mono

  # (b) Kill one replica while a client reads and writes: graceful
  # deletes (preStop), then forced deletes (no grace period).
  let bg = during $ws $work bg {|| kill-replicas $kills }
  let bg_s = check-loop "(b) graceful kills" $bg $ws bg
  print $"\n\(b\) ($kills) graceful replica kills while a client reads and writes: ($bg_s)"
  print ($bg.action | to md)
  let bf = during $ws $work bf {|| kill-replicas $kills --force }
  let bf_s = check-loop "(b) forced kills" $bf $ws bf
  print $"\n\(b\) ($kills) forced replica kills while a client reads and writes: ($bf_s)"
  print ($bf.action | to md)

  # (c) Rolling restarts of the Deployment while a client reads and writes.
  let c = during $ws $work c {||
    1..$rollouts | each {|i|
      let t0 = now-secs
      kc -n $NS rollout restart deployment/jj-server | ignore
      kc -n $NS rollout status deployment/jj-server --timeout 300s | ignore
      wait-deploy | ignore
      sleep 1sec
      {rollout: $i, secs: (secs-since $t0)}
    }
  }
  let c_s = check-loop "(c) rolling restarts" $c $ws c
  print $"\n\(c\) ($rollouts) rolling restarts while a client reads and writes: ($c_s)"
  print ($c.action | to md)

  # (d) Two clients, each through its own pod (kubectl port-forward),
  # write at the same time. No operation may be lost; the op heads must
  # converge to one.
  let pods = live-pods | get metadata.name
  let urls = $pods | zip $PF_PORTS | enumerate | each {|p| port-forward $p.item.0 $p.item.1 ($work | path join $"pf-($p.index).log") }
  let names = [pa pb]
  let clients = $names | zip $urls | each {|c| new-client $work $server_bin $c.1 $c.0 $ctx.layer $ctx.own $ctx.view | insert name $c.0 }
  let t_d = now-secs
  let d_rows = $names | par-each {|n|
    let cws = $work | path join $"ws-($n)"
    1..$writes | each {|i| write-cmd $cws [bookmark set $"d-($n)-($i)" -r "@-"] | insert client $n }
  } | flatten
  let d_secs = secs-since $t_d
  # A command through the Service loads the repo at its head: jj merges
  # divergent op heads there.
  let r = layer-read $ws [log --no-graph -r "@-" -T commit_id]
  if $r.exit != 0 { error make {msg: $"\(d\) read after the writes failed: ($r.error)"} }
  let heads = {
    service: (op-head $ws)
    pa: (op-head ($work | path join ws-pa))
    pb: (op-head ($work | path join ws-pb))
  }
  stop-port-forwards
  let pg_heads = pg-value "select count(*) from op_heads;" | into int
  let ops = do { cd $ws; ^$env.JJ_LAYER_BIN --ignore-working-copy op log --no-graph -T 'description ++ "\n"' } | lines
  let op_names = $ops | parse --regex '(?<name>d-p[ab]-\d+)' | get name | uniq
  let have = (bookmarks $ws d-pa) ++ (bookmarks $ws d-pb)
  let d = {
    pods: ($pods | str join ", ")
    writes: ($d_rows | length)
    secs: $d_secs
    failed_first_run: ($d_rows | where exit != 0 | length)
    failed_after_reruns: ($d_rows | where final_exit != 0 | length)
    retries: ($d_rows | get retries | math sum)
    bookmarks: ($have | length)
    ops_with_a_d_bookmark: ($op_names | length)
    merge_ops: ($ops | where ($it =~ "(?i)concurrent|reconcile|merge") | length)
    op_heads_in_postgres: $pg_heads
    same_head_in_3_clients: (($heads | values | uniq | length) == 1)
  }
  let want = 2 * $writes
  if $d.failed_after_reruns > 0 or $d.bookmarks != $want or $d.ops_with_a_d_bookmark != $want or $pg_heads != 1 or not $d.same_head_in_3_clients {
    error make {msg: $"\(d\) concurrent writers: ($d | to nuon); heads ($heads | to nuon)\n($d_rows | where exit != 0 | reject stderr | to md)"}
  }
  print $"\n\(d\) 2 clients through 2 pods, ($writes) writes each at the same time: ($d)"

  # (e) PostgreSQL pod restart while a client reads. The servers must
  # reconnect without a restart of their own, and the data must stay.
  let digest0 = pg-digest
  let restarts1 = pod-restarts
  let e = during $ws $work e --no-writes {||
    let uid = (pg-pod).metadata.uid
    let t0 = now-secs
    kc -n $NS delete pod $PG_POD --wait=false | ignore
    let pg_ready = wait-pg-ready $uid
    let servers = wait-deploy
    sleep 2sec
    {pg_ready_secs: $pg_ready, servers_ready_secs: (secs-since $t0)}
  }
  let e_s = check-loop "(e) PostgreSQL restart" $e $ws e --allow-failed-reads
  let digest1 = pg-digest
  if $digest1 != $digest0 {
    error make {msg: $"\(e\) data differs after the PostgreSQL restart: ($digest0 | zip $digest1 | where {|p| $p.0 != $p.1 } | to nuon)"}
  }
  let restarts2 = pod-restarts
  if $restarts2 != $restarts1 { error make {msg: $"\(e\) jj-server containers restarted: ($restarts1 | to nuon) -> ($restarts2 | to nuon)"} }
  # Each replica serves again: export-git through each pod.
  let per_pod = live-pods | get metadata.name | zip $PF_PORTS | enumerate | each {|p|
    let url = port-forward $p.item.0 $p.item.1 ($work | path join $"pf-e-($p.index).log")
    let ex = do {
      let out = $work | path join $"export-e-($p.index).git"
      ^$jjs server export-git --server $url --repo-id spike --bare --git-dir $out
      {one: (^git -C $out rev-parse "spike-one^{tree}" | str trim), hundred: (^git -C $out rev-parse "spike-hundred^{tree}" | str trim)}
    }
    {pod: $p.item.0, trees: (if $ex == $ctx.git_trees { "equal" } else { $ex | to nuon })}
  }
  stop-port-forwards
  if ($per_pod | any {|p| $p.trees != "equal" }) { error make {msg: $"\(e\) trees after the restart: ($per_pod | to nuon)"} }
  let after = write-cmd $ws [bookmark set e-after -r "@-"]
  if $after.exit != 0 { error make {msg: $"\(e\) first write after the restart failed: ($after.error)"} }
  print $"\n\(e\) PostgreSQL pod restart while a client reads: ($e_s | merge $e.action)"
  print $"    tables: ($digest1 | length), rows: ($digest1 | get rows | math sum), same digest; jj-server restarts: 0; export-git through each pod: ($per_pod | to nuon); first write after: ($after.secs) s"

  # The op log stays consistent: one head, and the client reads it.
  let r = layer-read $ws [op log --no-graph --limit 5]
  if $r.exit != 0 { error make {msg: $"op log failed: ($r.error)"} }
  let heads_end = pg-value "select count(*) from op_heads;" | into int
  if $heads_end != 1 { error make {msg: $"($heads_end) op heads at the end"} }
  let n_ops = do { cd $ws; ^$env.JJ_LAYER_BIN --ignore-working-copy op log --no-graph -T 'id ++ "\n"' } | lines | length
  print $"\nend: 1 op head in PostgreSQL; ($n_ops) operations in the op log"
}

# Run jj-layer-server in a client pod on the copied repo (POD_REPO), with
# --ignore-working-copy and the extra environment `vars`. Its debug log
# counts the calls it retried (crates/jj-layer-server/src/retry.rs).
def pod-layer [pod: string, args: list<string>, vars: record = {}] {
  let kv = {JJ_LOG: "jj_layer_server=debug"} | merge $vars | items {|k, v| $"($k)=($v)" }
  let t0 = now-secs
  let r = kc -n $SANDBOX_NS exec $pod -c client -- /busybox/env ...$kv /usr/local/bin/jj-layer-server -R $POD_REPO --ignore-working-copy ...$args | complete
  {
    exit: $r.exit_code
    secs: (secs-since $t0)
    retries: ($r.stderr | lines | where $it =~ "; retrying" | length)
    out: $r.stdout
    error: (if $r.exit_code != 0 { $r.stderr | ansi strip | lines | where $it !~ "DEBUG|; retrying" | str join " | " | str substring 0..400 } else { "" })
  }
}

# pod-layer that must pass. Returns its result.
def pod-ok [label: string, pod: string, args: list<string>, vars: record = {}] {
  let r = pod-layer $pod $args $vars
  if $r.exit != 0 { error make {msg: $"($label): failed \(exit ($r.exit)\): ($r.error)"} }
  $r
}

# pod-layer that must fail with an error that matches `pattern` (default:
# gRPC status Unauthenticated), with no retry by the client.
def pod-refused [label: string, pod: string, args: list<string>, vars: record = {}, pattern: string = "(?i)unauthenticated"] {
  let r = pod-layer $pod $args $vars
  let line = $r.error | split row " | " | where ($it =~ $pattern) | get -o 0
  if $r.exit == 0 or $line == null {
    error make {msg: $"($label): not refused as expected \(exit ($r.exit)\): ($r.error)"}
  }
  if $r.retries > 0 { error make {msg: $"($label): the client retried ($r.retries) times"} }
  {check: $label, exit: $r.exit, secs: $r.secs, retries: $r.retries, error: ($line | str trim | str substring 0..200)}
}

# The token file of a client pod. The script never prints it.
def pod-token [pod: string, file: string = $POD_TOKEN] {
  kc -n $SANDBOX_NS exec $pod -c client -- /busybox/cat $file | str trim
}

# The claims of a JWT (no signature check: only for the times).
def jwt-claims [token: string] {
  $token | split row "." | get 1 | decode base64 --url --nopad | decode utf-8 | from json
}

# Copy the .jj directory of the host repo `mono` into a client pod at
# POD_REPO, with the server URL of the TLS proxy instead of the host port.
# Each file goes through `kubectl exec` and busybox dd (no tar in the
# script). Returns the file count and size.
def copy-repo [mono: path, stage: path, pod: string] {
  if not ($stage | path exists) {
    mkdir $stage
    cp -r ($mono | path join .jj) $stage
    # The index sync watermarks of the host client name the host URL. They
    # are a cache: without them the pod client syncs the index again.
    rm -f ($stage | path join .jj repo index jj_server_sync_cursor.json)
    let cfgs = glob $"($stage)/.jj/**/config.toml"
    for c in $cfgs { open --raw $c | str replace --all $URL $TLS_URL | save --force $c }
    if not ($cfgs | any {|c| open --raw $c | str contains $TLS_URL }) {
      error make {msg: $"no config.toml in ($stage) has the server URL ($URL)"}
    }
    let host_url = glob $"($stage)/.jj/**/*" --no-dir | where {|f| (open --raw $f | into binary | bytes index-of ("127.0.0.1:18880" | into binary)) >= 0 }
    if ($host_url | is-not-empty) { error make {msg: $"files in the pod copy still have the host URL: ($host_url)"} }
  }
  let dirs = glob $"($stage)/.jj/**/*" --no-file | each {|d| $"($POD_REPO)/($d | path relative-to $stage)" }
  kc -n $SANDBOX_NS exec $pod -c client -- /busybox/mkdir -p $"($POD_REPO)/.jj" ...$dirs
  let files = glob $"($stage)/.jj/**/*" --no-dir
  for f in $files {
    let r = open --raw $f | kc -n $SANDBOX_NS exec -i $pod -c client -- /busybox/dd $"of=($POD_REPO)/($f | path relative-to $stage)" | complete
    if $r.exit_code != 0 { error make {msg: $"copy of ($f) into ($pod) failed: ($r.stderr)"} }
  }
  {pod: $pod, files: ($files | length), bytes: ($files | each {|f| ls $f | get 0.size } | append 0b | math sum)}
}

# The reasons of the refused credentials in the jj-server logs (debug lines
# of jj_server::auth; they have no token).
def auth-log-reasons [] {
  kc -n $NS logs -l app=jj-server --tail=-1 --prefix | lines | where $it =~ "rejected credential" | each {|l| $l | ansi strip | str replace -r '^.*rejected credential: ' '' | str substring 0..240 } | uniq
}

# dup-write in the sandbox pod: batched and with one RPC per write, and
# with the extra environment `vars`. Each run must pass: round 2 = round 1.
def pod-dup-write [label: string, vars: record = {}] {
  ["1" "0"] | each {|b|
    let kv = {JJ_SERVER_BATCH_WRITES: $b} | merge $vars | items {|k, v| $"($k)=($v)" }
    let r = kc -n $SANDBOX_NS exec sandbox -c client -- /busybox/env ...$kv /usr/local/bin/dup-write $"($POD_REPO)/.jj/repo" | complete
    print $"\n\(g5\) dup-write, ($label), JJ_SERVER_BATCH_WRITES=($b):\n($r.stdout)($r.stderr)"
    if $r.exit_code != 0 { error make {msg: $"\(g5\) ($label): a duplicate write failed or changed its ID \(JJ_SERVER_BATCH_WRITES=($b)\)"} }
    let rows = $r.stdout | lines | where ($it | str starts-with "| commit") | each {|l|
      let c = $l | split row "|" | each { str trim }
      {object: $c.1, same: $c.5, stored: $c.6}
    }
    {caller: $label, batched: ($b == "1"), commits: ($rows | length), same: ($rows | all {|x| $x.same == "true" }), g1_commit_stored: ($rows | where object =~ "g1-commit" | get -o 0.stored)}
  }
}

# (g6) The kubelet writes a new projected token before the old one ends.
# One client command every 15 s (each fourth a write) until the token file
# changed and the old token is past its `exp`. No command may fail. Then,
# after the 60 s leeway of the API server, the old token must be refused:
# the client used the new one.
def rotation [timeout: duration] {
  kc -n $SANDBOX_NS exec sandbox -c client -- /busybox/cp $POD_TOKEN /work/old-token
  let tok0 = pod-token sandbox
  let c0 = jwt-claims $tok0
  let t0 = now-secs
  mut rows = []
  mut rotated_at = -1.0
  mut k = 0
  loop {
    let now = now-secs
    if $rotated_at < 0 and (pod-token sandbox) != $tok0 { $rotated_at = $now }
    let args = if ($k mod 4) == 3 { [bookmark set $"g6-($k)" -r spike-hundred] } else { [log --no-graph -r spike-hundred -T commit_id] }
    let r = pod-layer sandbox $args
    $rows = $rows | append {k: $k, t: ($now - $t0 | math round), cmd: ($args | first), token: (if $rotated_at < 0 { "first" } else { "new" }), exit: $r.exit, retries: $r.retries, error: $r.error}
    # 10 s margin for the clock of the kind node.
    if $rotated_at >= 0 and $now > ($c0.exp + 10) { break }
    if $now - $t0 > ($timeout / 1sec) { error make {msg: $"\(g6\) no rotation and end of the first token within ($timeout): ($rows | last 3 | to nuon)"} }
    $k += 1
    sleep 15sec
  }
  let c1 = jwt-claims (pod-token sandbox)
  # The API server accepts a token up to 60 s after its `exp` (clock skew
  # leeway). Record the first token just after `exp`, then require its
  # refusal after the leeway.
  let old_vars = {JJ_SERVER_CLIENT_AUTH_TOKEN_FILE: /work/old-token}
  let early = pod-layer sandbox [log --no-graph -r spike-hundred -T commit_id] $old_vars
  let early_at = (now-secs) - $c0.exp | math round
  let wait = $c0.exp + 75 - (now-secs)
  if $wait > 0 { sleep ($wait * 1sec) }
  let old = pod-refused "(g6) first token 75 s after its exp" sandbox [log --no-graph -r spike-hundred -T commit_id] $old_vars
  let failed = $rows | where exit != 0
  let s = {
    token_lifetime_secs: ($c0.exp - $c0.iat)
    rotated_after_secs: ($rotated_at - $c0.iat | math round)
    new_token_newer: ($c1.iat > $c0.iat)
    commands: ($rows | length)
    commands_with_new_token: ($rows | where token == new | length)
    writes: ($rows | where cmd == bookmark | length)
    failed: ($failed | length)
    retries: ($rows | get retries | math sum)
    first_token_at_exp_plus: $"($early_at) s: (if $early.exit == 0 { 'accepted' } else { 'refused' })"
    first_token_at_exp_plus_75s: $old.error
  }
  if ($failed | is-not-empty) or not $s.new_token_newer {
    error make {msg: $"\(g6\) ($s | to nuon)\n($failed | to md)"}
  }
  $s
}

# (g0)-(g6) from the client pods (docs/s3.md §8, "TokenReview and TLS").
def auth-tests [ctx: record, jobs: int, rotation_timeout: duration, no_rotation: bool] {
  let mono = $ctx.mono
  let hundred = "spike-hundred"
  # Both auth modes are on in each replica.
  let modes = kc -n $NS logs -l app=jj-server --tail=-1 | lines | where $it =~ "authentication enabled" | each { ansi strip | str replace -r '^.*gRPC authentication' 'gRPC authentication' } | uniq
  if ($modes | is-empty) or not ($modes | all {|l| ($l | str contains "static-bearer") and ($l | str contains "k8s-tokenreview") }) {
    error make {msg: $"jj-server does not have both auth modes: ($modes)"}
  }
  print $"\nserver: ($modes | str join '; ')"

  # The client pods, with the test CA and a copy of the host repo.
  if (^docker image inspect $CLIENT_IMAGE | complete).exit_code != 0 { main build-client --jobs $jobs }
  ^kind load docker-image $CLIENT_IMAGE --name $CLUSTER
  kc create namespace $SANDBOX_NS --dry-run=client -o yaml | kc apply -f - | ignore
  kc -n $SANDBOX_NS create configmap test-ca $"--from-file=ca.crt=((test-ca).ca)" --dry-run=client -o yaml | kc apply -f - | ignore
  kc apply -f (deploy-file sandbox.yaml) | ignore
  kc -n $SANDBOX_NS wait --for=condition=Ready pod/sandbox pod/other --timeout 180s | ignore
  let stage = $ctx.work | path join pod-repo
  let copies = [sandbox other] | each {|p| copy-repo $mono $stage $p }
  print $"\nrepo copied into the pods \(server URL ($TLS_URL)\):\n($copies | to md)"
  # The static token for (g4), as a file in the sandbox pod, through a pipe.
  let r = open --raw (token-file) | kc -n $SANDBOX_NS exec -i sandbox -c client -- /busybox/dd of=/work/static-token | complete
  if $r.exit_code != 0 { error make {msg: $"copy of the static token failed: ($r.stderr)"} }

  # Reference values from the host (static token, host port).
  let host = {|args| do { cd $mono; ^$env.JJ_LAYER_BIN --ignore-working-copy ...$args } | complete }
  let path = $ctx.own | first
  let ref = {
    id: ((do $host [log --no-graph -r $hundred -T commit_id]).stdout | str trim)
    files: ((do $host [file list -r $hundred]).stdout | lines | length)
    file: (do $host [file show -r $hundred $"root:\"($path)\""]).stdout
  }
  let read = [log --no-graph -r $hundred -T commit_id]

  # (g0) TLS: a client without the test CA does not connect. The retry is
  # off: a failed connect is a transport error, which the client retries.
  let g0 = pod-refused "(g0) TLS, client without the test CA" sandbox $read {SSL_CERT_FILE: /etc/ssl/certs/ca-certificates.crt, JJ_LAYER_SERVER_RETRY_SECS: "0"} "(?i)certificate|unknownissuer"

  # (g1) The allowed ServiceAccount reads and writes through the TLS proxy.
  let r_id = pod-ok "(g1) log" sandbox $read
  let r_list = pod-ok "(g1) file list" sandbox [file list -r $hundred]
  let r_show = pod-ok "(g1) file show" sandbox [file show -r $hundred $"root:\"($path)\""]
  let w_bm = pod-ok "(g1) bookmark set" sandbox [bookmark set g1-sandbox -r $hundred]
  let w_new = pod-ok "(g1) new" sandbox [new --no-edit $hundred -m g1-commit]
  if ($r_id.out | str trim) != $ref.id { error make {msg: $"\(g1\) commit ID ($r_id.out), host ($ref.id)"} }
  if ($r_list.out | lines | length) != $ref.files { error make {msg: $"\(g1\) ($r_list.out | lines | length) files, host ($ref.files)"} }
  if $r_show.out != $ref.file { error make {msg: $"\(g1\) content of ($path) differs from the host"} }
  let g1_bm = (do $host [bookmark list g1-sandbox -T 'name ++ "\n"']).stdout | str trim
  let g1_commit = (do $host [log --no-graph -r 'description(exact:"g1-commit\n")' -T commit_id]).stdout | str trim
  if $g1_bm != "g1-sandbox" or $g1_commit == "" { error make {msg: $"\(g1\) the host does not see the writes: bookmark '($g1_bm)', commit '($g1_commit)'"} }
  # The server stamps the caller into the commits it stores (actor-sub).
  let stamped = pg-value "select count(*) from commits c where strpos(c::text, 'system:serviceaccount:jj-sandbox:sandbox') > 0 or strpos(c::text, encode(convert_to('system:serviceaccount:jj-sandbox:sandbox', 'UTF8'), 'hex')) > 0;" | into int
  let g1 = [
    {step: log, secs: $r_id.secs, retries: $r_id.retries, result: "commit ID equal to the host"}
    {step: "file list", secs: $r_list.secs, retries: $r_list.retries, result: $"($ref.files) files, equal to the host"}
    {step: "file show", secs: $r_show.secs, retries: $r_show.retries, result: "content equal to the host"}
    {step: "bookmark set", secs: $w_bm.secs, retries: $w_bm.retries, result: "the host sees the bookmark"}
    {step: "new --no-edit", secs: $w_new.secs, retries: $w_new.retries, result: $"the host sees commit ($g1_commit | str substring 0..<12)"}
  ]
  print $"\n\(g0\) ($g0 | to nuon)"
  print $"\n\(g1\) allowed ServiceAccount jj-sandbox/sandbox, audience jj-server, through ($TLS_URL):\n($g1 | to md)"
  print $"    commits in PostgreSQL with the actor system:serviceaccount:jj-sandbox:sandbox: ($stamped)"

  # (g2) A ServiceAccount outside the allowlist. (g3) Tokens of the allowed
  # ServiceAccount with another audience.
  let g2 = [
    (pod-refused "(g2) other SA, read" other $read)
    (pod-refused "(g2) other SA, write" other [bookmark set g2-other -r $hundred])
  ]
  if ((do $host [bookmark list g2-other -T 'name ++ "\n"']).stdout | str trim) != "" { error make {msg: "(g2) the refused write is on the server"} }
  let g3 = [
    (pod-refused "(g3) audience not-jj-server" sandbox $read {JJ_SERVER_CLIENT_AUTH_TOKEN_FILE: /var/run/secrets/other-audience/token})
    (pod-refused "(g3) audience of the API server" sandbox $read {JJ_SERVER_CLIENT_AUTH_TOKEN_FILE: /var/run/secrets/api-audience/token})
  ]
  let reasons = auth-log-reasons
  if not ($reasons | any {|x| $x | str contains "not in allowed service accounts" }) { error make {msg: $"\(g2\) no allowlist refusal in the server log: ($reasons)"} }
  if not ($reasons | any {|x| $x =~ "(?i)audience" }) { error make {msg: $"\(g3\) no audience refusal in the server log: ($reasons)"} }
  print $"\n\(g2\), \(g3\) refused credentials \(client side\):\n($g2 ++ $g3 | to md)"
  print $"server log reasons:\n($reasons | each {|x| $'- ($x)' } | str join "\n")"

  # (g4) The static break-glass token through the TLS proxy.
  let static = {JJ_SERVER_CLIENT_AUTH_TOKEN_FILE: /work/static-token}
  let g4r = pod-ok "(g4) static token, read" sandbox $read $static
  let g4w = pod-ok "(g4) static token, write" sandbox [bookmark set g4-static -r $hundred] $static
  print $"\n\(g4\) static token from the sandbox pod: read ($g4r.secs) s, write ($g4w.secs) s"

  # (g5) Duplicate writes under TokenReview, and with the static token.
  let g5 = (pod-dup-write "ServiceAccount jj-sandbox/sandbox") ++ (pod-dup-write "static token" $static)
  print $"\n\(g5\) duplicate writes:\n($g5 | to md)"

  # (g6) Token rotation.
  if $no_rotation {
    print "\n(g6) skipped (--no-rotation)"
  } else {
    let g6 = rotation $rotation_timeout
    print $"\n\(g6\) token rotation: ($g6)"
  }
}

# Tests of the TokenReview auth and the TLS proxy on a fresh postgres
# deploy (docs/s3.md §8, "TokenReview and TLS"): the shared auth checks and
# (a) from the host, (f) duplicate writes, then from client pods in the
# cluster: (g0) TLS trust, (g1) the allowed ServiceAccount reads and
# writes, (g2) a ServiceAccount outside the allowlist, (g3) other
# audiences, (g4) the static token, (g5) duplicate writes, (g6) the token
# rotation (about 10 minutes).
def "main test-auth" [
  --server-bin: path # Directory with the jj-server CLI `jj` (host build)
  --client-bin: path # Directory with jj-layer-server. Default: <crate target>/release
  --bin: path # Directory with layer. Default: <cargo target>/release
  --work: path # Work directory; must not exist. Default: .work.noindex/jj-server-env
  --files: int = 2000 # Own files in the generated repo
  --layers: int = 10 # Layers in the generated repo
  --seed: int = 2
  --jobs: int = 2 # CARGO_BUILD_JOBS if the client image is built
  --rotation-timeout: duration = 15min # (g6): the longest wait for the rotation and the end of the first token
  --no-rotation # Skip (g6)
  --keep # Keep the work directory and the client pods
] {
  need-cluster
  if (deployed-mode) != postgres { error make {msg: "test-auth needs jj-server in postgres mode: run `mise run jj-server-deploy`"} }
  if not (deploy-ready) { error make {msg: "deployment jj-server is not ready"} }
  if not (ready (pg-pod)) { error make {msg: $"($PG_POD) is not ready"} }
  let h = host-env $server_bin $client_bin $bin $work false
  let cleanup = {||
    if not $keep {
      kc delete namespace $SANDBOX_NS --ignore-not-found --wait --timeout 120s | complete | ignore
      if ($h.work | path join $MARKER | path exists) { rm -r $h.work }
    }
  }
  try {
    let ctx = prepare $h.work $h.root $h.server_bin $files $layers $seed $h.s3r
    dup-write-check $h.client $ctx.mono
    auth-tests $ctx $jobs $rotation_timeout $no_rotation
  } catch {|e|
    print --stderr $e.rendered
    do $cleanup
    error make {msg: $e.msg}
  }
  do $cleanup
}
