#!/usr/bin/env nu
# Phase 2b: model A through josh-proxy with a plain git client, and the
# pre-receive hook on the monorepo. Results: docs/josh.md §7. Tools: `mise
# install` (josh-proxy), `cargo build --release` (layer, examples git-http
# and josh-gate).
#
# Then the secret-layer gate cases G1-G7 (examples/josh-gate in front of
# josh-proxy). Results: docs/secret-layers.md, "Prototype results".
#
# Upstream: examples/git-http (git http-backend on 127.0.0.1). josh-proxy
# accepts only http(s) or ssh remotes, not file://.

def title [text: string] { print $"\n### ($text)" }

def write [path: path, text: string] { $"($text)\n" | save --force $path }

def print-lines [prefix: string, text: string] {
  $text | lines | each {|l| print $"($prefix)($l)" } | ignore
}

# Object store size (KiB: packs + loose) and object count of a .git directory.
def stats [dir: path] {
  let objs = ^git -C $dir count-objects -v | lines | parse "{k}: {v}" | transpose -r -d
  {
    git_kib: ((du ($dir | path join .git) | get 0.physical) / 1KiB | math round)
    pack_kib: (($objs.size-pack | into int) + ($objs.size | into int))
    objects: (($objs.count | into int) + ($objs.in-pack | into int))
    files: (^git -C $dir ls-files | lines | length)
  }
}

# Wait until a git URL answers.
def wait-for [url: string] {
  for i in 1..100 {
    if (^git ls-remote $url | complete | get exit_code) == 0 { return }
    sleep 200ms
  }
  error make {msg: $"($url) does not answer"}
}

# Commit all changes, push with a plain `git push`, print the result.
def push [msg: string, --no-verify] {
  ^git add -A
  let flags = if $no_verify { [--no-verify] } else { [] }
  let c = ^git commit -qm $msg ...$flags | complete
  if $c.exit_code != 0 {
    print $"  commit: exit ($c.exit_code)"
    print-lines "  commit: " $c.stderr
    return
  }
  let r = ^git push origin HEAD:main | complete
  print $"  push: exit ($r.exit_code)"
  print-lines "  push: " ($r.stderr | lines | where ($it =~ 'E[0-9]+\t|refused|->|rejected') | str join "\n")
}

def landed [mono: path] {
  ^git -C $mono show --format='mono: %s' --stat main | lines | compact --empty | each { print $"  ($in)" } | ignore
}

