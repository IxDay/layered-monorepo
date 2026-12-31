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
#
# PostgreSQL TLS (postgres mode, docs/s3.md §9): `deploy` also makes a
# server certificate for PostgreSQL from the same test CA, and an unrelated
# "wrong" CA. PostgreSQL refuses TCP without TLS; jj-server connects with
# sslmode=verify-full and POSTGRES_CA_CERT. `test-pg` runs the (h) tests:
# TLS refusals, a held connection pool, and a PostgreSQL failover drill.
#
# Replicated PostgreSQL (postgres mode, `deploy --pg cnpg`, docs/s3.md §9):
# instead of the one PostgreSQL pod, the CloudNativePG operator (release
# manifest downloaded and checked against CNPG_SHA256) runs a primary and
# two synchronous standbys (deploy/jj-server/cnpg-cluster.yaml), with WAL
# archiving and base backups to the backup bucket of scripts/s3-env.nu
# (Barman Cloud Plugin and cert-manager, checked the same way;
# deploy/jj-server/cnpg-backup.yaml). jj-server connects to the Service
# pg-rw with the CA of the operator. `test-failover` fails the primary
# (kill, partition, switchover, node loss) or cuts off standbys while a
# client reads and writes, and with --pitr restores new clusters from the
# bucket. Each URL has target_session_attrs=read-write and the tested
# timing parameters (scripts/pg-url.nu); `deploy --pg-params` overrides
# timing keys and `--pg-no-tuning` drops them (both backends). The script
# refuses a URL that it writes or reads without target_session_attrs.

use jj-server-spike.nu [own-files biggest branch jj view-tree steps s3-keys s3-check new-client db-digest txid]
use pg-url.nu [check-pg-url pg-query PG_READ_WRITE]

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
const PG_HOST = "postgres.jj-server.svc.cluster.local"
const PG_URL_HOST = "postgres.jj-server.svc.cluster.local:5432"
# `deploy --pg cnpg` (deploy/jj-server/cnpg-cluster.yaml). The release
# manifest of the operator: CNPG_SHA256 is the asset digest that GitHub
# publishes for cnpg-<version>.yaml (the release checksums.txt lists only
# the plugin archives). CNPG_IMAGE_DIGEST: the index digest of the operator
# image tag on ghcr.io; `deploy` pins the manifest's image to it. Bump the
# version, the SHA-256 and the image digest together.
const CNPG_VERSION = "1.30.3"
const CNPG_SHA256 = "31b9ff24a7e69de6d2742ffc7f3bfb0363da0a98f5f1495bc625a2ee48177251"
const CNPG_IMAGE_DIGEST = "sha256:9f17767e19b273220953f92a5554da7ed6b4aef8c99eae64340c3f8215136357"
const CNPG_NS = "cnpg-system"
const CNPG_CLUSTER = "pg"
const CNPG_URL_HOST = "pg-rw.jj-server.svc.cluster.local:5432"
# Backups (docs/s3.md §9, "Backups and PITR"): the Barman Cloud Plugin and
# cert-manager, which the plugin needs. Each release manifest: the SHA-256
# is the asset digest that GitHub publishes for it. Each image: the index
# digest of its tag (`docker buildx imagetools inspect`); `deploy` pins the
# manifest's references to it. Bump a version, its SHA-256 and its image
# digests together.
const CERT_MANAGER_VERSION = "1.21.4"
const CERT_MANAGER_SHA256 = "f991562a22be0eebbcc6d77da3cb12ae600648774a193f36233ecbeeff230e41"
const CERT_MANAGER_IMAGES = {
  cainjector: "sha256:453ca3e493397081a3331ae22109eda02c37cda0f6798d6117c2645f3127f520"
  controller: "sha256:797e6681925f16de9db1661c1aa59404ee47588e0a0a2ab2223a5747bc81a287"
  webhook: "sha256:28d1af89de94754473c10924624a9089cf6eaaf5881e119ec2ea89a53ce71924"
  acmesolver: "sha256:f057492e8473fdb09018bd534fa293dfe554356a90a0e753b3bdd3b680a7c3fa"
}
const BARMAN_VERSION = "0.16.0"
const BARMAN_SHA256 = "aee614683892dd4b44ff9f7afaca55254f1c28de17abbaa0552bf2e1228f7155"
const BARMAN_IMAGE_DIGEST = "sha256:6404a416718bd7aad943c67a25a7bb20d0558b43edfeab0bf167f013ca435882"
const BARMAN_SIDECAR_DIGEST = "sha256:c669259e20ed1e11fad821f735c396c19d929985aa05b9544b13ecc8b5a386d0"
const BARMAN_PLUGIN = "barman-cloud.cloudnative-pg.io"
# The bucket and its keys come from scripts/s3-env.nu (generated per
# cluster, file mode 0600).
const BACKUP_BUCKET = "layered-pg-backup"
const OBJECT_STORE = "pg-backup"
# test-pg: the bare test pods (not in the Service), the host port of the
# port-forward to the pool pod, and the node container of the kind cluster.
const TEST_POD_LABEL = "jj-server-test"
const POOL_POD = "jj-server-pool"
const POOL_PORT = 18883
const KIND_NODE = "layered-s3-control-plane"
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
# TLS with sslmode=verify-full: the server certificate must come from the
# CA of POSTGRES_CA_CERT and name PG_HOST (docs/s3.md §9).
def apply-pg-secret [host_port: string = $PG_URL_HOST] {
  let pw = pg-password
  {
    apiVersion: v1
    kind: Secret
    metadata: {name: jj-server-postgres, namespace: $NS}
    type: Opaque
    stringData: {
      password: $pw
      url: (pg-url $host_port)
    }
  } | to yaml | kc apply -f - | ignore
}

# The URL parameters of the last `deploy` (a file, so that the test pods
# of test-pg get the same URL; no password in it). No file: the defaults.
def pg-params-file [] { s3-state | path join jj-server-pg-params }
def pg-params [] {
  if (pg-params-file | path exists) { open --raw (pg-params-file) | str trim } else { pg-query "" false }
}

def pg-password [] {
  if not (pg-password-file | path exists) { new-token (pg-password-file) }
  open --raw (pg-password-file) | str trim
}

# The connection URL for jj-server, with the password. Never printed.
# Refused without target_session_attrs=read-write (a parameter file of an
# older script has none).
def pg-url [host_port: string] {
  let url = $"postgres://jj:(pg-password)@($host_port)/jj?(pg-params)"
  check-pg-url $url $"URL parameters in (pg-params-file) \(run `mise run jj-server-deploy` again\)"
  $url
}

# Refuse to test a cluster whose Secret jj-server-postgres has a URL that
# can reach a standby (a deploy of an older script). The test pods copy
# that URL. The URL stays in memory.
def check-deployed-pg-url [] {
  let url = kc -n $NS get secret jj-server-postgres -o "jsonpath={.data.url}" | decode base64 | decode
  check-pg-url $url "Secret jj-server-postgres (run `mise run jj-server-deploy` again)"
}

# The TLS files of PostgreSQL: the Secret postgres-tls (server certificate
# and key, as file paths to kubectl) and the ConfigMap jj-server-pg-ca with
# the test CA and the unrelated wrong CA (certificates only).
def apply-pg-tls [] {
  let f = test-ca
  kc -n $NS create secret tls postgres-tls $"--cert=($f.pg_crt)" $"--key=($f.pg_key)" --dry-run=client -o yaml | kc apply -f - | ignore
  kc -n $NS create configmap jj-server-pg-ca $"--from-file=ca.crt=($f.ca)" $"--from-file=wrong-ca.crt=($f.wrong_ca)" --dry-run=client -o yaml | kc apply -f - | ignore
}

# A test CA, a server certificate for the TLS proxy and one for PostgreSQL,
# made once per cluster with openssl (a system tool, as curl and docker).
# Also a "wrong" CA with the same subject but its own key, for the refusal
# test of test-pg. ECDSA P-256, valid 7 days. The keys are mode 0600 and
# never leave .work.noindex/s3-env/tls (s3-down deletes it) except in the
# Secrets jj-server-tls and postgres-tls. Only for the kind test cluster.
def test-ca [] {
  let d = tls-dir
  let p = {|n| $d | path join $n }
  let f = {
    ca_key: (do $p ca.key), ca: (do $p ca.crt), key: (do $p tls.key), csr: (do $p tls.csr), crt: (do $p tls.crt), cnf: (do $p openssl.cnf)
    pg_key: (do $p pg.key), pg_csr: (do $p pg.csr), pg_crt: (do $p pg.crt), wrong_key: (do $p wrong-ca.key), wrong_ca: (do $p wrong-ca.crt)
  }
  if ([$f.crt $f.pg_crt $f.wrong_ca] | all {|x| $x | path exists }) { return $f }
  mkdir $d
  [
    "[req]" "distinguished_name = dn" "prompt = no" "[dn]" "CN = unused"
    "[ca]" "basicConstraints = critical, CA:TRUE" "keyUsage = critical, keyCertSign, cRLSign" "subjectKeyIdentifier = hash"
    "[server]" "basicConstraints = critical, CA:FALSE" "keyUsage = critical, digitalSignature" "extendedKeyUsage = serverAuth"
    $"subjectAltName = DNS:($TLS_HOST), DNS:jj-server-tls.jj-server.svc"
    "subjectKeyIdentifier = hash" "authorityKeyIdentifier = keyid"
    "[pg]" "basicConstraints = critical, CA:FALSE" "keyUsage = critical, digitalSignature" "extendedKeyUsage = serverAuth"
    $"subjectAltName = DNS:($PG_HOST), DNS:postgres.jj-server.svc, DNS:postgres"
    "subjectKeyIdentifier = hash" "authorityKeyIdentifier = keyid"
  ] | str join "\n" | save --force $f.cnf
  # openssl writes into the existing files, so they keep mode 0600.
  for k in [$f.ca_key $f.key $f.pg_key $f.wrong_key] { touch $k; ^chmod 600 $k }
  let ec = [-newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc]
  let subj = "/CN=layered-monorepo test CA"
  ^openssl req -x509 -new ...$ec -keyout $f.ca_key -out $f.ca -days 7 -subj $subj -config $f.cnf -extensions ca
  ^openssl req -new ...$ec -keyout $f.key -out $f.csr -subj $"/CN=($TLS_HOST)" -config $f.cnf
  ^openssl x509 -req -in $f.csr -CA $f.ca -CAkey $f.ca_key -set_serial (random int 1..2147483647) -days 7 -extfile $f.cnf -extensions server -out $f.crt
  ^openssl req -new ...$ec -keyout $f.pg_key -out $f.pg_csr -subj $"/CN=($PG_HOST)" -config $f.cnf
  ^openssl x509 -req -in $f.pg_csr -CA $f.ca -CAkey $f.ca_key -set_serial (random int 1..2147483647) -days 7 -extfile $f.cnf -extensions pg -out $f.pg_crt
  ^openssl req -x509 -new ...$ec -keyout $f.wrong_key -out $f.wrong_ca -days 7 -subj $subj -config $f.cnf -extensions ca
  $f
}

# Make the Secret jj-server-tls for the TLS proxy. The key goes to kubectl
# as a file path; the script does not print it.
def apply-tls-secret [] {
  let f = test-ca
  kc -n $NS create secret tls jj-server-tls $"--cert=($f.crt)" $"--key=($f.key)" --dry-run=client -o yaml | kc apply -f - | ignore
}

# Install the CNPG operator from its release manifest: download it to a
# file, check its SHA-256 against CNPG_SHA256 before any use, pin the
# operator image (the Deployment and OPERATOR_IMAGE_NAME) to
# CNPG_IMAGE_DIGEST, apply it and wait for the operator. `sha256` overrides
# the expected hash (only to test that a wrong hash stops the install).
def cnpg-install [--sha256: string = $CNPG_SHA256] {
  let file = checked-download $"https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v($CNPG_VERSION)/cnpg-($CNPG_VERSION).yaml" $"cnpg-($CNPG_VERSION).yaml" $sha256
  let tag = $"ghcr.io/cloudnative-pg/cloudnative-pg:($CNPG_VERSION)"
  open --raw $file | pin-image $file $tag $CNPG_IMAGE_DIGEST 2 | kc apply --server-side -f - | ignore
  pin-control-plane $CNPG_NS cnpg-controller-manager
}

# Download `url` once into .work.noindex/s3-env/cnpg/<name> and check its
# SHA-256 before any use. A wrong hash deletes the file and stops.
def checked-download [url: string, name: string, sha256: string] {
  let dir = s3-state | path join cnpg
  mkdir $dir
  let file = $dir | path join $name
  if not ($file | path exists) {
    let part = $"($file).part"
    ^curl -fsSL --proto "=https" -o $part $url
    mv --force $part $file
  }
  let got = open --raw $file | hash sha256
  if $got != $sha256 {
    rm $file
    error make {msg: $"($name): SHA-256 ($got), want ($sha256): file deleted, nothing applied"}
  }
  $file
}

