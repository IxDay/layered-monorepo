#!/usr/bin/env nu
# Local S3 test environment: a kind cluster that runs SeaweedFS, with the
# S3 API on 127.0.0.1:18333 (docs/s3.md). Tools: kind and kubectl from
# mise.toml, curl and docker from the system.
#
# State (kubeconfig, marker) is in .work.noindex/s3-env. `up` writes the
# marker after it creates the cluster; `down` deletes only a cluster with
# that marker.
#
# `up --workers N` adds N worker nodes (docs/s3.md §9, "Three instances").
# SeaweedFS stays on the control plane, so the loss of a worker does not
# take the S3 store.
#
# The PostgreSQL backup bucket (docs/s3.md §9, "Backups and PITR"): `up`
# generates a second S3 identity with access to BACKUP_BUCKET only. Its
# keys are in .work.noindex/s3-env/pg-backup-keys.nuon (mode 0600), never
# in the repo; `down` deletes them with the cluster.

const CLUSTER = "layered-s3"
const ENDPOINT = "http://127.0.0.1:18333"
const REGION = "us-east-1"
const BUCKET = "layered-test"
const BACKUP_BUCKET = "layered-pg-backup"
# Test-only values, also in scripts/s3-env/seaweedfs.yaml. Not secrets.
const ACCESS_KEY = "layeredtestkey"
const SECRET_KEY = "layeredtestsecret"
const MARKER = ".s3-env"

def repo [] { $env.FILE_PWD | path dirname }
def state [] { repo | path join .work.noindex s3-env }
def marker [] { state | path join $MARKER }
def kubeconfig [] { state | path join kubeconfig }
def cfg [name: string] { repo | path join scripts s3-env $name }

def --wrapped kc [...args] { ^kubectl --kubeconfig (kubeconfig) ...$args }

def backup-keys-file [] { state | path join pg-backup-keys.nuon }

# The keys of the backup identity: made once per cluster, mode 0600.
def backup-keys [] {
  let f = backup-keys-file
  if not ($f | path exists) {
    touch $f
    ^chmod 600 $f
    {access_key: $"pgbackup(random chars --length 12)", secret_key: (random chars --length 40)} | to nuon | save --force $f
  }
  open $f
}

# The kind config: scripts/s3-env/kind.yaml plus `workers` worker nodes
# with the same node image, in the state folder.
def kind-config [workers: int] {
  let base = open (cfg kind.yaml)
  if $workers == 0 { return (cfg kind.yaml) }
  let image = $base.nodes.0.image
  let out = state | path join kind.yaml
  $base | upsert nodes ($base.nodes ++ (1..$workers | each { {role: worker, image: $image} })) | to yaml | save --force $out
  $out
}

# The SeaweedFS manifest with the backup identity added to the S3 config:
# Read, Write and List on BACKUP_BUCKET only. The config then has a
# generated key, so it goes into a Secret instead of the ConfigMap of the
# file. The keys go to kubectl through a pipe.
def seaweedfs-docs [] {
  let k = backup-keys
  let docs = open (cfg seaweedfs.yaml)
  $docs | each {|d|
    if $d.kind == ConfigMap and $d.metadata.name == seaweedfs-s3 {
      let s3 = $d.data."s3.json" | from json
      let id = {
        name: pg-backup
        credentials: [{accessKey: $k.access_key, secretKey: $k.secret_key}]
        actions: [$"Read:($BACKUP_BUCKET)" $"Write:($BACKUP_BUCKET)" $"List:($BACKUP_BUCKET)"]
      }
      {apiVersion: v1, kind: Secret, metadata: $d.metadata, type: Opaque, stringData: {"s3.json": ($s3 | upsert identities ($s3.identities ++ [$id]) | to json)}}
    } else if $d.kind == Deployment {
      $d | upsert spec.template.spec.volumes ($d.spec.template.spec.volumes | each {|v|
        if $v.name == s3-config { {name: $v.name, secret: {secretName: $v.configMap.name}} } else { $v }
      })
    } else { $d }
  }
}

def cluster-exists [] {
  ^kind get clusters | lines | any {|c| $c == $CLUSTER }
}