def main [
  work?: path # Work directory. Default: .work.noindex/josh-proxy-e2e
  --large: path # Also measure a repo from `mise run gen-large`
  --large-layer: string # Layer of --large to clone
  --port: int = 8765 # josh-proxy port; upstream port + 1; gates port + 2 and + 3
  --bin: path # Directory with layer, git-http and josh-gate. Default: target/release
] {
  if $large != null and $large_layer == null {
    error make {msg: "--large needs --large-layer"}
  }
  let root = $env.FILE_PWD | path dirname
  let work = $work | default ($root | path join .work.noindex josh-proxy-e2e) | path expand
  if ($work | path exists) {
    if not ($work | path join .josh-proxy-e2e | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join .josh-proxy-e2e)
  let bin = $bin | default ($root | path join target release) | path expand
  $env.PATH = $env.PATH | prepend [$bin ($bin | path join examples)]
  for tool in [layer git-http josh-gate josh-proxy] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `mise run release`"} }
  }
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "2"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"
  # The gate clones use test credentials in the URL: store them nowhere.
  $env.GIT_CONFIG_KEY_1 = "credential.helper"
  $env.GIT_CONFIG_VALUE_1 = ""

  let up = $work | path join up
  mkdir $up
  ^nu ($root | path join fixtures build.nu) ($work | path join fixture) | ignore
  let mono = $up | path join mono.git
  ^git clone -q --bare ($work | path join fixture) $mono
  write ($mono | path join hooks pre-receive) "#!/bin/sh\nexec layer hook pre-receive"
  chmod +x ($mono | path join hooks pre-receive)
  if $large != null {
    ^git clone -q --bare ($large | path expand) ($up | path join large.git)
  }

  # The pusher's identity: the host would set this per user.
  $env.LAYER_OWNERS = "@platform-team,@web-team"
  let upport = $port + 1
  # One josh-proxy for all cases (13 overlay packs on the fixture). The
  # 32-pack limit of 26.8.28 is fixed in 26.12.4 (docs/josh.md §9.5).
  job spawn { try { ^git-http $up $upport o+e> ($work | path join git-http.log) } } | ignore
  job spawn {
    try { ^josh-proxy --remote $"http://127.0.0.1:($upport)" --local ($work | path join josh-data) --port $port o+e> ($work | path join josh-proxy.log) }
  } | ignore
  let upstream = $"http://127.0.0.1:($upport)"
  let proxy = $"http://127.0.0.1:($port)"

  # Gate allowlists (docs/secret-layers.md §7.3): alice reads public
  # layers only, bob is in @vault-team.
  let acl = $work | path join acl
  mkdir $acl
  ^layer --repo $mono acl "" --url /mono.git | save ($acl | path join alice.txt)
  ^layer --repo $mono acl "bob,@vault-team" --url /mono.git | save ($acl | path join bob.txt)
  let gport = $port + 2
  job spawn { try { ^josh-gate $gport $port $acl o+e> ($work | path join josh-gate.log) } } | ignore
  let cport = $port + 3
  job spawn { try { ^josh-gate $cport $port $acl --check-wants o+e> ($work | path join josh-gate-check.log) } } | ignore
  let gate = $"http://127.0.0.1:($gport)"
  let check_gate = $"http://127.0.0.1:($cport)"

  try {
    wait-for $"($upstream)/mono.git"
    wait-for $"($proxy)/mono.git"
    cases $work $proxy $upstream $mono $large_layer ($large != null)
    gate-cases $work $gate $check_gate $upstream $mono
  } catch {|e|
    stop $work
    error make {msg: $e.msg}
  }
  stop $work
}

# Kill the two servers this script started (matched by the work dir).
def stop [work: path] {
  ps --long | where name in [git-http josh-proxy josh-gate] and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
}

def cases [work: path, proxy: string, upstream: string, mono: path, large_layer, large: bool] {
  let filter = ^layer --repo $mono josh-filter platform | str trim
  print $"filter: ($filter)"

  title "P1 plain git clone of platform through josh-proxy"
  let clone = $work | path join platform
  ^git clone -q $"($proxy)/mono.git($filter).git" $clone
  cd $clone
  ^git ls-files
  ^git log --format='%h %s'

  title "P2 layer setup, then the pre-commit hook refuses read-only core"
  ^layer setup platform
  write core/LICENSE 'license v2'
  push "platform: edit core"
  ^git reset -q --hard HEAD

  title "P3 edit platform, plain git push"
  write platform/server.txt 'platform server v2'
  push "platform: v2"
  landed $mono

  title "P4 skip the client hook, edit sealed core/LICENSE: pre-receive E10"
  write core/LICENSE 'license v3'
  push --no-verify "platform: edit sealed"
  ^git reset -q --hard origin/main

  title "P5 new file in another layer (E4): pre-receive refuses"
  write platform/.layer/tree/core/new.txt 'x'
  push "platform: add into core"
  ^git reset -q --hard origin/main

  title "P7 new file under platform/web (a nested layer the filter excludes)"
  mkdir platform/web
  write platform/web/new.txt 'from the platform clone'
  push "platform: file under web"
  print "  again with --no-verify:"
  push --no-verify "platform: file under web"
  print $"  in mono: (^git -C $mono ls-tree -r --name-only main -- platform/web/new.txt | str trim | default -e '(absent)')"
  ^git reset -q --hard origin/main

  title "P6 one commit over platform/web and platform"
  let web = $work | path join web
  let wfilter = ^layer --repo $mono josh-filter platform/web | str trim
  ^git clone -q $"($proxy)/mono.git($wfilter).git" $web
  cd $web
  ^layer setup platform/web | ignore
  write platform/web/app.txt 'web v2'
  write platform/server.txt 'server v3'
  push "web+platform"
  landed $mono
  let errors = ^layer --repo $mono check | complete | get stdout | lines | where ($it | str starts-with E)
  print $"check on mono: ($errors | length) errors"

  remapped $work $proxy $mono

  title "Size: layer clone vs full clone"
  mut rows = [(size-row $work $"($upstream)/mono.git" fixture full "")]
  for l in [core platform product] {
    let f = ^layer --repo $mono josh-filter $l | str trim
    $rows = $rows | append (size-row $work $"($proxy)/mono.git($f).git" fixture $l $f)
  }
  if $large {
    let lg = $work | path join up large.git
    $rows = $rows | append (size-row $work $"($upstream)/large.git" large full "")
    let f = ^layer --repo $lg josh-filter $large_layer | str trim
    $rows = $rows | append (size-row $work $"($proxy)/large.git($f).git" large $large_layer $f)
    $rows = $rows | append (size-row $work $"($proxy)/large.git($f).git" large $"($large_layer) again" $f)
  }
  print ($rows | table --expand)
}