# Replace each reference to the image `tag` in the text on stdin by
# tag@digest. The text must have exactly `n` references.
def pin-image [file: path, tag: string, digest: string, n: int] {
  let raw = $in
  let got = $raw | split row $tag | length | $in - 1
  if $got != $n { error make {msg: $"($file | path basename): ($got) references to ($tag), want ($n)"} }
  $raw | str replace --all $tag $"($tag)@($digest)"
}

# Install cert-manager and the Barman Cloud Plugin from their release
# manifests (checked and pinned as the operator), and wait for both. The
# plugin's sidecar image is in a Secret of the manifest (SIDECAR_IMAGE,
# base64): it is pinned there too.
def backup-install [] {
  let cm = checked-download $"https://github.com/cert-manager/cert-manager/releases/download/v($CERT_MANAGER_VERSION)/cert-manager.yaml" $"cert-manager-($CERT_MANAGER_VERSION).yaml" $CERT_MANAGER_SHA256
  mut raw = open --raw $cm
  for c in ($CERT_MANAGER_IMAGES | transpose name digest) {
    $raw = $raw | pin-image $cm $"quay.io/jetstack/cert-manager-($c.name):v($CERT_MANAGER_VERSION)" $c.digest 1
  }
  $raw | kc apply --server-side -f - | ignore
  for d in [cert-manager cert-manager-cainjector cert-manager-webhook] { pin-control-plane cert-manager $d }
  let bm = checked-download $"https://github.com/cloudnative-pg/plugin-barman-cloud/releases/download/v($BARMAN_VERSION)/manifest.yaml" $"plugin-barman-cloud-($BARMAN_VERSION).yaml" $BARMAN_SHA256
  let sidecar = $"ghcr.io/cloudnative-pg/plugin-barman-cloud-sidecar:v($BARMAN_VERSION)"
  let docs = open --raw $bm | pin-image $bm $"ghcr.io/cloudnative-pg/plugin-barman-cloud:v($BARMAN_VERSION)" $BARMAN_IMAGE_DIGEST 1 | from yaml | each {|d|
    if $d.kind == Secret and ($d.data?.SIDECAR_IMAGE? != null) {
      let img = $d.data.SIDECAR_IMAGE | str replace --all --regex '\s' '' | decode base64 | decode | str trim
      if $img != $sidecar { error make {msg: $"($bm | path basename): SIDECAR_IMAGE ($img), want ($sidecar)"} }
      $d | upsert data.SIDECAR_IMAGE ($"($sidecar)@($BARMAN_SIDECAR_DIGEST)" | encode base64)
    } else { $d }
  }
  if ($docs | where kind == Secret and ($it.data?.SIDECAR_IMAGE? != null) | length) != 1 { error make {msg: $"($bm | path basename): no SIDECAR_IMAGE Secret"} }
  # The webhook of a new cert-manager can refuse the first Certificates.
  for i in 1..20 {
    let r = {apiVersion: v1, kind: List, items: $docs} | to json | kc apply --server-side -f - | complete
    if $r.exit_code == 0 { break }
    if $i == 20 { error make {msg: $"apply ($bm | path basename): ($r.stderr)"} }
    sleep 3sec
  }
  pin-control-plane $CNPG_NS barman-cloud
}

# The CNPG Cluster as a record, or null.
def cnpg-cluster [] {
  let r = kc -n $NS get $"clusters.postgresql.cnpg.io/($CNPG_CLUSTER)" -o json | complete
  if $r.exit_code != 0 { return null }
  $r.stdout | from json
}

# The PostgreSQL backend of the postgres mode: cnpg (a CNPG Cluster) or
# single (deploy/jj-server/postgres.yaml).
def pg-backend [] {
  if (kc get crd clusters.postgresql.cnpg.io -o name | complete).exit_code == 0 and (cnpg-cluster) != null { "cnpg" } else { "single" }
}

# Deploy the CNPG Cluster and wait until all instances are ready and WAL
# archiving works. The application user comes from the test password file
# (Secret jj-server-pg-app); the backup keys from scripts/s3-env.nu (Secret
# pg-backup-s3). jj-server trusts only the CA certificate of CNPG
# (ConfigMap jj-server-pg-ca, with the unrelated wrong CA of test-ca).
def cnpg-deploy [] {
  {
    apiVersion: v1
    kind: Secret
    metadata: {name: jj-server-pg-app, namespace: $NS}
    type: kubernetes.io/basic-auth
    stringData: {username: jj, password: (pg-password)}
  } | to yaml | kc apply -f - | ignore
  let keys = s3-state | path join pg-backup-keys.nuon
  if not ($keys | path exists) { error make {msg: $"($keys) not found: run `mise run s3-up` again \(it makes the backup keys\)"} }
  let k = open $keys
  {
    apiVersion: v1
    kind: Secret
    metadata: {name: pg-backup-s3, namespace: $NS}
    type: Opaque
    stringData: {ACCESS_KEY_ID: $k.access_key, ACCESS_SECRET_KEY: $k.secret_key, REGION: "us-east-1"}
  } | to yaml | kc apply -f - | ignore
  let docs = open (deploy-file cnpg-backup.yaml)
  # A new archive folder per deploy (plugin parameter serverName).
  let server = $"pg-(date now | format date '%Y%m%d%H%M%S')"
  $server | save --force (backup-server-file)
  let cluster = open (deploy-file cnpg-cluster.yaml) | upsert spec.plugins {|c|
    $c.spec.plugins | each {|p| if $p.name == $BARMAN_PLUGIN { $p | upsert parameters.serverName $server } else { $p } }
  }
  # The webhooks of a new operator and plugin can refuse the first requests.
  for i in 1..20 {
    let r = $docs | where kind == ObjectStore | first | to json | kc apply -f - | complete
    let r = if $r.exit_code == 0 { $cluster | to json | kc apply -f - | complete } else { $r }
    if $r.exit_code == 0 { break }
    if $i == 20 { error make {msg: $"apply the ObjectStore and the Cluster: ($r.stderr)"} }
    sleep 3sec
  }
  kc -n $NS wait $"clusters.postgresql.cnpg.io/($CNPG_CLUSTER)" --for=condition=Ready --timeout=900s
  kc -n $NS wait $"clusters.postgresql.cnpg.io/($CNPG_CLUSTER)" --for=condition=ContinuousArchiving --timeout=300s
  $docs | where kind == ScheduledBackup | first | to json | kc apply -f - | ignore
  let f = test-ca
  let ca = tls-dir | path join cnpg-ca.crt
  kc -n $NS get secret $"($CNPG_CLUSTER)-ca" -o "jsonpath={.data.ca\\.crt}" | decode base64 | decode | save --force $ca
  kc -n $NS create configmap jj-server-pg-ca $"--from-file=ca.crt=($ca)" $"--from-file=wrong-ca.crt=($f.wrong_ca)" --dry-run=client -o yaml | kc apply -f - | ignore
}

# The serverName of the deployed Cluster in the backup bucket.
def backup-server-file [] { s3-state | path join jj-server-pg-backup-server }