def now-ms [] { date now | into int | $in / 1_000_000 }

# One SigV4-signed S3 request with path-style URLs. The body goes to
# `out`. Returns {code, out}. A connection failure is an error.
def s3 [method: string, path: string, --upload: path, --out: path, --keys: record] {
  let out = $out | default (state | path join last-body)
  let data = if $upload != null { [--data-binary $"@($upload)"] } else { [-H "Content-Length: 0"] }
  let user = if $keys != null { $"($keys.access_key):($keys.secret_key)" } else { $"($ACCESS_KEY):($SECRET_KEY)" }
  # The keys go to curl in a config on stdin, not in an argument.
  let r = (
    $"user = \"($user)\"\n" | ^curl -sS -K - -o $out -w "%{http_code}" -X $method
      --aws-sigv4 $"aws:amz:($REGION):s3"
      ...$data $"($ENDPOINT)/($path)"
    | complete
  )
  if $r.exit_code != 0 {
    error make {msg: $"curl ($method) /($path): exit ($r.exit_code): ($r.stderr | str trim)"}
  }
  {code: ($r.stdout | into int), out: $out}
}

def expect [what: string, r: record, ...codes: int] {
  if $r.code not-in $codes {
    error make {msg: $"($what): HTTP ($r.code), want ($codes | str join ' or '): (open --raw $r.out | str substring 0..400)"}
  }
}

# Wait until the S3 API answers a signed ListBuckets with 200.
def wait-s3 [] {
  for i in 1..90 {
    let ok = try { (s3 GET "").code == 200 } catch { false }
    if $ok { return }
    sleep 1sec
  }
  error make {msg: $"($ENDPOINT) does not answer"}
}

# The test settings as a record.
def settings [] {
  {
    AWS_ENDPOINT_URL: $ENDPOINT
    AWS_ACCESS_KEY_ID: $ACCESS_KEY
    AWS_SECRET_ACCESS_KEY: $SECRET_KEY
    AWS_REGION: $REGION
    S3_BUCKET: $BUCKET
  }
}

# Local S3 test environment (kind + SeaweedFS). See docs/s3.md.
def main [] {
  print (help main)
}

# Create the cluster, deploy SeaweedFS, wait, create the test bucket and
# the backup bucket. Check that the backup keys reach only the backup
# bucket.
def "main up" [
  --workers: int = 0 # Worker nodes in addition to the control plane
] {
  let t0 = now-ms
  if (cluster-exists) {
    if not (marker | path exists) {
      error make {msg: $"kind cluster ($CLUSTER) exists, but this script did not create it \(no (marker)\)"}
    }
    print $"cluster ($CLUSTER) exists: apply the manifest again"
  } else {
    mkdir (state)
    ^kind create cluster --name $CLUSTER --config (kind-config $workers) --kubeconfig (kubeconfig) --wait 180s
    touch (marker)
  }
  let t1 = now-ms
  {apiVersion: v1, kind: List, items: (seaweedfs-docs)} | to json | kc apply -f -
  kc -n seaweedfs rollout status deployment/seaweedfs --timeout 300s
  wait-s3
  let t2 = now-ms
  expect $"create bucket ($BUCKET)" (s3 PUT $BUCKET) 200 409
  expect $"create bucket ($BACKUP_BUCKET)" (s3 PUT $BACKUP_BUCKET) 200 409
  let k = backup-keys
  expect "backup keys: list the backup bucket" (s3 GET $"($BACKUP_BUCKET)?list-type=2" --keys $k) 200
  expect "backup keys: list the blob bucket (must be refused)" (s3 GET $"($BUCKET)?list-type=2" --keys $k) 403
  print $"up: cluster ((($t1 - $t0) / 1000) | math round -p 1) s, SeaweedFS ready ((($t2 - $t1) / 1000) | math round -p 1) s, nodes: (kc get nodes -o name | lines | length)"
  print $"backup bucket ($BACKUP_BUCKET): keys in (backup-keys-file); refused on ($BUCKET)"
  print "env ready:"
  print (settings | to nuon --indent 2)
}