# Stop the script if the last monorepo commit does not change exactly `paths`.
def expect-landed [mono: path, paths: list<string>] {
  let got = ^git -C $mono show --name-only --format= main | lines | compact --empty | sort
  if $got != ($paths | sort) {
    error make {msg: $"expected ($paths | str join ', ') in the last monorepo commit, got ($got | str join ', ')"}
  }
}

# Remapped clone (spec §4.6): product's own files at the root.
def remapped [work: path, proxy: string, mono: path] {
  title "R1 plain git clone of product with the --remap filter, layer setup --remap"
  let filter = ^layer --repo $mono josh-filter --remap product | str trim
  print $"filter: ($filter)"
  let clone = $work | path join product-remap
  ^git clone -q $"($proxy)/mono.git($filter).git" $clone
  cd $clone
  ^git ls-files
  ^layer setup --remap product

  title "R2 edit own main.txt and included platform/server.txt, push"
  write main.txt 'product main v2'
  write platform/server.txt 'server v4'
  push "product: main+platform"
  landed $mono
  expect-landed $mono [platform/server.txt product/main.txt]

  title "R3 edit read-only core/LICENSE: the pre-commit hook refuses (clone path)"
  write core/LICENSE 'license r3'
  push "product: edit core"
  if (^git -C $mono show --format=%s -s main) != "product: main+platform" {
    error make {msg: "R3: the refused commit reached the monorepo"}
  }
  ^git reset -q --hard HEAD

  # The pusher (LAYER_OWNERS of the server) does not own product, so E10
  # refuses the push; its lines show the repo paths the clone paths map to.
  title "R4 layer override with a clone path; pre-receive E10 names the repo paths"
  ^layer override core/conf.d/10-core.conf
  write .layer/tree/core/conf.d/10-core.conf 'core=product'
  push "product: override 10-core.conf"
  expect-landed $mono [platform/server.txt product/main.txt]
  ^git reset -q --hard origin/main
}

def size-row [work: path, url: string, repo: string, what: string, filter: string] {
  let dir = $work | path join sizes ($"($repo)-($what)" | str replace --all / _ | str replace --all ' ' _)
  let t = (timeit { ^git clone -q $url $dir }) / 1sec | math round --precision 2
  {repo: $repo, clone: $what, secs: $t} | merge (stats $dir)
}

# Object IDs of the vault/ tree, and of each tree and blob under it, in
# every commit of the monorepo.
def vault-objects [mono: path] {
  ^git -C $mono rev-list --all | lines | each {|c|
    ^git -C $mono ls-tree -r -t $c -- vault | lines | parse "{mode} {type} {oid}\t{path}" | get oid
  } | flatten | uniq
}