# Run a Deployment on the control plane (nodeSelector and toleration), so
# that the loss of a worker node does not take it. One kind node: no
# change of placement.
def pin-control-plane [ns: string, name: string] {
  let p = {spec: {template: {spec: {
    nodeSelector: {"node-role.kubernetes.io/control-plane": ""}
    tolerations: [{key: "node-role.kubernetes.io/control-plane", operator: Exists, effect: NoSchedule}]
  }}}}
  kc -n $ns patch deployment $name --type=strategic -p ($p | to json --raw) | ignore
  kc -n $ns rollout status $"deployment/($name)" --timeout 300s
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
# With CNPG: in the current primary (or `pod`), as the database user
# postgres (CNPG maps only the OS user postgres to it over the socket).
def psql [--pod: string] {
  let sql = $in
  let cnpg = $pod != null or (pg-backend) == cnpg
  let target = if $pod != null { $pod } else if $cnpg { (cnpg-cluster).status.currentPrimary } else { $PG_POD }
  let user = if $cnpg { "postgres" } else { "jj" }
  $sql | kc -n $NS exec -i $target -c postgres -- psql -X -q -U $user -d jj -v ON_ERROR_STOP=1 -tA -F "\t"
}

# A one-value query.
def pg-value [sql: string] { $sql | psql | str trim }

# Row count and a digest of the rows of each table (with --pod: on that
# CNPG instance, also a replica). The digest is the MD5 of the sorted MD5s
# of the rows: the server never holds a whole table as one text value
# (that ran the instance out of memory).
def pg-digest [--pod: string] {
  let q = {|sql| if $pod != null { $sql | psql --pod $pod } else { $sql | psql } }
  let tables = do $q "select table_name from information_schema.tables where table_schema = 'public' and table_type = 'BASE TABLE' order by 1;" | lines | where $it != ""
  let one = r#'select 'TABLE', count(*), md5(coalesce(string_agg(h, '' order by h), '')) from (select md5(x::text) h from "TABLE" x) s'#
  do $q ($tables | each {|t| $one | str replace --all TABLE $t } | str join " union all " | $in + ";") | lines | where $it != "" | each {|l|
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
  let r = kc -n $NS get deployments,pods -o json | complete
  if $r.exit_code != 0 { return false }
  deploy-ready-of ($r.stdout | from json | get items)
}

# deploy-ready on a list of objects (kubectl get ... -o json, items).
def deploy-ready-of [items: list] {
  let d = $items | where kind == Deployment and metadata.name == jj-server | get -o 0
  if $d == null { return false }
  let want = $d.spec.replicas
  let s = $d.status
  let pods = $items | where kind == Pod and ($it.metadata.labels.app? == jj-server)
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

# Stop the port-forward of this script on one host port, if it still runs.
def pf-stop [port: int] {
  let cfg = kubeconfig
  ps --long | where name == kubectl and ($it.command | str contains "port-forward") and ($it.command | str contains $cfg) and ($it.command | str contains $" ($port):8080") | each {|p| kill $p.pid } | ignore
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
  let retry_lines = $r.stderr | ansi strip | lines | where $it =~ "; retrying"
  {
    start: $t0
    exit: $r.exit_code
    secs: (secs-since $t0)
    retries: ($retry_lines | length)
    retried_calls: ($retry_lines | parse --regex 'jj-server (?<call>\w+) failed' | get call | uniq)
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
# script runs it again, at most `reruns` times (default 5), 1 s apart; one
# run must pass. `bookmark set` is idempotent, so a rerun after a lost
# answer passes too. `total_secs`: from the first start to the last end.
def write-cmd [ws: path, args: list<string>, --reruns: int = 5] {
  let first = layer-read $ws $args
  mut last = $first
  mut n = 0
  while $last.exit != 0 and $n < $reruns {
    sleep 1sec
    $last = layer-read $ws $args
    $n += 1
  }
  $first | insert reruns $n | insert final_exit $last.exit | insert total_secs (secs-since $first.start)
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
def during [ws: path, work: path, tag: string, action: closure, --no-writes, --reruns: int = 5] {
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
          $rows = $rows | append (write-cmd $ws [bookmark set $name -r "@-"] --reruns $reruns | insert cmd write | insert name $name)
        } else {
          let args = $reads | get ($nr mod ($reads | length))
          let r = layer-read $ws $args
          $rows = $rows | append ($r | insert reruns 0 | insert final_exit $r.exit | insert total_secs $r.secs | insert cmd ($args | first) | insert name "")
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
  --pg: string = "single" # postgres mode: single (one PostgreSQL pod) or cnpg (CNPG operator, 3 instances, backups to S3)
  --pg-params: string = "" # postgres mode: URL parameters that override the timing defaults, for example "connect_timeout=10"
  --pg-no-tuning # postgres mode: no timing defaults (a control run); target_session_attrs=read-write stays
  --jobs: int = 2 # CARGO_BUILD_JOBS if the image is built
] {
  if $mode not-in [postgres sqlite] { error make {msg: $"--mode ($mode): use postgres or sqlite"} }
  if $pg not-in [single cnpg] { error make {msg: $"--pg ($pg): use single or cnpg"} }
  # Check the URL parameters before any change.
  let query = if $mode == postgres { pg-query $pg_params $pg_no_tuning } else { "" }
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
    $query | save --force (pg-params-file)
    apply-pg-tls
    if $pg == cnpg {
      cnpg-install
      backup-install
      cnpg-deploy
      apply-pg-secret $CNPG_URL_HOST
    } else {
      apply-pg-secret
      kc apply -f (pg-manifest)
      kc -n $NS rollout status statefulset/postgres --timeout 300s
    }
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
  let extra = if $mode == postgres { $", PostgreSQL ($pg), URL parameters: '(pg-params)'" } else { "" }
  print $"deploy \(($mode)($extra)\): kind load (($t1 - $t0) | math round -p 1) s, ready (($t2 - $t1) | math round -p 1) s; gRPC at ($URL), token in (token-file)"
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
      postgres: (if (pg-backend) == cnpg { let c = cnpg-cluster; {primary: $c.status.currentPrimary?, phase: $c.status.phase?, ready_instances: $c.status.readyInstances?} } else { ready (pg-pod) })
      url_parameters: (pg-params)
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
  kc delete namespace $SANDBOX_NS $NS --ignore-not-found --wait --timeout 600s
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
    check-deployed-pg-url
    if not (ready (pg-pod)) { error make {msg: $"($PG_POD) is not ready \(with `deploy --pg cnpg`, run test-failover\)"} }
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

# Each replica serves the repo: `export-git` through each jj-server pod
# (a port-forward on PF_PORTS) must give the tree IDs of the Git backend.
def trees-per-pod [ctx: record, tag: string] {
  let jjs = $ctx.server_bin | path join jj
  let per_pod = live-pods | get metadata.name | zip $PF_PORTS | enumerate | each {|p|
    let url = port-forward $p.item.0 $p.item.1 ($ctx.work | path join $"pf-($tag)-($p.index).log")
    let out = $ctx.work | path join $"export-($tag)-($p.index).git"
    ^$jjs server export-git --server $url --repo-id spike --bare --git-dir $out
    let ex = {one: (^git -C $out rev-parse "spike-one^{tree}" | str trim), hundred: (^git -C $out rev-parse "spike-hundred^{tree}" | str trim)}
    {pod: $p.item.0, trees: (if $ex == $ctx.git_trees { "equal" } else { $ex | to nuon })}
  }
  if ($per_pod | any {|p| $p.trees != "equal" }) { error make {msg: $"\(($tag)\) trees through the pods: ($per_pod | to nuon)"} }
  $per_pod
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
  let per_pod = trees-per-pod $ctx e
  stop-port-forwards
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
  check-deployed-pg-url
  if not (ready (pg-pod)) { error make {msg: $"($PG_POD) is not ready \(with `deploy --pg cnpg`, run test-failover\)"} }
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

# Wait until the file `f` exists.
def wait-file [f: path, timeout: duration, what: string] {
  let t0 = now-secs
  while not ($f | path exists) {
    if (now-secs) - $t0 > ($timeout / 1sec) { error make {msg: $"($what): no ($f | path basename) after ($timeout)"} }
    sleep 50ms
  }
}

# Wait until the log of `pod` has `text`.
def wait-log [pod: string, text: string, timeout: duration] {
  let t0 = now-secs
  loop {
    if (kc -n $NS logs $pod | complete | get stdout | str contains $text) { break }
    if (now-secs) - $t0 > ($timeout / 1sec) { error make {msg: $"($pod): no '($text)' in the log after ($timeout)"} }
    sleep 500ms
  }
}

# A bare test pod made from the pod template of the Deployment jj-server.
# It is not in the Service (label app=jj-server-test), has restartPolicy
# Never, and has no probes and no preStop. `vars`: variables to set; a
# record value is a `valueFrom`.
def test-pod [name: string, vars: record] {
  let t = kc -n $NS get deployment jj-server -o json | from json | get spec.template
  let c = $t.spec.containers | first
  let names = $vars | columns
  let added = $vars | items {|k, v|
    if ($v | describe | str starts-with record) { {name: $k, valueFrom: $v} } else { {name: $k, value: ($v | into string)} }
  }
  let c2 = $c | upsert env (($c.env | where name not-in $names) ++ $added) | reject readinessProbe livenessProbe lifecycle
  {
    apiVersion: v1
    kind: Pod
    metadata: {name: $name, namespace: $NS, labels: {app: $TEST_POD_LABEL}}
    spec: ($t.spec | upsert containers [$c2] | upsert restartPolicy Never)
  } | to json | kc apply -f - | ignore
}

# A test pod that must not start: jj-server opens its PostgreSQL pool at
# start and exits when the TLS check fails. Returns the error line.
def tls-refused [label: string, name: string, vars: record] {
  test-pod $name $vars
  let t0 = now-secs
  mut phase = ""
  loop {
    $phase = (kc -n $NS get pod $name -o jsonpath={.status.phase} | complete | get stdout)
    if $phase in [Failed Succeeded] or (now-secs) - $t0 > 120 { break }
    sleep 500ms
  }
  let secs = secs-since $t0
  let log = kc -n $NS logs $name | complete | get stdout | ansi strip
  kc -n $NS delete pod $name --wait=false | ignore
  let line = $log | lines | where $it =~ "(?i)certificate|unknownissuer|notvalidforname|tls|ssl" | last 1 | get -o 0
  if $phase != Failed or $line == null {
    error make {msg: $"($label): not refused \(phase ($phase)\): ($log | lines | last 5 | str join ' | ')"}
  }
  {check: $label, result: $"pod ($phase) after ($secs) s", error: ($line | str trim | str substring 0..300)}
}

# (h2) PostgreSQL TLS. jj-server connects with sslmode=verify-full and the
# test CA; PostgreSQL refuses TCP without TLS; a jj-server with another CA,
# or with a host name that the certificate does not have, does not start.
def pg-tls-tests [] {
  let q = "select count(*), count(*) filter (where s.ssl), coalesce(min(s.version), '-') from pg_stat_activity a join pg_stat_ssl s using (pid) where a.backend_type = 'client backend' and a.client_addr is not null;"
  let f = $q | psql | str trim | split row "\t"
  let tcp = $f.0 | into int
  let tls = $f.1 | into int
  if $tcp == 0 or $tls != $tcp { error make {msg: $"\(h2\) ($tls) of ($tcp) TCP connections use TLS"} }
  let plain = kc -n $NS exec $PG_POD -c postgres -- psql -X -w "host=127.0.0.1 user=jj dbname=jj sslmode=disable" -c "select 1" | complete
  let plain_line = $plain.stderr | lines | where $it =~ "(?i)no encryption|pg_hba.conf rejects" | get -o 0
  if $plain.exit_code == 0 or $plain_line == null { error make {msg: $"\(h2\) a connection without TLS was not refused: ($plain.stderr)"} }
  # The same URL with the Service IP: verify-full needs the host name.
  let ip = kc -n $NS get service postgres -o jsonpath={.spec.clusterIP}
  {
    apiVersion: v1
    kind: Secret
    metadata: {name: jj-server-pg-test, namespace: $NS}
    type: Opaque
    stringData: {url_ip: (pg-url $"($ip):5432")}
  } | to yaml | kc apply -f - | ignore
  let rows = [
    {check: "(h2) jj-server connections", result: $"($tls) of ($tcp) with TLS", error: $"version ($f.2)"}
    {check: "(h2) psql, sslmode=disable", result: $"refused \(exit ($plain.exit_code)\)", error: ($plain_line | str trim)}
    (tls-refused "(h2) jj-server, wrong CA" jj-server-wrong-ca {POSTGRES_CA_CERT: /etc/jj-server/pg-ca/wrong-ca.crt})
    (tls-refused "(h2) jj-server, Service IP as host" jj-server-wrong-host {POSTGRES_URL: {secretKeyRef: {name: jj-server-pg-test, key: url_ip}}})
  ]
  kc -n $NS delete secret jj-server-pg-test --ignore-not-found | ignore
  print $"\n\(h2\) PostgreSQL TLS \(sslmode=verify-full, POSTGRES_CA_CERT\):\n($rows | to md)"
}

# The PIDs of the PostgreSQL backends of the client with the address `ip`.
def pg-backends [ip: string] {
  $"select pid from pg_stat_activity where backend_type = 'client backend' and client_addr = '($ip)'::inet;" | psql | lines | where $it != "" | each { into int }
}

# Send a signal (STOP, CONT) to PostgreSQL backends. They run as the UID of
# the container, so no capability is needed.
def pg-signal [sig: string, pids: list<int>] {
  kc -n $NS exec $PG_POD -c postgres -- kill $"-($sig)" ...($pids | each { into string }) | ignore
}

# Resume all client backends (after a failure in a pool hold).
def pg-resume-all [] {
  let r = "select pid from pg_stat_activity where backend_type = 'client backend';" | psql | complete
  let pids = $r.stdout | lines | where $it != "" | each { into int }
  # A backend can end between the query and the signal: ignore errors.
  for p in $pids { kc -n $NS exec $PG_POD -c postgres -- kill -CONT ($p | into string) | complete | ignore }
}

# (h1) One hold of the pool of the pool pod (POSTGRES_MAX_CONNS=1):
# 1. stop the one PostgreSQL backend of the pool (SIGSTOP);
# 2. a plug read (no client retry) takes the one pooled connection and
#    hangs on it;
# 3. open the gate: the client command `args` starts (or, with --editor,
#    leaves its editor; it has loaded the repo before);
# 4. resume the backend (SIGCONT) `release` after the gate.
# Each server request of the client command waits for the pool; after 30 s
# jj-server answers ResourceExhausted.
def pool-hold [label: string, ws: path, work: path, ip: string, args: list<string>, release: duration, vars: record = {}, --editor] {
  let gate = $work | path join pool-gate
  let ready = $work | path join pool-ready
  let held = $work | path join pool-held
  rm -f $gate $ready $held
  let read = [log --no-graph -r "@-" -T commit_id]
  # The pool must have its one connection before the stop.
  let warm = layer-read $ws $read
  if $warm.exit != 0 { error make {msg: $"($label): read before the hold failed: ($warm.error)"} }
  let pids = pg-backends $ip
  if ($pids | length) != 1 { error make {msg: $"($label): ($pids | length) PostgreSQL backends of the pool pod, want 1"} }
  let ex0 = pool-exhausted
  let out = [cmd plug ctl] | par-each {|role|
    if $role == cmd {
      if not $editor { wait-file $gate 180sec $label }
      let r = with-env ({POOL_GATE: $gate, POOL_READY: $ready} | merge $vars) { layer-read $ws $args }
      {role: $role, res: $r}
    } else if $role == plug {
      wait-file $held 180sec $label
      let r = with-env {JJ_LAYER_SERVER_RETRY_SECS: "0"} { layer-read $ws $read }
      {role: $role, res: $r}
    } else {
      let res = try {
        if $editor { wait-file $ready 120sec $label }
        pg-signal STOP $pids
        touch $held
        # Time for the plug to take the connection.
        sleep 1500ms
        touch $gate
        let t_gate = now-secs
        sleep $release
        pg-signal CONT $pids
        {released_after_gate_secs: (secs-since $t_gate)}
      } catch {|e|
        pg-signal CONT $pids
        touch $held $gate
        error make {msg: $"($label): ($e.msg)"}
      }
      {role: $role, res: $res}
    }
  }
  let cmd = $out | where role == cmd | get 0.res
  let plug = $out | where role == plug | get 0.res
  let ctl = $out | where role == ctl | get 0.res
  if $plug.secs < 3 { error make {msg: $"($label): the plug read ended after ($plug.secs) s: the hold did not take the pool"} }
  {
    case: $label
    release_s: ($release / 1sec)
    exit: $cmd.exit
    secs: $cmd.secs
    retries: $cmd.retries
    exhausted: ((pool-exhausted) - $ex0)
    retried_calls: ($cmd.retried_calls | str join " ")
    plug_secs: $plug.secs
    error: ($cmd.error | default "" | str substring 0..300)
  }
}

# The ResourceExhausted answers of the pool pod after a pool wait timeout,
# from its log: jj-server logs the cause of each one as a warning. The
# client debug line shows only the top error ("Failed to read operation
# heads"), not the gRPC status.
def pool-exhausted [] {
  kc -n $NS logs $POOL_POD | complete | get stdout | lines | where $it =~ "exhausted waiting for connection" | length
}

# (h1e) Run the editor command `args` in `ws`; while it waits in the editor,
# take an ACCESS EXCLUSIVE lock on op_heads in a psql session for 25 s,
# then open the gate.
def op-heads-lock [ws: path, work: path, args: list<string>, vars: record] {
  let gate = $work | path join pool-gate
  let ready = $work | path join pool-ready
  rm -f $gate $ready
  let label = "(h1e) describe, batched, op_heads locked 25 s"
  let locked = "select count(*) from pg_locks l join pg_class c on c.oid = l.relation where c.relname = 'op_heads' and l.mode = 'AccessExclusiveLock' and l.granted;"
  let out = [cmd locker opener] | par-each {|role|
    if $role == cmd {
      let r = with-env ({POOL_GATE: $gate, POOL_READY: $ready} | merge $vars) { layer-read $ws $args }
      {role: $role, res: $r}
    } else if $role == locker {
      wait-file $ready 120sec $label
      let r = "begin; lock table op_heads in access exclusive mode; select pg_sleep(25); commit;" | psql | complete
      {role: $role, res: $r.exit_code}
    } else {
      let res = try {
        wait-file $ready 120sec $label
        let t0 = now-secs
        while (pg-value $locked | into int) == 0 {
          if (now-secs) - $t0 > 30 { error make {msg: "no lock on op_heads after 30 s"} }
          sleep 100ms
        }
        touch $gate
        {gate_at: (now-secs)}
      } catch {|e| touch $gate; error make {msg: $"($label): ($e.msg)"} }
      {role: $role, res: $res}
    }
  }
  let cmd = $out | where role == cmd | get 0.res
  {
    case: $label
    release_s: 25.0
    exit: $cmd.exit
    secs: $cmd.secs
    retries: $cmd.retries
    exhausted: 0
    retried_calls: ($cmd.retried_calls | str join " ")
    plug_secs: null
    error: ($cmd.error | default "" | str substring 0..300)
  }
}

# The description of the commit `rev`, through the layer client.
def description [ws: path, rev: string] {
  do { cd $ws; ^$env.JJ_LAYER_BIN --ignore-working-copy log --no-graph -r $rev -T description } | str trim
}

# (h1) Pool exhaustion on a test pod with POSTGRES_MAX_CONNS=1, through a
# port-forward (the pod has no readiness probe: /readyz also takes a pooled
# connection, and its 5 s limit would evict the held one).
def pool-tests [ctx: record] {
  let work = $ctx.work
  test-pod $POOL_POD {POSTGRES_MAX_CONNS: "1"}
  kc -n $NS wait --for=condition=Ready $"pod/($POOL_POD)" --timeout 180s | ignore
  wait-log $POOL_POD "listening on" 60sec
  let url = port-forward $POOL_POD $POOL_PORT ($work | path join pf-pool.log)
  new-client $work $ctx.server_bin $url pool $ctx.layer $ctx.own $ctx.view | ignore
  let ws = $work | path join ws-pool
  let ip = kc -n $NS get pod $POOL_POD -o jsonpath={.status.podIP}
  # An editor that waits for the gate, then writes POOL_MSG.
  let editor = $work | path join pool-editor.nu
  [
    "def main [file: path] {"
    "  touch $env.POOL_READY"
    "  let t0 = date now"
    "  while not ($env.POOL_GATE | path exists) {"
    "    if (date now) - $t0 > 3min { error make {msg: 'pool editor: no gate after 3 min'} }"
    "    sleep 50ms"
    "  }"
    "  $\"($env.POOL_MSG)\\n\" | save --force $file"
    "}"
  ] | str join "\n" | save --force $editor
  let ed = [--config $'ui.editor=["($nu.current-exe)", "-n", "($editor)"]']
  for t in [pool-d pool-e] {
    jj $ws new --no-edit spike-hundred -m $t | ignore
    jj $ws bookmark set $t -r ('description(exact:"' + $t + '\n")') | ignore
  }
  let read = [log --no-graph -r "@-" -T commit_id]
  # Print each result at once, so that it stays in the log after a failure.
  let checks = {|r, ok: bool, what: string|
    print $"\(h1\) ($r | to nuon)"
    if not $ok { error make {msg: $"($r.case): ($what): ($r | to nuon)"} }
  }

  # (h1a) A hold shorter than the pool wait: the read waits, no error.
  let a = pool-hold "(h1a) read, release 8 s after the start" $ws $work $ip $read 8sec
  do $checks $a ($a.exit == 0 and $a.exhausted == 0) "want a pass with no ResourceExhausted"
  # (h1b) The pool wait ends (30 s): ResourceExhausted, retried; the
  # release 5 s later is inside the 10 s budget.
  let b = pool-hold "(h1b) read, release 35 s after the start" $ws $work $ip $read 35sec
  do $checks $b ($b.exit == 0 and $b.exhausted > 0) "want a pass after ResourceExhausted retries"
  # (h1c) The release 18 s after the first ResourceExhausted is after the
  # budget: the read fails cleanly; a rerun after the release passes.
  let c = pool-hold "(h1c) read, release 48 s after the start" $ws $work $ip $read 48sec
  do $checks $c ($c.exit != 0 and $c.exhausted > 0 and ($c.error =~ "(?i)resource ?exhausted|operation heads")) "want a failure with ResourceExhausted"
  let c2 = layer-read $ws $read
  if $c2.exit != 0 { error make {msg: $"\(h1c\) rerun after the release failed: ($c2.error)"} }
  # (h1d) Content-addressed writes, one RPC per write: the first write
  # after the editor gets ResourceExhausted and is retried.
  let d = pool-hold "(h1d) describe, one RPC per write, release 35 s" $ws $work $ip ($ed ++ [describe pool-d]) 35sec {POOL_MSG: pool-d-new, JJ_SERVER_BATCH_WRITES: "0"} --editor
  let d_desc = description $ws pool-d
  do $checks $d ($d.exit == 0 and $d.exhausted > 0 and ($d.retried_calls =~ "write_") and $d_desc == "pool-d-new") $"want a pass after retried writes; description '($d_desc)'"
  # (h1e) update_op_heads, which the client does not retry. A pool hold
  # cannot reach it alone: after the editor, `describe` first reads a
  # commit (retried), so it waits out the hold (run 3). So this case holds
  # an ACCESS EXCLUSIVE lock on the table op_heads from a psql session for
  # 25 s. Reads of commits do not touch that table; the batched writes and
  # the op-heads update wait for the lock, and after lock_timeout (10 s)
  # jj-server answers Unavailable. The command must fail cleanly: no
  # operation published; a rerun passes.
  let heads0 = pg-value "select count(*) from op_heads;" | into int
  let e = op-heads-lock $ws $work ($ed ++ [describe pool-e]) {POOL_MSG: pool-e-new}
  let e_desc = description $ws pool-e
  let heads1 = pg-value "select count(*) from op_heads;" | into int
  do $checks $e ($e.exit != 0 and $e_desc == "pool-e" and $heads1 == 1) $"want a clean failure; description '($e_desc)', op heads ($heads0) -> ($heads1)"
  let gate = $work | path join pool-gate
  let e2 = with-env {POOL_GATE: $gate, POOL_READY: ($work | path join pool-ready), POOL_MSG: pool-e-new} { layer-read $ws ($ed ++ [describe pool-e]) }
  let e2_desc = description $ws pool-e
  let heads2 = pg-value "select count(*) from op_heads;" | into int
  if $e2.exit != 0 or $e2_desc != "pool-e-new" or $heads2 != 1 {
    error make {msg: $"\(h1e\) rerun: exit ($e2.exit), description '($e2_desc)', op heads ($heads2): ($e2.error)"}
  }
  stop-port-forwards
  kc -n $NS delete pod $POOL_POD --wait=false | ignore
  print $"\n\(h1\) pool hold on ($POOL_POD) \(POSTGRES_MAX_CONNS=1\); the release time counts from the start of the client command:"
  print ([$a $b $c $d $e] | to md)
  print $"    \(h1c\) rerun after the release: exit 0, ($c2.secs) s. \(h1e\) after the failure: description unchanged, ($heads1) op head; rerun: exit 0, ($e2.secs) s, description changed, ($heads2) op head"
}

# The client commands of `during` that started in [from, to).
def window-summary [rows: list, from: float, to: float] {
  let rows = $rows | where start >= $from and start < $to
  let reads = $rows | where cmd != write
  let writes = $rows | where cmd == write
  {
    reads: ($reads | length)
    failed_reads: ($reads | where exit != 0 | length)
    writes: ($writes | length)
    writes_failed_first_run: ($writes | where exit != 0 | length)
    max_write_reruns: ($writes | get reruns | append 0 | math max)
    longest_cmd_secs: ($rows | get total_secs | append 0 | math max)
  }
}

# The storage warnings and errors in the logs of the live jj-server pods,
# with the time of each line (kubelet timestamp on the node clock, minus
# `offset`: host seconds since the epoch). jj-server logs the cause of each
# storage answer (server/src/store/error.rs). A create timeout counts as
# `create` only, not also as `unavailable`.
def server-log-events [--offset: float = 0.0] {
  let kinds = [
    [kind pattern];
    [create "timed out \\(Create\\)"]
    [unavailable "Storage backend unavailable"]
    [exhausted "Storage backend resource exhausted"]
    [deadline "Storage operation exceeded deadline"]
    [internal "Storage backend error"]
  ]
  live-pods | get metadata.name | each {|p|
    kc -n $NS logs $p --timestamps | complete | get stdout | ansi strip | lines | each {|l|
      let k = $kinds | where {|k| $l =~ $k.pattern } | get -o 0.kind
      if $k != null {
        let ts = $l | split row " " | first
        {pod: $p, kind: $k, at: (($ts | into datetime | into int) / 1e9 - $offset), line: ($l | str substring 0..300)}
      }
    } | compact
  } | flatten
}

# Counts of server-log-events in [from, to), by kind.
def log-counts [events: list, from: float, to: float] {
  let w = $events | where at >= $from and at < $to
  {
    log_create_timeouts: ($w | where kind == create | length)
    log_unavailable: ($w | where kind == unavailable | length)
    log_exhausted: ($w | where kind == exhausted | length)
    log_deadline: ($w | where kind == deadline | length)
    log_internal: ($w | where kind == internal | length)
  }
}

# One PostgreSQL outage of the drill. `delete`: graceful delete of the pod;
# the StatefulSet makes a new pod on the same volume. `kill`: SIGKILL of
# the container through the container runtime of the kind node; the kubelet
# restarts it in the same pod, and PostgreSQL runs crash recovery.
# Then poll: PostgreSQL ready, both jj-server replicas ready, and a probe
# read with no client retry that passes after a failed one.
def pg-outage [how: string, ws: path] {
  let p0 = pg-pod
  let rc0 = $p0.status.containerStatuses | where name == postgres | get 0.restartCount
  let read = [log --no-graph -r "@-" -T commit_id]
  let t0 = now-secs
  if $how == delete {
    kc -n $NS delete pod $PG_POD --wait=false | ignore
  } else {
    let cid = $p0.status.containerStatuses | where name == postgres | get 0.containerID | str replace --regex '^[a-z]+://' ''
    ^docker exec $KIND_NODE crictl stop --timeout 0 $cid | ignore
  }
  mut pg_up: any = null
  mut srv_down = false
  mut srv_up: any = null
  mut probe_fail: any = null
  mut probe_ok: any = null
  mut probes = 0
  mut failed = 0
  loop {
    let now = now-secs
    let p = pg-pod
    let rc = if $p == null { -1 } else { $p.status.containerStatuses? | default [] | where name == postgres | get -o 0.restartCount | default 0 }
    let new = $p != null and (if $how == delete { $p.metadata.uid != $p0.metadata.uid } else { $rc > $rc0 })
    if $pg_up == null and $new and (ready $p) { $pg_up = $now }
    let srv = deploy-ready
    if not $srv { $srv_down = true; $srv_up = null }
    if $pg_up != null and $srv_up == null and $srv { $srv_up = $now }
    if $probe_ok == null {
      let r = with-env {JJ_LAYER_SERVER_RETRY_SECS: "0"} { layer-read $ws $read }
      $probes += 1
      if $r.exit != 0 {
        $failed += 1
        if $probe_fail == null { $probe_fail = $r.start }
      } else if $probe_fail != null {
        $probe_ok = $r.start + $r.secs
      }
    }
    let done = $pg_up != null and $srv_up != null and ($probe_ok != null or ($probe_fail == null and $now - $pg_up > 3))
    if $done { break }
    if $now - $t0 > 300 { error make {msg: $"\(h3\) ($how): no recovery after 300 s"} }
    sleep 200ms
  }
  let rel = {|t| if $t == null { null } else { $t - $t0 | math round --precision 2 } }
  {
    at: $t0
    how: $how
    pg_ready_secs: (do $rel $pg_up)
    servers_ready_secs: (do $rel $srv_up)
    servers_left_service: $srv_down
    first_failed_probe_secs: (do $rel $probe_fail)
    recovery_secs: (do $rel (if $probe_ok != null { $probe_ok } else { $t0 }))
    probes: $probes
    failed_probes: $failed
  }
}

# (h3) Failover drill on one PostgreSQL instance: `n` graceful pod deletes,
# then `n` container kills, while one client reads and writes through the
# Service. Writes run again for up to 60 s. Recovery: from the outage to
# the end of the first passing probe read (no client retry) after a failed
# one.
def failover-drill [ctx: record, n: int] {
  let ws = $ctx.ws
  let res = during $ws $ctx.work h3 --reruns 60 {||
    [delete kill] | each {|how|
      1..$n | each {|i|
        let r = pg-outage $how $ws | insert n $i
        # Let the client run on a healthy database before the next outage.
        sleep 3sec
        $r
      }
    } | flatten
  }
  let s = check-loop "(h3) failover drill" $res $ws h3 --allow-failed-reads
  let outs = $res.action
  let ends = $outs | get at | skip 1 | append 1e12
  let logs = server-log-events
  let per = $outs | zip $ends | each {|p|
    let o = $p.0
    $o | reject at | merge (window-summary $res.rows $o.at $p.1) | merge (log-counts $logs $o.at $p.1)
  }
  print $"\nURL parameters: '(pg-params)'"
  print $"\n\(h3\) failover drill, ($n) graceful deletes and ($n) kills of PostgreSQL, one client reads and writes through the Service: ($s)"
  print ($per | to md)
}

# Tests of the PostgreSQL side on a fresh postgres deploy (docs/s3.md §9,
# "Production tests"): the shared auth checks and (a) from the host, then
# (h2) PostgreSQL TLS, (h1) pool exhaustion on a test pod with
# POSTGRES_MAX_CONNS=1, (h3) a failover drill. About 10 minutes.
def "main test-pg" [
  --server-bin: path # Directory with the jj-server CLI `jj` (host build)
  --client-bin: path # Directory with jj-layer-server. Default: <crate target>/release
  --bin: path # Directory with layer. Default: <cargo target>/release
  --work: path # Work directory; must not exist. Default: .work.noindex/jj-server-env
  --files: int = 2000 # Own files in the generated repo
  --layers: int = 10 # Layers in the generated repo
  --seed: int = 2
  --outages: int = 3 # (h3): graceful deletes, and the same number of kills
  --skip: list<string> = [] # Skip some of h1, h2, h3
  --keep # Keep the work directory
] {
  need-cluster
  if (deployed-mode) != postgres { error make {msg: "test-pg needs jj-server in postgres mode: run `mise run jj-server-deploy`"} }
  if not (deploy-ready) { error make {msg: "deployment jj-server is not ready"} }
  check-deployed-pg-url
  if not (ready (pg-pod)) { error make {msg: $"($PG_POD) is not ready \(with `deploy --pg cnpg`, run test-failover\)"} }
  let h = host-env $server_bin $client_bin $bin $work false
  let cleanup = {||
    stop-port-forwards
    pg-resume-all
    kc -n $NS delete pod -l $"app=($TEST_POD_LABEL)" --ignore-not-found --wait=false | complete | ignore
    kc -n $NS delete secret jj-server-pg-test --ignore-not-found | complete | ignore
    if not $keep and ($h.work | path join $MARKER | path exists) { rm -r $h.work }
  }
  try {
    let ctx = prepare $h.work $h.root $h.server_bin $files $layers $seed $h.s3r
    if h2 not-in $skip { pg-tls-tests }
    if h1 not-in $skip { pool-tests $ctx }
    if h3 not-in $skip { failover-drill $ctx $outages }
  } catch {|e|
    print --stderr $e.rendered
    do $cleanup
    error make {msg: $e.msg}
  }
  do $cleanup
}

# Replicated failover (`deploy --pg cnpg`, docs/s3.md §9, "Replicated
# failover", "Three instances"). The canary: a psql loop in a pod that
# inserts one row per new connection through pg-rw and logs each
# acknowledged ID.
const CANARY_POD = "pg-canary"
const HEALTHY = "Cluster in healthy state"
const EVENTS = [kill partition switchover node standby standbys]

# The CNPG instance pods of the Cluster `cluster` (default: pg).
def cnpg-pods [cluster: string = $CNPG_CLUSTER] {
  kc -n $NS get pods -l $"cnpg.io/cluster=($cluster),cnpg.io/instanceName" -o json | from json | get items
}

# The instances that are not `primary`, sorted by name.
def cnpg-standbys [primary: string] {
  cnpg-pods | get metadata.name | where $it != $primary | sort
}

# The number of instances in the Cluster spec.
def cnpg-instances [] { (cnpg-cluster).spec.instances }

# The kind node (Docker container) of a pod.
def node-of [pod: string] {
  kc -n $NS get pod $pod -o jsonpath={.spec.nodeName} | str trim
}

# One snapshot in one kubectl call: the Cluster, the pods, the Deployment
# jj-server, the ready addresses of the Service pg-rw, and the nodes.
def cnpg-snap [] {
  let items = kc -n $NS get pods,endpointslices,deployments,clusters.postgresql.cnpg.io,nodes -o json | from json | get items
  let c = $items | where kind == Cluster and metadata.name == $CNPG_CLUSTER | get 0
  let rw = $items | where kind == EndpointSlice and ($it.metadata.labels."kubernetes.io/service-name"? == $"($CNPG_CLUSTER)-rw")
  {
    current: $c.status.currentPrimary?
    target: $c.status.targetPrimary?
    phase: $c.status.phase?
    timeline: $c.status.timelineID?
    rw_ips: ($rw | each {|e| $e.endpoints? | default [] | where {|x| $x.conditions?.ready? | default false } | get addresses | flatten } | flatten)
    pods: ($items | where kind == Pod)
    nodes: ($items | where kind == Node)
    items: $items
  }
}

# The jj-server replicas serve: with `lost` null, deploy-ready; else every
# live jj-server pod that is not on the node `lost` is ready (the pod on a
# lost node stays until its eviction, 300 s).
def serving-ready [items: list, lost: any] {
  if $lost == null { return (deploy-ready-of $items) }
  let pods = $items | where kind == Pod and ($it.metadata.labels.app? == jj-server) and ($it.metadata.deletionTimestamp? == null) and ($it.spec.nodeName? != $lost)
  ($pods | is-not-empty) and ($pods | all {|p| ready $p })
}

# The standbys on the primary: name:sync_state/state, one per line.
def repl-state [] {
  "select application_name || ':' || sync_state || '/' || state from pg_stat_replication order by 1;" | psql | lines | where $it != ""
}

# Wait until every standby streams as a synchronous standby (quorum or
# sync). Only then can a commit wait for a standby's disk, and only then
# does the quorum check of a failover see all standbys.
def wait-sync [--timeout: duration = 300sec] {
  let want = (cnpg-instances) - 1
  let t0 = now-secs
  loop {
    let st = try { repl-state } catch { [] }
    if ($st | where $it =~ "(sync|quorum)/streaming" | length) >= $want { return ($st | str join ",") }
    if (now-secs) - $t0 > ($timeout / 1sec) { error make {msg: $"($want) synchronous standbys not streaming after ($timeout): ($st | str join ',')"} }
    sleep 1sec
  }
}

# Wait until the cluster is healthy: all instances ready, the primary is
# the target, every standby is a synchronous standby. Seconds since `t0`.
def cnpg-wait-healthy [t0: float, --timeout: duration = 600sec] {
  let want = cnpg-instances
  loop {
    let s = (cnpg-cluster).status
    if $s.phase? == $HEALTHY and ($s.readyInstances? | default 0) == $want and $s.currentPrimary? == $s.targetPrimary? { break }
    if (now-secs) - $t0 > ($timeout / 1sec) { error make {msg: $"cluster ($CNPG_CLUSTER) not healthy after ($timeout): ($s.phase?), ($s.readyInstances?) of ($want) ready"} }
    sleep 1sec
  }
  let st = wait-sync
  {healthy_secs: (secs-since $t0), sync_after: $st}
}

# The network namespace of a pod, from its sandbox on its kind node.
def pod-netns [pod: string] {
  let node = node-of $pod
  let id = ^docker exec $node crictl pods --namespace $NS --name $"^($pod)$" --state ready -q | lines | where $it != "" | first
  let ns = ^docker exec $node crictl inspectp $id | from json | get info.runtimeSpec.linux.namespaces | where type == network | get 0.path
  {pod: $pod, node: $node, netns: $ns}
}

# Drop (on) or allow again (off) all traffic of a pod except loopback:
# iptables in its network namespace on its node. The rules stay while the
# sandbox lives, also across container restarts. Peers get no RST.
def partition [p: record, on: bool] {
  let op = if $on { "-I" } else { "-D" }
  ^docker exec $p.node nsenter $"--net=($p.netns)" iptables $op INPUT "!" -i lo -j DROP
  ^docker exec $p.node nsenter $"--net=($p.netns)" iptables $op OUTPUT "!" -o lo -j DROP
}

# The partitions and the stopped node of a drill event, so that a cleanup
# after a failure can undo them.
def partition-file [] { s3-state | path join jj-server-partition.nuon }
def node-file [] { s3-state | path join jj-server-node-down.nuon }

# Remove the partitions that partition-file records, if any.
def heal [] {
  let f = partition-file
  if ($f | path exists) {
    for p in (open $f) {
      try { partition $p false } catch {|e| print --stderr $"heal ($p.pod): ($e.msg)" }
    }
    rm $f
  }
}

# Start the node that node-file records, if any, and wait until it is
# Ready. Seconds from the start, or null.
def node-back [] {
  let f = node-file
  if not ($f | path exists) { return null }
  let n = open $f
  let t0 = now-secs
  ^docker start $n.node | ignore
  rm $f
  loop {
    let r = kc get node $n.node -o json | complete
    if $r.exit_code == 0 and ($r.stdout | from json | get status.conditions | any {|c| $c.type == Ready and $c.status == "True" }) { break }
    if (now-secs) - $t0 > 300 { error make {msg: $"node ($n.node) not Ready 300 s after docker start"} }
    sleep 1sec
  }
  secs-since $t0
}

# A planned switchover to `target`. The same status change as
# `kubectl cnpg promote` of CNPG_VERSION (internal/cmd/plugin/promote):
# targetPrimary, its timestamp and the phase, with the resourceVersion as
# an optimistic lock.
def cnpg-switchover [target: string] {
  let c = cnpg-cluster
  if $c.status.phase? != $HEALTHY { error make {msg: $"switchover: cluster phase ($c.status.phase?)"} }
  let ts = date now | date to-timezone UTC | format date "%Y-%m-%dT%H:%M:%S%.6fZ"
  let p = {
    metadata: {resourceVersion: $c.metadata.resourceVersion}
    status: {targetPrimary: $target, targetPrimaryTimestamp: $ts, phase: "Switchover in progress", phaseReason: $"Switching over to ($target)"}
  }
  kc -n $NS patch $"clusters.postgresql.cnpg.io/($CNPG_CLUSTER)" --subresource=status --type=merge -p ($p | to json --raw) | ignore
}

def loadavg [] {
  ^sysctl -n vm.loadavg | str replace --all --regex '[{}]' '' | str trim | split row " " | first | into float
}

# On a shared machine: wait until the 1-minute load is under `max` (env
# DRILL_MAX_LOAD, default 12), polled each 60 s, so that the timings of an
# event do not measure the load of other work.
def wait-load [] {
  let max = $env.DRILL_MAX_LOAD? | default "12" | into float
  mut l = loadavg
  while $l >= $max {
    print $"load ($l) >= ($max): wait 60 s"
    sleep 60sec
    $l = loadavg
  }
}

# Seconds that the kind node clock is ahead of the host clock. Pod and
# kubelet timestamps come from the node clock (all nodes share the clock
# of the Docker VM).
def vm-clock-offset [] {
  let a = now-secs
  let vm = ^docker exec $KIND_NODE date +%s.%N | str trim | into float
  let b = now-secs
  $vm - ($a + $b) / 2 | math round --precision 3
}

# A probe lane of one event: a read and a write (bookmark set) with no
# client retry, through one jj-server pod (workspace `ws`), until the file
# `done` exists. For the watcher: <name>-ok has the start of the last
# passing pair, <name>-failed the end of the last failed one.
def probe-lane [name: string, ws: path, dir: path, tag: string] {
  mut rows = []
  mut k = 0
  let t0 = now-secs
  while not ($dir | path join done | path exists) and (now-secs) - $t0 < 600 {
    let bm = $"probe-($tag)-($name)-($k)"
    let r = with-env {JJ_LAYER_SERVER_RETRY_SECS: "0"} { layer-read $ws [log --no-graph -r "@-" -T commit_id] }
    let w = with-env {JJ_LAYER_SERVER_RETRY_SECS: "0"} { layer-read $ws [bookmark set $bm -r "@-"] }
    let end = $w.start + $w.secs
    $rows = $rows | append {lane: $name, start: $r.start, end: $end, wstart: $w.start, read_secs: $r.secs, write_secs: $w.secs, read_exit: $r.exit, write_exit: $w.exit, bookmark: $bm, error: ($r.error | default $w.error)}
    if $r.exit == 0 and $w.exit == 0 {
      $"($r.start)" | save --force ($dir | path join $"($name)-ok")
    } else {
      $"($end)" | save --force ($dir | path join $"($name)-failed")
    }
    $k += 1
    sleep 100ms
  }
  $rows
}

# A lane has a passing pair that started after `since` and after its last
# failure.
def lane-settled [dir: path, name: string, since: float] {
  try {
    let okf = $dir | path join $"($name)-ok"
    if not ($okf | path exists) { return false }
    let ok = open --raw $okf | into float
    let failf = $dir | path join $"($name)-failed"
    let failed = if ($failf | path exists) { open --raw $failf | into float } else { 0.0 }
    $ok > $since and $ok > $failed
  } catch { false }
}

# The recovery of one lane: the end of the first passing pair after its
# last failed pair, from `t0`; 0 if no pair failed.
def lane-recovery [rows: list, t0: float] {
  let fails = $rows | where read_exit != 0 or write_exit != 0
  let longest = $rows | each {|r| [$r.read_secs $r.write_secs] } | flatten | append 0 | math max
  if ($fails | is-empty) { return {recovery_secs: 0, failed_pairs: 0, pairs: ($rows | length), longest_probe_secs: $longest, errors: []} }
  let last_fail = $fails | last | get end
  let ok = $rows | where read_exit == 0 and write_exit == 0 and start >= $last_fail | get -o 0
  {
    recovery_secs: (if $ok != null { $ok.end - $t0 | math round --precision 2 })
    failed_pairs: ($fails | length)
    pairs: ($rows | length)
    longest_probe_secs: $longest
    errors: ($fails | get error | compact | each {|e| $e | str substring 0..160 } | uniq)
  }
}

# Poll until the new primary is ready, pg-rw routes to it, the jj-server
# replicas serve (see serving-ready), and each probe lane has settled.
# With `lost`: also the time until that node is not Ready. Seconds since
# `t0`.
def watch-failover [dir: path, old: string, t0: float, lanes: list<string>, --lost: string] {
  mut np: any = null
  mut rw: any = null
  mut left = false
  mut up: any = null
  mut node_down: any = null
  mut polls = 0
  loop {
    let s = cnpg-snap
    let now = now-secs
    $polls += 1
    let cur = $s.current
    let pod = $s.pods | where metadata.name == $cur | get -o 0
    if $np == null and $cur != null and $cur != $old and $s.target == $cur and (ready $pod) { $np = $now }
    if $np != null and $rw == null and $pod != null and $s.rw_ips == [$pod.status.podIP?] { $rw = $now }
    if not (serving-ready $s.items $lost) { $left = true; $up = null } else if $up == null and $rw != null { $up = $now }
    if $lost != null and $node_down == null {
      let n = $s.nodes | where metadata.name == $lost | get -o 0
      if $n != null and not ($n.status.conditions | any {|c| $c.type == Ready and $c.status == "True" }) { $node_down = $now }
    }
    let since = $rw
    let settled = $since != null and ($lanes | all {|l| lane-settled $dir $l $since })
    if $np != null and $rw != null and $up != null and $settled { break }
    if $now - $t0 > 420 { error make {msg: $"failover watch: no recovery after 420 s: ($s | reject pods nodes items | to nuon)"} }
    sleep 250ms
  }
  let rel = {|t| if $t == null { null } else { $t - $t0 | math round --precision 2 } }
  {
    new_primary_secs: (do $rel $np)
    rw_switched_secs: (do $rel $rw)
    servers_left_service: $left
    servers_ready_secs: (if $left { do $rel $up })
    node_not_ready_secs: (do $rel $node_down)
    polls: $polls
  }
}

# Count of the PostgreSQL log lines of the instance `pod` that report a
# cancelled wait for synchronous replication (the commit is then local
# only).
def syncrep-cancels [pod: string] {
  kc -n $NS logs $pod -c postgres | complete | get stdout | lines | where $it =~ "canceling wait for synchronous replication" | length
}

# A hold event: the standbys `victims` are cut off for `hold` seconds; the
# primary must stay. Then the partitions go and the probe lanes must pass
# again.
def watch-hold [dir: path, primary: string, t0: float, hold: int, lanes: list<string>] {
  mut changed = false
  while (now-secs) - $t0 < $hold {
    let s = cnpg-snap
    if $s.current != $primary { $changed = true }
    sleep 1sec
  }
  let healed = now-secs
  heal
  loop {
    if ($lanes | all {|l| lane-settled $dir $l $healed }) { break }
    if (now-secs) - $healed > 300 { error make {msg: "hold: the probe lanes did not pass 300 s after the partitions went"} }
    sleep 250ms
  }
  {healed_at: $healed, primary_changed: $changed}
}

# One event while the client loop runs. Before it, every standby is a
# synchronous standby. Failover events (a new primary must come):
# - kill: forced delete of the primary pod;
# - partition: all traffic of the primary dropped until pg-rw routes to the
#   new primary and the probes passed;
# - switchover: planned, to the first standby;
# - node: `docker kill` of the kind node of the primary (a worker), started
#   again after the recovery.
# Hold events (the primary must stay): standby / standbys: one / both
# standbys cut off for `hold` seconds.
# After each event the cluster is healthy again.
def cnpg-event [how: string, n: int, lanes: list<record>, work: path, hold: int] {
  let s0 = cnpg-snap
  let old = $s0.current
  let standbys = cnpg-standbys $old
  let sync_before = wait-sync
  let dir = $work | path join $"ev-($n)-($how)"
  mkdir $dir
  let victim_node = if $how == node { node-of $old }
  if $how == node and ($s0.nodes | where metadata.name == $victim_node | get 0.metadata.labels | columns | any {|l| $l == "node-role.kubernetes.io/control-plane" }) {
    error make {msg: $"node: the primary ($old) runs on the control plane ($victim_node); use `s3-env.nu up --workers 3`"}
  }
  # A lane through a jj-server pod on the lost node cannot recover before
  # the node is back: leave it out of that event.
  let all_lanes = $lanes
  let lanes = if $how == node { $lanes | where {|l| (node-of $l.pod) != $victim_node } } else { $lanes }
  if ($lanes | is-empty) { error make {msg: $"($how): no probe lane left"} }
  let victims = match $how {
    "partition" => [$old]
    "standby" => [($standbys | first)]
    "standbys" => $standbys
    _ => []
  }
  let cuts = $victims | each {|p| pod-netns $p }
  wait-load
  let cancels0 = if $how in [standby standbys] { syncrep-cancels $old } else { 0 }
  let load = loadavg
  let t0 = now-secs
  match $how {
    "kill" => { kc -n $NS delete pod $old --grace-period=0 --force --wait=false | complete | ignore }
    "switchover" => { cnpg-switchover ($standbys | first) }
    "node" => {
      {node: $victim_node} | to nuon | save --force (node-file)
      ^docker kill $victim_node | ignore
    }
    _ => {
      $cuts | to nuon | save --force (partition-file)
      for p in $cuts { partition $p true }
    }
  }
  let names = $lanes | get name
  let failover = $how not-in [standby standbys]
  let out = try {
    [watch] ++ $names | par-each {|role|
      if $role == watch {
        let w = try {
          if $failover {
            if $how == node { watch-failover $dir $old $t0 $names --lost $victim_node } else { watch-failover $dir $old $t0 $names }
          } else {
            watch-hold $dir $old $t0 $hold $names
          }
        } catch {|e| touch ($dir | path join done); error make {msg: $e.msg} }
        touch ($dir | path join done)
        {role: $role, res: $w}
      } else {
        let l = $lanes | where name == $role | first
        {role: $role, res: (probe-lane $role $l.ws $dir $"($n)-($how)")}
      }
    }
  } catch {|e|
    heal
    try { node-back | ignore } catch {|e2| print --stderr $"node-back: ($e2.msg)" }
    error make {msg: $e.msg}
  }
  let healed = if $how == partition { let t = now-secs; heal; $t - $t0 | math round --precision 2 }
  let node_back = if $how == node { let t = now-secs; let b = node-back; {at: ($t - $t0 | math round --precision 2), ready_secs: $b} }
  let h = cnpg-wait-healthy $t0
  wait-deploy | ignore
  # The pods on the lost node run in new sandboxes: their port-forwards
  # broke. Start them again on the same ports.
  if $how == node {
    for l in ($all_lanes | where name not-in ($lanes | get name)) {
      pf-stop $l.port
      port-forward $l.pod $l.port ($work | path join $"pf-($l.name)-($n).log") | ignore
    }
  }
  let s1 = cnpg-snap
  let w = $out | where role == watch | get 0.res
  if $failover {
    if $s1.current == $old { error make {msg: $"($how): ($old) is still the primary"} }
    if ($s1.timeline | default 0) <= ($s0.timeline | default 0) { error make {msg: $"($how): timeline ($s0.timeline) -> ($s1.timeline): no promotion"} }
  } else {
    if $w.primary_changed or $s1.current != $old { error make {msg: $"($how): the primary changed \(($old) -> ($s1.current)\) while only standbys were cut off"} }
  }
  let probes = $out | where role != watch | get res | flatten
  let base = if $failover { $t0 } else { $w.healed_at }
  let per = $names | each {|l| lane-recovery ($probes | where lane == $l) $base }
  let hold_rows = if $failover { [] } else { $probes | where wstart >= $t0 and wstart < $w.healed_at }
  # A write that failed in the hold can still be committed on the primary
  # (a cancelled wait for synchronous replication).
  let failed_names = $hold_rows | where write_exit != 0 | get bookmark
  let have = if ($failed_names | is-empty) { [] } else { bookmarks ($lanes | first | get ws) probe }
  let r = {
    at: $t0
    event: $"($n)-($how)"
    load_1m: $load
    primary: $"($old) -> ($s1.current)"
    timeline: $"($s0.timeline) -> ($s1.timeline)"
    cut_off: (if $how == node { $victim_node } else if ($victims | is-not-empty) { $victims | str join "," } else { "-" })
    sync_before: $sync_before
    new_primary_secs: ($w.new_primary_secs? | default null)
    rw_switched_secs: ($w.rw_switched_secs? | default null)
    node_not_ready_secs: ($w.node_not_ready_secs? | default null)
    servers_left_service: ($w.servers_left_service? | default false)
    servers_ready_secs: ($w.servers_ready_secs? | default null)
    recovery_secs: ($per | get recovery_secs | each {|x| $x | default 9999 } | math max)
    failed_probe_pairs: ($per | get failed_pairs | math sum)
    probe_pairs: ($per | get pairs | math sum)
    longest_probe_secs: ($per | get longest_probe_secs | math max)
    probe_errors: ($per | get errors | flatten | uniq)
    hold_writes: ($hold_rows | length)
    hold_writes_passed: ($hold_rows | where write_exit == 0 | length)
    hold_writes_failed_but_committed: ($failed_names | where $it in $have | length)
    hold_longest_write_secs: ($hold_rows | get write_secs | append 0 | math max)
    syncrep_cancels: (if $failover { null } else { (syncrep-cancels $old) - $cancels0 })
    healed_secs: $healed
    node_back: $node_back
    healthy_secs: $h.healthy_secs
    probes: $probes
  }
  print $"event: ($r | reject probes | to nuon)"
  $r
}

# The libpq URL of the canary, with the password. Never printed.
def canary-url [] {
  let url = $"postgresql://jj:(pg-password)@($CNPG_URL_HOST)/jj?sslmode=verify-full&sslrootcert=/etc/canary/ca.crt&connect_timeout=2&application_name=canary&($PG_READ_WRITE)"
  check-pg-url $url "canary URL"
  $url
}

# Start the canary: a table, a Secret with a libpq URL (verify-full with the
# CNPG CA, connect_timeout 2 s, target_session_attrs=read-write) and a pod
# with a psql loop. Each insert opens a new connection through pg-rw; the
# log has one line per try: `ack <id> <start> <end>` or `fail - <start>
# <end>` (node clock).
def canary-start [] {
  "create table if not exists drill_canary (id bigserial primary key, at timestamptz not null default now()); alter table drill_canary owner to jj;" | psql | ignore
  {
    apiVersion: v1
    kind: Secret
    metadata: {name: jj-server-pg-canary, namespace: $NS}
    type: Opaque
    stringData: {url: (canary-url)}
  } | to yaml | kc apply -f - | ignore
  let loop = r#'while true; do t=$(date +%s.%N); if id=$(psql "$CANARY_URL" -XAtq -c "insert into drill_canary default values returning id" 2>/dev/null); then echo "ack $id $t $(date +%s.%N)"; else echo "fail - $t $(date +%s.%N)"; fi; sleep 0.1; done'#
  {
    apiVersion: v1
    kind: Pod
    metadata: {name: $CANARY_POD, namespace: $NS, labels: {app: $TEST_POD_LABEL}}
    spec: {
      restartPolicy: Never
      # On the control plane: a node loss must not stop the canary.
      nodeSelector: {"node-role.kubernetes.io/control-plane": ""}
      tolerations: [{key: "node-role.kubernetes.io/control-plane", operator: Exists, effect: NoSchedule}]
      securityContext: {runAsNonRoot: true, runAsUser: 26, runAsGroup: 26, seccompProfile: {type: RuntimeDefault}}
      containers: [{
        name: canary
        image: (cnpg-cluster).spec.imageName
        command: [bash -c $loop]
        env: [{name: CANARY_URL, valueFrom: {secretKeyRef: {name: jj-server-pg-canary, key: url}}}]
        securityContext: {readOnlyRootFilesystem: true, allowPrivilegeEscalation: false, capabilities: {drop: [ALL]}}
        volumeMounts: [{name: ca, mountPath: /etc/canary, readOnly: true}]
      }]
      volumes: [{name: ca, configMap: {name: jj-server-pg-ca}}]
    }
  } | to json | kc apply -f - | ignore
  wait-log $CANARY_POD "ack " 180sec
}

# The canary lines with host times.
def canary-events [offset: float] {
  kc -n $NS logs $CANARY_POD | lines | parse "{kind} {id} {start} {end}" | each {|r|
    {kind: $r.kind, id: $r.id, start: (($r.start | into float) - $offset), end: (($r.end | into float) - $offset)}
  }
}

# Canary tries that started and ended in [from, to): failures, the end of
# the first ack after the last failure, from `from`, and the longest try.
# (A try that ends after `to` can be a failure of the next event.)
def canary-window [events: list, from: float, to: float] {
  let w = $events | where start >= $from and end < $to
  let fails = $w | where kind == fail
  let back = if ($fails | is-empty) { 0 } else {
    let last = $fails | last | get end
    let ack = $w | where kind == ack and start >= $last | get -o 0
    if $ack == null { null } else { $ack.end - $from | math round --precision 2 }
  }
  let longest = $w | each {|r| $r.end - $r.start } | append 0 | math max | math round --precision 2
  {canary_tries: ($w | length), canary_failed: ($fails | length), canary_back_secs: $back, canary_longest_try_secs: $longest}
}

# Acknowledged canary IDs that are missing on the instance `pod`.
def canary-missing [events: list, pod: string] {
  let ids = $events | where kind == ack | get id
  if ($ids | is-empty) { return [] }
  $"select a.id from unnest\('{($ids | str join ',')}'::bigint[]\) a\(id\) where not exists \(select 1 from drill_canary d where d.id = a.id\);" | psql --pod $pod | lines | where $it != ""
}

# Wait until every standby has replayed the WAL of the primary, then
# compare the row digests of the jj-server tables on all instances (the
# canary table goes on changing).
def replica-check [] {
  let primary = (cnpg-cluster).status.currentPrimary
  let lsn = "select pg_current_wal_lsn();" | psql --pod $primary | str trim
  let a = pg-digest --pod $primary | where table != drill_canary
  let standbys = cnpg-standbys $primary
  for r in $standbys {
    let t0 = now-secs
    while ($"select pg_last_wal_replay_lsn\(\) >= '($lsn)'::pg_lsn;" | psql --pod $r | str trim) != "t" {
      if (now-secs) - $t0 > 120 { error make {msg: $"($r) did not replay ($lsn) in 120 s"} }
      sleep 500ms
    }
    let b = pg-digest --pod $r | where table != drill_canary
    if $a != $b { error make {msg: $"digests differ: ($primary) ($a | to nuon), ($r) ($b | to nuon)"} }
  }
  {primary: $primary, standbys: $standbys, tables: ($a | length), rows: ($a | get rows | math sum)}
}

# TLS of the CNPG backend: each TCP connection of jj-server to the primary
# uses TLS, and a connection without TLS is refused.
def cnpg-tls-check [] {
  let q = "select count(*), count(*) filter (where s.ssl), coalesce(min(s.version), '-') from pg_stat_activity a join pg_stat_ssl s using (pid) where a.backend_type = 'client backend' and a.client_addr is not null and a.usename = 'jj';"
  let f = $q | psql | str trim | split row "\t"
  if ($f.0 | into int) == 0 or $f.1 != $f.0 { error make {msg: $"TLS: ($f.1) of ($f.0) jj-server connections use TLS"} }
  let primary = (cnpg-cluster).status.currentPrimary
  let plain = kc -n $NS exec $primary -c postgres -- psql -X -w "host=127.0.0.1 user=jj dbname=jj sslmode=disable" -c "select 1" | complete
  let line = $plain.stderr | lines | where $it =~ "(?i)no encryption|pg_hba.conf rejects" | get -o 0
  if $plain.exit_code == 0 or $line == null { error make {msg: $"TLS: a connection without TLS was not refused: ($plain.stderr)"} }
  print $"\nTLS \(CNPG CA, sslmode=verify-full, host ($CNPG_URL_HOST)\): ($f.1) of ($f.0) jj-server connections with TLS \(($f.2)\); sslmode=disable refused: ($line | str trim)"
}

# One drill run: each event of `events` while the client loop reads and
# writes (writes run again for up to 60 times). Then: every write that
# passed has its bookmark, all standbys have the same rows, one op head,
# and no acknowledged canary insert is missing on any instance.
def failover-round [ctx: record, i: int, events: list<string>, lanes: list<record>, retry_secs: int, offset: float, hold: int] {
  let tag = $"r($i)"
  let wall0 = date now
  let res = with-env {JJ_LAYER_SERVER_RETRY_SECS: ($retry_secs | into string)} {
    during $ctx.ws $ctx.work $tag --reruns 60 {||
      $events | each {|how|
        let e = cnpg-event $how $i $lanes $ctx.work $hold
        # Let the client run on a healthy cluster before the next event.
        sleep 3sec
        $e
      }
    }
  }
  let wall1 = date now
  let load_end = loadavg
  let s = check-loop $"round ($i)" $res $ctx.ws $tag --allow-failed-reads
  let probes = $res.action | get probes | flatten
  let passed = $probes | where write_exit == 0 | get bookmark
  let have = bookmarks $ctx.ws probe
  let lost_probes = $passed | where $it not-in $have
  if ($lost_probes | is-not-empty) { error make {msg: $"round ($i): probe writes lost: ($lost_probes)"} }
  let rc = replica-check
  # An OOM kill restarts PostgreSQL like a crash: it would blur the events.
  let oom = cnpg-pods | where {|p| $p.status.containerStatuses? | default [] | any {|c| $c.lastState?.terminated?.reason? == OOMKilled } } | get metadata.name
  if ($oom | is-not-empty) { error make {msg: $"round ($i): OOM kills of ($oom | str join ', ')"} }
  # A load through the Service merges sibling op heads.
  let r = layer-read $ctx.ws [log --no-graph -r "@-" -T commit_id]
  if $r.exit != 0 { error make {msg: $"round ($i): read after the events failed: ($r.error)"} }
  let heads = pg-value "select count(*) from op_heads;" | into int
  if $heads != 1 { error make {msg: $"round ($i): ($heads) op heads"} }
  let canary = canary-events $offset
  for p in ([$rc.primary] ++ $rc.standbys) {
    let missing = canary-missing $canary $p
    if ($missing | is-not-empty) { error make {msg: $"round ($i): acknowledged canary IDs missing on ($p): ($missing)"} }
  }
  let logs = server-log-events --offset $offset
  let evs = $res.action
  let ends = $evs | get at | skip 1 | append (($wall1 | into int) / 1e9)
  let per = $evs | zip $ends | each {|p|
    let e = $p.0
    $e | reject at probes | merge (window-summary $res.rows $e.at $p.1) | merge (log-counts $logs $e.at $p.1) | merge (canary-window $canary $e.at $p.1)
  }
  print $"\nround ($i): ($wall0 | format date '%H:%M:%S')-($wall1 | format date '%H:%M:%S'), 1-min load at the events ($evs | get load_1m | str join ', '), at the end ($load_end)"
  print $"client \(JJ_LAYER_SERVER_RETRY_SECS=($retry_secs)\): ($s)"
  print $"probe writes: ($passed | length) passed, all present; replicas: ($rc | to nuon); op heads: 1; canary: ($canary | where kind == ack | length) acknowledged, 0 missing on ($rc.standbys | length | $in + 1) instances"
  print ($per | to md)
  {round: $i, wall: $"($wall0 | format date '%H:%M:%S')-($wall1 | format date '%H:%M:%S')", events: $per, client: $s, writes: ($res.rows | where cmd == write | get name), probe_writes: $passed}
}

# The objects of `bucket` under `prefix` (admin test keys of s3-env.nu),
# with sizes.
def bucket-objects [bucket: string, prefix: string] {
  let s3 = s3-settings
  let auth = $"user = \"($s3.AWS_ACCESS_KEY_ID):($s3.AWS_SECRET_ACCESS_KEY)\"\n"
  mut keys = []
  mut token = ""
  loop {
    let q = {list-type: 2, prefix: $prefix} | if $token == "" { $in } else { $in | insert continuation-token $token }
    let url = $"($s3.AWS_ENDPOINT_URL)/($bucket)?($q | url build-query)"
    let xml = $auth | ^curl -sS --fail-with-body -K - --aws-sigv4 $"aws:amz:($s3.AWS_REGION):s3" $url | from xml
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

# Backup size by kind (base backups, WAL) in the backup bucket.
def backup-size [server: string] {
  let objs = bucket-objects $BACKUP_BUCKET $"($server)/"
  let part = {|p| $objs | where ($it.key | str starts-with $"($server)/($p)/") }
  {
    objects: ($objs | length)
    total: ($objs | get size | append 0 | math sum | into filesize)
    base: (do $part base | get size | append 0 | math sum | into filesize)
    wals: (do $part wals | length)
    wal_bytes: (do $part wals | get size | append 0 | math sum | into filesize)
  }
}

# Wait until the object `kind/name` has `.status.phase` in `phases`;
# error on a phase in `fail`. Seconds.
def wait-phase [obj: string, phases: list<string>, fail: list<string>, timeout: duration] {
  let t0 = now-secs
  loop {
    let ph = kc -n $NS get $obj -o jsonpath={.status.phase} | complete | get stdout | str trim
    if $ph in $phases { break }
    if $ph in $fail { error make {msg: $"($obj): phase ($ph): (kc -n $NS get $obj -o jsonpath={.status.error} | complete | get stdout)"} }
    if (now-secs) - $t0 > ($timeout / 1sec) { error make {msg: $"($obj): phase '($ph)' after ($timeout)"} }
    sleep 1sec
  }
  secs-since $t0
}

# The refs of the repo through jj-server at `url` (`jj server export-git`):
# name, commit, tree.
def export-refs [server_bin: path, url: string, out: path] {
  ^($server_bin | path join jj) server export-git --server $url --repo-id spike --bare --git-dir $out
  ^git -C $out for-each-ref --format "%(refname)\t%(objectname)\t%(tree)" | lines | parse "{ref}\t{commit}\t{tree}" | sort-by ref
}

# The transaction ID horizon on the primary: no write transaction started
# while it stays the same.
def xmax [] { pg-value "select pg_snapshot_xmax(pg_current_snapshot());" }

# Restore a new 1-instance Cluster `name` from the backup bucket, to the
# time `target` (RFC 3339) or to the end of the archive (null). Seconds
# from the create to Ready.
def restore-cluster [name: string, target: any] {
  let src = cnpg-cluster
  let server = open --raw (backup-server-file) | str trim
  let recovery = {source: origin, database: jj, owner: jj, secret: {name: jj-server-pg-app}}
  let recovery = if $target != null { $recovery | insert recoveryTarget {targetTime: $target} } else { $recovery }
  let c = {
    apiVersion: postgresql.cnpg.io/v1
    kind: Cluster
    metadata: {name: $name, namespace: $NS}
    spec: {
      instances: 1
      imageName: $src.spec.imageName
      enableSuperuserAccess: false
      postgresql: {parameters: $src.spec.postgresql.parameters, pg_hba: $src.spec.postgresql.pg_hba}
      bootstrap: {recovery: $recovery}
      externalClusters: [{name: origin, plugin: {name: $BARMAN_PLUGIN, parameters: {barmanObjectName: $OBJECT_STORE, serverName: $server}}}]
      storage: $src.spec.storage
      resources: $src.spec.resources
    }
  }
  let t0 = now-secs
  $c | to json | kc apply -f - | ignore
  kc -n $NS wait $"clusters.postgresql.cnpg.io/($name)" --for=condition=Ready --timeout=900s | ignore
  secs-since $t0
}

# A write through the Service: must pass (at most 5 reruns).
def must-write [ws: path, args: list<string>] {
  let w = write-cmd $ws $args
  if $w.final_exit != 0 { error make {msg: $"write ($args) failed: ($w.error)"} }
}

# PITR (docs/s3.md §9, "Backups and PITR"): a base backup, set A of
# writes, the record of time T, set B, then two new clusters from the
# bucket: one at T (must equal the record, with no B) and one at the end of
# the archive (must have B). A jj-server test pod on the cluster at T must
# give the refs and trees of the record.
def pitr-test [ctx: record] {
  let ws = $ctx.ws
  let server = open --raw (backup-server-file) | str trim
  kc -n $NS delete pod $CANARY_POD --ignore-not-found --wait=true | complete | ignore
  let sysid = pg-value "select system_identifier from pg_control_system();"
  # 1. A base backup from the primary (it switches the WAL), before set A.
  let bname = $"pitr-base-(date now | format date '%H%M%S')"
  {
    apiVersion: postgresql.cnpg.io/v1, kind: Backup
    metadata: {name: $bname, namespace: $NS}
    spec: {cluster: {name: $CNPG_CLUSTER}, method: plugin, target: primary, pluginConfiguration: {name: $BARMAN_PLUGIN}}
  } | to json | kc apply -f - | ignore
  let backup_wait = wait-phase $"backups.postgresql.cnpg.io/($bname)" [completed] [failed] 600sec
  let b = kc -n $NS get $"backups.postgresql.cnpg.io/($bname)" -o json | from json | get status
  let backup_secs = (($b.stoppedAt | into datetime) - ($b.startedAt | into datetime)) / 1sec
  # 2. Set A.
  for k in 1..5 { must-write $ws [bookmark set $"pitr-a-($k)" -r "@-"] }
  must-write $ws [new --no-edit -r "@-" -m "pitr-a-commit"]
  must-write $ws [bookmark set pitr-a-commit -r 'description(exact:"pitr-a-commit\n")']
  # 3. T in a quiet gap of 2 s on each side: no write transaction starts.
  let x0 = xmax
  sleep 2sec
  let t = pg-value "select to_char(clock_timestamp() at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"');"
  let lsn_t = pg-value "select pg_current_wal_insert_lsn();"
  let digest_t = pg-digest | where table != drill_canary
  let refs_t = export-refs $ctx.server_bin $URL ($ctx.work | path join pitr-t.git)
  sleep 2sec
  let x1 = xmax
  if $x0 != $x1 { error make {msg: $"PITR: a write transaction started in the quiet gap around T \(xmax ($x0) -> ($x1)\)"} }
  # 4. Set B.
  for k in 1..5 { must-write $ws [bookmark set $"pitr-b-($k)" -r "@-"] }
  must-write $ws [new --no-edit -r "@-" -m "pitr-b-commit"]
  must-write $ws [bookmark set pitr-b-commit -r 'description(exact:"pitr-b-commit\n")']
  let digest_b = pg-digest | where table != drill_canary
  if $digest_b == $digest_t { error make {msg: "PITR: set B did not change the database"} }
  # 5. The WAL with set B in the archive.
  let t5 = now-secs
  let seg = pg-value "select pg_walfile_name(pg_switch_wal());"
  loop {
    let last = pg-value "select coalesce(last_archived_wal, '') from pg_stat_archiver;"
    if $last >= $seg { break }
    if (now-secs) - $t5 > 300 { error make {msg: $"PITR: ($seg) not archived after 300 s \(last ($last)\)"} }
    sleep 1sec
  }
  let archive_secs = secs-since $t5
  let size = backup-size $server
  # 6. Restore to T.
  wait-load
  let restore_t = restore-cluster pg-pitr $t
  let pod_t = cnpg-pods pg-pitr | get 0.metadata.name
  let got_t = pg-digest --pod $pod_t | where table != drill_canary
  let sysid_t = "select system_identifier from pg_control_system();" | psql --pod $pod_t | str trim
  if $got_t != $digest_t {
    error make {msg: $"PITR: the cluster at T differs from the record:\n($got_t | to md)\nrecord:\n($digest_t | to md)"}
  }
  # 7. A jj-server test pod on the cluster at T: refs and trees of the
  # record, no set-B bookmark.
  let f = test-ca
  let ca_t = tls-dir | path join pitr-ca.crt
  kc -n $NS get secret pg-pitr-ca -o "jsonpath={.data.ca\\.crt}" | decode base64 | decode | save --force $ca_t
  let ca = tls-dir | path join cnpg-ca.crt
  kc -n $NS create configmap jj-server-pg-ca $"--from-file=ca.crt=($ca)" $"--from-file=wrong-ca.crt=($f.wrong_ca)" $"--from-file=pitr-ca.crt=($ca_t)" --dry-run=client -o yaml | kc apply -f - | ignore
  {
    apiVersion: v1, kind: Secret, type: Opaque
    metadata: {name: jj-server-pg-pitr, namespace: $NS}
    stringData: {url: (pg-url "pg-pitr-rw.jj-server.svc.cluster.local:5432")}
  } | to yaml | kc apply -f - | ignore
  test-pod jj-server-pitr {POSTGRES_URL: {secretKeyRef: {name: jj-server-pg-pitr, key: url}}, POSTGRES_CA_CERT: /etc/jj-server/pg-ca/pitr-ca.crt}
  kc -n $NS wait pod/jj-server-pitr --for=condition=Ready --timeout=180s | ignore
  let pf = port-forward jj-server-pitr ($PF_PORTS | first) ($ctx.work | path join pf-pitr.log)
  # The pod has no readiness probe: try until the server answers.
  mut refs_got: any = null
  for i in 1..30 {
    let out = $ctx.work | path join $"pitr-got-($i).git"
    let r = try { export-refs $ctx.server_bin $pf $out } catch {|e| if $i == 30 { error make {msg: $"PITR: export-git through the test pod: ($e.msg)"} }; null }
    if $r != null { $refs_got = $r; break }
    sleep 2sec
  }
  let refs_got = $refs_got
  if $refs_got != $refs_t { error make {msg: $"PITR: refs through jj-server at T differ:\n($refs_got | to md)\nrecord:\n($refs_t | to md)"} }
  let b_refs = $refs_got | where ($it.ref | str contains "pitr-b")
  let a_refs = $refs_got | where ($it.ref | str contains "pitr-a")
  if ($b_refs | is-not-empty) or ($a_refs | length) != 6 { error make {msg: $"PITR: set A refs ($a_refs | length) of 6, set B refs ($b_refs | length)"} }
  # A client that synced past T (the probe workspace p0, bound to this
  # port) against the rewound database.
  let stale = with-env {JJ_LAYER_SERVER_RETRY_SECS: "0"} { layer-read ($ctx.work | path join ws-p0) [log --no-graph -r "@-" -T commit_id] }
  stop-port-forwards
  kc -n $NS delete pod jj-server-pitr --ignore-not-found --wait=false | ignore
  kc -n $NS delete $"clusters.postgresql.cnpg.io/pg-pitr" --wait=true --timeout=120s | ignore
  # 8. Control: restore to the end of the archive: set B must be there.
  wait-load
  let restore_end = restore-cluster pg-latest null
  let pod_e = cnpg-pods pg-latest | get 0.metadata.name
  let got_e = pg-digest --pod $pod_e | where table != drill_canary
  if $got_e != $digest_b { error make {msg: "PITR: the cluster at the end of the archive does not have set B"} }
  kc -n $NS delete $"clusters.postgresql.cnpg.io/pg-latest" --wait=true --timeout=120s | ignore
  kc -n $NS delete secret jj-server-pg-pitr --ignore-not-found | ignore
  let r = {
    target_time: $t
    lsn_at_t: $lsn_t
    base_backup: {name: $bname, id: $b.backupId?, from: ($b.instanceID?.podName? | default "-"), secs: $backup_secs, wait_secs: $backup_wait}
    archive_wait_secs: $archive_secs
    bucket: $size
    restore_to_t_secs: $restore_t
    restore_to_end_secs: $restore_end
    tables_equal_at_t: ($digest_t | length)
    rows_at_t: ($digest_t | get rows | math sum)
    refs_equal_at_t: ($refs_t | length)
    set_a_refs: ($a_refs | length)
    set_b_refs_at_t: 0
    end_has_set_b: true
    system_identifier_same: ($sysid_t == $sysid)
    stale_client: {exit: $stale.exit, secs: $stale.secs, error: ($stale.error | default "" | str substring 0..300)}
  }
  print $"\nPITR: ($r | reject bucket base_backup stale_client | to nuon)"
  print $"base backup: ($r.base_backup | to nuon)"
  print $"bucket ($BACKUP_BUCKET)/($server): ($size | to nuon)"
  print $"client that synced past T, against the restored database: ($r.stale_client | to nuon)"
  $r
}

# Replicated failover drill on a fresh `deploy --pg cnpg` (docs/s3.md §9,
# "Replicated failover", "Three instances", "Backups and PITR"): the
# shared auth checks and (a), TLS to the primary, then `--rounds` drill
# runs, then with --pitr the PITR test. Each run: the events of --events
# while one client reads and writes through the jj-server Service, a probe
# lane per jj-server pod reads and writes with no client retry, and the
# canary inserts through pg-rw.
def "main test-failover" [
  --server-bin: path # Directory with the jj-server CLI `jj` (host build)
  --client-bin: path # Directory with jj-layer-server. Default: <crate target>/release
  --bin: path # Directory with layer. Default: <cargo target>/release
  --work: path # Work directory; must not exist. Default: .work.noindex/jj-server-env
  --files: int = 2000 # Own files in the generated repo
  --layers: int = 10 # Layers in the generated repo
  --seed: int = 2
  --rounds: int = 3 # Drill runs
  --events: string = "kill,partition,switchover" # Comma-separated: kill, partition, switchover, node, standby, standbys (see cnpg-event)
  --hold-secs: int = 75 # standby/standbys: how long the standbys stay cut off
  --retry-secs: int = 10 # JJ_LAYER_SERVER_RETRY_SECS of the client loop
  --pitr # After the runs: the PITR test
  --keep # Keep the work directory
] {
  need-cluster
  if (deployed-mode) != postgres or (pg-backend) != cnpg { error make {msg: "test-failover needs `mise run jj-server-deploy -- --pg cnpg`"} }
  let events = $events | split row "," | each { str trim } | where $it != ""
  let bad = $events | where $it not-in $EVENTS
  if ($bad | is-not-empty) { error make {msg: $"--events ($bad): use ($EVENTS | str join ', ')"} }
  if not (deploy-ready) { error make {msg: "deployment jj-server is not ready"} }
  check-deployed-pg-url
  for node in (kc get nodes -o name | lines | each { str replace "node/" "" }) {
    let r = ^docker exec $node sh -c "command -v nsenter && command -v iptables && command -v crictl" | complete
    if $r.exit_code != 0 { error make {msg: $"the drills need nsenter, iptables and crictl on ($node): ($r.stdout)"} }
  }
  let h = host-env $server_bin $client_bin $bin $work false
  let cleanup = {||
    stop-port-forwards
    heal
    try { node-back | ignore } catch {|e| print --stderr $"node-back: ($e.msg)" }
    kc -n $NS delete pod -l $"app=($TEST_POD_LABEL)" --ignore-not-found --wait=false | complete | ignore
    kc -n $NS delete secret jj-server-pg-canary jj-server-pg-pitr --ignore-not-found | complete | ignore
    kc -n $NS delete clusters.postgresql.cnpg.io pg-pitr pg-latest --ignore-not-found --wait=false | complete | ignore
    if not $keep and ($h.work | path join $MARKER | path exists) { rm -r $h.work }
  }
  try {
    let ctx = prepare $h.work $h.root $h.server_bin $files $layers $seed $h.s3r
    cnpg-wait-healthy (now-secs) | ignore
    cnpg-tls-check
    canary-start
    let lanes = live-pods | get metadata.name | zip $PF_PORTS | enumerate | each {|p|
      let name = $"p($p.index)"
      let url = port-forward $p.item.0 $p.item.1 ($h.work | path join $"pf-probe-($p.index).log")
      new-client $h.work $h.server_bin $url $name $ctx.layer $ctx.own $ctx.view | ignore
      {name: $name, pod: $p.item.0, port: $p.item.1, ws: ($h.work | path join $"ws-($name)")}
    }
    let offset = vm-clock-offset
    let placement = cnpg-pods | each {|p| $"($p.metadata.name)@($p.spec.nodeName)" } | str join ", "
    print $"\nURL parameters: '(pg-params)'; probe lanes: ($lanes | each {|l| $'($l.name)=($l.pod)@(node-of $l.pod)' } | str join ', '); instances: ($placement); node clock offset ($offset) s"
    print $"synchronous_standby_names: (pg-value 'show synchronous_standby_names;')"
    let rounds = if $rounds < 1 { [] } else { 1..$rounds } | each {|i| failover-round $ctx $i $events $lanes $retry_secs $offset $hold_secs }
    # Every write that passed in any run still has its bookmark.
    let names = $rounds | get writes | flatten
    let probe_names = $rounds | get probe_writes | flatten
    let have = ($rounds | each {|r| bookmarks $ctx.ws $"r($r.round)" } | flatten) ++ (bookmarks $ctx.ws probe)
    let lost = ($names ++ $probe_names) | where $it not-in $have
    if ($lost | is-not-empty) { error make {msg: $"writes lost by the end: ($lost)"} }
    stop-port-forwards
    let per_pod = trees-per-pod $ctx failover
    print $"\nend: ($names | length) client writes and ($probe_names | length) probe writes present; export-git through each pod: ($per_pod | to nuon)"
    let all = $rounds | get events | flatten
    if ($all | is-not-empty) {
      print ($all | select event new_primary_secs rw_switched_secs node_not_ready_secs recovery_secs failed_reads writes_failed_first_run canary_back_secs hold_writes_passed hold_writes_failed_but_committed syncrep_cancels log_create_timeouts log_deadline log_internal | to md)
      let worst = $all | where new_primary_secs != null | get recovery_secs | append 0 | math max
      print $"longest failover recovery: ($worst) s; 1.5 times, at least 30 s: ([30 ($worst * 1.5 | math ceil)] | math max) s"
    }
    if $pitr { stop-port-forwards; pitr-test $ctx | ignore }
  } catch {|e|
    print --stderr $e.rendered
    do $cleanup
    error make {msg: $e.msg}
  }
  do $cleanup
}
