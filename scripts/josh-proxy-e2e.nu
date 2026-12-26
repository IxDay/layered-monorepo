#!/usr/bin/env nu
# Phase 2b: model A through josh-proxy with a plain git client, and the
# pre-receive hook on the monorepo. Results: docs/josh.md §7. Tools: `mise
# install` (josh-proxy), `cargo build --release` (layer, example git-http).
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
  work?: path # Work directory. Default: .work/josh-proxy-e2e
  --large: path # Also measure a repo from `mise run gen-large`
  --large-layer: string # Layer of --large to clone
  --port: int = 8765 # josh-proxy port; the upstream uses port + 1
] {
  if $large != null and $large_layer == null {
    error make {msg: "--large needs --large-layer"}
  }
  let root = $env.FILE_PWD | path dirname
  let work = $work | default ($root | path join .work josh-proxy-e2e) | path expand
  if ($work | path exists) {
    if not ($work | path join .josh-proxy-e2e | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join .josh-proxy-e2e)
  $env.PATH = $env.PATH | prepend [($root | path join target release) ($root | path join target release examples)]
  for tool in [layer git-http josh-proxy] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `mise run release`"} }
  }
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "1"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"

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
  # One josh-proxy for all cases: on the fixture they make 13 overlay packs,
  # under the 32-pack limit of josh-proxy 26.8.28 (docs/josh.md §9).
  job spawn { try { ^git-http $up $upport o+e> ($work | path join git-http.log) } } | ignore
  job spawn {
    try { ^josh-proxy --remote $"http://127.0.0.1:($upport)" --local ($work | path join josh-data) --port $port o+e> ($work | path join josh-proxy.log) }
  } | ignore
  let upstream = $"http://127.0.0.1:($upport)"
  let proxy = $"http://127.0.0.1:($port)"

  try {
    wait-for $"($upstream)/mono.git"
    wait-for $"($proxy)/mono.git"
    cases $work $proxy $upstream $mono $large_layer ($large != null)
  } catch {|e|
    stop $work
    error make {msg: $e.msg}
  }
  stop $work
}

# Kill the two servers this script started (matched by the work dir).
def stop [work: path] {
  ps --long | where name in [git-http josh-proxy] and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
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