# HTTP status of a GET (or a POST with `--body`) as a principal.
def status [url: string, user?: string, --body: string] {
  let h = if $user == null { [] } else { [X-Layer-User $user] }
  let r = if $body == null {
    http get --full --allow-errors --headers $h $url
  } else {
    http post --full --allow-errors --headers $h --content-type application/json $url $body
  }
  $r.status
}

# Fetch one object ID with a plain git client; did it arrive?
def want [dir: path, url: string, oid: string, proto: int] {
  let r = ^git -C $dir -c $"protocol.version=($proto)" fetch -q $url $oid | complete
  let has = (^git -C $dir cat-file -e $oid | complete | get exit_code) == 0
  let why = $r.stderr | lines | where ($it | str trim | is-not-empty) | first 1 | str join
  {exit: $r.exit_code, received: $has, stderr: $why}
}

def verdict [ok: bool] { if $ok { "PASS" } else { "FAIL" } }

# G6 through one gate: a new clone as alice (her haves), and an empty
# repo (no haves); each wants each object with protocol v2 and v0. True if
# the clone works and no object arrives.
def want-case [work: path, name: string, gate: string, filter: string, oids: table] {
  let url = $"http://alice:x@($gate | str replace 'http://' '')/mono.git($filter).git"
  let clone = $work | path join $"($name)-alice"
  let c = ^git clone -q $url $clone | complete
  print $"  clone of platform through this gate: exit ($c.exit_code)"
  let fresh = $work | path join $"($name)-empty"
  ^git init -q $fresh
  mut rows = []
  for o in $oids {
    for p in [2 0] {
      for d in [[haves, dir]; [clone, $clone] [none, $fresh]] {
        if $c.exit_code != 0 and $d.haves == clone { continue }
        $rows = $rows | append ({object: $o.what, proto: $p, haves: $d.haves} | merge (want $d.dir $url $o.oid $p))
      }
    }
  }
  print ($rows | update stderr {|r| $r.stderr | str substring 0..59 } | table)
  $c.exit_code == 0 and ($rows | all {|r| not $r.received })
}

# One pkt-line.
def pkt [s: string] {
  let n = ($s | str length --utf-8-bytes) + 4
  let hex = [12 8 4 0] | each {|b| '0123456789abcdef' | str substring (($n bit-shr $b) bit-and 15)..(($n bit-shr $b) bit-and 15) } | str join
  $"($hex)($s)"
}

# A protocol v0 `git-upload-pack` request body (josh-proxy answers v0
# even when a client asks for v2).
def fetch-body [wants: list, haves: list] {
  [
    (pkt $"want ($wants | first) ofs-delta no-progress\n")
    ...($wants | skip 1 | each {|w| pkt $"want ($w)\n" })
    "0000"
    ...($haves | each {|h| pkt $"have ($h)\n" })
    (pkt "done\n")
  ] | str join
}

# POST a git-upload-pack request as alice: HTTP status, response size and
# the first response line (NAK or ACK <id>).
def upload-pack [url: string, body: string, --encoding: string] {
  mut h = [X-Layer-User alice]
  mut b = $body | into binary
  if $encoding != null {
    $h = $h | append [Content-Encoding $encoding]
    $b = $body | ^gzip -c -n | into binary
  }
  let r = http post --full --allow-errors --headers $h --content-type application/x-git-upload-pack-request $"($url)/git-upload-pack" $b
  let raw = $r.body | into binary
  let end = $raw | bytes index-of 0x[0a]
  let first = if $end > 4 { $raw | bytes at 4..<$end | decode utf-8 } else { "" }
  {status: $r.status, bytes: ($raw | bytes length), first: $first}
}

# Make `n` commits that change platform/ (no hooks) on top of origin/main.
def commits [n: int, tag: string] {
  ^git fetch -q origin
  ^git reset -q --hard origin/main
  for i in 1..$n {
    write platform/g7.txt $"($tag) ($i)"
    ^git add platform/g7.txt
    ^git commit -qn -m $"g7: ($tag) ($i)"
  }
}