# Print the test settings: a nushell record (nuon), or `export` lines.
def "main env" [
  --export # Print `export NAME=value` lines for sh
] {
  if $export {
    print (settings | items {|k, v| $"export ($k)=($v)" } | str join "\n")
  } else {
    print (settings | to nuon --indent 2)
  }
}

# Show the cluster, the pod and the S3 API state.
def "main status" [] {
  let exists = cluster-exists
  let pods = if $exists and (kubeconfig | path exists) {
    kc -n seaweedfs get pods -o wide | complete | get stdout | str trim
  } else { "" }
  let s3 = try { (s3 GET "").code } catch { null }
  let bucket = if $s3 == 200 { (s3 HEAD $BUCKET).code } else { null }
  {
    cluster: $CLUSTER
    exists: $exists
    created_by_script: (marker | path exists)
    endpoint: $ENDPOINT
    list_buckets_http: $s3
    bucket: $BUCKET
    bucket_http: $bucket
    pods: $pods
  }
}

# Create, put, get, list and delete one object with curl --aws-sigv4.
def "main smoke" [] {
  let dir = state | path join smoke
  mkdir $dir
  let key = $"smoke/(random chars --length 12).txt"
  let src = $dir | path join src.txt
  let got = $dir | path join got.txt
  $"layered-monorepo smoke (date now | format date '%+')\n" | save --force $src
  let steps = [
    {step: "put", run: {|| s3 PUT $"($BUCKET)/($key)" --upload $src }, want: [200]}
    {step: "get", run: {|| s3 GET $"($BUCKET)/($key)" --out $got }, want: [200]}
    {step: "list", run: {|| s3 GET $"($BUCKET)?list-type=2&prefix=smoke/" }, want: [200]}
    {step: "delete", run: {|| s3 DELETE $"($BUCKET)/($key)" }, want: [204]}
    {step: "get-deleted", run: {|| s3 GET $"($BUCKET)/($key)" }, want: [404]}
  ]
  let rows = $steps | each {|s|
    let t = now-ms
    let r = do $s.run
    let ms = (now-ms) - $t | math round
    expect $s.step $r ...$s.want
    if $s.step == "get" and (open --raw $got) != (open --raw $src) {
      error make {msg: "get: body differs from put"}
    }
    if $s.step == "list" and not (open --raw $r.out | str contains $"<Key>($key)</Key>") {
      error make {msg: $"list: ($key) is missing"}
    }
    {step: $s.step, http: $r.code, ms: $ms}
  }
  print $rows
  print $"smoke: ok \(bucket ($BUCKET), key ($key)\)"
}

# Put, get and delete N objects one after the other; print the timings.
def "main bench" [
  --count: int = 100 # Number of objects
  --size: filesize = 1KiB # Size of each object
] {
  let dir = state | path join bench
  mkdir $dir
  let src = $dir | path join obj
  random binary $size | save --force $src
  let out = $dir | path join out
  let phase = {|name: string, method: string, want: int|
    let t = now-ms
    for i in 0..<$count {
      let r = s3 $method $"($BUCKET)/bench/($i)" --upload (if $method == PUT { $src }) --out $out
      expect $"($name) ($i)" $r $want
    }
    let ms = (now-ms) - $t | math round
    {phase: $name, objects: $count, total_ms: $ms, ms_per_op: (($ms / $count) | math round -p 1)}
  }
  let rows = [
    (do $phase put PUT 200)
    (do $phase get GET 200)
    (do $phase delete DELETE 204)
  ]
  print $"bench: ($count) objects of ($size | into int) bytes, one curl process per request"
  print $rows
}

# Delete the cluster and the state folder, if this script created them.
def "main down" [] {
  if (cluster-exists) {
    if not (marker | path exists) {
      error make {msg: $"kind cluster ($CLUSTER) exists, but this script did not create it \(no (marker)\): not deleted"}
    }
    ^kind delete cluster --name $CLUSTER --kubeconfig (kubeconfig)
  } else {
    print $"no kind cluster ($CLUSTER)"
  }
  if (marker | path exists) {
    rm -r (state)
  }
}
