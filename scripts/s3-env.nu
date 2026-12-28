#!/usr/bin/env nu
# Local S3 test environment: a kind cluster that runs SeaweedFS, with the
# S3 API on 127.0.0.1:18333 (docs/s3.md). Tools: kind and kubectl from
# mise.toml, curl and docker from the system.
#
# State (kubeconfig, marker) is in .work.noindex/s3-env. `up` writes the
# marker after it creates the cluster; `down` deletes only a cluster with
# that marker.

const CLUSTER = "layered-s3"
const ENDPOINT = "http://127.0.0.1:18333"
const REGION = "us-east-1"
const BUCKET = "layered-test"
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

def cluster-exists [] {
  ^kind get clusters | lines | any {|c| $c == $CLUSTER }
}

def now-ms [] { date now | into int | $in / 1_000_000 }

# One SigV4-signed S3 request with path-style URLs. The body goes to
# `out`. Returns {code, out}. A connection failure is an error.
def s3 [method: string, path: string, --upload: path, --out: path] {
  let out = $out | default (state | path join last-body)
  let data = if $upload != null { [--data-binary $"@($upload)"] } else { [-H "Content-Length: 0"] }
  let r = (
    ^curl -sS -o $out -w "%{http_code}" -X $method
      --aws-sigv4 $"aws:amz:($REGION):s3" --user $"($ACCESS_KEY):($SECRET_KEY)"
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

# Create the cluster, deploy SeaweedFS, wait, create the test bucket.
def "main up" [] {
  let t0 = now-ms
  if (cluster-exists) {
    if not (marker | path exists) {
      error make {msg: $"kind cluster ($CLUSTER) exists, but this script did not create it \(no (marker)\)"}
    }
    print $"cluster ($CLUSTER) exists: apply the manifest again"
  } else {
    mkdir (state)
    ^kind create cluster --name $CLUSTER --config (cfg kind.yaml) --kubeconfig (kubeconfig) --wait 120s
    touch (marker)
  }
  let t1 = now-ms
  kc apply -f (cfg seaweedfs.yaml)
  kc -n seaweedfs rollout status deployment/seaweedfs --timeout 300s
  wait-s3
  let t2 = now-ms
  expect $"create bucket ($BUCKET)" (s3 PUT $BUCKET) 200 409
  print $"up: cluster ((($t1 - $t0) / 1000) | math round -p 1) s, SeaweedFS ready ((($t2 - $t1) / 1000) | math round -p 1) s"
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