# G7: gzip request bodies through `josh-gate --check-wants`. True if an
# incremental fetch with a gzip body works and crafted gzip bodies get the
# right refusal.
def g7 [work: path, writer: path, gate: string, filter: string, oids: table] {
  title "G7 incremental fetch with many haves (gzip body) through `josh-gate --check-wants`"
  let url = $"http://alice:x@($gate | str replace 'http://' '')/mono.git($filter).git"
  cd $writer
  commits 50 "first batch"
  ^git push -q origin HEAD:main
  let reader = $work | path join g7-reader
  ^git clone -q $url $reader
  cd $reader
  # Local commits that the server does not have: Git sends them as haves.
  ^git switch -q -c wip
  commits 60 "local wip"
  ^git switch -q main
  cd $writer
  commits 50 "second batch"
  ^git push -q origin HEAD:main
  let log = $work | path join josh-gate-check.log
  let skip_n = open $log | lines | length
  cd $reader
  let f = ^git fetch origin | complete
  let tip = ^git ls-remote $url refs/heads/main | str trim | split row "\t" | first
  let got = ^git rev-parse origin/main | str trim
  let reqs = open $log | lines | skip $skip_n | where ($it | str contains "git-upload-pack ->")
  print $"  fetch: exit ($f.exit_code), origin/main is the server tip: ($got == $tip)"
  print-lines "  gate: " ($reqs | str join "\n")
  let gz = $reqs | where ($it =~ 'forward \(gzip')
  let fetch_ok = $f.exit_code == 0 and $got == $tip and ($gz | is-not-empty)

  print "  crafted requests to git-upload-pack:"
  let g = $"($gate)/mono.git($filter).git"
  let bomb = '' | fill --character a --width 9_000_000
  let rows = [
    [case, body, encoding, expect];
    ["control: want tip", (fetch-body [$tip] []), gzip, 200]
  ] | append ($oids | each {|o| {case: $"want ($o.what)", body: (fetch-body [$o.oid] []), encoding: gzip, expect: 403} }) | append [
    {case: "9 MB decoded", body: $bomb, encoding: gzip, expect: 413}
    {case: "deflate encoding", body: (fetch-body [$tip] []), encoding: deflate, expect: 403}
  ]
  let crafted = $rows | each {|r|
    {case: $r.case, encoding: $r.encoding, expect: $r.expect, got: (upload-pack $g $r.body --encoding $r.encoding).status}
  }
  print ($crafted | table)

  # Not a pass criterion: what a `have` does (docs/secret-layers.md §7.4).
  print "  haves (no gzip): response for want <tip> + one have"
  let mono = $work | path join up mono.git
  let id = {|what| $oids | where what == $what | get oid.0 }
  let haves = [
    [have, oid];
    [none, null]
    ["unknown ID", ("0123456789abcdef" | fill --character 0 --width 40)]
    ["hidden: monorepo commit", (do $id "monorepo commit")]
    ["hidden: vault blob", (do $id blob)]
    ["hidden: monorepo platform/ tree", (^git -C $mono rev-parse main:platform | str trim)]
    ["public: parent of the tip", (^git -C $reader rev-parse origin/main~1 | str trim)]
  ] | each {|r|
    let list = if $r.oid == null { [] } else { [$r.oid] }
    {have: $r.have} | merge (upload-pack $g (fetch-body [$tip] $list)) | update first { str substring 0..15 }
  }
  print ($haves | table)

  $fetch_ok and ($crafted | all {|r| $r.got == $r.expect })
}

# Secret layers through the gate: go/no-go G1-G7 (docs/secret-layers.md §7.3).
def gate-cases [work: path, gate: string, check_gate: string, upstream: string, mono: path] {
  let filter = ^layer --repo $mono josh-filter platform | str trim
  let vfilter = ^layer --repo $mono josh-filter vault | str trim
  let vault = vault-objects $mono
  print $"\nvault objects in the monorepo: ($vault | length)"
  mut results = []

  title "G1 alice (no vault access) clones platform through the gate (basic auth)"
  let clone = $work | path join g-alice
  let url = $"http://alice:x@($gate | str replace 'http://' '')/mono.git($filter).git"
  ^git clone -q $url $clone
  let objs = ^git -C $clone cat-file --batch-all-objects --batch-check='%(objectname)' | lines
  let leaked = $objs | where $it in $vault
  let mono_commits = ^git -C $mono rev-list --all | lines
  let real = $objs | where $it in $mono_commits
  let paths = ^git -C $clone log --all --format= --name-only | lines | where ($it | str starts-with vault)
  print $"  objects: ($objs | length), vault objects: ($leaked | length), monorepo commit IDs: ($real | length), vault paths in history: ($paths | length)"
  $results = $results | append {id: G1, result: (verdict (($leaked | is-empty) and ($paths | is-empty) and ($objs | length) > 0))}

  title "G2 alice asks for other paths: each must get 403"
  let ok_refs = "/info/refs?service=git-upload-pack"
  let rows = [
    [case, url, user, body, expect];
    ["control: platform", $"($gate)/mono.git($filter).git($ok_refs)", alice, null, 200]
    ["control: bob, vault", $"($gate)/mono.git($vfilter).git($ok_refs)", bob, null, 200]
    ["no principal", $"($gate)/mono.git($filter).git($ok_refs)", null, null, 401]
    [":/vault", $"($gate)/mono.git:/vault.git($ok_refs)", alice, null, 403]
    ["vault filter of bob", $"($gate)/mono.git($vfilter).git($ok_refs)", alice, null, 403]
    ["full repo", $"($gate)/mono.git($ok_refs)", alice, null, 403]
    ["hand-made ::vault/", $"($gate)/mono.git:[::core/,::vault/].git($ok_refs)", alice, null, 403]
    ["platform + vault", $"($gate)/mono.git($filter | str replace -r '\]$' ',::vault/]').git($ok_refs)", alice, null, 403]
    ["{@} message filter", $"($gate)/mono.git($filter):\"{@}\".git($ok_refs)", alice, null, 403]
    ["percent-encoded filter", $"($gate)/mono.git%253A%252Fvault.git($ok_refs)", alice, null, 403]
    ["dumb HTTP HEAD", $"($gate)/mono.git($filter).git/HEAD", alice, null, 403]
    ["/~/graphql", $"($gate)/~/graphql/mono.git", alice, '{"query":"{ rev(at:\"HEAD\") { hash } }"}', 403]
    ["/~/ui", $"($gate)/~/ui/", alice, null, 403]
  ]
  let got = $rows | each {|r|
    let s = if $r.body == null { status $r.url $r.user } else { status $r.url $r.user --body $r.body }
    {case: $r.case, user: ($r.user | default "-"), expect: $r.expect, got: $s}
  }
  print ($got | table)
  $results = $results | append {id: G2, result: (verdict ($got | all {|r| $r.got == $r.expect }))}

  title "G3 alice pushes a platform change through the gate"
  let before = ^git -C $mono rev-parse main:vault | str trim
  cd $clone
  ^layer setup platform | ignore
  write platform/server.txt 'platform server via gate'
  push "platform: via gate"
  landed $mono
  let after = ^git -C $mono rev-parse main:vault | str trim
  let subject = ^git -C $mono log -1 --format=%s main | str trim
  print $"  vault tree before ($before | str substring 0..11), after ($after | str substring 0..11)"
  $results = $results | append {id: G3, result: (verdict ($subject == "platform: via gate" and $before == $after))}

  title "G4 crafted commit that changes vault/, pushed to the upstream with alice's hook environment"
  let crafted = $work | path join g-crafted
  ^git clone -q $"($upstream)/mono.git" $crafted
  cd $crafted
  write vault/keys.txt 'overwritten'
  write platform/server.txt 'cover change'
  ^git add -A
  ^git commit -qm "crafted"
  let r = ^git push origin HEAD:main | complete
  let lines = $r.stderr | lines | where ($it =~ 'E[0-9]+\t|refused|rejected')
  print $"  push: exit ($r.exit_code)"
  print-lines "  push: " ($lines | str join "\n")
  let named = $r.stderr | str contains vault
  print $"  hook output names vault: ($named)"
  let g4a = $r.exit_code != 0 and (not $named) and ($r.stderr | str contains "E12")
  print "  G4b: alice adds vault/new.txt in the platform clone (--no-verify), push through the gate"
  cd $clone
  mkdir vault
  write vault/new.txt 'from alice'
  push --no-verify "platform: try vault"
  let in_mono = ^git -C $mono ls-tree -r --name-only main -- vault/new.txt | str trim
  let vafter = ^git -C $mono rev-parse main:vault | str trim
  print $"  in mono: ($in_mono | default -e '(absent)'), vault tree unchanged: ($vafter == $before)"
  ^git reset -q --hard origin/main
  $results = $results | append {id: G4, result: (verdict ($g4a and ($in_mono | is-empty) and $vafter == $before))}

  title "G5 a reader commits over vault/ and platform/ in one commit"
  let reader = $work | path join g-reader
  ^git clone -q $mono $reader
  cd $reader
  write vault/keys.txt 'rotated keys'
  write platform/server.txt 'server for rotated keys'
  ^git add -A
  ^git commit -qm "reader: rotate vault keys, bump server"
  let r = with-env {LAYER_READERS: "@vault-team", LAYER_OWNERS: ""} { ^git push -q origin HEAD:main | complete }
  print $"  reader push \(local, LAYER_READERS=@vault-team\): exit ($r.exit_code)"
  cd $clone
  ^git fetch -q origin
  let shown = ^git log -1 --format='%s|%an' --name-only origin/main | lines | compact --empty
  print-lines "  alice sees: " ($shown | str join "\n")
  let leak_msg = ($shown | first) =~ "rotate vault keys"
  let files = $shown | skip 1
  print $"  message leaks: ($leak_msg), files: ($files | str join ', ')"
  $results = $results | append {id: G5, result: (if $r.exit_code == 0 and $files == [platform/server.txt] and $leak_msg { "PASS (known leak: message)" } else { "FAIL" })}

  let oids = [
    [what, oid];
    [blob (^git -C $mono rev-parse main:vault/keys.txt | str trim)]
    [tree (^git -C $mono rev-parse main:vault | str trim)]
    ["monorepo commit" (^git -C $mono rev-parse main | str trim)]
  ]

  title "G6 alice sends want <id> for hidden objects through the gate"
  let r = want-case $work g6 $gate $filter $oids
  $results = $results | append {id: G6, result: (verdict $r)}

  title "G6 with `josh-gate --check-wants` (a want must be an advertised tip)"
  let r = want-case $work g6-check $check_gate $filter $oids
  $results = $results | append {id: "G6 + check-wants", result: (verdict $r)}

  let r = g7 $work $clone $check_gate $filter $oids
  $results = $results | append {id: G7, result: (verdict $r)}

  # josh-proxy writes uploadpack.allow{Any,Reachable,Tip}SHA1InWant = true
  # into its repos. Try again with them off, without the want check.
  title "G6 with uploadpack.allow*SHA1InWant = false in the josh-proxy repos"
  let jd = $work | path join josh-data
  for r in [mirror overlay] {
    for k in [allowAnySHA1InWant allowReachableSHA1InWant allowTipSHA1InWant] {
      ^git --git-dir ($jd | path join $r) config $"uploadpack.($k)" false
    }
  }
  let r = want-case $work g6-config $gate $filter $oids
  let flags = [mirror overlay] | each {|r| ^git --git-dir ($jd | path join $r) config --get uploadpack.allowAnySHA1InWant | str trim }
  print $"  uploadpack.allowAnySHA1InWant after the run: ($flags | str join ', ')"
  $results = $results | append {id: "G6 + josh config", result: (verdict $r)}

  title "Gate decisions (audit log, refusals)"
  for log in [josh-gate.log josh-gate-check.log] {
    open ($work | path join $log) | lines | where ($it =~ '-> 4(01|03|13)') | uniq | each { print $"  ($log): ($in)" } | ignore
  }

  title "Go/no-go"
  print ($results | table)
}
