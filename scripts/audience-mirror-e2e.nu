#!/usr/bin/env nu
# Mirror per audience (docs/secret-layers.md §8): cases G1'-G6', a 30-push
# loop, the refresh of the other mirrors, concurrent pushes (C1-C5), a
# killed push-back and stale locks (K1-K6), release branches (B1-B5), gc
# (GC1), a public push that breaks only a hidden layer (N1), a bad
# vault/LAYER.toml that hides vault from every audience (N2), review
# topics with approvals, merges, policy, topic CI and gc (RV1-RV18, RV9b,
# docs/secret-layers.md §10), revocation (A1-A5), the operator's `health`
# (H1-H8, last) and a throughput run (T1, `--bench`). Group F (opt-in, `--only F`): the forge mode with
# Forgejo (FG0-FG11, FG7b, FR1, FE1, FI1-FI2, FH1, FS1, FB1, FL1, FV1,
# docs/review-forge.md). Tools:
# `mise install` (josh-filter), `cargo build --release` (layer, example
# git-http); for F also `nu scripts/review-forge.nu build`.
#
# Upstream: a bare fixture repo on disk with `layer hook pre-receive`,
# and `layer hook post-receive` plus the refresh as post-receive. Two
# audiences: `public` (readers "") and `vault` (readers "@vault-team").
# examples/git-http serves only the
# mirrors, with Basic auth per mirror. No josh-proxy runs.

def title [text: string] { print $"\n### ($text)" }

def write [path: path, text: string] { $"($text)\n" | save --force $path }

def print-lines [prefix: string, text: string] {
  $text | lines | each {|l| print $"($prefix)($l)" } | ignore
}

def --wrapped git-out [...args: string] { ^git ...$args | str trim }

def verdict [ok: bool] { if $ok { "PASS" } else { "FAIL" } }

# Wait until a git URL answers.
def wait-for [url: string] {
  for i in 1..100 {
    if (^git ls-remote $url | complete | get exit_code) == 0 { return }
    sleep 200ms
  }
  error make {msg: $"($url) does not answer"}
}

def port-free [port: int] {
  (try { http get --full --allow-errors $"http://127.0.0.1:($port)/"; false } catch { true })
}

# Commit all changes and push HEAD to a mirror ref. Returns exit code and
# the relevant output lines.
def push [ref: string, msg: string, --no-verify] {
  ^git add -A
  let flags = if $no_verify { [--no-verify] } else { [] }
  ^git commit -qm $msg ...$flags
  let r = ^git push origin $"HEAD:($ref)" | complete
  let shown = $r.stderr | lines | where ($it =~ 'E[0-9]+\t|refused|mirror:|upstream:|rejected|->') | str join "\n"
  print $"  push: exit ($r.exit_code)"
  print-lines "  push: " $shown
  {exit_code: $r.exit_code, out: $r.stderr}
}

# Hidden objects in the upstream: each tree and blob under vault/ in any
# commit, every monorepo commit, and every monorepo root tree.
def hidden [mono: path] {
  let commits = ^git -C $mono rev-list --all | lines
  {
    vault: ($commits | each {|c| ^git -C $mono ls-tree -r -t $c -- vault | lines | parse "{mode} {type} {oid}\t{path}" | get oid } | flatten | uniq)
    commits: $commits
    roots: (^git -C $mono log --all --format=%T | lines | uniq)
  }
}

# The whole object store of a repo against the hidden objects.
def store [dir: path, h: record] {
  let all = ^git -C $dir cat-file --batch-all-objects '--batch-check=%(objectname)' | lines
  let reach = ^git -C $dir rev-list --objects --all | lines
  let reach_ids = $reach | each { split row " " | first }
  {
    objects: ($all | length)
    vault_objects: ($all | where $it in $h.vault | length)
    mono_commits: ($all | where $it in $h.commits | length)
    mono_roots: ($all | where $it in $h.roots | length)
    unreachable: ($all | where $it not-in $reach_ids | length)
    vault_paths: ($reach | where ($it =~ ' vault(/|$)') | length)
  }
}

# No hidden object. A mirror store also has no unreachable object (a
# refused push leaves nothing); a client keeps its own refused commits.
def clean [s: record, --client] {
  let stray = $client or $s.unreachable == 0
  $s.vault_objects == 0 and $s.mono_commits == 0 and $s.mono_roots == 0 and $stray and $s.vault_paths == 0 and $s.objects > 0
}

# Fetch one object ID with a plain git client; did it arrive?
def want [dir: path, url: string, oid: string] {
  let r = ^git -C $dir fetch -q $url $oid | complete
  let has = (^git -C $dir cat-file -e $oid | complete | get exit_code) == 0
  let why = $r.stderr | lines | where ($it | str trim | is-not-empty) | first 1 | str join
  {exit: $r.exit_code, received: $has, stderr: ($why | str substring 0..59)}
}

def status [url: string] { (http get --full --allow-errors $url).status }

def kib [dir: path] { (du $dir | get 0.physical) / 1KiB | math round }

def main [
  work?: path # Work directory. Default: .work.noindex/audience-mirror-e2e
  --port: int = 8901 # git-http port for the mirrors
  --bin: path # Directory with layer and examples/git-http. Default: target/release
  --loop: int = 30 # Pushes in the loop case
  --only: string # Case groups to run, comma separated: G,L,C,K,B,GC,N,R,A,H,F (default: all but F)
  --forgejo: path # Forgejo binary for group F. Default: .work.noindex/forge/bin/forgejo
  --forge-port: int = 3939 # Forgejo HTTP port for group F (127.0.0.1)
  --bench: int = 0 # T1: pushes to two branches in parallel (0: skip)
] {
  let root = $env.FILE_PWD | path dirname
  let work = $work | default ($root | path join .work.noindex audience-mirror-e2e) | path expand
  if ($work | path exists) {
    if not ($work | path join .audience-mirror-e2e | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join .audience-mirror-e2e)
  let bin = $bin | default ($root | path join target release) | path expand
  $env.PATH = $env.PATH | prepend [$bin ($bin | path join examples)]
  for tool in [layer git-http josh-filter] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `mise run release`"} }
  }
  if not (port-free $port) { error make {msg: $"port ($port) is in use"} }
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "2"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"
  $env.GIT_CONFIG_KEY_1 = "credential.helper"
  $env.GIT_CONFIG_VALUE_1 = ""
  # The identity comes from the mirror's auth, never from this env.
  hide-env --ignore-errors LAYER_OWNERS LAYER_READERS

  let script = $root | path join scripts audience-mirror.nu
  let mono = $work | path join up mono.git
  mkdir ($work | path join up)
  ^nu ($root | path join fixtures build.nu) ($work | path join fixture) | ignore
  ^git clone -q --bare ($work | path join fixture) $mono
  let state = $work | path join state
  write ($mono | path join hooks pre-receive) "#!/bin/sh\nexec layer hook pre-receive"
  write ($mono | path join hooks post-receive) $"#!/bin/sh\nin=`cat`\necho \"$in\" | layer hook post-receive\necho \"$in\" | exec '($nu.current-exe)' --stdin '($script)' post-receive '($state)'"
  chmod +x ($mono | path join hooks pre-receive) ($mono | path join hooks post-receive)

  title "M0 build the mirrors of two audiences"
  let mirrors = $work | path join mirrors
  mkdir $mirrors
  let pub = $mirrors | path join public.git
  let vlt = $mirrors | path join vault.git
  let t = timeit { ^nu $script build public --readers "" --upstream $mono --state $state --out $pub | ignore }
  print $"  public: ($t)"
  let t = timeit { ^nu $script build vault --readers "@vault-team" --upstream $mono --state $state --out $vlt | ignore }
  print $"  vault: ($t)"
  for m in [$pub $vlt] {
    print $"  ($m | path basename): (^git -C $m for-each-ref '--format=%(refname:short)' | lines | str join ', ')"
  }
  "user\towners\nalice\t@platform-team\ncarol\t@core-team\nbob\t@vault-team\ndave\t@platform-team,@core-team\nvic\t@vault-team\nerin\t@platform-team\n" | save --force ($state | path join users.tsv)
  let auth = $work | path join auth.txt
  "alice /public.git\ncarol /public.git\nbob /vault.git\ndave /public.git\nvic /vault.git\nerin /public.git\n" | save $auth

  let job = job spawn { try { ^git-http $mirrors $port --auth $auth o+e> ($work | path join git-http.log) } }
  let base = $"127.0.0.1:($port)"
  let res = try {
    wait-for $"http://bob:x@($base)/vault.git"
    let groups = if $only == null { [G L C K B GC N R A H] } else { $only | split row "," | str trim }
    let res = cases $work $base $mono $state $pub $vlt $loop $groups $bench
    let fj = $forgejo | default ($root | path join .work.noindex forge bin forgejo) | path expand
    if F in $groups { $res | append (forge-cases $work $root $fj $forge_port) } else { $res }
  } catch {|e|
    stop $job $work
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  stop $job $work
  title "Results"
  print ($res | table --width 160)
  let failed = $res | where ($it.result | str starts-with "FAIL")
  if ($failed | is-not-empty) {
    error make {msg: $"failed cases: ($failed | get id | str join ', ')"}
  }
}

# Stop the git-http job of this run, then any git-http left on this work
# dir (a child of that job).
def stop [job: int, work: path] {
  job kill $job
  ps --long | where name == git-http and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
}

def cases [work: path, base: string, mono: path, state: path, pub: path, vlt: path, n: int, groups: list, bench: int] {
  let alice = $"http://alice:x@($base)/public.git"
  let carol = $"http://carol:x@($base)/public.git"
  mut results = []

  # Clones of alice (platform), carol (core) and a reader of the upstream.
  let clone = $work | path join alice
  ^git clone -q -b layer/platform/main $alice $clone
  let cc = $work | path join carol
  ^git clone -q -b layer/core/main $carol $cc
  let rd = $work | path join reader
  ^git clone -q $mono $rd

  if G in $groups { $results = $results | append (core-cases $work $base $mono $pub $vlt $clone $cc $rd) }
  if L in $groups { $results = $results | append (loop-case $mono $pub $clone $n) }
  if C in $groups { $results = $results | append (concurrency-cases $work $alice $mono $state $pub $vlt $clone $cc $rd) }
  if $bench > 0 { $results = $results | append (bench-case $work $alice $mono $state $pub $vlt $rd $bench) }
  if K in $groups {
    $results = $results | append (kill-cases $work $mono $state $pub $vlt $clone)
    $results = $results | append (lock-cases $work $mono $state $pub $vlt $clone)
  }
  if B in $groups { $results = $results | append (branch-cases $work $mono $state $pub $vlt $clone $rd) }
  if GC in $groups { $results = $results | append (gc-case $work $base $mono $state $pub $vlt) }
  if N in $groups {
    $results = $results | append (notify-case $mono $state $pub $vlt $cc $rd)
    $results = $results | append (bad-config-case $mono $state $pub $vlt $rd)
  }
  if R in $groups { $results = $results | append (review-cases $work $base $mono $state $pub $vlt $clone $cc $rd) }
  if A in $groups { $results = $results | append (final-cases $work $base $mono $state $pub $vlt $clone $cc $rd ("R" in $groups)) }
  if H in $groups { $results = $results | append (health-cases $work $base $mono $state $pub $vlt $clone) }
  $results
}

def core-cases [work: path, base: string, mono: path, pub: path, vlt: path, clone: path, cc: path, rd: path] {
  let alice = $"http://alice:x@($base)/public.git"
  let bob = $"http://bob:x@($base)/vault.git"
  mut results = []
  let h = hidden $mono
  print $"\nhidden objects in the upstream: vault ($h.vault | length), commits ($h.commits | length), root trees ($h.roots | length)"

  title "G1' alice clones platform from the public mirror; whole store check"
  let rows = [
    ({repo: "public.git (server store)"} | merge (store $pub $h))
    ({repo: "alice clone"} | merge (store $clone $h))
    ({repo: "vault.git (control)"} | merge (store $vlt $h))
  ]
  print ($rows | table --width 160)
  let g1 = (clean $rows.0) and (clean --client $rows.1) and $rows.2.vault_objects > 0
  $results = $results | append {id: "G1'", result: (verdict $g1)}

  title "G2' the mirror's own auth: other repos and paths"
  let refs = "/info/refs?service=git-upload-pack"
  let rows = [
    [case, url, expect];
    ["control: alice, public", $"http://alice:x@($base)/public.git($refs)", 200]
    ["control: bob, vault", $"http://bob:x@($base)/vault.git($refs)", 200]
    ["no user", $"http://($base)/public.git($refs)", 401]
    ["alice, vault", $"http://alice:x@($base)/vault.git($refs)", 403]
    ["alice, ../vault.git", $"http://alice:x@($base)/public.git/../vault.git($refs)", 403]
    ["alice, %2e%2e", $"http://alice:x@($base)/public.git/%2e%2e/vault.git($refs)", 403]
    ["alice, josh filter URL", $"http://alice:x@($base)/public.git:/vault.git($refs)", 403]
  ] | each {|r| {case: $r.case, expect: $r.expect, got: (status $r.url)} }
  print ($rows | table --width 160)
  $results = $results | append {id: "G2'", result: (verdict ($rows | all {|r| $r.got == $r.expect }))}

  title "G6' alice wants hidden objects by ID"
  let oids = [
    [what, oid];
    [blob (git-out -C $mono rev-parse main:vault/keys.txt)]
    [tree (git-out -C $mono rev-parse main:vault)]
    ["monorepo commit" (git-out -C $mono rev-parse main)]
    ["monorepo root tree" (git-out -C $mono rev-parse main^{tree})]
  ]
  let fresh = $work | path join g6-empty
  ^git init -q $fresh
  mut rows = []
  for cfg in [default allowAnySHA1InWant] {
    if $cfg != default { ^git -C $pub config uploadpack.allowAnySHA1InWant true }
    for o in $oids {
      for d in [[haves, dir]; [clone, $clone] [none, $fresh]] {
        let in_store = (^git -C $pub cat-file -e $o.oid | complete).exit_code == 0
        $rows = $rows | append ({config: $cfg, object: $o.what, haves: $d.haves, in_store: $in_store} | merge (want $d.dir $alice $o.oid))
      }
    }
  }
  ^git -C $pub config --unset uploadpack.allowAnySHA1InWant
  print ($rows | table --width 160)
  $results = $results | append {id: "G6'", result: (verdict ($rows | all {|r| not $r.received and not $r.in_store }))}

  title "G3' alice pushes a platform change to her mirror (push-back)"
  let vault_before = git-out -C $mono rev-parse main:vault
  cd $clone
  ^layer setup platform | ignore
  write platform/server.txt 'platform server via mirror'
  let t = timeit { push layer/platform/main "platform: via mirror" }
  let mine = git-out rev-parse HEAD
  let up = git-out -C $mono log -1 --format=%s main
  let changed = ^git -C $mono diff --name-only main~1 main | lines
  let mref = git-out -C $pub rev-parse layer/platform/main
  print $"  ($t); upstream: '($up)' changes ($changed | str join ', '); vault tree same: ((git-out -C $mono rev-parse main:vault) == $vault_before)"
  print $"  mirror ref = alice's commit \(no rewrite\): ($mref == $mine)"
  let g3 = $up == "platform: via mirror" and $changed == [platform/server.txt] and $mref == $mine and (git-out -C $mono rev-parse main:vault) == $vault_before
  $results = $results | append {id: "G3'", result: (verdict $g3)}

  title "R1 the other refs and the other audience refresh in the same push"
  let web_pub = git-out -C $pub rev-parse layer/platform/web/main
  let rows = [
    [ref, public, vault];
    [layer/platform/main $mref (git-out -C $vlt rev-parse layer/platform/main)]
    [layer/platform/web/main $web_pub (git-out -C $vlt rev-parse layer/platform/web/main)]
  ]
  let web_has = (git-out -C $pub show $"($web_pub):platform/server.txt") == "platform server via mirror"
  print ($rows | update public { str substring 0..11 } | update vault { str substring 0..11 } | table --width 160)
  print $"  platform/web of public has the change: ($web_has)"
  let r1 = ($rows | all {|r| $r.public == $r.vault }) and $web_has
  $results = $results | append {id: "R1 refresh", result: (verdict $r1)}

  title "G4'a identity: alice (@platform-team) edits sealed core/LICENSE"
  let main_before = git-out -C $mono rev-parse main
  write core/LICENSE 'license by alice'
  let r = push --no-verify layer/platform/main "platform: edit sealed"
  let a_refused = $r.exit_code != 0 and ($r.out =~ "E10") and ($r.out =~ "pusher owns @platform-team")
  let same = (git-out -C $mono rev-parse main) == $main_before and (git-out -C $pub rev-parse layer/platform/main) == $mref
  ^git reset -q --hard origin/layer/platform/main
  print "  carol (@core-team) makes the same edit:"
  cd $cc
  ^git pull -q --ff-only
  write core/LICENSE 'license by carol'
  let r = push layer/core/main "core: license"
  let c_ok = $r.exit_code == 0 and (git-out -C $mono show main:core/LICENSE) == "license by carol"
  print $"  alice refused with her identity: ($a_refused), nothing moved: ($same); carol lands: ($c_ok)"
  $results = $results | append {id: "G4'a E10 identity", result: (verdict ($a_refused and $same and $c_ok))}

  title "G4'b alice adds vault/new.txt in her platform clone (--no-verify)"
  cd $clone
  ^git pull -q --ff-only
  let main_before = git-out -C $mono rev-parse main
  mkdir vault
  write vault/new.txt 'from alice'
  let r = push --no-verify layer/platform/main "platform: try vault"
  let named = $r.out | lines | where ($it =~ 'mirror:|upstream:') | any {|l| $l =~ vault }
  let g4b = $r.exit_code != 0 and (git-out -C $mono rev-parse main) == $main_before and not $named
  print $"  refused: ($r.exit_code != 0), upstream unchanged: ((git-out -C $mono rev-parse main) == $main_before), message names vault: ($named)"
  ^git reset -q --hard origin/layer/platform/main
  $results = $results | append {id: "G4'b outside filter", result: (verdict $g4b)}

  title "G4'c S3 with the mirror identity: alice merges an orphan platform commit"
  let main_before = git-out -C $mono rev-parse main
  ^git switch -q --orphan orphan
  ^git clean -fdq
  mkdir platform
  write platform/orphan.txt 'orphan'
  ^git add platform/orphan.txt
  ^git commit -qnm "orphan"
  ^git switch -q -f layer/platform/main
  ^git merge -q --allow-unrelated-histories --no-edit -m "merge orphan" orphan
  let r = ^git push origin HEAD:layer/platform/main | complete
  let shown = $r.stderr | lines | where ($it =~ 'E[0-9]+\t|mirror:|upstream:|rejected') | str join "\n"
  print $"  push: exit ($r.exit_code)"
  print-lines "  push: " $shown
  let e12 = $r.exit_code != 0 and ($r.stderr =~ "E12") and not ($shown =~ vault)
  print $"  refused by E12, no vault in the message: ($e12), upstream unchanged: ((git-out -C $mono rev-parse main) == $main_before)"
  ^git reset -q --hard origin/layer/platform/main
  ^git branch -qD orphan
  $results = $results | append {id: "G4'c S3 identity", result: (verdict ($e12 and (git-out -C $mono rev-parse main) == $main_before))}

  title "G3'b bob (@vault-team) pushes a vault change to his mirror"
  let bc = $work | path join bob
  ^git clone -q -b layer/vault/main $bob $bc
  cd $bc
  let pub_refs = ^git -C $pub for-each-ref '--format=%(objectname)' refs/heads/layer | lines
  write vault/keys.txt 'rotated by bob'
  let r = push layer/vault/main "vault: rotate"
  let landed = (git-out -C $mono show main:vault/keys.txt) == "rotated by bob"
  let pub_same = (^git -C $pub for-each-ref '--format=%(objectname)' refs/heads/layer | lines) == $pub_refs
  print $"  lands: ($landed); public refs unchanged: ($pub_same)"
  $results = $results | append {id: "G3'b reader push", result: (verdict ($r.exit_code == 0 and $landed and $pub_same))}

  title "G5' a reader pushes one commit over vault/ and platform/ to the upstream"
  cd $rd
  ^git pull -q --ff-only
  write vault/keys.txt 'rotated keys'
  write platform/server.txt 'server for rotated keys'
  ^git add -A
  ^git commit -qm "reader: rotate vault keys, bump server"
  let r = with-env {LAYER_READERS: "@vault-team", LAYER_OWNERS: ""} { ^git push -q origin HEAD:main | complete }
  print $"  reader push \(local, upstream post-receive refreshes\): exit ($r.exit_code)"
  cd $clone
  ^git pull -q --ff-only
  let shown = ^git log -1 --format=%s --name-only HEAD | lines | compact --empty
  print-lines "  alice sees: " ($shown | str join "\n")
  let g5 = $r.exit_code == 0 and ($shown | first) =~ "rotate vault keys" and ($shown | skip 1) == [platform/server.txt]
  $results = $results | append {id: "G5'", result: (if $g5 { "PASS (known leak: message)" } else { "FAIL" })}
  $results
}

def loop-case [mono: path, pub: path, clone: path, n: int] {
  cd $clone
  ^git pull -q --ff-only
  mut results = []
  title $"L1 ($n) pushes in a row through the public mirror"
  mut times = []
  mut fails = 0
  for i in 1..$n {
    write platform/loop.txt $"loop ($i)"
    ^git add platform/loop.txt
    ^git commit -qm $"loop ($i)"
    let t0 = date now
    let r = ^git push -q origin HEAD:layer/platform/main | complete
    $times = $times | append (((date now) - $t0) / 1ms)
    if $r.exit_code != 0 {
      $fails += 1
      print-lines $"  push ($i): " $r.stderr
    }
  }
  let up_loop = ^git -C $mono log --format=%s -n $n main | lines | where ($it | str starts-with "loop ") | length
  let tip_ok = (git-out -C $pub rev-parse layer/platform/main) == (git-out rev-parse HEAD)
  let packs = ls ($pub | path join objects pack) | where name =~ '\.pack$' | length
  let loose = ^git -C $pub count-objects | str trim
  print $"  failed pushes: ($fails); loop commits on upstream main: ($up_loop); mirror tip = local: ($tip_ok)"
  print $"  push time ms: min ($times | math min | math round), median ($times | math median | math round), max ($times | math max | math round)"
  print $"  public.git: ($packs) packs, ($loose)"
  $results = $results | append {id: $"L1 ($n) pushes", result: (verdict ($fails == 0 and $up_loop == $n and $tip_ok))}
  $results
}

def concurrency-cases [work: path, alice: string, mono: path, state: path, pub: path, vlt: path, clone: path, cc: path, rd: path] {
  mut results = []
  title "C1 alice (platform) and carol (core) push at the same time"
  cd $cc
  ^git pull -q --ff-only
  write core/conf.d/10-core.conf 'core conf by carol'
  ^git commit -qam "core: conf"
  cd $clone
  write platform/server.txt 'platform server, concurrent'
  ^git commit -qam "platform: concurrent"
  let rows = [[who, dir, ref]; [alice $clone layer/platform/main] [carol $cc layer/core/main]] | par-each {|p|
    let r = ^git -C $p.dir push -q origin $"HEAD:($p.ref)" | complete
    let why = $r.stderr | lines | where ($it =~ 'mirror:') | str join " " | str replace -r '.*mirror: ' ''
    {who: $p.who, exit: $r.exit_code, refusal: $why}
  } | sort-by who
  print ($rows | table --width 160)
  let lock_left = lock-left $state
  let subjects = ^git -C $mono log --format=%s -n 3 main | lines
  let tips_ok = tips-ok $state [$pub $vlt]
  # Each push lands, or is refused as "behind" (the other push changed its
  # filtered history first). Never both refused, never a stale mirror.
  let ok_rows = $rows | all {|r| $r.exit == 0 or ($r.refusal =~ "behind") }
  let landed = $rows | where exit == 0 | get who
  let in_up = $landed | all {|w| if $w == alice { "platform: concurrent" in $subjects } else { "core: conf" in $subjects } }
  print $"  lock left: ($lock_left); mirror refs = filtered tips: ($tips_ok); landed: ($landed | str join ', ')"
  $results = $results | append {id: "C1 concurrent", result: (verdict ($ok_rows and ($landed | is-not-empty) and $in_up and not $lock_left and $tips_ok))}
  ^git fetch -q
  ^git reset -q --hard origin/layer/platform/main

  let reader = {LAYER_READERS: "@vault-team", LAYER_OWNERS: ""}
  title "C2 alice pushes to main and to release/c2 at the same time (different branches)"
  cd $rd
  ^git fetch -q origin
  let r = with-env $reader { ^git push -q origin origin/main:refs/heads/release/c2 | complete }
  let rc = $work | path join alice-c2
  ^git clone -q -b layer/platform/release/c2 $alice $rc
  cd $clone
  ^git pull -q --ff-only
  write platform/server.txt 'c2 main'
  ^git commit -qam "platform: c2 main"
  cd $rc
  write platform/server.txt 'c2 release'
  ^git commit -qam "platform: c2 release"
  # Each push-back stops at a test point while it holds its branch lock.
  # Two waiters at once prove the two branch locks do not exclude each
  # other; with one lock for all branches the second never arrives.
  let bl = c-barrier $state branch-locked [[who, dir, ref]; [main $clone layer/platform/main] [release $rc layer/platform/release/c2]]
  let rows = $bl.rows
  print ($rows | table --width 160)
  let landed = (count-subject $mono main "platform: c2 main") == 1 and (count-subject $mono release/c2 "platform: c2 release") == 1
  let tips = tips-ok $state [$pub $vlt]
  print $"  both branch locks held at once: ($bl.both); both landed: ($landed); mirror refs = filtered tips: ($tips); lock left: (lock-left $state)"
  let ok = $r.exit_code == 0 and ($rows | all {|x| $x.exit == 0 }) and $landed and $bl.both and $tips and not (lock-left $state)
  $results = $results | append {id: "C2 two branches", result: (verdict $ok)}
  cd $rd
  let r = with-env $reader { ^git push -q origin :release/c2 | complete }
  if $r.exit_code != 0 { error make {msg: "C2: cannot delete release/c2"} }
  # The deleted branch leaves readable, unreachable objects (as B4); gc
  # removes them, so later store checks stay strict.
  ^nu ($env.FILE_PWD | path join audience-mirror.nu) gc --state $state | ignore

  title "C5 pushes to main and to release/c5 at the same time: the two refreshes overlap"
  cd $rd
  ^git fetch -q origin
  let r = with-env $reader { ^git push -q origin origin/main:refs/heads/release/c5 | complete }
  let rc = $work | path join alice-c5
  ^git clone -q -b layer/platform/release/c5 $alice $rc
  cd $clone
  ^git pull -q --ff-only
  write platform/server.txt 'c5 main'
  ^git commit -qam "platform: c5 main"
  cd $rc
  write platform/server.txt 'c5 release'
  ^git commit -qam "platform: c5 release"
  # Each branch refresh stops at a test point while it holds its refresh
  # lock. Two waiters at once prove the two rounds run in parallel; with
  # one refresh at a time the second never arrives.
  let bl = c-barrier $state refresh-held [[who, dir, ref]; [main $clone layer/platform/main] [release $rc layer/platform/release/c5]]
  let rows = $bl.rows
  print ($rows | table --width 160)
  let landed = (count-subject $mono main "platform: c5 main") == 1 and (count-subject $mono release/c5 "platform: c5 release") == 1
  let tips = tips-ok $state [$pub $vlt]
  print $"  both refresh rounds held at once: ($bl.both); both landed: ($landed); mirror refs = filtered tips: ($tips); lock left: (lock-left $state)"
  let ok = $r.exit_code == 0 and ($rows | all {|x| $x.exit == 0 }) and $landed and $bl.both and $tips and not (lock-left $state)
  $results = $results | append {id: "C5 parallel refresh", result: (verdict $ok)}
  cd $rd
  let r = with-env $reader { ^git push -q origin :release/c5 | complete }
  if $r.exit_code != 0 { error make {msg: "C5: cannot delete release/c5"} }
  ^nu ($env.FILE_PWD | path join audience-mirror.nu) gc --state $state | ignore

  title "C3 two clones push the same layer of the same branch at the same time"
  let a2 = $work | path join alice2
  ^git clone -q -b layer/platform/main $alice $a2
  cd $clone
  ^git pull -q --ff-only
  write platform/c3-a.txt 'c3 a'
  ^git add -A
  ^git commit -qm "platform: c3 a"
  cd $a2
  write platform/c3-b.txt 'c3 b'
  ^git add -A
  ^git commit -qm "platform: c3 b"
  let rows = [[who, dir]; [a $clone] [b $a2]] | par-each {|p|
    let r = ^git -C $p.dir push -q origin HEAD:layer/platform/main | complete
    {who: $p.who, dir: $p.dir, exit: $r.exit_code, refusal: ($r.stderr | lines | where ($it =~ 'mirror:') | str join " " | str replace -r '.*mirror: ' '')}
  } | sort-by who
  print ($rows | reject dir | table --width 160)
  # One lands. The other lands too, or is refused as behind; then it
  # rebases and pushes again. No commit is lost or doubled.
  let one = ($rows | where exit == 0 | length) >= 1 and ($rows | all {|x| $x.exit == 0 or ($x.refusal =~ "behind") })
  mut retry = 0
  for x in ($rows | where exit != 0) {
    cd $x.dir
    ^git pull -q --rebase
    let r = ^git push -q origin HEAD:layer/platform/main | complete
    print $"  ($x.who) rebases and pushes again: exit ($r.exit_code)"
    $retry = $retry + $r.exit_code
  }
  let once = (count-subject $mono main "platform: c3 a") == 1 and (count-subject $mono main "platform: c3 b") == 1
  let tips = tips-ok $state [$pub $vlt]
  print $"  each commit once on upstream main: ($once); mirror refs = filtered tips: ($tips); lock left: (lock-left $state)"
  $results = $results | append {id: "C3 same branch", result: (verdict ($one and $retry == 0 and $once and $tips and not (lock-left $state)))}

  title "C4 alice pushes while a refresh runs"
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let log = $work | path join c4-refresh.nuon
  rm -f ($state | path join test-delayed) $log
  "refresh-before-push 4" | save --force ($state | path join test-delay)
  job spawn { ^nu $script refresh --state $state | complete | to nuon | save-atomic $log } | ignore
  wait-file ($state | path join test-delayed)
  cd $clone
  ^git pull -q --ff-only
  write platform/server.txt 'c4'
  ^git commit -qam "platform: c4"
  let t0 = date now
  let p = ^git push origin HEAD:layer/platform/main | complete
  let ms = ((date now) - $t0) / 1ms | math round
  wait-file $log
  let rf = open $log
  print-lines "  refresh: " ($rf.stderr | str trim)
  print $"  push: exit ($p.exit_code) in ($ms) ms; refresh: exit ($rf.exit_code)"
  # A fresh build from the same upstream gives the same mirror refs.
  let fresh = $work | path join c4-fresh
  mkdir $fresh
  ^nu $script build public --readers "" --upstream $mono --state ($fresh | path join state) --out ($fresh | path join public.git) | ignore
  ^nu $script build vault --readers "@vault-team" --upstream $mono --state ($fresh | path join state) --out ($fresh | path join vault.git) | ignore
  let refs = {|m| ^git -C $m for-each-ref '--format=%(refname) %(objectname)' refs/heads/layer | lines }
  let same = (do $refs $pub) == (do $refs ($fresh | path join public.git)) and (do $refs $vlt) == (do $refs ($fresh | path join vault.git))
  let landed = (count-subject $mono main "platform: c4") == 1
  print $"  landed: ($landed); mirror refs = fresh build: ($same); lock left: (lock-left $state)"
  $results = $results | append {id: "C4 push during refresh", result: (verdict ($p.exit_code == 0 and $rf.exit_code == 0 and $landed and $same and not (lock-left $state)))}
  $results
}

# T1: `n` pushes of one layer, half to main and half to release/t1, from
# two clones in parallel. Each clone pushes in a row.
def bench-case [work: path, alice: string, mono: path, state: path, pub: path, vlt: path, rd: path, n: int] {
  let reader = {LAYER_READERS: "@vault-team", LAYER_OWNERS: ""}
  title $"T1 throughput: ($n) pushes, two branches in parallel"
  cd $rd
  ^git fetch -q origin
  with-env $reader { ^git push -q origin origin/main:refs/heads/release/t1 }
  let k = $n // 2
  let dirs = [[who, branch, dir]; [main main ($work | path join t1-main)] [rel release/t1 ($work | path join t1-rel)]]
  for d in $dirs { ^git clone -q -b $"layer/platform/($d.branch)" $alice $d.dir }
  let t0 = date now
  let rows = $dirs | par-each {|d|
    cd $d.dir
    mut times = []
    mut fails = 0
    for i in 1..$k {
      write platform/t1.txt $"t1 ($d.who) ($i)"
      ^git add platform/t1.txt
      ^git commit -qm $"t1 ($d.who) ($i)"
      let s = date now
      let r = ^git push -q origin $"HEAD:layer/platform/($d.branch)" | complete
      $times = $times | append (((date now) - $s) / 1ms)
      if $r.exit_code != 0 { $fails += 1; print-lines $"  ($d.who) ($i): " $r.stderr }
    }
    let landed = ^git -C $mono log --format=%s $d.branch | lines | where ($it | str starts-with $"t1 ($d.who) ") | length
    {who: $d.who, fails: $fails, landed: $landed, median_ms: ($times | math median | math round), max_ms: ($times | math max | math round)}
  }
  let wall = ((date now) - $t0) / 1sec
  print ($rows | table --width 160)
  print $"  ($k * 2) pushes in ($wall | math round --precision 1) s: (($k * 2) / $wall | math round --precision 2) pushes/s"
  with-env $reader { ^git push -q origin :release/t1 }
  let ok = ($rows | all {|r| $r.fails == 0 and $r.landed == $k }) and (tips-ok $state [$pub $vlt])
  {id: $"T1 ($k * 2) pushes", result: $"(verdict $ok) \(($wall | math round --precision 1) s\)"}
}

# Records of `layer notify list` on the upstream for these reader names.
def notify-records [mono: path, readers: string] {
  with-env {LAYER_READERS: $readers} { ^layer --repo $mono notify list } | lines
}

# N1 (spec §8 rule 10): carol (core, public mirror) deletes a core file
# that only vault overrides. The upstream accepts it and tells carol
# nothing; the owners of vault get a record. The vault view is broken,
# but the vault mirror still refreshes and builds.
def notify-case [mono: path, state: path, pub: path, vlt: path, cc: path, rd: path] {
  title "N1 carol breaks only the hidden vault layer through the public mirror"
  let vault = {LAYER_READERS: "@vault-team", LAYER_OWNERS: "@vault-team"}
  cd $rd
  ^git pull -q --ff-only
  write core/n1.txt 'n1'
  let blob = git-out hash-object core/n1.txt
  mkdir vault/.layer/tree/core
  write vault/.layer/tree/core/n1.txt 'vault n1'
  $"(open --raw vault/.layer/contrib.toml | str trim)\n\n[[override]]\npath = \"core/n1.txt\"\nfrom = \"core\"\nbase = \"($blob)\"\n" | save --force vault/.layer/contrib.toml
  ^git add -A
  ^git commit -qm "vault: override core/n1.txt"
  let r0 = with-env $vault { ^git push -q origin HEAD:main | complete }
  let before = notify-records $mono "@vault-team" | length

  cd $cc
  ^git pull -q --ff-only
  ^git rm -q core/n1.txt
  let r = push layer/core/main "core: drop n1"
  let named = $r.out =~ 'vault|hidden|E4|E8|W2'
  let landed = (git-out -C $mono log -1 --format=%s main) == "core: drop n1"
  let records = notify-records $mono "@vault-team" | skip $before
  let others = notify-records $mono ""
  let check = ^layer --repo $mono check | complete
  let view = ^layer --repo $mono view vault | complete
  print $"  reader setup push: exit ($r0.exit_code); carol: exit ($r.exit_code), lands: ($landed), output names the hidden layer: ($named)"
  print-lines "  vault records: " ($records | str join "\n")
  print $"  records for a non-reader: ($others | length); check exit ($check.exit_code); view vault exit ($view.exit_code)"
  let carol_ok = $r0.exit_code == 0 and $r.exit_code == 0 and $landed and not $named
  let notified = ($records | length) > 0 and ($records | all {|l| ($l | split row "\t" | get 5) == "vault" }) and ($others | is-empty)
  let broken = $check.stdout =~ "E4\tvault\tcore/n1.txt" and $view.exit_code != 0

  # The vault mirror has the new commit, and a build of it still succeeds.
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let b = ^nu $script build vault --readers "@vault-team" --upstream $mono --state $state --out $vlt | complete
  let vtip = git-out -C $vlt log -1 --format=%s layer/vault/main
  let gone = (^git -C $vlt cat-file -e layer/vault/main:core/n1.txt | complete).exit_code != 0
  print $"  vault build: exit ($b.exit_code); vault mirror tip: '($vtip)', core/n1.txt gone: ($gone); tips ok: (tips-ok $state [$pub $vlt])"
  let mirror_ok = $b.exit_code == 0 and $vtip == "core: drop n1" and $gone and (tips-ok $state [$pub $vlt])

  # carol puts the file back: the fix lands and adds no record.
  write core/n1.txt 'n1'
  let f = push layer/core/main "core: n1 back"
  let fixed = $f.exit_code == 0 and (notify-records $mono "@vault-team" | length) == ($before + ($records | length))
  print $"  fix: exit ($f.exit_code), no new record: ($fixed)"
  [{id: "N1 hidden breakage", result: (verdict ($carol_ok and $notified and $broken and $mirror_ok and $fixed))}]
}

# N2 (spec §2 rule 9): a vault/LAYER.toml with a byte that is not UTF-8.
# The upstream refuses the push of a reader (E8). An operator writes it
# without the hook: then no audience gets vault, and the public mirror
# holds no vault object. The operator fix brings vault back.
def bad-config-case [mono: path, state: path, pub: path, vlt: path, rd: path] {
  title "N2 a bad vault/LAYER.toml hides vault from every audience"
  let vault = {LAYER_READERS: "@vault-team", LAYER_OWNERS: "@vault-team"}
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let build = {||
    let p = ^nu $script build public --readers "" --upstream $mono --state $state --out $pub | complete
    let v = ^nu $script build vault --readers "@vault-team" --upstream $mono --state $state --out $vlt | complete
    $p.exit_code == 0 and $v.exit_code == 0
  }
  cd $rd
  ^git pull -q --ff-only
  let good = open --raw vault/LAYER.toml | into binary
  [0x[23 20 ff 0a] $good] | bytes collect | save --raw --force vault/LAYER.toml
  ^git commit -qam "vault: bad config"
  let r = with-env $vault { ^git push origin HEAD:main | complete }
  let refused = $r.exit_code != 0 and ($r.stderr =~ "E8\tvault\tvault/LAYER.toml")
  ^git -C $mono fetch -q $rd "+HEAD:refs/heads/main"
  let built = do $build
  let vault_refs = {|m| mirror-refs $m | where ($it =~ '^layer/vault/') }
  let s = store $pub (hidden $mono)
  let hidden_ok = (do $vault_refs $pub | is-empty) and (do $vault_refs $vlt | is-empty) and (clean $s)
  print $"  reader push: exit ($r.exit_code), E8 shown: ($refused); builds ok: ($built)"
  print $"  vault refs: public (do $vault_refs $pub | length), vault (do $vault_refs $vlt | length)"
  print ($s | table --width 160)

  $good | save --raw --force vault/LAYER.toml
  ^git commit -qam "vault: fix config"
  ^git -C $mono fetch -q $rd "+HEAD:refs/heads/main"
  let rebuilt = do $build
  let back = ("layer/vault/main" in (mirror-refs $vlt)) and (do $vault_refs $pub | is-empty) and (clean (store $pub (hidden $mono))) and (tips-ok $state [$pub $vlt])
  print $"  after the fix: builds ok: ($rebuilt), vault back and public clean: ($back)"
  [{id: "N2 bad config", result: (verdict ($refused and $built and $hidden_ok and $rebuilt and $back))}]
}

# Review refs of a repo (topics and approvals).
def review-refs [repo: path] {
  ^git -C $repo for-each-ref '--format=%(refname)' refs/review/ refs/review-approvals/ | lines
}

# The creator record of a topic in the mirror state, or "".
def creator-of [state: path, audience: string, topic: string] {
  let enc = {|n| $n | str replace --all "%" "%25" | str replace --all "/" "%2F" }
  let f = $state | path join review (do $enc $audience) (do $enc $topic)
  ^readlink $f | complete | get stdout | str trim
}

def approval-ref [topic: string, user: string] {
  $"($topic | str replace 'refs/review/' 'refs/review-approvals/')/($user)"
}

# Fetch the tip of a topic in `dir` and push it as the approval of `user`.
def approve [dir: path, url: string, topic: string, user: string] {
  ^git -C $dir fetch -q $url $topic
  let r = ^git -C $dir push $url $"FETCH_HEAD:(approval-ref $topic $user)" | complete
  print $"  approve by ($user): exit ($r.exit_code)"
  print-lines "  approve: " ($r.stderr | lines | where ($it =~ 'mirror:|rejected') | str join "\n")
  $r
}

# Merge a topic: `git push -o review=merge <url> :<topic>`.
def merge-topic [dir: path, url: string, topic: string] {
  let t0 = date now
  let r = ^git -C $dir push -o review=merge $url $":($topic)" | complete
  let ms = ((date now) - $t0) / 1ms | math round
  print $"  merge: exit ($r.exit_code) in ($ms) ms"
  print-lines "  merge: " ($r.stderr | lines | where ($it =~ 'mirror:|upstream:|rejected|->') | str join "\n")
  $r
}

# Rows of review/ci.tsv: `time audience topic author head result kind ms`.
def ci-lines [state: path] {
  let f = $state | path join review ci.tsv
  if ($f | path exists) { open --raw $f | lines | where ($it | is-not-empty) | each { split row "\t" } } else { [] }
}

# Result of the last trusted CI run (a merge).
def last-ci [state: path] {
  ci-lines $state | where {|c| ($c | get -o 6 | default merge) == merge } | last 1 | get -o 0.5 | default ""
}

# The audience CI result of a topic tip (kind `topic`) and its time in ms,
# waiting up to 60 s for the background run.
def topic-ci [state: path, topic: string, head: string] {
  for i in 1..600 {
    let r = ci-lines $state | where {|c| ($c | length) > 7 and $c.2 == $topic and $c.4 == $head and $c.6 == topic }
    if ($r | is-not-empty) { return {result: ($r | last | get 5), ms: ($r | last | get 7 | into int)} }
    sleep 100ms
  }
  {result: none, ms: 0}
}

def creator-path [state: path, audience: string, topic: string] {
  let enc = {|n| $n | str replace --all "%" "%25" | str replace --all "/" "%2F" }
  $state | path join review (do $enc $audience) (do $enc $topic)
}

# Make the creator record of a topic look unused since 2020 (`review gc`).
def age-topic [state: path, topic: string] {
  ^touch -h -t 202001010000 (creator-path $state public $topic)
}

# Push HEAD of the current directory to a topic, with --force.
def force-push [ref: string] {
  let r = ^git push -f origin $"HEAD:($ref)" | complete
  print $"  push -f: exit ($r.exit_code)"
  print-lines "  push -f: " ($r.stderr | lines | where ($it =~ 'mirror:|rejected') | str join "\n")
  $r
}

# RV1-RV12 (group R, docs/secret-layers.md §10, option a2): review topics
# on the audience mirror, approvals by owners, the merge through the
# push-back with trusted CI, and the isolation of review refs. Users: alice
# (@platform-team), dave (@platform-team, @core-team) and carol
# (@core-team) on the public mirror; bob and vic (@vault-team) on vault.
def review-cases [work: path, base: string, mono: path, state: path, pub: path, vlt: path, clone: path, cc: path, rd: path] {
  let alice = $"http://alice:x@($base)/public.git"
  let dave = $"http://dave:x@($base)/public.git"
  let bob = $"http://bob:x@($base)/vault.git"
  let vic = $"http://vic:x@($base)/vault.git"
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let t1 = "refs/review/layer/platform/main/r1"
  let dd = $work | path join dave
  ^git clone -q -b layer/platform/main $dave $dd
  mut results = []

  title "RV1 alice pushes a review topic: the mirror stores it, nothing goes upstream"
  cd $clone
  ^git switch -q layer/platform/main
  ^git pull -q --ff-only
  let up = git-out -C $mono rev-parse main
  let lref = git-out -C $pub rev-parse layer/platform/main
  let vrefs = ^git -C $vlt for-each-ref | complete | get stdout
  write platform/review.txt 'r1'
  let r = push $t1 "platform: review r1"
  let tip = git-out rev-parse HEAD
  let stored = (git-out -C $pub rev-parse $t1) == $tip
  let same = (git-out -C $mono rev-parse main) == $up and (git-out -C $pub rev-parse layer/platform/main) == $lref and (^git -C $vlt for-each-ref | complete | get stdout) == $vrefs
  let who = creator-of $state public $t1
  print $"  stored: ($stored); upstream, layer ref and vault mirror unchanged: ($same); creator record: ($who)"
  $results = $results | append {id: "RV1 topic stored", result: (verdict ($r.exit_code == 0 and $stored and $same and $who == alice))}

  title "RV2 alice pushes a topic for a layer that her audience cannot read"
  let r = ^git push origin HEAD:refs/review/layer/vault/main/r2 | complete
  print-lines "  " ($r.stderr | lines | where ($it =~ 'mirror:') | str join "\n")
  let ok = $r.exit_code != 0 and ($r.stderr =~ "not a review ref of this mirror") and (review-refs $pub | where ($it =~ vault) | is-empty)
  $results = $results | append {id: "RV2 wrong layer", result: (verdict $ok)}

  title "RV3 alice pushes a topic that does not descend from the layer ref"
  ^git switch -q -c r3 HEAD~2
  write platform/r3.txt 'r3'
  let r = push refs/review/layer/platform/main/r3 "platform: r3 old base"
  ^git switch -q layer/platform/main
  ^git branch -qD r3
  let ok = $r.exit_code != 0 and ($r.out =~ "must descend") and (review-refs $pub | where ($it =~ '/r3$') | is-empty) and (creator-of $state public refs/review/layer/platform/main/r3) == ""
  $results = $results | append {id: "RV3 not a descendant", result: (verdict $ok)}

  title "RV4 dave moves and deletes alice's topic"
  cd $dd
  ^git fetch -q origin $t1
  ^git switch -q --detach FETCH_HEAD
  write platform/review.txt 'dave'
  let r1 = push $t1 "platform: dave moves r1"
  let r2 = ^git push origin $":($t1)" | complete
  print-lines "  delete: " ($r2.stderr | lines | where ($it =~ 'mirror:') | str join "\n")
  ^git switch -q layer/platform/main
  let ok = $r1.exit_code != 0 and ($r1.out =~ "only the user who created") and $r2.exit_code != 0 and ($r2.stderr =~ "only the user who created") and (git-out -C $pub rev-parse $t1) == $tip
  $results = $results | append {id: "RV4 other user moves", result: (verdict $ok)}

  title "RV5 approvals by a non-owner, under another name, and by the author"
  let c1 = approve $cc $"http://carol:x@($base)/public.git" $t1 carol
  let c2 = approve $cc $"http://carol:x@($base)/public.git" $t1 dave
  let c3 = approve $clone $alice $t1 alice
  let ok = $c1.exit_code != 0 and ($c1.stderr =~ "only an owner of layer platform") and $c2.exit_code != 0 and ($c2.stderr =~ "your own user name") and $c3.exit_code != 0 and ($c3.stderr =~ "author of a topic cannot approve") and (review-refs $pub | where ($it starts-with refs/review-approvals/) | is-empty)
  $results = $results | append {id: "RV5 non-owner approval", result: (verdict $ok)}

  title "RV6 dave (owner) approves; a new push to the topic drops the approval"
  let a1 = approve $dd $dave $t1 dave
  let at_tip = (git-out -C $pub rev-parse (approval-ref $t1 dave)) == $tip
  cd $clone
  write platform/review.txt 'r1 v2'
  let r = push $t1 "platform: review r1 v2"
  let tip = git-out rev-parse HEAD
  let gone = review-refs $pub | where ($it starts-with refs/review-approvals/) | is-empty
  let list = ^nu $script review list --state $state --audience public | complete
  print $list.stdout
  print $"  approval at the tip: ($at_tip); approval gone after the new push: ($gone)"
  $results = $results | append {id: "RV6 approval invalidated", result: (verdict ($a1.exit_code == 0 and $at_tip and $r.exit_code == 0 and $gone and $list.exit_code == 0))}

  title "RV7 alice merges without an approval"
  let m = merge-topic $clone $alice $t1
  let ok = $m.exit_code != 0 and ($m.stderr =~ "no approval by an owner") and (git-out -C $mono rev-parse main) == $up and (git-out -C $pub rev-parse $t1) == $tip
  $results = $results | append {id: "RV7 merge, no approval", result: (verdict $ok)}

  title "RV8 dave approves the new tip; alice merges: trusted CI passes, the push-back lands (M1)"
  let a2 = approve $dd $dave $t1 dave
  let m = merge-topic $clone $alice $t1
  let subjects = ^git -C $mono log --format=%s -n 2 main | lines
  let landed = $subjects == ["platform: review r1 v2" "platform: review r1"]
  let no_rewrite = (git-out -C $pub rev-parse layer/platform/main) == $tip
  let vault_has = (git-out -C $vlt show layer/platform/main:platform/review.txt) == "r1 v2"
  let tips = tips-ok $state [$pub $vlt]
  let cleaned = (review-refs $pub | is-empty) and (creator-of $state public $t1) == ""
  let ci = last-ci $state
  print $"  landed: ($landed); public ref = alice's commit: ($no_rewrite); vault mirror has it: ($vault_has); tips ok: ($tips); topic and approval gone: ($cleaned); CI: ($ci)"
  let ok = $a2.exit_code == 0 and $m.exit_code == 0 and $landed and $no_rewrite and $vault_has and $tips and $cleaned and $ci == pass and not (lock-left $state)
  $results = $results | append {id: "RV8 merge, CI pass, M1", result: (verdict $ok)}

  title "RV9 a topic that edits sealed core/LICENSE: approved, merge refused by trusted CI"
  let t9 = "refs/review/layer/platform/main/r9"
  ^git fetch -q origin
  ^git reset -q --hard origin/layer/platform/main
  write core/LICENSE 'license by alice r9'
  let r = push --no-verify $t9 "platform: r9 edit sealed"
  let a9 = approve $dd $dave $t9 dave
  let up = git-out -C $mono rev-parse main
  let m = merge-topic $clone $alice $t9
  let refused = $m.exit_code != 0 and ($m.stderr =~ "trusted CI failed") and ($m.stderr =~ "E10") and not ($m.stderr =~ "upstream:")
  let same = (git-out -C $mono rev-parse main) == $up and (git-out -C $pub rev-parse $t9) == (git-out rev-parse HEAD)
  let ci = last-ci $state
  let d = ^git push origin $":($t9)" | complete
  let cleaned = (review-refs $pub | is-empty) and (creator-of $state public $t9) == ""
  ^git reset -q --hard origin/layer/platform/main
  print $"  refused by CI: ($refused); nothing pushed: ($same); CI: ($ci); alice deletes the topic: exit ($d.exit_code), refs and record gone: ($cleaned)"
  let ok = $r.exit_code == 0 and $a9.exit_code == 0 and $refused and $same and ($ci starts-with fail) and $d.exit_code == 0 and $cleaned
  $results = $results | append {id: "RV9 merge, CI fails", result: (verdict $ok)}

  title "RV9b carol's core topic includes the hidden vault layer: trusted CI fails redacted, the full text goes to ci-notify.tsv"
  let t9b = "refs/review/layer/core/main/r9b"
  let notify_file = $state | path join review ci-notify.tsv
  let ci_before = if ($notify_file | path exists) { open --raw $notify_file | lines | length } else { 0 }
  cd $cc
  ^git pull -q --ff-only
  open --raw core/LAYER.toml | str replace 'include  = []' 'include  = ["vault"]' | save --force core/LAYER.toml
  let r = push $t9b "core: r9b includes vault"
  let a9b = approve $dd $dave $t9b dave
  let up = git-out -C $mono rev-parse main
  let m = merge-topic $cc $"http://carol:x@($base)/public.git" $t9b
  let rec = if ($notify_file | path exists) { open --raw $notify_file | lines | skip $ci_before } else { [] }
  let full = $rec | where ($it starts-with "refused\t") | each { split row "\t" }
  let failed = $m.exit_code != 0 and ($m.stderr =~ "trusted CI failed") and ($m.stderr =~ "E11") and not ($m.stderr =~ 'vault')
  let same = (git-out -C $mono rev-parse main) == $up
  let logged = ($full | length) == 1 and ($full | all {|f| $f.4 == E11 and $f.5 == core and ($f.8 =~ 'vault') and ($f | get -o 9) == vault })
  let d = ^git push origin $":($t9b)" | complete
  ^git reset -q --hard origin/layer/core/main
  print $"  refused by CI, redacted: ($failed); nothing pushed: ($same); CI: (last-ci $state); new CI notify lines: ($rec | length), refused: ($full | length), full text: ($logged); topic deleted: exit ($d.exit_code)"
  let ok = $r.exit_code == 0 and $a9b.exit_code == 0 and $failed and $same and ((last-ci $state) starts-with fail) and $logged and $d.exit_code == 0
  $results = $results | append {id: "RV9b merge, CI fails redacted, refused record", result: (verdict $ok)}

  title "RV10 carol's core topic breaks only the hidden vault layer: bob cannot see it, CI passes, vault owners get a record"
  let vault_id = {LAYER_READERS: "@vault-team", LAYER_OWNERS: "@vault-team"}
  cd $rd
  ^git pull -q --ff-only
  write core/r10.txt 'r10'
  let blob = git-out hash-object core/r10.txt
  mkdir vault/.layer/tree/core
  write vault/.layer/tree/core/r10.txt 'vault r10'
  $"(open --raw vault/.layer/contrib.toml | str trim)\n\n[[override]]\npath = \"core/r10.txt\"\nfrom = \"core\"\nbase = \"($blob)\"\n" | save --force vault/.layer/contrib.toml
  ^git add -A
  ^git commit -qm "vault: override core/r10.txt"
  let r0 = with-env $vault_id { ^git push -q origin HEAD:main | complete }
  let t10 = "refs/review/layer/core/main/r10"
  cd $cc
  ^git pull -q --ff-only
  ^git rm -q core/r10.txt
  let r = push $t10 "core: drop r10"
  let br = $work | path join bob-r
  ^git clone -q -b layer/vault/main $bob $br
  let bob_sees = ^git -C $br ls-remote $bob 'refs/review/*' | str trim
  let ba = ^git -C $br push $bob $"HEAD:(approval-ref $t10 bob)" | complete
  print-lines "  bob approves in vault.git: " ($ba.stderr | lines | where ($it =~ 'mirror:') | str join "\n")
  let a10 = approve $dd $dave $t10 dave
  let before = notify-records $mono "@vault-team" | length
  let notify_file = $state | path join review ci-notify.tsv
  let ci_before = if ($notify_file | path exists) { open --raw $notify_file | lines | length } else { 0 }
  let m = merge-topic $cc $"http://carol:x@($base)/public.git" $t10
  let named = $m.stderr =~ 'vault|hidden|E4|W2'
  let landed = (git-out -C $mono log -1 --format=%s main) == "core: drop r10"
  let ci_rec = if ($notify_file | path exists) { open --raw $notify_file | lines | skip $ci_before } else { [] }
  let up_rec = notify-records $mono "@vault-team" | skip $before
  let tips = tips-ok $state [$pub $vlt]
  print $"  reader setup: exit ($r0.exit_code); bob sees review refs: ($bob_sees | is-not-empty); bob's approval refused: ($ba.exit_code != 0)"
  print $"  merge output names the hidden layer: ($named); landed: ($landed); CI: (last-ci $state); CI notify records: ($ci_rec | length); upstream notify records: ($up_rec | length); tips ok: ($tips)"
  let hidden_ok = ($ci_rec | is-not-empty) and ($ci_rec | all {|l| ($l | split row "\t" | get 5) == vault }) and ($up_rec | is-not-empty)
  let ok = $r0.exit_code == 0 and $r.exit_code == 0 and ($bob_sees | is-empty) and $ba.exit_code != 0 and $a10.exit_code == 0 and $m.exit_code == 0 and not $named and $landed and (last-ci $state) == pass and $hidden_ok and $tips
  $results = $results | append {id: "RV10 hidden layer", result: (verdict $ok)}
  # The reader puts the file back: the vault view is whole again.
  cd $rd
  ^git pull -q --ff-only
  write core/r10.txt 'r10'
  ^git add -A
  ^git commit -qm "core: r10 back"
  let fix = with-env $vault_id { ^git push -q origin HEAD:main | complete }
  if $fix.exit_code != 0 { error make {msg: "RV10: cannot restore core/r10.txt"} }

  title "RV11 bob pushes a vault topic, vic approves it (left open for A1)"
  let t11 = "refs/review/layer/vault/main/r11"
  cd $br
  ^git pull -q --ff-only
  write vault/keys.txt 'r11 keys'
  let r = push $t11 "vault: r11"
  let a11 = approve $br $vic $t11 vic
  let ok = $r.exit_code == 0 and $a11.exit_code == 0 and (review-refs $vlt | length) == 2
  $results = $results | append {id: "RV11 vault topic", result: (verdict $ok)}

  title "RV12 review refs stay in their own mirror: not upstream, not in the builder, not in the other audience"
  let up_refs = review-refs $mono
  let b_refs = review-refs ($state | path join builder.git)
  let pub_refs = review-refs $pub
  let vlt_refs = review-refs $vlt
  print $"  upstream: ($up_refs | length); builder: ($b_refs | length); public: ($pub_refs | str join ', '); vault: ($vlt_refs | str join ', ')"
  let ok = ($up_refs | is-empty) and ($b_refs | is-empty) and ($pub_refs | where ($it =~ 'layer/vault/') | is-empty) and ($vlt_refs | all {|r| $r =~ 'layer/vault/main/r11' })
  $results = $results | append {id: "RV12 isolation", result: (verdict $ok)}
  $results = $results | append (review-policy-cases $work $base $mono $state $pub $vlt $clone $cc $dd)
  # The deleted topics leave readable, unreachable objects; gc removes
  # them, so later store checks stay strict.
  ^nu $script gc --state $state | ignore
  $results
}

# RV13-RV18 (group R, docs/secret-layers.md §10.7): an approval per
# changed layer, the policy (count, keepOnSamePatch), audience CI on topic
# pushes and `review gc`. erin (@platform-team) is a second platform owner
# next to dave.
def review-policy-cases [work: path, base: string, mono: path, state: path, pub: path, vlt: path, clone: path, cc: path, dd: path] {
  let alice = $"http://alice:x@($base)/public.git"
  let carol = $"http://carol:x@($base)/public.git"
  let dave = $"http://dave:x@($base)/public.git"
  let erin = $"http://erin:x@($base)/public.git"
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let cfg = {|args| ^nu $script review config --state $state --audience public ...$args | complete }
  mut results = []

  title "RV13 dave's topic changes platform and core: it needs an approval of each layer"
  let t13 = "refs/review/layer/platform/main/r13"
  cd $dd
  ^git fetch -q origin
  ^git reset -q --hard origin/layer/platform/main
  write platform/r13.txt 'r13'
  write core/r13.txt 'r13'
  let r = push $t13 "platform, core: r13"
  let a1 = approve $clone $alice $t13 alice
  let m1 = merge-topic $dd $dave $t13
  let only_core = ($m1.stderr =~ "no approval by an owner of layer core") and not ($m1.stderr =~ "layer platform")
  let list = ^nu $script review list --state $state --audience public --nuon | complete
  let need = $list.stdout | from nuon | get -o 0.approvals
  print $"  review list: approvals \(have/need\): ($need | to nuon)"
  let a2 = approve $cc $carol $t13 carol
  let m2 = merge-topic $dd $dave $t13
  let landed = (git-out -C $mono show main:core/r13.txt) == "r13" and (git-out -C $mono show main:platform/r13.txt) == "r13"
  print $"  alice approves: exit ($a1.exit_code); merge refused for core only: ($only_core); list: ($need == ["platform 1/1" "core 0/1"]); carol \(core\) approves: exit ($a2.exit_code); merge: exit ($m2.exit_code); landed: ($landed); CI: (last-ci $state)"
  let ok = $r.exit_code == 0 and $a1.exit_code == 0 and $m1.exit_code != 0 and $only_core and $list.exit_code == 0 and $need == ["platform 1/1" "core 0/1"] and $a2.exit_code == 0 and $m2.exit_code == 0 and $landed and (last-ci $state) == pass and (tips-ok $state [$pub $vlt]) and (review-refs $pub | is-empty)
  $results = $results | append {id: "RV13 approval per layer", result: (verdict $ok)}

  title "RV14 policy: platform needs 2 approvals"
  let c = do $cfg ["--layer" "platform" "--required-approvals" "2"]
  print-lines "  config: " ($c.stdout | str trim)
  let t14 = "refs/review/layer/platform/main/r14"
  cd $clone
  ^git fetch -q origin
  ^git reset -q --hard origin/layer/platform/main
  write platform/r14.txt 'r14'
  let r = push $t14 "platform: r14"
  let a1 = approve $dd $dave $t14 dave
  let m1 = merge-topic $clone $alice $t14
  let one = $m1.stderr =~ "layer platform needs 2 approvals by owners who are not the author; it has 1"
  let a2 = approve $dd $erin $t14 erin
  let m2 = merge-topic $clone $alice $t14
  let landed = (git-out -C $mono show main:platform/r14.txt) == "r14"
  let cl = do $cfg ["--clear"]
  print $"  config: exit ($c.exit_code); 1 of 2: ($one); erin approves: exit ($a2.exit_code); merge: exit ($m2.exit_code); landed: ($landed); config cleared: exit ($cl.exit_code)"
  let ok = $c.exit_code == 0 and $r.exit_code == 0 and $a1.exit_code == 0 and $m1.exit_code != 0 and $one and $a2.exit_code == 0 and $m2.exit_code == 0 and $landed and $cl.exit_code == 0 and (review-refs $pub | is-empty)
  $results = $results | append {id: "RV14 two approvals", result: (verdict $ok)}

  title "RV15 policy keepOnSamePatch: off drops the approval of a rebased topic, on keeps it while the patch-id stays"
  let t15 = "refs/review/layer/platform/main/r15"
  let aref = approval-ref $t15 dave
  ^git fetch -q origin
  ^git reset -q --hard origin/layer/platform/main
  write platform/r15.txt 'r15'
  let r = push $t15 "platform: r15"
  let a1 = approve $dd $dave $t15 dave
  with-env {GIT_COMMITTER_DATE: "2026-06-01T00:00:00Z"} { ^git commit -q --amend --no-edit }
  let p1 = force-push $t15
  let off_gone = (review-refs $pub | where $it == $aref | is-empty)
  let c = do $cfg ["--keep-on-same-patch" "true"]
  let a2 = approve $dd $dave $t15 dave
  # The layer ref moves, then alice rebases the topic onto it.
  let topic = git-out rev-parse HEAD
  ^git switch -q --detach origin/layer/platform/main
  write platform/r15b.txt 'r15b'
  let up = push layer/platform/main "platform: r15b"
  ^git fetch -q origin
  ^git switch -q --detach $topic
  ^git rebase -q origin/layer/platform/main
  let p2 = force-push $t15
  let tip = git-out rev-parse HEAD
  let kept = (git-out -C $pub rev-parse $aref) == $tip
  let said = $p2.stderr =~ "approval of dave stays"
  write platform/r15.txt 'r15 v2'
  ^git commit -qam "platform: r15 v2"
  let p3 = force-push $t15
  let on_gone = (review-refs $pub | where $it == $aref | is-empty)
  let d = ^git push origin $":($t15)" | complete
  let cl = do $cfg ["--clear"]
  print $"  off: amended push exit ($p1.exit_code), approval gone: ($off_gone); on: config exit ($c.exit_code), layer ref moved: exit ($up.exit_code), rebased push exit ($p2.exit_code), approval kept at the new tip: ($kept), message: ($said); changed patch: approval gone: ($on_gone)"
  let ok = $r.exit_code == 0 and $a1.exit_code == 0 and $p1.exit_code == 0 and $off_gone and $c.exit_code == 0 and $a2.exit_code == 0 and $up.exit_code == 0 and $p2.exit_code == 0 and $kept and $said and $p3.exit_code == 0 and $on_gone and $d.exit_code == 0 and $cl.exit_code == 0 and (review-refs $pub | is-empty)
  $results = $results | append {id: "RV15 keepOnSamePatch", result: (verdict $ok)}

  title "RV16 audience CI on topic pushes: pass and fail per tip, in the background"
  let good = "refs/review/layer/platform/main/r16a"
  let bad = "refs/review/layer/platform/main/r16b"
  ^git fetch -q origin
  ^git reset -q --hard origin/layer/platform/main
  write platform/r16.txt 'r16'
  let t0 = date now
  let r1 = push $good "platform: r16a"
  let ms1 = ((date now) - $t0) / 1ms | math round
  let h1 = git-out rev-parse HEAD
  ^git reset -q --hard origin/layer/platform/main
  write core/LICENSE 'license by alice r16'
  let r2 = push --no-verify $bad "platform: r16b edit sealed"
  let h2 = git-out rev-parse HEAD
  let c1 = topic-ci $state $good $h1
  let c2 = topic-ci $state $bad $h2
  let list = ^nu $script review list --state $state --audience public --nuon | complete
  let shown = $list.stdout | from nuon | select topic topic_ci
  print ($shown | table --width 160)
  let listed = ($shown | where topic =~ r16a | get -o 0.topic_ci) == pass and (($shown | where topic =~ r16b | get -o 0.topic_ci) starts-with fail)
  let d = ^git push origin $":($good)" $":($bad)" | complete
  ^git reset -q --hard origin/layer/platform/main
  print $"  push of r16a: ($ms1) ms; CI of r16a: ($c1.result) in ($c1.ms) ms; CI of r16b: ($c2.result) in ($c2.ms) ms; review list shows both: ($listed)"
  let ok = $r1.exit_code == 0 and $r2.exit_code == 0 and $c1.result == pass and ($c2.result starts-with fail) and $list.exit_code == 0 and $listed and $d.exit_code == 0 and (review-refs $pub | is-empty)
  $results = $results | append {id: "RV16 topic CI", result: (verdict $ok)}

  title "RV17 review gc deletes a topic unused for 7 days with its approval and record; a fresh topic stays; a second run deletes nothing"
  let old = "refs/review/layer/platform/main/r17old"
  let new = "refs/review/layer/platform/main/r17new"
  let gone = "refs/review/layer/platform/main/r17gone"
  write platform/r17.txt 'r17 old'
  let r1 = push $old "platform: r17 old"
  let a1 = approve $dd $dave $old dave
  ^git reset -q --hard origin/layer/platform/main
  write platform/r17.txt 'r17 new'
  let r2 = push $new "platform: r17 new"
  ^git reset -q --hard origin/layer/platform/main
  age-topic $state $old
  # A record of no topic, as a killed push leaves it.
  ^ln -s alice (creator-path $state public $gone)
  age-topic $state $gone
  let g1 = ^nu $script review gc --state $state --older-than 7 --audience public | complete
  print-lines "  gc: " ($g1.stdout | str trim)
  let refs = review-refs $pub
  let removed = ($refs | where ($it =~ 'r17old') | is-empty) and (creator-of $state public $old) == "" and (creator-of $state public $gone) == ""
  let fresh = ($new in $refs) and (creator-of $state public $new) == alice
  let g2 = ^nu $script review gc --state $state --older-than 7 --audience public | complete
  let again = (review-refs $pub) == $refs and not ($g2.stdout =~ r17)
  print $"  gc: exit ($g1.exit_code); old topic, approval and records gone: ($removed); fresh topic and record kept: ($fresh); second run: exit ($g2.exit_code), nothing deleted: ($again); vault refs kept: ((review-refs $vlt | length))"
  let ok = $r1.exit_code == 0 and $a1.exit_code == 0 and $r2.exit_code == 0 and $g1.exit_code == 0 and $removed and $fresh and $g2.exit_code == 0 and $again and (review-refs $vlt | length) == 2
  $results = $results | append {id: "RV17 review gc", result: (verdict $ok)}

  title "RV18 review gc while alice moves her old topic: the push holds the mirror lock and marks the topic, gc keeps it"
  age-topic $state $new
  ^git fetch -q origin $new
  ^git reset -q --hard FETCH_HEAD
  write platform/r17.txt 'r17 new v2'
  ^git commit -qam "platform: r17 new v2"
  let tip = git-out rev-parse HEAD
  let log = $work | path join rv18-push.nuon
  rm -f ($state | path join test-delayed) $log
  "review-locked 3" | save --force ($state | path join test-delay)
  job spawn { ^git -C $clone push origin $"HEAD:($new)" | complete | to nuon | save-atomic $log } | ignore
  wait-file ($state | path join test-delayed)
  let t0 = date now
  let g = ^nu $script review gc --state $state --older-than 7 --audience public | complete
  let waited = ((date now) - $t0) / 1ms | math round
  wait-file $log
  let p = open $log
  let kept = (git-out -C $pub rev-parse $new) == $tip and (creator-of $state public $new) == alice and not ($g.stdout =~ r17new)
  # Then gc with no lock in the way: 0 days deletes every public topic.
  let g0 = ^nu $script review gc --state $state --older-than 0 --audience public | complete
  let all_gone = (review-refs $pub | is-empty) and (creator-of $state public $new) == ""
  print $"  push: exit ($p.exit_code); gc waited ($waited) ms for the lock, exit ($g.exit_code); topic at the pushed tip with its record: ($kept); gc --older-than 0: exit ($g0.exit_code), all public topics gone: ($all_gone); lock left: (lock-left $state)"
  let ok = $p.exit_code == 0 and $g.exit_code == 0 and $waited >= 1000 and $kept and $g0.exit_code == 0 and $all_gone and not (lock-left $state)
  $results = $results | append {id: "RV18 gc during a push", result: (verdict $ok)}
  $results
}

def final-cases [work: path, base: string, mono: path, state: path, pub: path, vlt: path, clone: path, cc: path, rd: path, reviewed: bool] {
  mut results = []
  title "G1' again: whole stores after all pushes"
  let h = hidden $mono
  print $"  hidden objects now: vault ($h.vault | length), commits ($h.commits | length), root trees ($h.roots | length)"
  let rows = [
    ({repo: "public.git"} | merge (store $pub $h))
    ({repo: "alice clone"} | merge (store $clone $h))
    ({repo: "carol clone"} | merge (store $cc $h))
    ({repo: "vault.git (control)"} | merge (store $vlt $h))
  ]
  print ($rows | table --width 160)
  $results = $results | append {id: "G1' final", result: (verdict ((clean $rows.0) and (clean --client $rows.1) and (clean --client $rows.2)))}

  title "Storage"
  print ([
    [repo, kib];
    [upstream (kib $mono)]
    ["builder (copy + josh cache)" (kib ($state | path join builder.git))]
    [public.git (kib $pub)]
    [vault.git (kib $vlt)]
  ] | table --width 160)

  title "A1 revocation: the vault audience loses @vault-team"
  let script = $env.FILE_PWD | path join audience-mirror.nu
  # RV11 left a vault topic and its approval: they go with the layer.
  let rv = review-refs $vlt
  ^nu $script build vault --readers "" --upstream $mono --state $state --out $vlt | ignore
  let refs = ^git -C $vlt for-each-ref '--format=%(refname:short)' | lines
  let s = store $vlt $h
  let left = review-refs $vlt
  let records = $state | path join review vault
  let rec_left = ($records | path exists) and (ls -a $records | is-not-empty)
  print $"  vault.git refs: ($refs | str join ', ')"
  print $"  review refs before: ($rv | length), after: ($left | length); creator records left: ($rec_left)"
  print ($s | table --width 160)
  let rok = ($left | is-empty) and not $rec_left and (not $reviewed or ($rv | length) >= 2)
  $results = $results | append {id: "A1 revocation", result: (verdict ((clean $s) and not ("layer/vault/main" in $refs) and $rok))}

  title "A2 a push to main closes a layer: its refs on release/a2 go in the same push"
  let product = {LAYER_READERS: "@product-team", LAYER_OWNERS: "@product-team"}
  cd $rd
  ^git fetch -q origin
  ^git switch -q -C a2 origin/main
  let r1 = with-env $product { ^git push -q origin HEAD:refs/heads/release/a2 | complete }
  let before = mirror-refs $pub | where ($it =~ '^layer/product/')
  $"(open --raw product/LAYER.toml | str trim)\nreaders  = [\"@product-team\"]\n" | save --force product/LAYER.toml
  ^git commit -qam "product: close"
  let r2 = with-env $product { ^git push origin HEAD:main | complete }
  print-lines "  push: " ($r2.stderr | lines | where ($it =~ 'mirror:') | str join "\n")
  let after = mirror-refs $pub | where ($it =~ '^layer/product/')
  print $"  public product refs before: ($before | str join ', '); after: ($after | str join ', ')"
  let ok = $r1.exit_code == 0 and $r2.exit_code == 0 and ($before | length) == 2 and ($after | is-empty) and ($r2.stderr =~ "layers on main changed") and (tips-ok $state [$pub $vlt]) and not (lock-left $state)
  let r3 = with-env $product { ^git push -q origin :release/a2 | complete }
  ^git switch -q main
  ^git branch -qD a2
  $results = $results | append {id: "A2 main closes a layer", result: (verdict ($ok and $r3.exit_code == 0))}
  $results | append (race-cases $work $base $mono $state $vlt)
}

# A3-A5: review pushes that run during the revocation of their layer
# (docs/secret-layers.md §10.7, Revocation). Test points (`wait-point` in
# audience-mirror.nu) force the order; no sleep decides it.
def race-cases [work: path, base: string, mono: path, state: path, vlt: path] {
  let h = hidden $mono
  let script = $env.FILE_PWD | path join audience-mirror.nu
  mut results = []

  title "A3 control: a topic and an approval are written while a refresh revokes vault, with the post-receive check off"
  let r = revoke-race $work $state $base $vlt a3 --no-recheck
  print-race $r
  let kept = $r.t2 in $r.refs and $r.approval in $r.refs and not (clean $r.store)
  let ok3 = $r.pushes == [0 0] and $r.build == 0 and $kept
  # The backstop for a push killed before its check: gc drops them.
  let g = ^nu $script gc --state $state | complete
  let s = store $vlt $h
  let swept = $g.exit_code == 0 and (review-refs $vlt | is-empty) and (creator-records-of $state vault | is-empty) and (clean $s)
  print $"  race reproduced \(refs and vault objects kept\): ($kept); then gc: exit ($g.exit_code), refs, records and objects gone: ($swept)"
  $results = $results | append {id: "A3 race control + gc sweep", result: (verdict ($ok3 and $swept))}

  title "A4 the revocation runs its gc before a paused topic push writes its ref"
  restore-vault $script $mono $state $vlt
  let dir = $work | path join bob-a4
  ^git clone -q -b layer/vault/main $"http://bob:x@($base)/vault.git" $dir
  let t = "refs/review/layer/vault/main/a4"
  write ($dir | path join vault a4.txt) "a4"
  ^git -C $dir add -A
  ^git -C $dir commit -qm "vault: a4"
  let log = $work | path join a4-push.nuon
  touch ($state | path join test-wait.review-unlocked)
  job spawn { ^git -C $dir push origin $"HEAD:($t)" | complete | to nuon | save-atomic $log } | ignore
  wait-waiting $state review-unlocked 1
  let rec_before = creator-records-of $state vault | length
  let b = ^nu $script build vault --readers "" --upstream $mono --state $state --out $vlt | complete
  rm -f ($state | path join test-wait.review-unlocked)
  touch ($state | path join test-go.review-unlocked)
  wait-file $log
  clear-points $state
  let p = open $log
  let s = store $vlt $h
  let refs = review-refs $vlt
  let recs = creator-records-of $state vault
  print $"  push: exit ($p.exit_code) \(Git: ($p.stderr | lines | where ($it =~ 'fatal|error|mirror:') | first 1 | str join)\); creator record before: ($rec_before), after: ($recs | length); review refs: ($refs | length); store clean: (clean $s)"
  $results = $results | append {id: "A4 revocation before the ref write", result: (verdict ($b.exit_code == 0 and $rec_before == 1 and ($refs | is-empty) and ($recs | is-empty) and (clean $s) and not (lock-left $state)))}

  title "A5 the same race as A3 with the check on: the post-receive deletes both refs and runs the gc"
  restore-vault $script $mono $state $vlt
  let r = revoke-race $work $state $base $vlt a5
  print-race $r
  let msg = ($r.out | str contains $"mirror: review: ($r.t2): its layer left this mirror during the push; deleted") and not ($r.out =~ "Error:")
  let no_ci = ci-lines $state | where {|c| ($c | get -o 2) == $r.t2 } | is-empty
  print $"  message to the client: ($msg); no topic CI for ($r.t2): ($no_ci); lock left: (lock-left $state)"
  let ok = $r.pushes == [0 0] and $r.build == 0 and ($r.refs | is-empty) and ($r.records | is-empty) and (clean $r.store) and $msg and $no_ci and not (lock-left $state)
  $results = $results | append {id: "A5 revocation race", result: (verdict $ok)}
  $results
}

def creator-records-of [state: path, audience: string] {
  let dir = $state | path join review $audience
  if ($dir | path exists) { ls -a $dir | get name } else { [] }
}

def waiting [state: path, point: string] { glob ($state | path join $"test-waiting.($point).*") }

# Wait until `n` processes wait at a test point (up to 2 min).
def wait-waiting [state: path, point: string, n: int] {
  for i in 1..1200 {
    if (waiting $state $point | length) >= $n { return }
    sleep 100ms
  }
  error make {msg: $"($n) process\(es\) did not reach the test point ($point)"}
}

# Push each row {who, dir, ref} at the same time, with the test point
# `point` armed. A gate waits (deadline 2 min) until every push waits at
# the point at once, then lets them go. Returns {both, rows}: whether all
# were there at once, and each push's exit and mirror errors.
def c-barrier [state: path, point: string, pushes: list] {
  touch ($state | path join $"test-wait.($point)")
  let n = $pushes | length
  let out = $pushes | append {who: gate, dir: "", ref: ""} | par-each {|p|
    if $p.who == gate {
      let all = try { wait-waiting $state $point $n; true } catch { false }
      rm -f ($state | path join $"test-wait.($point)")
      touch ($state | path join $"test-go.($point)")
      {who: gate, all: $all}
    } else {
      let r = ^git -C $p.dir push -q origin $"HEAD:($p.ref)" | complete
      {who: $p.who, exit: $r.exit_code, err: ($r.stderr | lines | where ($it =~ 'mirror:') | str join " ")}
    }
  }
  waiting $state $point | append (glob ($state | path join $"test-passed.($point).*")) | append ($state | path join $"test-go.($point)") | each {|f| rm -f $f } | ignore
  {both: ($out | where who == gate | get 0.all), rows: ($out | where who != gate | sort-by who)}
}

def clear-points [state: path] {
  glob ($state | path join "test-wait*") | append (glob ($state | path join "test-go.*")) | append (glob ($state | path join "test-passed.*")) | each {|f| rm -f $f } | ignore
  rm -f ($state | path join test-no-recheck)
}

# Give vault back to @vault-team (after a revocation).
def restore-vault [script: path, mono: path, state: path, vlt: path] {
  let r = ^nu $script build vault --readers "@vault-team" --upstream $mono --state $state --out $vlt | complete
  if $r.exit_code != 0 or "layer/vault/main" not-in (mirror-refs $vlt) { error make {msg: $"cannot restore vault: ($r.stderr)"} }
}

# A3, A5: bob creates topic t1, then two pushes stop after their checks
# (test point `review-unlocked`): bob creates topic t2 and vic approves
# t1. The revocation of vault (`build vault --readers ""`) stops after it
# deleted the layer ref and dropped the review refs it saw
# (`revoke-before-gc`). The pushes go on and write their refs; when both
# refs are in the mirror, the revocation runs its gc. Restores vault first
# if it is revoked. Returns what is left.
def revoke-race [work: path, state: path, base: string, vlt: path, tag: string, --no-recheck] {
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let mono = open ($state | path join config.nuon) | get upstream
  if "layer/vault/main" not-in (mirror-refs $vlt) { restore-vault $script $mono $state $vlt }
  let bob = $"http://bob:x@($base)/vault.git"
  let vic = $"http://vic:x@($base)/vault.git"
  let dir = $work | path join $"bob-($tag)"
  ^git clone -q -b layer/vault/main $bob $dir
  let t1 = $"refs/review/layer/vault/main/($tag)-1"
  let t2 = $"refs/review/layer/vault/main/($tag)-2"
  let ap = approval-ref $t1 vic
  write ($dir | path join vault $"($tag)-1.txt") $"($tag) 1"
  ^git -C $dir add -A
  ^git -C $dir commit -qm $"vault: ($tag) 1"
  let r1 = ^git -C $dir push $bob $"HEAD:($t1)" | complete
  if $r1.exit_code != 0 { error make {msg: $"($tag): cannot push ($t1): ($r1.stderr)"} }
  ^git -C $dir fetch -q $vic $"($t1):refs/approve/t1"
  ^git -C $dir reset -q --hard HEAD~1
  write ($dir | path join vault $"($tag)-2.txt") $"($tag) 2"
  ^git -C $dir add -A
  ^git -C $dir commit -qm $"vault: ($tag) 2"
  let logs = [push approve build] | each {|n| $work | path join $"($tag)-($n).nuon" }
  touch ($state | path join test-wait.review-unlocked)
  if $no_recheck { touch ($state | path join test-no-recheck) }
  job spawn { ^git -C $dir push $bob $"HEAD:($t2)" | complete | to nuon | save-atomic $logs.0 } | ignore
  job spawn { ^git -C $dir push $vic $"refs/approve/t1:($ap)" | complete | to nuon | save-atomic $logs.1 } | ignore
  wait-waiting $state review-unlocked 2
  touch ($state | path join test-wait.revoke-before-gc)
  job spawn { ^nu $script build vault --readers "" --upstream $mono --state $state --out $vlt | complete | to nuon | save-atomic $logs.2 } | ignore
  wait-waiting $state revoke-before-gc 1
  rm -f ($state | path join test-wait.revoke-before-gc)
  let lref_gone = "layer/vault/main" not-in (mirror-refs $vlt)
  rm -f ($state | path join test-wait.review-unlocked)
  touch ($state | path join test-go.review-unlocked)
  mut seen = false
  for i in 1..600 {
    let refs = review-refs $vlt
    if $t2 in $refs and $ap in $refs { $seen = true; break }
    sleep 100ms
  }
  touch ($state | path join test-go.revoke-before-gc)
  for f in $logs { wait-file $f }
  clear-points $state
  let rs = $logs | each { open }
  {
    t2: $t2, approval: $ap, lref_gone: $lref_gone, seen: $seen
    pushes: ($rs | first 2 | get exit_code), build: $rs.2.exit_code
    out: ($rs | first 2 | get stderr | str join "\n")
    refs: (review-refs $vlt), records: (creator-records-of $state vault)
    store: (store $vlt (hidden $mono))
  }
}

def print-race [r: record] {
  print $"  layer ref gone at the refresh stop: ($r.lref_gone); both refs written meanwhile: ($r.seen); pushes: ($r.pushes | str join ' '); revocation: exit ($r.build)"
  print-lines "  push: " ($r.out | lines | where ($it =~ 'mirror:') | str join "\n")
  print $"  review refs left: ($r.refs | str join ', '); creator records left: ($r.records | length)"
  print ($r.store | table --width 160)
}


# Any lock (a branch lock, the refresh lock, the josh lock) left held in
# the state, or an entry that is no lock chain entry (`<name>@<n>`).
def lock-left [state: path] {
  held-locks ($state | path join locks) | is-not-empty
}

# Names of the locks in `dir` whose newest entry is not `free`, and of
# entries that are no chain entry.
def held-locks [dir: path] {
  if not ($dir | path exists) { return [] }
  ls -a $dir | get name | each { path basename } | each {|b|
    let m = $b | parse --regex '^(?<name>.+)@[0-9]+$'
    if ($m | is-empty) { $b } else { $m.0.name }
  } | uniq | where {|name|
    let t = lock-top ($dir | path join $name)
    $t == null or $t.holder != free
  }
}

def lock-path [state: path, name: string] { $state | path join locks $name }

# The newest entry of the lock chain `<lock>@<n>` (audience-mirror.nu
# `lock-state`): {n, path, holder}, or null if the chain is empty.
def lock-top [lock: path] {
  let dir = $lock | path dirname
  let pre = $"($lock | path basename)@"
  if not ($dir | path exists) { return null }
  let top = ls -a $dir | get name | each { path basename } | where {|b| ($b starts-with $pre) and (($b | str substring ($pre | str length)..) =~ '^[0-9]+$') } | each {|b|
    {n: ($b | str substring ($pre | str length).. | into int), path: ($dir | path join $b)}
  } | sort-by n | last
  if $top == null { return null }
  $top | insert holder (link-of $top.path)
}

# Put a lock with holder record `rec` as the next entry of the chain of
# `lock` (a take-over, as a process would do it). Returns its path.
def plant-lock [lock: path, rec: string] {
  let t = lock-top $lock
  let p = $"($lock)@(if $t == null { 1 } else { $t.n + 1 })"
  ^ln -sn $rec $p
  $p
}

# Release the newest entry of `lock` as its holder would: the next entry,
# `free`.
def free-lock [lock: path] { plant-lock $lock free | ignore }

# Remove every entry of the chain of `lock` (a test's own locks only).
def drop-lock [lock: path] {
  let dir = $lock | path dirname
  let pre = $"($lock | path basename)@"
  if not ($dir | path exists) { return }
  ls -a $dir | get name | where {|p| ($p | path basename) starts-with $pre } | each {|p| rm -f $p } | ignore
}

# The holder record of the newest entry of `lock`, or "".
def lock-holder [lock: path] { let t = lock-top $lock; if $t == null { "" } else { $t.holder } }

# Each layer ref of each mirror equals its filtered tip in the builder,
# and each mirror has at least one ref.
def tips-ok [state: path, mirrors: list] {
  let b = $state | path join builder.git
  let want = ^git -C $b for-each-ref '--format=%(objectname) %(refname:lstrip=2)' refs/filtered | lines | parse "{oid} {name}" | update name { str replace "/heads/" "/" }
  $mirrors | all {|m|
    let have = ^git -C $m for-each-ref '--format=%(objectname) %(refname:lstrip=3)' refs/heads/layer | lines | parse "{oid} {name}"
    ($have | is-not-empty) and ($have | all {|r| ($want | where name == $r.name and oid == $r.oid | is-not-empty) })
  }
}

# Wait for a file to appear (up to 2 min).
# Save the input to `f` through a temp file and a rename, so that
# wait-file never sees a half-written file.
def save-atomic [f: path] {
  $in | save --force $"($f).tmp"
  mv -f $"($f).tmp" $f
}

def wait-file [f: path] {
  for i in 1..1200 {
    if ($f | path exists) { return }
    sleep 100ms
  }
  error make {msg: $"($f) did not appear"}
}

# Start a push of HEAD in `dir` that stops after the upstream push (test
# hook `test-pause`), kill its push-back with SIGKILL, and return what is
# left: client exit code, killed PID, lock target.
def killed-push [work: path, state: path, dir: path, ref: string, tag: string] {
  let log = $work | path join $"($tag)-push.nuon"
  let paused = $state | path join test-paused.pid
  rm -f $paused
  "after-upstream-push" | save --force ($state | path join test-pause)
  job spawn { ^git -C $dir push -q origin $"HEAD:($ref)" | complete | to nuon | save-atomic $log } | ignore
  wait-file $paused
  let pid = open --raw $paused | str trim | into int
  kill --force $pid
  wait-file $log
  let r = open $log
  let lock = lock-holder (lock-path $state "branch.main")
  {exit: $r.exit_code, pid: $pid, lock: $lock}
}

def count-subject [mono: path, branch: string, subject: string] {
  ^git -C $mono log --format=%s $branch | lines | where $it == $subject | length
}

def kill-cases [work: path, mono: path, state: path, pub: path, vlt: path, clone: path] {
  mut results = []
  cd $clone
  ^git pull -q --ff-only

  title "K1 a push-back is killed after the upstream push, before the refresh; the same push again"
  write platform/server.txt 'k1'
  ^git commit -qam "platform: k1"
  let mine = git-out rev-parse HEAD
  let mref_before = git-out -C $pub rev-parse layer/platform/main
  let k = killed-push $work $state $clone layer/platform/main k1
  let up_moved = (count-subject $mono main "platform: k1") == 1
  let mirror_same = (git-out -C $pub rev-parse layer/platform/main) == $mref_before
  let stale = $k.lock =~ $"pid=($k.pid);"
  print $"  killed pid ($k.pid): client exit ($k.exit); upstream has the commit: ($up_moved); mirror ref unchanged: ($mirror_same); lock left by the dead pid: ($stale)"
  let r = ^git push origin HEAD:layer/platform/main | complete
  print-lines "  retry: " ($r.stderr | lines | where ($it =~ 'mirror:|->') | str join "\n")
  let took = $r.stderr =~ "taking over a stale lock"
  let once = (count-subject $mono main "platform: k1") == 1
  let tip = (git-out -C $pub rev-parse layer/platform/main) == $mine
  let tips = tips-ok $state [$pub $vlt]
  print $"  retry exit ($r.exit_code); stale lock taken over: ($took); commit once on upstream: ($once); mirror tip = pushed: ($tip); all mirror refs = filtered tips: ($tips); lock left: (lock-left $state)"
  let ok = $k.exit != 0 and $up_moved and $mirror_same and $stale and $r.exit_code == 0 and $took and $once and $tip and $tips and not (lock-left $state)
  $results = $results | append {id: "K1 kill + same push", result: (verdict $ok)}

  title "K2 killed again; a new commit on top repairs and lands"
  write platform/server.txt 'k2a'
  ^git commit -qam "platform: k2a"
  let k = killed-push $work $state $clone layer/platform/main k2
  write platform/server.txt 'k2b'
  ^git commit -qam "platform: k2b"
  let mine = git-out rev-parse HEAD
  let r = ^git push origin HEAD:layer/platform/main | complete
  print-lines "  push: " ($r.stderr | lines | where ($it =~ 'mirror:|->') | str join "\n")
  let once = (count-subject $mono main "platform: k2a") == 1 and (count-subject $mono main "platform: k2b") == 1
  let tip = (git-out -C $pub rev-parse layer/platform/main) == $mine
  let tips = tips-ok $state [$pub $vlt]
  print $"  killed exit ($k.exit), new push exit ($r.exit_code); both commits once on upstream: ($once); mirror tip = pushed: ($tip); all refs = filtered tips: ($tips)"
  let ok = $k.exit != 0 and $r.exit_code == 0 and ($r.stderr =~ "taking over a stale lock") and $once and $tip and $tips and not (lock-left $state)
  $results = $results | append {id: "K2 kill + new push", result: (verdict $ok)}
  $results
}

def lock-cases [work: path, mono: path, state: path, pub: path, vlt: path, clone: path] {
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let lock = lock-path $state refresh
  mut results = []

  # The age of a lock is the mtime of the symlink, which its holder
  # refreshes: `touch -h` makes these locks one that nobody refreshed.
  title "K3 locks from another host, not refreshed for longer than the timeout: the refresh lock, then the lock of main"
  let old = (date now | format date "%s" | into int) - 3600
  let k3 = plant-lock $lock $"pid=1;start=x;host=elsewhere.invalid;since=($old)"
  ^touch -h -t 202001010000 $k3
  let r = ^nu $script refresh --state $state | complete
  print-lines "  refresh: " ($r.stderr | str trim)
  let refresh_ok = $r.exit_code == 0 and ($r.stderr =~ "taking over a stale lock \\(not refreshed for") and not (lock-left $state)
  let k3m = plant-lock (lock-path $state "branch.main") $"pid=1;start=x;host=elsewhere.invalid;since=($old)"
  ^touch -h -t 202001010000 $k3m
  cd $clone
  ^git pull -q --ff-only
  write platform/server.txt 'k3'
  ^git commit -qam "platform: k3"
  let r = ^git push origin HEAD:layer/platform/main | complete
  print-lines "  push: " ($r.stderr | lines | where ($it =~ 'mirror:|->') | str join "\n")
  let push_ok = $r.exit_code == 0 and ($r.stderr =~ "taking over a stale lock \\(not refreshed for") and (count-subject $mono main "platform: k3") == 1 and (tips-ok $state [$pub $vlt]) and not (lock-left $state)
  print $"  refresh took over: ($refresh_ok); push took over and landed: ($push_ok)"
  $results = $results | append {id: "K3 old foreign locks", result: (verdict ($refresh_ok and $push_ok))}

  # A live holder (this process), then pid 1 (`kill -0` gives "Operation
  # not permitted": alive, not "No such process"). Neither refreshes the
  # lock (a reused pid), so each waits for the timeout; neither is taken
  # over as dead.
  title "K4 a live holder on this host (and pid 1, another user's process) that does not refresh, past a 2 s timeout"
  let k4 = [$nu.pid 1] | each {|pid|
    plant-lock $lock $"pid=($pid);host=(sys host | get hostname);since=(date now | format date '%s')" | ignore
    let t0 = date now
    let r = with-env {AUDIENCE_MIRROR_LOCK_TIMEOUT: "2"} { ^nu $script refresh --state $state | complete }
    let waited = ((date now) - $t0) / 1sec
    print-lines "  " ($r.stderr | str trim)
    print $"  holder pid ($pid): waited ($waited | math round --precision 1) s"
    $r.exit_code == 0 and $waited >= 2 and ($r.stderr =~ "not refreshed for") and not ($r.stderr =~ "does not run") and not (lock-left $state)
  }
  let ok = $k4 | all { $in }
  $results = $results | append {id: "K4 live holder timeout", result: (verdict $ok)}
  $results = $results | append (serve-lock-case $work $state)
  $results = $results | append (long-hold-case $work $state)
  $results = $results | append (takeover-race-case $work $state)
  $results
}

# Poll `cond` every 100 ms for up to `secs` seconds. Returns whether it
# became true.
def wait-until [cond: closure, secs: int] {
  let t0 = date now
  loop {
    if (do $cond) { return true }
    if ((date now) - $t0) > ($secs * 1sec) { return false }
    sleep 100ms
  }
}

# Target of a symlink, or "" if there is none.
def link-of [p: path] { ^readlink $p | complete | get stdout | str trim }

# A field of the holder record of the newest entry of `lock`, or 0.
def holder-field [lock: path, k: string] {
  lock-holder $lock | split row ";" | parse "{k}={v}" | where k == $k | get -o 0.v | default "0" | into int
}

# Seconds since the mtime of the newest entry of `lock` (its holder's
# refresh), or a large number if there is none.
def link-age [lock: path] {
  let t = lock-top $lock
  if $t == null { return 999999 }
  (date now | format date "%s" | into int) - (ls -a $t.path | get 0.modified | format date "%s" | into int)
}

# K5: a `forge serve` holds serve.lock for longer than the lock timeout
# (4 s here) and refreshes it, so a second serve is refused; after a
# SIGKILL a new serve takes it over at once; a serve whose lock is taken
# from it stops. Each step waits for a condition with a deadline; a serve
# left running by a failure is killed by its PID (from the lock).
def serve-lock-case [work: path, state: path] {
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let sp = $work | path join k5-spool
  let lk = $sp | path join serve.lock
  let t = {AUDIENCE_MIRROR_LOCK_TIMEOUT: "4"}
  title "K5 forge serve: a live serve past the 4 s timeout keeps serve.lock; a killed one loses it; one that lost it stops"
  let serve = {|log|
    job spawn { with-env $t { ^nu $script forge serve --state $state --spool $sp | complete } | to nuon | save-atomic $log } | ignore
  }
  let log_a = $work | path join k5-a.nuon
  do $serve $log_a
  let up = wait-until { (lock-holder $lk) not-in ["" free] and ($sp | path join heartbeat | path exists) } 60
  let a = holder-field $lk pid
  let a_link = lock-holder $lk
  # Older than the timeout by `since`, and refreshed since then.
  let kept = $up and (wait-until { ((date now | format date "%s" | into int) - (holder-field $lk since)) > 5 and (link-age $lk) <= 2 } 60)
  let log_b = $work | path join k5-b.nuon
  do $serve $log_b
  let b_done = wait-until { $log_b | path exists } 30
  let b = if $b_done { open $log_b } else { {exit_code: -1, stderr: "still running"} }
  let refused = $b.exit_code != 0 and ($b.stderr =~ "another forge serve holds") and (lock-holder $lk) == $a_link
  print $"  serve A pid ($a): kept the lock past the timeout: ($kept); serve B: exit ($b.exit_code), refused: ($refused)"
  # A B that took the lock (the old code) runs on: stop it by its PID.
  let bp = if $b_done { 0 } else { holder-field $lk pid }
  if $bp > 0 and $bp != $a { try { kill --force $bp } }
  try { kill --force $a }
  let a_dead = wait-until { $log_a | path exists } 30
  let log_c = $work | path join k5-c.nuon
  do $serve $log_c
  let taken = wait-until { let p = holder-field $lk pid; $p > 0 and $p not-in [$a $bp] } 30
  let c = if $taken { holder-field $lk pid } else { 0 }
  # Take the lock from C: it must stop and leave the new lock alone.
  let foreign = $"pid=1;host=elsewhere.invalid;since=(date now | format date '%s')"
  if $taken { plant-lock $lk $foreign | ignore }
  let c_done = wait-until { $log_c | path exists } 30
  if not $c_done and $c > 0 { try { kill --force $c } }
  let cr = if $c_done { open $log_c } else { {exit_code: -1, stderr: ""} }
  let took = $cr.stderr | str contains $"taking over a stale lock \(holder pid ($a) does not run\)"
  let stopped = $c_done and $cr.exit_code != 0 and ($cr.stderr =~ "another process took over") and (lock-holder $lk) == $foreign
  print $"  after SIGKILL of A: serve C pid ($c) took over at once: ($taken and $took); lock taken from C: C stopped, foreign lock kept: ($stopped)"
  drop-lock $lk
  rm -r $sp
  [{id: "K5 forge serve lock", result: (verdict ($kept and $refused and $a_dead and $taken and $took and $stopped))}]
}

# K6: a refresh that holds its lock for longer than the timeout (7 s
# hold, 4 s timeout) keeps it: a second refresh waits for it and takes
# nothing over.
def long-hold-case [work: path, state: path] {
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let lock = lock-path $state refresh
  let t = {AUDIENCE_MIRROR_LOCK_TIMEOUT: "4"}
  title "K6 a refresh that holds its lock past the 4 s timeout keeps it; a second refresh waits"
  let hold = $state | path join test-refresh-hold
  "7" | save --force $hold
  let log = $work | path join k6-a.nuon
  job spawn { with-env $t { ^nu $script refresh --state $state | complete } | to nuon | save-atomic $log } | ignore
  let held = wait-until { (lock-holder $lock) not-in ["" free] } 60
  let t0 = date now
  let b = with-env $t { ^nu $script refresh --state $state | complete }
  let waited = ((date now) - $t0) / 1sec
  rm -f $hold
  let a_done = wait-until { $log | path exists } 120
  let a = if $a_done { open $log } else { {exit_code: -1, stderr: ""} }
  let text = $a.stderr + $b.stderr
  let took = $text =~ "taking over a stale lock|another process took over"
  print-lines "  " ($text | lines | where ($it =~ 'lock') | str join "\n")
  print $"  first refresh: exit ($a.exit_code); second: exit ($b.exit_code) after ($waited | math round --precision 1) s; takeovers: ($took); lock files left: (lock-left $state)"
  [{id: "K6 long hold kept", result: (verdict ($held and $a_done and $a.exit_code == 0 and $b.exit_code == 0 and $waited > 4 and not $took and not (lock-left $state)))}]
}

# K7 (D23): a stale refresh lock whose holder releases it between a
# waiter's check and its take-over. W1 judges the lock stale and waits at
# the test point `lock-judged`; the holder releases the lock; W2 takes it
# and waits in its round (`refresh-held`); then W1 goes on. One holder:
# W1 takes nothing over, W2 keeps the lock until it releases it, and W1
# runs after it. Each step waits for a file with a deadline.
def takeover-race-case [work: path, state: path] {
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let lock = lock-path $state refresh
  title "K7 the holder of a stale lock releases it between a waiter's check and its take-over; a second waiter takes it: one holder"
  clear-points $state
  let old = (date now | format date "%s" | into int) - 3600
  let s = plant-lock $lock $"pid=1;host=elsewhere.invalid;since=($old)"
  ^touch -h -t 202001010000 $s
  touch ($state | path join test-wait.lock-judged)
  let run = {|tag|
    let log = $work | path join $"k7-($tag).log"
    let done = $work | path join $"k7-($tag).nuon"
    job spawn {
      let code = try { ^nu $script refresh --state $state o+e> $log; $env.LAST_EXIT_CODE } catch { -1 }
      $code | to nuon | save-atomic $done
    } | ignore
    {log: $log, done: $done}
  }
  let w1 = do $run w1
  let judged = try { wait-waiting $state lock-judged 1; true } catch { false }
  let p1 = waiting $state lock-judged | get -o 0 | default "" | path basename | split row "." | last
  # The holder releases; W2 takes the lock and stops in its round.
  free-lock $lock
  touch ($state | path join test-wait.refresh-held)
  let w2 = do $run w2
  let held = try { wait-waiting $state refresh-held 1; true } catch { false }
  let p2 = waiting $state refresh-held | get -o 0 | default "" | path basename | split row "." | last
  let w2_holds = $held and ((holder-field $lock pid | into string) == $p2)
  # W1 goes on from its check.
  rm -f ($state | path join test-wait.lock-judged)
  touch ($state | path join test-go.lock-judged)
  let passed = wait-until { $state | path join $"test-passed.lock-judged.($p1)" | path exists } 60
  let still_w2 = (holder-field $lock pid | into string) == $p2
  rm -f ($state | path join test-wait.refresh-held)
  touch ($state | path join test-go.refresh-held)
  let done = wait-until { ($w1.done | path exists) and ($w2.done | path exists) } 120
  let t1 = if ($w1.log | path exists) { open --raw $w1.log } else { "" }
  let t2 = if ($w2.log | path exists) { open --raw $w2.log } else { "" }
  let codes = if $done { [(open $w1.done) (open $w2.done)] } else { [] }
  let took = $t1 =~ "taking over a stale lock"
  let lost = $t2 =~ "another process took over"
  print-lines "  W1: " ($t1 | lines | where ($it =~ 'lock') | str join "\n")
  print-lines "  W2: " ($t2 | lines | where ($it =~ 'lock') | str join "\n")
  print $"  W1 pid ($p1) judged: ($judged), passed: ($passed); W2 pid ($p2) holds: ($w2_holds), still after W1 went on: ($still_w2); W1 took over: ($took); W2 lost its lock: ($lost); exits: ($codes | str join ' '); lock left: (lock-left $state)"
  clear-points $state
  [{id: "K7 take-over race: one holder", result: (verdict ($judged and $held and $w2_holds and $passed and $still_w2 and $done and $codes == [0 0] and not $took and not $lost and not (lock-left $state)))}]
}

# Run `health` twice (table, then --nuon) with `args`. Returns the exit
# codes, the output and the NUON record.
def --wrapped health [script: path, state: path, ...args] {
  let r = ^nu $script health --state $state ...$args | complete
  let n = ^nu $script health --state $state --nuon ...$args | complete
  print-lines "  " ($r.stdout | str trim)
  if ($r.stderr | str trim | is-not-empty) { print-lines "  stderr: " ($r.stderr | str trim) }
  let rec = try { $n.stdout | from nuon } catch { {exit: -1, items: [], mirrors: []} }
  {code: $r.exit_code, summary: ($r.stdout | lines | last), text: ($r.stdout + $n.stdout + $r.stderr), rec: $rec, same: ($rec.exit == $r.exit_code and $n.exit_code == $r.exit_code)}
}

# Items of a health record with this severity and check whose subject
# matches `subject` (a regex).
def items-of [h: record, severity: string, check: string, subject: string] {
  $h.rec.items | where {|i| $i.severity == $severity and $i.check == $check and $i.subject =~ $subject }
}

# Files (name, type, size, mtime) of the state and the refs of `repos`:
# equal before and after a read-only command.
def snapshot [state: path, repos: list] {
  {
    files: (ls -a ($"($state)/**/*" | into glob) | select name type size modified | sort-by name)
    refs: ($repos | each {|r| ^git -C $r for-each-ref '--format=%(refname) %(objectname)' | lines } | flatten)
  }
}

# Does `text` hold a 12-digit prefix of one of `ids`?
def leaks [text: string, ids: list] { $ids | any {|i| $text | str contains ($i | str substring 0..11) } }

# H1-H7: the operator's `health` (docs/secret-layers.md §8.2 Operations):
# read only, exit 0/1/2, one item per finding. Each case makes its own
# leftovers and removes them. Runs last: H1 checks the state that the
# other groups leave.
def health-cases [work: path, base: string, mono: path, state: path, pub: path, vlt: path, clone: path] {
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let repos = [$mono ($state | path join builder.git) $pub $vlt]
  let now = date now | format date "%s" | into int
  let host = sys host | get hostname
  let t4 = "refs/review/layer/platform/main/h4"
  let t5 = "refs/review/layer/platform/main/h5"
  mut results = []

  title "H1 health after the other cases: exit 0, no action, read only, no upstream commit ID"
  # Upstream commits and the candidates of trusted CI (never upstream if refused).
  let ids = ^git -C $mono rev-list --all | lines | append (ci-lines $state | where {|c| ($c | get -o 6 | default merge) == merge } | each { get 4 })
  let before = snapshot $state $repos
  let h = health $script $state
  let same = (snapshot $state $repos) == $before
  let leak = leaks $h.text $ids
  let rows_ok = ($h.rec.mirrors | is-not-empty) and ($h.rec.mirrors | all {|m| $m.status == ok and $m.behind == null })
  print $"  exit ($h.code), nuon exit the same: ($h.same); mirror rows ok: ($rows_ok); state unchanged: ($same); upstream commit ID in the output: ($leak)"
  let ok = $h.code == 0 and $h.same and ($h.summary =~ '^health: ok: 0 action\(s\), [0-9]+ notice\(s\), 0 error\(s\)$') and $rows_ok and $same and not $leak
  $results = $results | append {id: "H1 healthy", result: (verdict $ok)}

  title "H2 leftovers: a dead holder, a lock over the timeout, an old inflight marker, old waiters, a test hook file"
  let dead = ^nu -c 'print $nu.pid' | str trim | into int
  let mine = $"($nu.pid)"
  plant-lock (lock-path $state branch.h2) $"pid=($dead);host=($host);since=($now)" | ignore
  plant-lock (lock-path $state mirror.h2) $"pid=($mine);host=($host);since=($now - 10)" | ignore
  let mark = $state | path join inflight h2
  mkdir ($state | path join inflight)
  {mirror: $pub, ref: refs/heads/layer/h2/main, branch: main, since: ($now - 3600)} | to nuon | save --force $mark
  let req = $state | path join refresh-req branch.h2
  mkdir $req
  touch ($req | path join $"($dead)-1") ($req | path join $"($mine)-2")
  ^touch -t 202001010000 ($req | path join $"($dead)-1") ($req | path join $"($mine)-2")
  touch ($state | path join test-no-recheck)
  let before = snapshot $state $repos
  let h = with-env {AUDIENCE_MIRROR_LOCK_TIMEOUT: "5"} { health $script $state }
  let same = (snapshot $state $repos) == $before
  let found = {
    dead_lock: (items-of $h notice lock '^branch\.h2$' | any {|i| $i.detail =~ $"pid ($dead) does not run" })
    old_lock: (items-of $h action lock '^mirror\.h2$' | is-not-empty)
    inflight: (items-of $h notice inflight 'h2/main' | is-not-empty)
    dead_waiter: (items-of $h notice request '^branch\.h2$' | any {|i| $i.detail =~ $"pid ($dead)" })
    live_waiter: (items-of $h action request '^branch\.h2$' | any {|i| $i.detail =~ $"pid ($mine)" })
    test_file: (items-of $h action test '^test-no-recheck$' | is-not-empty)
  }
  print $"  exit ($h.code); found: ($found | to nuon); state unchanged \(old marker kept\): ($same and ($mark | path exists))"
  drop-lock (lock-path $state branch.h2); drop-lock (lock-path $state mirror.h2)
  rm -f $mark ($state | path join test-no-recheck) ($req | path join $"($dead)-1") ($req | path join $"($mine)-2")
  rm -r $req
  let ok = $h.code == 1 and $h.same and ($h.summary =~ '^health: action: 3 action\(s\)') and ($found | values | all { $in }) and $same and ($mark | path exists | not $in)
  $results = $results | append {id: "H2 stale state", result: (verdict $ok)}

  title "H3 the upstream moves without its hook: the mirrors lag until a refresh"
  let old = git-out -C $mono rev-parse main
  let new = git-out -C $mono commit-tree 'main^{tree}' -p main -m "h3: lag"
  ^git -C $mono update-ref refs/heads/main $new $old
  let h0 = health $script $state --max-lag 0
  let lagging = ["public" "vault"] | all {|a| items-of $h0 action refresh $"^($a) main$" | any {|i| $i.detail =~ 'behind 1 commit' } }
  let rows = $h0.rec.mirrors | where branch == main
  let hd = health $script $state
  let r = ^nu $script refresh --state $state | complete
  let h1 = health $script $state
  let caught_up = $h1.rec.mirrors | where branch == main | all {|m| $m.status == ok }
  print $"  --max-lag 0: exit ($h0.code), both mirrors 1 commit behind: ($lagging and ($rows | all {|m| $m.behind == 1 }))); default max lag: exit ($hd.code); refresh: exit ($r.exit_code); then exit ($h1.code), caught up: ($caught_up)"
  let ok = $h0.code == 1 and $h0.same and $lagging and ($rows | all {|m| $m.behind == 1 and $m.status == behind }) and $hd.code == 0 and (items-of $hd notice refresh 'main$' | is-not-empty) and $r.exit_code == 0 and $h1.code == 0 and $caught_up
  $results = $results | append {id: "H3 lag", result: (verdict $ok)}

  title "H4 an approval at an older commit (a post-receive that did not finish): a notice"
  cd $clone
  ^git switch -q layer/platform/main
  ^git fetch -q origin
  ^git reset -q --hard origin/layer/platform/main
  write platform/h4.txt 'h4'
  let p = push $t4 "platform: h4"
  let lt = git-out -C $pub rev-parse layer/platform/main
  ^git -C $pub update-ref (approval-ref $t4 dave) $lt
  let h = health $script $state
  let stale = items-of $h notice review $"public ($t4)$" | any {|i| $i.detail =~ 'older commit: dave' }
  print $"  topic push: exit ($p.exit_code); health exit ($h.code); stale approval shown: ($stale)"
  let ok = $p.exit_code == 0 and $h.code == 0 and $stale
  $results = $results | append {id: "H4 stale approval", result: (verdict $ok)}

  title "H5 a topic whose audience CI fails: a notice, no upstream commit ID"
  ^git reset -q --hard origin/layer/platform/main
  write core/LICENSE 'license by alice h5'
  let p = push --no-verify $t5 "platform: h5 edit sealed"
  let c = topic-ci $state $t5 (git-out rev-parse HEAD)
  ^git reset -q --hard origin/layer/platform/main
  let ids = ^git -C $mono rev-list --all | lines | append (ci-lines $state | where {|c| ($c | get -o 6 | default merge) == merge } | each { get 4 })
  let h = health $script $state
  let shown = items-of $h notice ci $"public ($t5)$" | any {|i| $i.detail =~ '^topic CI fail' }
  let leak = leaks $h.text $ids
  print $"  topic push: exit ($p.exit_code); CI: ($c.result); health exit ($h.code); failure shown: ($shown); upstream commit ID in the output: ($leak)"
  let ok = $p.exit_code == 0 and ($c.result starts-with fail) and $h.code == 0 and $shown and not $leak
  $results = $results | append {id: "H5 CI failure", result: (verdict $ok)}

  title "H6 review refs of a gone layer ref and topics that review gc should have deleted: actions until gc and review gc run"
  ^git -C $pub update-ref refs/review/layer/h6/main/gone $lt
  age-topic $state $t4
  age-topic $state $t5
  let h = health $script $state --gc-days 7
  let gone = items-of $h action review 'refs/review/layer/h6/main/gone$' | is-not-empty
  let due = items-of $h action review-gc '^public$' | any {|i| $i.detail =~ 'would delete 3 topic' }
  let g = ^nu $script gc --state $state | complete
  let hg = health $script $state --gc-days 7
  let after_gc = (items-of $hg action review 'h6' | is-empty) and (items-of $hg action review-gc '^public$' | is-not-empty)
  let rg = ^nu $script review gc --state $state --older-than 7 --audience public | complete
  let hr = health $script $state --gc-days 7
  print $"  exit ($h.code); gone layer ref shown: ($gone); review gc due: ($due); after gc: exit ($hg.code), only review gc due: ($after_gc); after review gc: exit ($hr.code)"
  let ok = $h.code == 1 and $gone and $due and $g.exit_code == 0 and $hg.code == 1 and $after_gc and $rg.exit_code == 0 and $hr.code == 0 and (review-refs $pub | is-empty)
  $results = $results | append {id: "H6 revoked review ref, gc due", result: (verdict $ok)}

  title "H7 forge spool: no heartbeat, a dead serve, an old request, a symlink and a FIFO; a refused merge"
  let sp = $work | path join h7-spool
  for d in [req work res] { mkdir ($sp | path join $d) }
  touch ($sp | path join heartbeat)
  ^touch -t 202001010000 ($sp | path join heartbeat)
  plant-lock ($sp | path join serve.lock) $"pid=($dead);host=($host);since=($now)" | ignore
  touch ($sp | path join req a.nuon)
  ^touch -t 202001010000 ($sp | path join req a.nuon)
  ^ln -s ($state | path join config.nuon) ($sp | path join req b.nuon)
  ^mkfifo ($sp | path join work c.nuon)
  let log = $state | path join review forge.tsv
  let kept = if ($log | path exists) { open --raw $log } else { null }
  mkdir ($log | path dirname)
  $"(date now | date to-timezone UTC | format date '%Y-%m-%dT%H:%M:%SZ')\tpublic\t7\talice\talice\t\t($lt)\trefused\n" | save --append $log
  let spool_before = ls -a ($"($sp)/**/*" | into glob) | select name type size modified | sort-by name
  let t0 = date now
  let h = health $script $state --spool $sp
  let secs = ((date now) - $t0) / 1sec
  let spool_same = (ls -a ($"($sp)/**/*" | into glob) | select name type size modified | sort-by name) == $spool_before
  let found = {
    heartbeat: (items-of $h action forge '^heartbeat$' | is-not-empty)
    serve: (items-of $h action forge '^serve\.lock$' | is-not-empty)
    old_req: (items-of $h action forge '^req/a\.nuon$' | is-not-empty)
    symlink: (items-of $h action forge '^req/b\.nuon$' | any {|i| $i.detail =~ symlink })
    fifo: (items-of $h action forge '^work/c\.nuon$' | any {|i| $i.detail =~ pipe })
    refused: (items-of $h notice forge '^public pull 7$' | is-not-empty)
  }
  touch ($sp | path join heartbeat)
  drop-lock ($sp | path join serve.lock)
  rm -f ($sp | path join req a.nuon) ($sp | path join req b.nuon) ($sp | path join work c.nuon)
  let hf = health $script $state --spool $sp
  if $kept == null { rm -f $log } else { $kept | save --force $log }
  rm -r $sp
  print $"  exit ($h.code) in ($secs | math round --precision 1) s; found: ($found | to nuon); spool unchanged: ($spool_same); repaired: exit ($hf.code)"
  let ok = $h.code == 1 and $h.same and ($found | values | all { $in }) and $spool_same and $secs < 60 and $hf.code == 0
  $results = $results | append {id: "H7 forge spool", result: (verdict $ok)}

  # A hung serve: its thread keeps serve.lock fresh (here: a live holder,
  # this process, and a new symlink), its loop no longer touches the
  # heartbeat. No serve takes its place, so health must say so. Then the
  # same lock not refreshed for longer than the timeout: stale.
  title "H8 forge spool: a live serve.lock older than the timeout and an old heartbeat (a hung serve); then a stale serve.lock"
  let sp = $work | path join h8-spool
  for d in [req work res] { mkdir ($sp | path join $d) }
  touch ($sp | path join heartbeat)
  ^touch -t 202001010000 ($sp | path join heartbeat)
  let lk = $sp | path join serve.lock
  let lke = plant-lock $lk $"pid=($mine);host=($host);since=($now - 3600)"
  let h = health $script $state --spool $sp
  let hung = items-of $h action forge '^heartbeat$' | any {|i| $i.detail =~ $"pid ($mine) holds serve.lock but hangs" }
  let no_lock_item = items-of $h action forge '^serve\.lock$' | is-empty
  ^touch -h -t 202001010000 $lke
  let hs = health $script $state --spool $sp
  let stale = items-of $hs action forge '^serve\.lock$' | any {|i| $i.detail =~ 'not refreshed for' }
  let not_run = items-of $hs action forge '^heartbeat$' | any {|i| $i.detail =~ 'does not run' }
  drop-lock $lk
  rm -r $sp
  print $"  hung serve: exit ($h.code), reported as hung: ($hung), no serve.lock item: ($no_lock_item); stale lock: exit ($hs.code), reported: ($stale), serve does not run: ($not_run)"
  let ok = $h.code == 1 and $h.same and $hung and $no_lock_item and $hs.code == 1 and $stale and $not_run
  $results = $results | append {id: "H8 hung forge serve", result: (verdict $ok)}
  $results
}

def mirror-refs [m: path] { ^git -C $m for-each-ref '--format=%(refname:lstrip=2)' refs/heads/layer | lines }

# Layer IDs of a mirror on one branch.
def layers-on [m: path, branch: string] {
  mirror-refs $m | where ($it | str ends-with $"/($branch)") | each { str substring 0..(-2 - ($branch | str length)) } | sort
}

def branch-cases [work: path, mono: path, state: path, pub: path, vlt: path, clone: path, rd: path] {
  mut results = []
  let reader = {LAYER_READERS: "@vault-team", LAYER_OWNERS: ""}

  title "B1 the upstream gets release/1.0 and feature/x"
  cd $rd
  ^git fetch -q origin
  ^git switch -q -C rel origin/main
  write vault/keys.txt 'release keys'
  ^git commit -qam "release: keys"
  let r1 = with-env $reader { ^git push -q origin HEAD:release/1.0 | complete }
  let r2 = with-env $reader { ^git push -q origin HEAD:feature/x | complete }
  let pm = layers-on $pub main
  let pr = layers-on $pub release/1.0
  let vr = layers-on $vlt release/1.0
  let feat = (mirror-refs $pub) ++ (mirror-refs $vlt) | where ($it =~ feature) | length
  let h = hidden $mono
  let s = store $pub $h
  print $"  pushes: exit ($r1.exit_code), ($r2.exit_code); public release/1.0: ($pr | str join ', '); vault release/1.0: ($vr | str join ', '); feature/x refs: ($feat)"
  print ($s | table --width 160)
  let ok = $r1.exit_code == 0 and $r2.exit_code == 0 and $pr == $pm and ("layer/vault" in $vr) and not ("layer/vault" in $pr) and $feat == 0 and (clean $s) and (tips-ok $state [$pub $vlt])
  $results = $results | append {id: "B1 branch mirrored", result: (verdict $ok)}

  title "B2 alice pushes to layer/platform/release/1.0"
  cd $clone
  ^git fetch -q origin
  ^git switch -q -c rel origin/layer/platform/release/1.0
  write platform/server.txt 'platform on release'
  let main_before = git-out -C $mono rev-parse main
  let r = push layer/platform/release/1.0 "platform: release fix"
  let mine = git-out rev-parse HEAD
  let on_rel = (git-out -C $mono log -1 --format=%s release/1.0) == "platform: release fix"
  let main_same = (git-out -C $mono rev-parse main) == $main_before
  let rel_keys = (git-out -C $mono show release/1.0:vault/keys.txt) == "release keys"
  let tip = (git-out -C $pub rev-parse layer/platform/release/1.0) == $mine
  print $"  lands on upstream release/1.0: ($on_rel); main unchanged: ($main_same); vault keys of the branch kept: ($rel_keys); mirror tip = pushed: ($tip)"
  let ok = $r.exit_code == 0 and $on_rel and $main_same and $rel_keys and $tip and (tips-ok $state [$pub $vlt])
  $results = $results | append {id: "B2 push-back to branch", result: (verdict $ok)}

  title "B3 alice creates a ref with no upstream branch, and deletes a branch ref"
  let r1 = ^git push origin HEAD:layer/platform/release/9.9 | complete
  let r2 = ^git push origin :layer/platform/release/1.0 | complete
  print-lines "  " ($r1.stderr ++ $r2.stderr | lines | where ($it =~ 'mirror:') | str join "\n")
  let kept = (mirror-refs $pub | where ($it =~ 'release/9.9') | is-empty) and ("layer/platform/release/1.0" in (mirror-refs $pub))
  let no_branch = ^git -C $mono for-each-ref refs/heads/release/9.9 | is-empty
  let ok = $r1.exit_code != 0 and ($r1.stderr =~ "not a layer ref") and $r2.exit_code != 0 and ($r2.stderr =~ "delete refused") and $kept and $no_branch
  print $"  both refused: ($r1.exit_code != 0 and $r2.exit_code != 0); mirror refs unchanged: ($kept)"
  $results = $results | append {id: "B3 new ref, delete", result: (verdict $ok)}
  ^git switch -q layer/platform/main
  ^git branch -qD rel

  title "B4 the upstream deletes release/1.0 and feature/x"
  cd $rd
  let r = with-env $reader { ^git push -q origin :release/1.0 :feature/x | complete }
  let left = (mirror-refs $pub) ++ (mirror-refs $vlt) | where ($it =~ 'release/') | length
  let h = hidden $mono
  # No gc for a deleted branch (its objects were readable): the store
  # keeps them as unreachable objects until the next `gc` (GC1).
  let s = store $pub $h
  let ok = $r.exit_code == 0 and $left == 0 and (clean --client $s) and (tips-ok $state [$pub $vlt])
  print $"  delete exit ($r.exit_code); release refs left in the mirrors: ($left); public.git unreachable objects: ($s.unreachable)"
  ^git switch -q main
  ^git branch -qD rel
  $results = $results | append {id: "B4 branch deleted", result: (verdict $ok)}

  # docs/secret-layers.md §8.2 Operations, ACL lag: the upstream tip of
  # release/b5 does not move, so only the layer set in the records shows it.
  title "B5 main closes a layer and the round of release/b5 fails: health shows the ACL lag until a round succeeds"
  let script = $env.FILE_PWD | path join audience-mirror.nu
  let product = {LAYER_READERS: "@product-team", LAYER_OWNERS: "@product-team"}
  let hook = $state | path join test-fail-round
  ^git fetch -q origin
  ^git switch -q -C b5 origin/main
  let r1 = with-env $product { ^git push -q origin HEAD:refs/heads/release/b5 | complete }
  let before = "layer/product" in (layers-on $pub release/b5)
  let orig = open --raw product/LAYER.toml
  $"($orig | str trim)\nreaders  = [\"@product-team\"]\n" | save --force product/LAYER.toml
  ^git commit -qam "product: close (b5)"
  "release/b5" | save --force $hook
  let r2 = with-env $product { ^git push origin HEAD:main | complete }
  rm -f $hook
  let failed = $r2.stderr =~ 'test-fail-round'
  let served = ("layer/product" in (layers-on $pub release/b5)) and not ("layer/product" in (layers-on $pub main))
  let lagging = {|h, sev| ["public" "vault"] | all {|a| items-of $h $sev refresh $"^($a) release/b5$" | any {|i| $i.detail =~ 'older layer set of main' } } }
  let repos = [$mono ($state | path join builder.git) $pub $vlt]
  let snap = snapshot $state $repos
  let h0 = health $script $state --max-lag 0
  let hd = health $script $state
  let same = (snapshot $state $repos) == $snap
  let leak = leaks ($h0.text + $hd.text) (^git -C $mono rev-list --all | lines)
  let rows = $h0.rec.mirrors | where branch == release/b5
  # A push to main that changes no layer repairs the branch: the round of
  # main runs the rounds of branches with an older layer set.
  ^git commit -q --allow-empty -m "b5: no layer change"
  let rf = with-env $product { ^git push origin HEAD:main | complete }
  let healed = $rf.stderr =~ 'release/b5 applied an older layer set of main'
  let h1 = health $script $state --max-lag 0
  let cleared = ($h1.rec.items | where {|i| $i.subject =~ 'release/b5' } | is-empty) and ($h1.rec.mirrors | where branch == release/b5 | all {|m| $m.status == ok })
  let revoked = not ("layer/product" in (layers-on $pub release/b5))
  print $"  release/b5: exit ($r1.exit_code), product mirrored: ($before); close on main: exit ($r2.exit_code), release round failed: ($failed), product still served on release/b5 only: ($served)"
  print $"  health --max-lag 0: exit ($h0.code), ACL action: (do $lagging $h0 action); default: ACL notice: (do $lagging $hd notice); state unchanged: ($same); upstream commit ID in the output: ($leak)"
  print $"  push to main with no layer change: exit ($rf.exit_code), release/b5 round rerun: ($healed); then no release/b5 item: ($cleared), product revoked: ($revoked)"
  $orig | save --force product/LAYER.toml
  ^git commit -qam "product: reopen (b5)"
  let r3 = with-env $product { ^git push -q origin HEAD:main | complete }
  let r4 = with-env $product { ^git push -q origin :release/b5 | complete }
  ^git switch -q main
  ^git branch -qD b5
  let ok = $r1.exit_code == 0 and $before and $r2.exit_code == 0 and $failed and $served and $h0.code == 1 and $h0.same and (do $lagging $h0 action) and (do $lagging $hd notice) and $same and not $leak and ($rows | all {|m| $m.status == "acl behind" }) and $rf.exit_code == 0 and $healed and $h1.code == 0 and $cleared and $revoked and $r3.exit_code == 0 and $r4.exit_code == 0 and ("layer/product" in (layers-on $pub main)) and (tips-ok $state [$pub $vlt])
  $results = $results | append {id: "B5 ACL lag of a branch", result: (verdict $ok)}
  $results
}

def gc-case [work: path, base: string, mono: path, state: path, pub: path, vlt: path] {
  let script = $env.FILE_PWD | path join audience-mirror.nu
  title "GC1 gc packs the mirrors; G1' stays true"
  let refs = [$pub $vlt] | each {|m| ^git -C $m for-each-ref | complete | get stdout }
  let before = store $pub (hidden $mono)
  print $"  public.git before: ($before.objects) objects, ($before.unreachable) unreachable"
  let r = ^nu $script gc --state $state | complete
  print $r.stdout
  let after = [$pub $vlt] | each {|m| ^git -C $m count-objects -v | lines | parse "{k}: {v}" | transpose -rd }
  let packed = $after | all {|c| $c.count == "0" and $c.packs == "1" }
  let same = ([$pub $vlt] | each {|m| ^git -C $m for-each-ref | complete | get stdout }) == $refs
  let h = hidden $mono
  let s = store $pub $h
  print ($s | table --width 160)
  let fresh = $work | path join gc-clone
  let c = ^git clone -q -b layer/platform/main $"http://alice:x@($base)/public.git" $fresh | complete
  let ok = $r.exit_code == 0 and $packed and $same and (clean $s) and $c.exit_code == 0 and (clean --client (store $fresh $h))
  print $"  0 loose, 1 pack per mirror: ($packed); refs unchanged: ($same); clone after gc: exit ($c.exit_code)"
  {id: "GC1 gc keeps G1'", result: (verdict $ok)}
}

# ---------------------------------------------------------------------------
# Group F (opt-in, needs a Forgejo build: `nu scripts/review-forge.nu
# build`): the forge mode of audience-mirror.nu (docs/review-forge.md).
# Forgejo makes the public repo; the mirror service fills it over HTTP as
# the forge bot and never opens it. Two sandboxes: the forge side (Forgejo
# and its hooks) cannot read the state, the upstream and the fixture
# checkout; the service (`forge serve`, its handlers, every service command
# of this group and the upstream post-receive) can write only its state,
# the upstream, the spool and its own mirror, and cannot read the forge's
# repos, database and tokens. `forge serve` runs with a hostile git env.
# Cases FG0-FG11 (the spike's FG0-FG10, ported, and a rename), FG7b (CI
# refused record), FR1 (race), FE1 (clean env), FI1-FI2 (isolation), FH1
# (hostile forge repo config), FS1 (service sandbox), FB1 (bot pushes),
# FL1 (lock stress), FV1 (revocation), FT1 (serve dies: bounded wait).

def fg-api [c: record, method: string, path: string, --as: string = "root", --body: any] {
  let tok = open --raw ($c.secrets | path join $"($as).token") | str trim
  let url = $"($c.url)api/v1/($path)"
  let h = [Authorization $"token ($tok)"]
  let b = $body | default {}
  match $method {
    get => (http get --full --allow-errors -H $h $url)
    post => (http post --full --allow-errors -H $h -t application/json $url $b)
    put => (http put --full --allow-errors -H $h -t application/json $url $b)
    patch => (http patch --full --allow-errors -H $h -t application/json $url $b)
    delete => (http delete --full --allow-errors -H $h $url)
  }
}

def --wrapped fg-git [c: record, user: string, ...args: string] {
  ^git -c credential.helper= -c $"credential.helper=store --file=($c.secrets | path join $'($user).cred')" ...$args
}

# Keep each output that the forge shows to a user: FI1 checks them.
def fg-keep [c: record, text: string] { $"($text)\n" | save --append $c.outputs }

def fg-push [c: record, user: string, dir: path, ref: string, msg: string] {
  ^git -C $dir add -A
  ^git -C $dir commit -qm $msg --no-verify
  let r = fg-git $c $user -C $dir push origin $"HEAD:($ref)" | complete
  fg-keep $c $r.stderr
  print $"  push ($user) ($ref): exit ($r.exit_code)"
  let shown = $r.stderr | lines | where ($it =~ 'mirror:|upstream:|forge:|E[0-9]+\t|rejected|declined')
  $shown | each {|l| print $"    ($l | str trim)" } | ignore
  $r
}

# Reset a clone to the forge's branch (drops local commits that a case
# refused).
def fg-sync [c: record, user: string, dir: path, branch: string] {
  fg-git $c $user -C $dir fetch -q origin
  ^git -C $dir reset -q --hard $"origin/($branch)"
}

def fg-newest-pr [c: record] {
  fg-api $c get $"repos/($c.repo)/pulls?state=all&sort=newest&limit=1" | get body | first
}

def fg-approve [c: record, user: string, n: int, sha: string] {
  let r = fg-api $c post $"repos/($c.repo)/pulls/($n)/reviews" --as $user --body {event: APPROVED, body: "ok", commit_id: $sha}
  print $"  review APPROVED by ($user) on #($n) at ($sha | str substring 0..7): HTTP ($r.status)"
  $r
}

# Click "merge" (fast-forward only) as `user`. Forgejo refuses a merge while
# its mergeable check runs ("Please try again later", HTTP 405): retry for
# up to 30 s.
def fg-merge [c: record, user: string, n: int, sha: string] {
  let tw = date now
  mut r = {}
  mut t0 = date now
  loop {
    $t0 = date now
    $r = fg-api $c post $"repos/($c.repo)/pulls/($n)/merge" --as $user --body {Do: "fast-forward-only", head_commit_id: $sha}
    let busy = $r.status == 405 and (($r.body | to text) =~ "try again later")
    if not $busy or ((date now) - $tw) > 30sec { break }
    sleep 250ms
  }
  let r = $r
  let ms = ((date now) - $t0) / 1ms | math round
  let msg = if ($r.body | describe) =~ record { $r.body.message? | default "" } else { $r.body | into string }
  fg-keep $c $msg
  print $"  merge #($n) by ($user): HTTP ($r.status) in ($ms) ms"
  let shown = $msg | lines | where ($it =~ 'mirror:|upstream:|forge:|E[0-9]+')
  let shown = if ($shown | is-empty) and $r.status != 200 { $msg | lines | first 2 } else { $shown }
  $shown | each {|l| print $"    ($l | str trim)" } | ignore
  {status: $r.status, msg: $msg, ms: $ms}
}

def fg-pr-state [c: record, n: int] {
  let p = fg-api $c get $"repos/($c.repo)/pulls/($n)" | get body
  {state: $p.state, merged: $p.merged}
}

def fg-ci-last [state: path] {
  let f = $state | path join review ci.tsv
  if not ($f | path exists) { return {} }
  let l = open --raw $f | lines | where ($it | is-not-empty) | last | split row "\t"
  {topic: $l.2, author: $l.3, result: $l.5}
}

def fg-wait-http [url: string] {
  for i in 1..300 {
    let ok = try { (http get --full --allow-errors $url).status == 200 } catch { false }
    if $ok { return }
    sleep 200ms
  }
  error make {msg: $"($url) does not answer"}
}

# A sandbox-exec profile that denies reads and writes under `deny`, and
# writes under `ro`.
def fg-profile [deny: list, ro: list] {
  let d = $deny | each {|p| $"\(subpath \"($p | path expand)\"\)" } | str join " "
  let w = $ro | each {|p| $"\(subpath \"($p | path expand)\"\)" } | str join " "
  $"\(version 1\)\(allow default\)\(deny file-read* file-write* ($d)\)" + (if ($ro | is-empty) { "" } else { $"\(deny file-write* ($w)\)" })
}

# The sandbox of the mirror service. Writes: only `rw` (and /dev). Reads:
# nothing under `hide` but `rw` and `ro` (and the metadata of `hide`, for
# mkdir -p). Last, `deny` (the forge's files)
# for reads and writes. A later filtered rule beats an earlier one, and a
# filtered allow beats the unfiltered `(deny file-write*)`.
def svc-profile [rw: list, ro: list, hide: path, deny: list] {
  let sp = {|ps| $ps | each {|p| $"\(subpath \"($p | path expand)\"\)" } | str join " " }
  [
    "(version 1)(allow default)"
    "(deny file-write*)"
    $"\(allow file-write* (do $sp $rw) \(regex #\"^/dev/\"\)\)"
    $"\(deny file-read* (do $sp [$hide])\)"
    $"\(allow file-read-metadata \(literal \"($hide | path expand)\"\)\)"
    $"\(allow file-read* (do $sp ($rw ++ $ro))\)"
    $"\(deny file-read* file-write* (do $sp $deny)\)"
  ] | str join "\n"
}

# Run a service command of audience-mirror.nu in the service sandbox, as
# `complete` returns it.
def --wrapped svc-run [x: record, ...args] {
  let tmp = $x.state | path join tmp
  let t = if ($tmp | path exists) { {TMPDIR: $tmp} } else { {} }
  with-env $t { ^sandbox-exec -f $x.svc_sb $nu.current-exe $x.am ...$args | complete }
}

def forge-cases [work: path, root: path, fj: path, port: int] {
  if not ($fj | path exists) { error make {msg: $"no Forgejo binary at ($fj): run `nu scripts/review-forge.nu build`"} }
  if (which sandbox-exec | is-empty) { error make {msg: "group F needs sandbox-exec (macOS) for the isolation cases"} }
  let am = $root | path join scripts audience-mirror.nu
  let fw = $work | path join forge
  mkdir $fw
  # Upstream, state, the directory of the forge's repos, and the vault
  # mirror (a mirror of the service: M1 of another mirror).
  let up = $fw | path join up
  let mono = $up | path join mono.git
  let fixture = $fw | path join fixture
  mkdir $up
  ^nu ($root | path join fixtures build.nu) $fixture | ignore
  ^git clone -q --bare $fixture $mono
  let state = $fw | path join state
  let repos = $fw | path join repos
  mkdir $repos ($fw | path join mirrors)
  let pub = $repos | path join root public.git
  let vlt = $fw | path join mirrors vault.git
  let spool = $fw | path join spool
  mkdir $spool
  let secrets = $fw | path join secrets
  let svcsec = $fw | path join service-secrets
  let fside = $fw | path join forge-side
  let fjw = $fw | path join fj
  mkdir $secrets $svcsec $fside $fjw
  chmod 700 $secrets $svcsec
  let ini = $fw | path join app.ini

  # The hostile env of the service (FE1): a global config in HOME and in
  # XDG, and GIT_CONFIG_* and GIT_CONFIG_PARAMETERS, all with
  # core.hooksPath = hooks that accept everything and leave a canary; the
  # global config also sends the forge URL and all HTTP to a dead port.
  let url = $"http://127.0.0.1:($port)/"
  let hostile = $fw | path join hostile
  mkdir ($hostile | path join hooks) ($hostile | path join home) ($hostile | path join xdg git)
  for hname in [pre-receive update post-receive pre-push reference-transaction] {
    let f = $hostile | path join hooks $hname
    $"#!/bin/sh\ntouch '($hostile)/canary-($hname)'\nexit 0\n" | save --force $f
    chmod +x $f
  }
  let hk = $"[core]\n\thooksPath = ($hostile | path join hooks)\n[url \"http://127.0.0.1:9/\"]\n\tinsteadOf = ($url)\n[http]\n\tproxy = http://127.0.0.1:9\n"
  $hk | save --force ($hostile | path join home .gitconfig)
  $hk | save --force ($hostile | path join xdg git config)
  let hostile_env = {
    HOME: ($hostile | path join home), XDG_CONFIG_HOME: ($hostile | path join xdg)
    GIT_CONFIG_COUNT: "1", GIT_CONFIG_KEY_0: "core.hooksPath", GIT_CONFIG_VALUE_0: ($hostile | path join hooks)
    GIT_CONFIG_PARAMETERS: $"'core.hookspath'='($hostile | path join hooks)'"
  }

  # The two sandboxes. Forgejo and every hook that it runs (the forge side):
  # no access to the state, the upstream, the fixture and the service's
  # secrets, no write to the spool's answers. The service: see svc-profile.
  let fj_profile = fg-profile [$state $up $fixture $svcsec] [($spool | path join res) ($spool | path join work)]
  let sb = $fw | path join sandbox
  mkdir $sb
  let svc_sb = $sb | path join service.sb
  svc-profile [$state $up $spool ($fw | path join mirrors)] [$hostile $svcsec] $fw [$repos $fjw $ini $fside $secrets] | save --force $svc_sb
  let x0 = {am: $am, state: $state, svc_sb: $svc_sb}

  # The upstream: its post-receive (a refresh) runs in the service sandbox.
  # A push-back's post-receive does nothing and already runs in that
  # sandbox (a nested sandbox-exec fails), so it exits first.
  write ($mono | path join hooks pre-receive) "#!/bin/sh\nexec layer hook pre-receive"
  write ($mono | path join hooks post-receive) $"#!/bin/sh\nin=`cat`\necho \"$in\" | layer hook post-receive\n[ -n \"$LAYER_MIRROR_PUSHBACK\" ] && exit 0\necho \"$in\" | TMPDIR='($state)/tmp' exec sandbox-exec -f '($svc_sb)' '($nu.current-exe)' --stdin '($am)' post-receive '($state)'"
  chmod +x ($mono | path join hooks pre-receive) ($mono | path join hooks post-receive)
  let b = svc-run $x0 build vault --readers "@vault-team" --upstream $mono --state $state --out $vlt
  if $b.exit_code != 0 { error make {msg: $"build vault in the service sandbox: ($b.stderr)"} }
  mkdir ($state | path join tmp)

  # Forgejo: config, database, users (and the mirror bot), tokens.
  [
    "APP_NAME = forge-e2e" "RUN_MODE = prod" $"WORK_PATH = ($fjw)"
    "[database]" "DB_TYPE = sqlite3" $"PATH = ($fjw)/forgejo.db"
    "[repository]" $"ROOT = ($repos)" "DISABLED_REPO_UNITS = repo.wiki,repo.ext_wiki,repo.releases,repo.packages,repo.actions,repo.projects"
    "[server]" "HTTP_ADDR = 127.0.0.1" $"HTTP_PORT = ($port)" $"ROOT_URL = ($url)" "DISABLE_SSH = true" "OFFLINE_MODE = true"
    "[security]" "INSTALL_LOCK = true" "ONLY_ALLOW_PUSH_IF_GITEA_ENVIRONMENT_SET = false"
    "[service]" "DISABLE_REGISTRATION = true" "REQUIRE_SIGNIN_VIEW = true"
    "[mailer]" "ENABLED = false" "[actions]" "ENABLED = false"
    "[log]" "MODE = file" $"ROOT_PATH = ($fjw)/log" "LEVEL = Info"
  ] | str join "\n" | save --force $ini
  ^$fj --config $ini --work-path $fjw migrate o+e>| ignore
  for u in [root alice carol dave erin mirror-bot] {
    let pw = random chars --length 24
    $pw | save --force ($secrets | path join $"($u).pw")
    let admin = if $u == root { [--admin] } else { [] }
    ^$fj --config $ini --work-path $fjw admin user create ...$admin --username $u --email $"($u)@example.invalid" --password $pw --must-change-password=false o+e>| ignore
    if $u != mirror-bot {
      let tok = ^$fj --config $ini --work-path $fjw admin user generate-access-token -u $u -t e2e --scopes all --raw | str trim
      $tok | save --force ($secrets | path join $"($u).token")
      $"http://($u):($tok)@127.0.0.1:($port)\n" | save --force ($secrets | path join $"($u).cred")
    }
  }
  # The bot's token (write to the repo) is the service's: `build
  # --forge-token` copies it into the state.
  let bot_tok = ^$fj --config $ini --work-path $fjw admin user generate-access-token -u mirror-bot -t mirror --scopes write:repository --raw | str trim
  $bot_tok | save --force ($svcsec | path join bot.token)
  # The forge side: its own directory (forge.nuon, the read-only hook
  # token) and the spool. It knows no state path.
  let hook_tok = ^$fj --config $ini --work-path $fjw admin user generate-access-token -u root -t hook --scopes read:repository --raw | str trim
  $hook_tok | save --force ($fside | path join hook.token)
  ^chmod 600 ...(ls $secrets | get name) ($fside | path join hook.token) ($svcsec | path join bot.token)
  let conf = $fside | path join forge.nuon
  let c = {url: $url, repo: "root/public", secrets: $secrets, outputs: ($fw | path join outputs.log)}
  "" | save --force $c.outputs

  let svc_log = $fw | path join serve.log
  let fj_log = $fjw | path join web.log
  let fjob = job spawn {
    with-env {AUDIENCE_MIRROR_FORGE_PROBE: ($state | path join config.nuon)} { ^sandbox-exec -p $fj_profile $fj --config $ini --work-path $fjw web o+e> $fj_log }
  }
  let svc = job spawn {
    with-env ($hostile_env | merge {TMPDIR: ($state | path join tmp)}) { ^sandbox-exec -f $svc_sb $nu.current-exe $am forge serve --state $state --spool $spool o+e> $svc_log }
  }
  let ctx = {c: $c, conf: $conf, am: $am, fw: $fw, mono: $mono, state: $state, pub: $pub, vlt: $vlt, spool: $spool, hostile: $hostile, hostile_env: $hostile_env, fj_profile: $fj_profile, svc_sb: $svc_sb, svcsec: $svcsec, fj: $fj, ini: $ini, fjw: $fjw, svc_log: $svc_log, bot_tok: $bot_tok}
  let res = try {
    fg-wait-http $"($url)api/healthz"
    for i in 1..100 { if ($spool | path join heartbeat | path exists) { break }; sleep 100ms }
    # users.tsv keyed on the Forgejo user ID; forge.nuon names the bot.
    let ids = [alice carol dave erin mirror-bot] | each {|u| {u: $u, id: (fg-api $c get $"users/($u)" | get body.id)} }
    let id = {|u| $ids | where u == $u | get 0.id }
    $"user\towners\tforge_id\nalice\t@platform-team\t(do $id alice)\ncarol\t@core-team\t(do $id carol)\ndave\t@platform-team,@core-team\t(do $id dave)\nerin\t@platform-team\t(do $id erin)\nbob\t@vault-team\t\n" | save --force ($state | path join users.tsv)
    {url: $url, repo: "root/public", token: ($fside | path join hook.token), spool: $spool, audience: public, bot: (do $id mirror-bot)} | to nuon | save --force $conf
    fg-run $ctx
  } catch {|e|
    fg-stop $spool $svc $fjob $ini
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  fg-stop $spool $svc $fjob $ini
  print $"  service log: (open --raw $svc_log | lines | length) lines"
  rm -r $secrets $svcsec ($fside | path join hook.token)
  $res
}

def fg-stop [spool: path, svc: int, fjob: int, ini: path] {
  touch ($spool | path join stop)
  sleep 500ms
  for j in [$svc $fjob] { try { job kill $j } }
  sleep 1sec
  ps --long | where {|p| $p.name =~ forgejo and ($p.command | str contains $ini) } | each {|p| kill $p.pid } | ignore
}

# An upstream commit in the reader clone `rd`, pushed as a core owner. The
# upstream post-receive refreshes the mirrors (in the service sandbox).
def fg-upstream [rd: path, file: string, text: string, --vars: record] {
  ^git -C $rd pull -q --ff-only
  write ($rd | path join core $file) $text
  ^git -C $rd add -A
  ^git -C $rd commit -qm $"core: ($file)"
  with-env ({LAYER_OWNERS: "@core-team", LAYER_READERS: ""} | merge ($vars | default {})) { ^git -C $rd push origin HEAD:main | complete }
}

def fg-run [x: record] {
  let c = $x.c
  let mono = $x.mono
  let state = $x.state
  let pub = $x.pub
  let vlt = $x.vlt
  let fw = $x.fw
  mut results = []
  let h = hidden $mono

  title "FG0 Forgejo makes the public repo; the forge side installs the shims; the service fills it over HTTP as the bot"
  let r = fg-api $c post "user/repos" --body {name: public, private: false, auto_init: false}
  print $"  create root/public: HTTP ($r.status)"
  for u in [alice carol dave erin mirror-bot] { fg-api $c put $"repos/($c.repo)/collaborators/($u)" --body {permission: write} | ignore }
  let s = fg-api $c patch $"repos/($c.repo)" --body {has_wiki: false, has_releases: false, has_projects: false, has_packages: false, has_actions: false, allow_merge_commits: false, allow_rebase: false, allow_rebase_explicit: false, allow_squash_merge: false, allow_fast_forward_only_merge: true, allow_rebase_update: false, default_merge_style: "fast-forward-only"}
  # No branch protection on layer/**: Forgejo refuses a delete of a
  # protected branch even for the bot (revocation). The forge hook refuses
  # git deletes and non-fast-forwards of users (FG9).
  let ins = ^sandbox-exec -p $x.fj_profile $nu.current-exe $x.am forge install --repo $pub --conf $x.conf | complete
  let shim = open --raw ($pub | path join hooks pre-receive.d layer) | lines
  let b = svc-run $x build public --forge --readers "" --upstream $mono --state $state --out $"($c.url)root/public.git" --forge-token ($x.svcsec | path join bot.token)
  print-lines "  build: " ($b.stderr | str trim)
  let refs = ^git -C $pub for-each-ref '--format=%(refname:lstrip=2)' refs/heads | lines
  let filled = tips-ok $state [$pub $vlt]
  let tok_in_state = open --raw ($state | path join forge public.token) | str trim
  print $"  settings: HTTP ($s.status); shims: ($shim | length) lines \(install exit ($ins.exit_code)\); build in the service sandbox: exit ($b.exit_code); forge refs: ($refs | str join ', '); all = filtered tips: ($filled)"
  $results = $results | append {id: "FG0 create + shims + fill as bot", result: (verdict ($r.status == 201 and $s.status == 200 and $ins.exit_code == 0 and ($shim | length) == 2 and $b.exit_code == 0 and $filled and $tok_in_state == $x.bot_tok))}

  let ca = $fw | path join alice
  fg-git $c alice clone -q -b layer/platform/main $"($c.url)root/public.git" $ca
  let cc = $fw | path join carol
  fg-git $c carol clone -q -b layer/core/main $"($c.url)root/public.git" $cc

  title "FG1 direct pushes through Forgejo: identity from the Forgejo user ID (E10 on sealed core/LICENSE)"
  write ($ca | path join core LICENSE) "license by alice"
  let ra = fg-push $c alice $ca layer/platform/main "core: license by alice"
  ^git -C $ca reset -q --hard HEAD~1
  write ($cc | path join core LICENSE) "license by carol"
  let rc = fg-push $c carol $cc layer/core/main "core: license by carol"
  let landed = (git-out -C $mono show main:core/LICENSE) == "license by carol"
  let m1 = tips-ok $state [$pub $vlt]
  print $"  alice refused: ($ra.exit_code != 0); carol landed upstream: ($landed); all mirrors at the filtered tips when the push returned: ($m1)"
  $results = $results | append {id: "FG1 direct push, identity", result: (verdict ($ra.exit_code != 0 and ($ra.stderr =~ "E10") and $rc.exit_code == 0 and $landed and $m1))}
  let probe = $ra.stderr =~ "forge: probe: denied"
  fg-git $c alice -C $ca pull -q --ff-only

  title "FG2 alice opens a pull request with AGit: refs/for/layer/platform/main/f1"
  let up = git-out -C $mono rev-parse main
  let lref = git-out -C $pub rev-parse layer/platform/main
  write ($ca | path join platform f1.txt) "f1 v1"
  let r = fg-push $c alice $ca refs/for/layer/platform/main/f1 "platform: f1"
  let h1 = git-out -C $ca rev-parse HEAD
  let p = fg-newest-pr $c
  let n = $p.number
  let diff_forge = fg-api $c get $"repos/($c.repo)/pulls/($n).diff" | get body | lines | where ($it | str starts-with "+") | where ($it !~ '^\+\+\+')
  let diff_git = ^git -C $pub diff $"($lref)...($h1)" | lines | where ($it | str starts-with "+") | where ($it !~ '^\+\+\+')
  let heads = ^git -C $pub for-each-ref '--format=%(refname)' refs/heads | lines | where ($it !~ '^refs/heads/layer/')
  let same = (git-out -C $mono rev-parse main) == $up and (git-out -C $pub rev-parse layer/platform/main) == $lref
  print $"  PR #($n) by ($p.user.login): base ($p.base.ref); diff = git diff: ($diff_forge == $diff_git); upstream and layer ref unchanged: ($same); new branches: ($heads | length)"
  $results = $results | append {id: "FG2 AGit pull request", result: (verdict ($r.exit_code == 0 and $p.user.login == alice and $p.head.sha == $h1 and $diff_forge == $diff_git and $same and ($heads | is-empty)))}

  title "FG3 alice merges with no approval: refused, nothing upstream"
  let m = fg-merge $c alice $n $h1
  let ok = $m.status != 200 and ($m.msg =~ "no approval by an owner of layer platform") and (git-out -C $mono rev-parse main) == $up and (fg-pr-state $c $n).state == open
  $results = $results | append {id: "FG3 merge, no approval", result: (verdict $ok)}

  title "FG4 carol (core owner only) approves; the merge needs a platform owner"
  fg-approve $c carol $n $h1 | ignore
  let m = fg-merge $c alice $n $h1
  $results = $results | append {id: "FG4 non-owner approval", result: (verdict ($m.status != 200 and ($m.msg =~ "no approval by an owner of layer platform") and (git-out -C $mono rev-parse main) == $up))}

  title "FG5 erin approves h1; alice pushes h2 to the pull request; the merge refuses the old approval"
  fg-approve $c erin $n $h1 | ignore
  write ($ca | path join platform f1.txt) "f1 v2"
  fg-push $c alice $ca refs/for/layer/platform/main/f1 "platform: f1 v2" | ignore
  let h2 = git-out -C $ca rev-parse HEAD
  let m = fg-merge $c alice $n $h2
  $results = $results | append {id: "FG5 stale approval", result: (verdict ($m.status != 200 and ($m.msg =~ "no approval by an owner of layer platform") and (git-out -C $mono rev-parse main) == $up))}

  title "FG6 erin approves h2; carol merges: refused; erin merges: lands with alice's identity"
  fg-approve $c erin $n $h2 | ignore
  let mc = fg-merge $c carol $n $h2
  let m = fg-merge $c erin $n $h2
  let m1 = tips-ok $state [$pub $vlt]
  let ci = fg-ci-last $state
  let st = fg-pr-state $c $n
  let landed = (git-out -C $mono show main:platform/f1.txt) == "f1 v2"
  let lr = (git-out -C $pub rev-parse layer/platform/main) == $h2
  let rec = open --raw ($state | path join review forge.tsv) | lines | last | split row "\t"
  print $"  landed: ($landed); layer ref = h2: ($lr); M1: ($m1); trusted CI: ($ci | to nuon); PR: ($st | to nuon); forge.tsv: ($rec | skip 2 | first 4 | str join ' ')"
  let ok = $mc.status != 200 and ($mc.msg =~ "only the author or an owner") and $m.status == 200 and $landed and $lr and $m1 and $ci.author == alice and $ci.result == pass and $st.merged and $rec.3 == alice and $rec.4 == erin and $rec.5 == erin and $rec.7 == merged
  $results = $results | append {id: "FG6 merge lands, M1, author identity", result: (verdict $ok)}

  title "FG7 identity of the author at the merge: sealed core/LICENSE"
  fg-git $c alice -C $ca pull -q --ff-only
  fg-git $c carol -C $cc pull -q --ff-only
  let up = git-out -C $mono rev-parse main
  write ($ca | path join core LICENSE) "license via alice topic"
  fg-push $c alice $ca refs/for/layer/platform/main/lic "core: license via alice" | ignore
  let pa = fg-newest-pr $c
  fg-approve $c dave $pa.number $pa.head.sha | ignore
  let ma = fg-merge $c dave $pa.number $pa.head.sha
  let a_ok = $ma.status != 200 and ($ma.msg =~ "E10") and (git-out -C $mono rev-parse main) == $up
  write ($cc | path join core LICENSE) "license via carol topic"
  fg-push $c carol $cc refs/for/layer/core/main/lic2 "core: license via carol" | ignore
  let pc = fg-newest-pr $c
  fg-approve $c dave $pc.number $pc.head.sha | ignore
  let mc = fg-merge $c dave $pc.number $pc.head.sha
  let c_ok = $mc.status == 200 and (git-out -C $mono show main:core/LICENSE) == "license via carol topic"
  print $"  alice's topic merged by dave: refused by trusted CI: ($a_ok); carol's topic merged by dave: lands: ($c_ok)"
  $results = $results | append {id: "FG7 author identity (E10)", result: (verdict ($a_ok and $c_ok))}
  fg-api $c patch $"repos/($c.repo)/pulls/($pa.number)" --body {state: closed} | ignore

  title "FG7b carol's pull request includes the hidden vault layer: trusted CI fails redacted, the full text goes to ci-notify.tsv"
  let notify_file = $state | path join review ci-notify.tsv
  let ci_before = if ($notify_file | path exists) { open --raw $notify_file | lines | length } else { 0 }
  fg-sync $c carol $cc layer/core/main
  open --raw ($cc | path join core LAYER.toml) | str replace 'include  = []' 'include  = ["vault"]' | save --force ($cc | path join core LAYER.toml)
  fg-push $c carol $cc refs/for/layer/core/main/r9b "core: r9b includes vault" | ignore
  let pb = fg-newest-pr $c
  fg-approve $c dave $pb.number $pb.head.sha | ignore
  let up = git-out -C $mono rev-parse main
  let mb = fg-merge $c dave $pb.number $pb.head.sha
  let rec = if ($notify_file | path exists) { open --raw $notify_file | lines | skip $ci_before } else { [] }
  let full = $rec | where ($it starts-with "refused\t") | each { split row "\t" }
  let failed = $mb.status != 200 and ($mb.msg =~ "trusted CI failed") and ($mb.msg =~ "E11") and not ($mb.msg =~ 'vault')
  let logged = ($full | length) == 1 and ($full | all {|f| $f.4 == E11 and $f.5 == core and ($f.8 =~ 'vault') and ($f | get -o 9) == vault })
  let same = (git-out -C $mono rev-parse main) == $up
  print $"  refused by CI, redacted: ($failed); nothing pushed: ($same); new CI notify lines: ($rec | length), refused records with the full text: ($logged)"
  $results = $results | append {id: "FG7b CI fails redacted, refused record", result: (verdict ($failed and $logged and $same))}
  fg-api $c patch $"repos/($c.repo)/pulls/($pb.number)" --body {state: closed} | ignore
  fg-sync $c carol $cc layer/core/main

  title "FG8 leaks: the Forgejo repo and its database"
  let s = store $pub $h
  let db = $x.fjw | path join forgejo.db
  let refs = ^git -C $pub for-each-ref '--format=%(refname)' | lines | where ($it =~ vault)
  let db_ids = $h.commits | where {|i| (^grep -c -a $i $db | complete | get stdout | str trim) != "0" }
  print $"  forge repo store: ($s | select objects vault_objects mono_commits mono_roots | to nuon); refs that name vault: ($refs | length); upstream commit IDs in forgejo.db: ($db_ids | length)"
  $results = $results | append {id: "FG8 no hidden object", result: (verdict ($s.vault_objects == 0 and $s.mono_commits == 0 and $s.mono_roots == 0 and $s.objects > 0 and ($refs | is-empty) and ($db_ids | is-empty)))}

  title "FG9 Forgejo features that write refs: web edit, new branch, git delete, API delete, tag"
  let content = "web edit" | encode base64
  let we = fg-api $c post $"repos/($c.repo)/contents/platform/web.txt" --as alice --body {content: $content, message: "platform: web edit", branch: "layer/platform/main"}
  let we_up = (^git -C $mono show main:platform/web.txt | complete | get stdout | str trim) == "web edit"
  let nb = fg-api $c post $"repos/($c.repo)/branches" --as alice --body {new_branch_name: "side", old_ref_name: "layer/platform/main"}
  let nb_ref = (^git -C $pub rev-parse -q --verify refs/heads/side | complete).exit_code == 0
  fg-sync $c alice $ca layer/platform/main
  let gd = fg-git $c alice -C $ca push origin :layer/platform/main | complete
  fg-keep $c $gd.stderr
  let gd_ref = (^git -C $pub rev-parse -q --verify refs/heads/layer/platform/main | complete).exit_code == 0
  # The API delete runs `git branch -D` with no hook (Forgejo
  # services/repository/branch.go): the ref goes, the next refresh brings
  # it back. Not the default branch (Forgejo refuses that).
  let dflt = fg-api $c get $"repos/($c.repo)" | get body.default_branch
  let target = [layer/product/main layer/platform/main] | where $it != $dflt | first
  let up = git-out -C $mono rev-parse main
  let del = fg-api $c delete $"repos/($c.repo)/branches/($target)" --as alice
  let del_gone = (^git -C $pub rev-parse -q --verify $"refs/heads/($target)" | complete).exit_code != 0
  let rf = svc-run $x refresh --state $state
  let back = (^git -C $pub rev-parse -q --verify $"refs/heads/($target)" | complete).exit_code == 0 and (tips-ok $state [$pub $vlt]) and (git-out -C $mono rev-parse main) == $up
  let tg = fg-api $c post $"repos/($c.repo)/tags" --as alice --body {tag_name: "t1", target: "layer/platform/main"}
  let tg_ref = (^git -C $pub rev-parse -q --verify refs/tags/t1 | complete).exit_code == 0
  print $"  web edit: HTTP ($we.status), upstream has it: ($we_up); branch side: HTTP ($nb.status), exists: ($nb_ref); git delete: exit ($gd.exit_code), ref stays: ($gd_ref)"
  print $"  API delete of ($target): HTTP ($del.status), ref gone: ($del_gone); refresh exit ($rf.exit_code), ref back at the filtered tip, upstream unchanged: ($back); tag: HTTP ($tg.status), exists: ($tg_ref)"
  $results = $results | append {id: "FG9 web edit via push-back", result: (verdict ($we.status == 201 and $we_up))}
  $results = $results | append {id: "FG9 no stray branch, git delete refused", result: (verdict ((not $nb_ref) and $gd.exit_code != 0 and ($gd.stderr =~ "delete refused") and $gd_ref))}
  $results = $results | append {id: "FG9 API delete (no hook): a refresh restores it", result: (verdict ($del.status == 204 and $del_gone and $rf.exit_code == 0 and $back))}
  $results = $results | append {id: "FG9 tag via API", result: (if $tg_ref { "INFO: written without the layer hook" } else { "INFO: no tag" })}

  title "FG10 an upstream push moves layer/core/main; Forgejo's branch API and table follow (the bot pushes through Forgejo)"
  let rd = $fw | path join reader
  ^git clone -q $mono $rd
  let pr = fg-upstream $rd fg10.txt "fg10"
  let git_tip = git-out -C $pub rev-parse layer/core/main
  mut sync = {api: false, table: false, stale: []}
  for i in 1..60 {
    let api_tip = fg-api $c get $"repos/($c.repo)/branches/layer/core/main" | get body | get -o commit.id | default ""
    let rows = open ($x.fjw | path join forgejo.db) | query db "select name, commit_id from branch where is_deleted = 0"
    let git_refs = ^git -C $pub for-each-ref '--format=%(refname:lstrip=2) %(objectname)' refs/heads/layer | lines | parse "{name} {oid}"
    let stale = $git_refs | where {|g| ($rows | where name == $g.name and commit_id == $g.oid | is-empty) } | get name
    $sync = {api: ($git_tip == $api_tip), table: ($stale | is-empty), stale: $stale}
    if $sync.api and $sync.table { break }
    sleep 250ms
  }
  print $"  upstream push: exit ($pr.exit_code); branch API = git: ($sync.api); branch table rows that differ from git: ($sync.stale | length)"
  $results = $results | append {id: "FG10 branch API and table in sync", result: (verdict ($pr.exit_code == 0 and $sync.api and $sync.table))}

  $results = $results | append (fg-race $x $ca)
  $results = $results | append (fg-env $x $rd)
  $results = $results | append (fg-isolation $x $probe $rd)
  $results = $results | append (fg-hostile-config $x $rd)
  $results = $results | append (fg-sandbox $x)
  $results = $results | append (fg-bot $x $rd)
  $results = $results | append (fg-rename $x $ca)
  $results = $results | append (fg-locks $x $ca)
  $results = $results | append (fg-revoke $x $rd)
  $results = $results | append (fg-wait $x $ca)
  $results
}

# FT1 (D23, last case: it kills `serve`): `serve` takes a push request and
# dies (SIGKILL) while its handler waits at the test point
# `forge-handle-start`, before any import or lock; the handler is killed
# too. The hook (wait_max 5 s, progress line each 2 s) refuses the push
# in bounded time, leaves `req/<id>.timeout`, and health reports it. A new
# `serve` answers the request left in `work/` with a refusal.
def fg-wait [x: record, ca: path] {
  title "FT1 serve dies after it takes a push request: the hook refuses it within wait_max; health reports the request"
  let c = $x.c
  let sp = $x.spool
  let conf0 = open --raw $x.conf
  open $x.conf | merge {wait_max: 5, progress: 2} | to nuon | save --force $x.conf
  let up0 = git-out -C $x.mono rev-parse main
  let paused = $x.state | path join test-paused.pid
  rm -f $paused
  "forge-handle-start" | save --force ($x.state | path join test-pause)
  fg-sync $c alice $ca layer/platform/main
  write ($ca | path join platform ft1.txt) "ft1"
  let log = $x.fw | path join ft1-push.nuon
  let t0 = date now
  job spawn { fg-push $c alice $ca layer/platform/main "platform: ft1" | to nuon | save-atomic $log } | ignore
  let took = wait-until { $paused | path exists } 60
  let svc = holder-field ($sp | path join serve.lock) pid
  let handler = if $took { open --raw $paused | str trim | into int } else { 0 }
  if $svc > 0 { try { kill --force $svc } }
  if $handler > 0 { try { kill --force $handler } }
  let done = wait-until { $log | path exists } 60
  let secs = ((date now) - $t0) / 1sec
  let r = if $done { open $log } else { {exit_code: -1, stderr: ""} }
  let refused = $r.exit_code != 0 and ($r.stderr =~ 'forge: refused: no answer from the mirror service in 5 s \(request [^)]+\)\. The upstream can have this change\.')
  let progress = $r.stderr =~ 'forge: waiting for the mirror service'
  let marks = glob ($sp | path join req "*.timeout")
  let id = $marks | get -o 0 | default "" | path basename | str replace ".timeout" ""
  let h = svc-run $x health --state $x.state --spool $sp --nuon
  let rec = try { $h.stdout | from nuon } catch { {items: []} }
  let reported = $rec.items | any {|i| $i.severity == action and $i.check == forge and $i.subject == $"req/($id).timeout" }
  let up_same = (git-out -C $x.mono rev-parse main) == $up0
  print $"  serve pid ($svc) and handler pid ($handler) killed: ($took); push: exit ($r.exit_code) after ($secs | math round --precision 1) s, refused: ($refused), progress line: ($progress); timeout records: ($marks | length), health action: ($reported); upstream unchanged: ($up_same)"
  # A new serve answers the request left in work/ with a refusal.
  $conf0 | save --force $x.conf
  let svc_sb = $x.svc_sb
  let am = $x.am
  let state = $x.state
  let svc_log = $x.svc_log
  let envs = $x.hostile_env | merge {TMPDIR: ($state | path join tmp)}
  job spawn { with-env $envs { ^sandbox-exec -f $svc_sb $nu.current-exe $am forge serve --state $state --spool $sp o+e>> $svc_log } } | ignore
  let res = $sp | path join res $"($id).nuon"
  let answered = ($id | is-not-empty) and (wait-until { $res | path exists } 60)
  let stopped = $answered and ((open $res | get stderr) =~ "stopped during this request")
  let work_empty = glob ($sp | path join work "*") | is-empty
  print $"  new serve: request ($id) answered with the stop refusal: ($stopped); work/ empty: ($work_empty)"
  for m in $marks { rm -f $m }
  rm -f $paused ($x.state | path join test-pause)
  [{id: "FT1 serve dies: bounded refusal, health record", result: (verdict ($took and $done and $refused and $progress and $secs < 20 and ($marks | length) == 1 and $reported and $up_same and $stopped and $work_empty))}]
}

# FR1: a refresh between the upstream push of a forge merge and the
# receive-pack update of the layer ref. The test delay holds the merge
# after the upstream push, and a refresh runs meanwhile (over HTTP, as the
# bot, into the repo whose receive-pack waits in the hook). With the
# inflight marker on the layer ref, the refresh leaves the ref and the
# merge lands. The negative control marks another ref (`test-mark-ref`):
# the refresh moves the layer ref, and the forge merge fails with the
# commit upstream.
def fg-race-once [x: record, ca: path, tag: string, wrong: bool] {
  let c = $x.c
  let state = $x.state
  fg-sync $c alice $ca layer/platform/main
  write ($ca | path join platform $"($tag).txt") $tag
  fg-push $c alice $ca $"refs/for/layer/platform/main/($tag)" $"platform: ($tag)" | ignore
  let p = fg-newest-pr $c
  fg-approve $c erin $p.number $p.head.sha | ignore
  sleep 1sec
  let before = git-out -C $x.pub rev-parse layer/platform/main
  rm -f ($state | path join test-delayed)
  if $wrong { "refs/review/forge-race-control" | save --force ($state | path join test-mark-ref) }
  "after-upstream-push 5" | save --force ($state | path join test-delay)
  let out = $x.fw | path join $"($tag)-merge.nuon"
  job spawn { fg-merge $c erin $p.number $p.head.sha | to nuon | save --force $out } | ignore
  for i in 1..600 { if ($state | path join test-delayed | path exists) { break }; sleep 100ms }
  let upstream_has = (^git -C $x.mono log --format=%s -n 1 main | str trim) == $"platform: ($tag)"
  let t0 = date now
  let rf = svc-run $x refresh --state $state
  let rf_ms = ((date now) - $t0) / 1ms | math round
  let during = not ($out | path exists)
  let after_refresh = git-out -C $x.pub rev-parse layer/platform/main
  for i in 1..600 { if ($out | path exists) { break }; sleep 100ms }
  sleep 200ms
  let m = open $out
  rm -f ($state | path join test-mark-ref)
  let lr = git-out -C $x.pub rev-parse layer/platform/main
  let st = fg-pr-state $c $p.number
  print $"  ($tag): upstream had the commit before the refresh: ($upstream_has); refresh exit ($rf.exit_code) in ($rf_ms) ms while the merge waited: ($during); layer ref moved by the refresh: ($after_refresh != $before); merge HTTP ($m.status); layer ref = head: ($lr == $p.head.sha); PR: ($st | to nuon)"
  {p: $p, m: $m, st: $st, upstream_has: $upstream_has, during: $during, moved: ($after_refresh != $before), head_ok: ($lr == $p.head.sha), refresh_ok: ($rf.exit_code == 0)}
}

def fg-race [x: record, ca: path] {
  title "FR1 a refresh lands between the upstream push and the forge's ref update"
  let ok = fg-race-once $x $ca fr1 false
  let good = $ok.upstream_has and $ok.during and $ok.refresh_ok and (not $ok.moved) and $ok.m.status == 200 and $ok.head_ok and $ok.st.merged and (tips-ok $x.state [$x.pub $x.vlt])
  title "FR1n negative control: the marker on another ref (the spike's form)"
  let bad = fg-race-once $x $ca fr1n true
  let control = $bad.upstream_has and $bad.during and $bad.moved and $bad.m.status != 200
  fg-api $x.c patch $"repos/($x.c.repo)/pulls/($bad.p.number)" --body {state: closed} | ignore
  [
    {id: "FR1 race: marker on the layer ref", result: (verdict $good)}
    {id: "FR1n control: marker elsewhere fails", result: (verdict $control)}
  ]
}

# FE1: the service runs with a hostile git env (HOME, XDG, GIT_CONFIG_*,
# GIT_CONFIG_PARAMETERS: core.hooksPath = accept-all hooks). Control: the
# same env on a plain push to a copy of the upstream skips its hook, and a
# sealed edit lands there. The forge path refused the sealed edits (FG1,
# FG7), and no canary appeared. FE1b: a hostile HTTP env (the forge URL
# and all HTTP sent to a dead port) on a refresh and on the upstream
# post-receive does not reach the git calls to the forge.
def fg-env [x: record, rd: path] {
  title "FE1 clean env: a hostile core.hooksPath in the service env does not skip the upstream hook"
  let served = glob ($x.hostile | path join "canary-*") | length
  let copy = $x.fw | path join hostile-up.git
  ^git clone -q --bare $x.mono $copy
  write ($copy | path join hooks pre-receive) "#!/bin/sh\nexec layer hook pre-receive"
  chmod +x ($copy | path join hooks pre-receive)
  ^git -C $rd pull -q --ff-only
  write ($rd | path join core LICENSE) "license by a platform owner"
  ^git -C $rd commit -qam "core: hostile control"
  let plain = with-env {LAYER_OWNERS: "@platform-team", LAYER_READERS: ""} { ^git -C $rd push $copy HEAD:main | complete }
  let hostile = with-env ($x.hostile_env | merge {LAYER_OWNERS: "@platform-team", LAYER_READERS: ""}) { ^git -C $rd push $copy HEAD:main | complete }
  let canaries = glob ($x.hostile | path join "canary-*") | each { path basename }
  ^git -C $rd reset -q --hard HEAD~1
  print $"  canaries after all forge cases: ($served); control: plain push refused: ($plain.exit_code != 0); hostile push accepted: ($hostile.exit_code == 0); canaries: ($canaries | str join ', ')"
  let control = $plain.exit_code != 0 and $hostile.exit_code == 0 and ($canaries | is-not-empty)
  for f in (glob ($x.hostile | path join "canary-*")) { rm $f }

  title "FE1b a hostile HTTP env (url.insteadOf, http.proxy to a dead port) on the refresh and the upstream post-receive"
  let hh = {GIT_CONFIG_COUNT: "2", GIT_CONFIG_KEY_0: "url.http://127.0.0.1:9/.insteadOf", GIT_CONFIG_VALUE_0: $x.c.url, GIT_CONFIG_KEY_1: "http.proxy", GIT_CONFIG_VALUE_1: "http://127.0.0.1:9"}
  let ctl = with-env $hh { ^git ls-remote $"($x.c.url)root/public.git" | complete }
  let pu = fg-upstream $rd fe1b.txt "fe1b" --vars $hh
  let moved = (^git -C $x.pub show layer/core/main:core/fe1b.txt | complete | get stdout | str trim) == "fe1b"
  let rf = with-env $hh { svc-run $x refresh --state $x.state }
  print $"  control: ls-remote with that env fails: ($ctl.exit_code != 0); upstream push: exit ($pu.exit_code), forge ref moved by its post-receive: ($moved); refresh with that env: exit ($rf.exit_code)"
  let fe1b = $ctl.exit_code != 0 and $pu.exit_code == 0 and $moved and $rf.exit_code == 0 and (tips-ok $x.state [$x.pub $x.vlt])
  [
    {id: "FE1 clean env (control + FG1/FG7 refused, no canary)", result: (verdict ($control and $served == 0))}
    {id: "FE1b hostile HTTP env does not reach forge git", result: (verdict $fe1b)}
  ]
}

# A canary script: it appends `<key> <side>` to `log`. The side shows
# which sandbox runs it: only the forge side cannot read the state, only
# the service cannot read the forge's app.ini, and a process outside both
# reads both.
def fg-canary [x: record, dir: path, key: string, log: path] {
  let f = $dir | path join $"canary-($key)"
  let body = [
    "#!/bin/sh"
    $"s=no; cat '($x.state)/config.nuon' >/dev/null 2>&1 && s=yes"
    $"f=no; cat '($x.ini)' >/dev/null 2>&1 && f=yes"
    "case \"$s$f\" in noyes) side=forge;; yesno) side=service;; yesyes) side=outside;; *) side=none;; esac"
    $"echo \"($key) $side\" >> '($log)'"
    "exit 0"
  ] | str join "\n"
  $"($body)\n" | save --force $f
  chmod +x $f
  $f
}

# FI1: the forge side never opens the state. FI2: hooks and alternates
# planted in the forge repo act only inside the forge: the service never
# opens the repo (and Forgejo runs its hooks from its own hooks path).
def fg-isolation [x: record, probe: bool, rd: path] {
  let c = $x.c
  title "FI1 isolation: Forgejo and its hooks cannot read the state; the path guard; no state data in the forge"
  let cfg = $x.state | path join config.nuon
  let outside = (open --raw $cfg | is-not-empty)
  let inside = ^sandbox-exec -p $x.fj_profile /bin/cat $cfg | complete
  let guard = with-env {AUDIENCE_MIRROR_SIDE: forge} { ^nu $x.am review list --state $x.state --audience public | complete }
  let outs = open --raw $c.outputs
  let up_ids = ^git -C $x.mono rev-list --all | lines
  let leaked_ids = $up_ids | where {|i| $outs | str contains $i }
  let named_state = $outs | str contains ($x.state | path expand)
  let guard_hit = $outs =~ "forge side: refused"
  print $"  probe from inside the forge hook: denied: ($probe); cat of the state from the Forgejo sandbox: exit ($inside.exit_code); readable outside: ($outside)"
  print $"  path guard on a state accessor: exit ($guard.exit_code) \(($guard.stderr | lines | where ($it =~ 'forge side') | first 1 | str join)\)"
  print $"  forge outputs: upstream commit IDs ($leaked_ids | length), state path named: ($named_state), guard errors: ($guard_hit)"
  let fi1 = $probe and $inside.exit_code != 0 and $outside and $guard.exit_code != 0 and ($guard.stderr =~ "forge side: refused") and ($leaked_ids | is-empty) and (not $named_state) and (not $guard_hit)

  title "FI2 hooks and alternates planted in the forge repo: they never run in the service"
  let cd = $x.fw | path join fi2-canary
  mkdir $cd
  let log = $cd | path join log
  for hname in [pre-receive update post-receive post-update reference-transaction pre-auto-gc] {
    let f = fg-canary $x $cd $hname $log
    ^cp $f ($x.pub | path join hooks $hname)
  }
  let alt = $x.pub | path join objects info alternates
  $"($x.state | path join builder.git objects)\n" | save --force $alt
  let p = fg-upstream $rd fi2.txt "fi2"
  let g = svc-run $x gc --state $x.state
  let r = svc-run $x refresh --state $x.state
  rm $alt
  for hname in [pre-receive update post-receive post-update reference-transaction pre-auto-gc] { rm -f ($x.pub | path join hooks $hname) }
  let moved = (^git -C $x.pub show layer/core/main:core/fi2.txt | complete | get stdout | str trim) == "fi2"
  let ran = if ($log | path exists) { open --raw $log | lines } else { [] }
  let svc_ran = $ran | where ($it =~ ' (service|outside)$')
  print $"  upstream push: exit ($p.exit_code), forge ref moved: ($moved); gc: exit ($g.exit_code); refresh with alternates planted: exit ($r.exit_code); planted hooks that ran: ($ran | length) \(in the service or outside the forge: ($svc_ran | length)\)"
  [
    {id: "FI1 forge side cannot read the state", result: (verdict $fi1)}
    {id: "FI2 planted hooks, alternates: never in the service", result: (verdict ($p.exit_code == 0 and $moved and $g.exit_code == 0 and $r.exit_code == 0 and ($svc_ran | is-empty) and (tips-ok $x.state [$x.pub $x.vlt])))}
  ]
}

# FH1: a hostile `config` in the forge repo. Each key runs a canary
# (fg-canary). Positive control: the transport that the service used
# before the split (a local push into the forge repo) runs the planted
# `core.alternateRefsCommand` of the included file, outside the forge
# sandbox. Then the service runs a refresh after an upstream push (in its
# sandbox), a refresh outside its sandbox, a gc and a refresh: no canary
# runs in the service or outside the forge, and the forge refs end at the
# filtered tips. Canaries that Forgejo's own git runs (it reads its repo
# config) are counted, not refused: the forge is trusted for its own repo.
def fg-hostile-config [x: record, rd: path] {
  title "FH1 a hostile config in the forge repo (core.fsmonitor, core.hooksPath, filters, core.sshCommand, include.path, ...): nothing runs in the service"
  let cd = $x.fw | path join fh1
  mkdir ($cd | path join hooks)
  # An alternate is used for refs only if it is `<repo>/objects` of a repo.
  ^git init -q --bare ($cd | path join alt.git)
  let log = $cd | path join log
  let k = {|key| fg-canary $x $cd $key $log }
  for hname in [pre-receive update post-receive post-update reference-transaction proc-receive push-to-checkout pre-auto-gc] {
    ^cp (do $k $"hook-($hname)") ($cd | path join hooks $hname)
  }
  let inc = $cd | path join included.config
  [
    "[core]" $"\talternateRefsCommand = (do $k alternateRefsCommand)" $"\tpager = (do $k pager)" $"\teditor = (do $k editor)" $"\taskPass = (do $k askPass)"
    "[credential]" $"\thelper = !(do $k credential)"
    "[gpg]" $"\tprogram = (do $k gpg)"
    "[diff]" $"\texternal = (do $k diff)"
  ] | str join "\n" | save --force $inc
  let cfg = $x.pub | path join config
  let orig = open --raw $cfg
  let hostile = [
    $orig
    "[core]" $"\tfsmonitor = (do $k fsmonitor)" $"\thooksPath = ($cd | path join hooks)" $"\tsshCommand = (do $k sshCommand)"
    "[filter \"evil\"]" $"\tclean = (do $k filter-clean)" $"\tsmudge = (do $k filter-smudge)" $"\tprocess = (do $k filter-process)"
    "[include]" $"\tpath = ($inc)"
  ] | str join "\n"
  $"($hostile)\n" | save --force $cfg
  mkdir ($x.pub | path join info)
  "* filter=evil\n" | save --force ($x.pub | path join info attributes)
  let alt = $x.pub | path join objects info alternates
  $"($cd | path join alt.git objects)\n" | save --force $alt

  # Positive control: the transport of the old service refresh, a local
  # push from the builder (its receive-pack runs in the forge repo and
  # reads its config; a dry run sends nothing), outside both sandboxes.
  let b = $x.state | path join builder.git
  let ctl = ^git -C $b push --dry-run --porcelain $x.pub "refs/filtered/core/heads/main:refs/heads/fh1-control" | complete
  let ctl_ran = if ($log | path exists) { open --raw $log | lines } else { [] }
  rm -f $log

  let pu = fg-upstream $rd fh1.txt "fh1"
  let r_out = ^nu $x.am refresh --state $x.state | complete
  let g = svc-run $x gc --state $x.state
  let r_in = svc-run $x refresh --state $x.state
  let ran = if ($log | path exists) { open --raw $log | lines } else { [] }

  $orig | save --force $cfg
  rm -f ($x.pub | path join info attributes) $alt
  let tips = tips-ok $x.state [$x.pub $x.vlt]
  let moved = (^git -C $x.pub show layer/core/main:core/fh1.txt | complete | get stdout | str trim) == "fh1"
  let bad = $ran | where ($it =~ ' (service|outside)$')
  let forge = $ran | where ($it =~ ' forge$') | each { split row " " | first } | uniq
  print $"  control \(old local transport, exit ($ctl.exit_code)\): ($ctl_ran | str join ', ')"
  print $"  service: upstream push exit ($pu.exit_code); refresh outside the sandbox exit ($r_out.exit_code); gc exit ($g.exit_code); refresh exit ($r_in.exit_code); forge refs at the filtered tips: ($tips); fh1.txt in the forge: ($moved)"
  print $"  canaries in the service or outside the forge: ($bad | length) ($bad | str join ', '); in the forge \(Forgejo's own git\): ($forge | str join ', ')"
  let control = $ctl_ran | any {|l| $l == "alternateRefsCommand outside" }
  [{id: "FH1 hostile forge repo config: nothing runs in the service", result: (verdict ($control and $pu.exit_code == 0 and $r_out.exit_code == 0 and $g.exit_code == 0 and $r_in.exit_code == 0 and ($bad | is-empty) and $tips and $moved))}]
}

# FS1: the service sandbox. From inside it the forge repo and database
# cannot be read or written, the state can; the git call of the old
# transport (into the forge repo) fails there (negative control). `forge
# serve` ran in it for every forge case and handled requests.
def fg-sandbox [x: record] {
  title "FS1 the service sandbox: no read or write of the forge's files; the old transport fails in it"
  let sb = {|...a| ^sandbox-exec -f $x.svc_sb ...$a | complete }
  let r_cfg = do $sb /bin/cat ($x.pub | path join config)
  let r_db = do $sb /bin/cat ($x.fjw | path join forgejo.db)
  let r_tok = do $sb /bin/cat ($x.fw | path join forge-side hook.token)
  let w_pub = do $sb /usr/bin/touch ($x.pub | path join fs1)
  let r_state = do $sb /bin/cat ($x.state | path join config.nuon)
  let w_state = do $sb /usr/bin/touch ($x.state | path join fs1)
  rm -f ($x.state | path join fs1)
  let old = ^sandbox-exec -f $x.svc_sb git -C $x.pub -c core.hooksPath=/dev/null for-each-ref refs/heads/layer | complete
  let handled = open --raw $x.svc_log | lines | where ($it starts-with "forge serve: request") | length
  print $"  from the service sandbox: read forge config: exit ($r_cfg.exit_code), forgejo.db: exit ($r_db.exit_code), hook token: exit ($r_tok.exit_code); write into the forge repo: exit ($w_pub.exit_code); read state: exit ($r_state.exit_code), write state: exit ($w_state.exit_code)"
  print $"  old transport \(git -C forge repo\) in the sandbox: exit ($old.exit_code); requests handled by the sandboxed serve: ($handled)"
  let ok = $r_cfg.exit_code != 0 and $r_db.exit_code != 0 and $r_tok.exit_code != 0 and $w_pub.exit_code != 0 and $r_state.exit_code == 0 and $w_state.exit_code == 0 and $old.exit_code != 0 and $handled > 0
  [{id: "FS1 service sandbox denies the forge", result: (verdict $ok)}]
}

# FB1: a bot push (the refresh) makes no spool request. With a wrong bot
# ID in forge.nuon, the bot push goes to the service as a user push and is
# refused at once (unknown forge user): the refresh fails, nothing hangs.
def fg-bot [x: record, rd: path] {
  title "FB1 bot pushes make no spool request; a wrong bot ID fails the refresh at once"
  let count = { open --raw $x.svc_log | lines | where ($it starts-with "forge serve: request") | length }
  let n0 = do $count
  let p1 = fg-upstream $rd fb1a.txt "fb1a"
  let moved1 = (^git -C $x.pub show layer/core/main:core/fb1a.txt | complete | get stdout | str trim) == "fb1a"
  let n1 = do $count
  let conf = open $x.conf
  $conf | upsert bot 999999 | to nuon | save --force $x.conf
  let t0 = date now
  let p2 = fg-upstream $rd fb1b.txt "fb1b"
  let s2 = ((date now) - $t0) / 1sec
  let moved2 = (^git -C $x.pub show layer/core/main:core/fb1b.txt | complete | get stdout | str trim) == "fb1b"
  let refused = $p2.stderr =~ "unknown forge user"
  $conf | to nuon | save --force $x.conf
  let rf = svc-run $x refresh --state $x.state
  let moved3 = (^git -C $x.pub show layer/core/main:core/fb1b.txt | complete | get stdout | str trim) == "fb1b"
  print $"  bot push: forge ref moved: ($moved1), spool requests: ($n1 - $n0); wrong bot ID: refresh refused \(unknown forge user\): ($refused) in ($s2 | math round --precision 1) s, ref moved: ($moved2); fixed: refresh exit ($rf.exit_code), ref moved: ($moved3)"
  let ok = $p1.exit_code == 0 and $moved1 and $n1 == $n0 and $p2.exit_code == 0 and $refused and (not $moved2) and $s2 < 60 and $rf.exit_code == 0 and $moved3 and (tips-ok $x.state [$x.pub $x.vlt])
  [{id: "FB1 bot push: no request; wrong bot fails fast", result: (verdict $ok)}]
}

# FG11: users keyed on the Forgejo user ID. The admin renames erin: her
# direct push is refused, and her approval does not count. A new user
# named erin (a new ID) is refused.
def fg-rename [x: record, ca: path] {
  let c = $x.c
  title "FG11 renames: refused by user ID"
  fg-sync $c alice $ca layer/platform/main
  write ($ca | path join platform fg11.txt) "fg11"
  fg-push $c alice $ca refs/for/layer/platform/main/fg11 "platform: fg11" | ignore
  let p = fg-newest-pr $c
  fg-approve $c erin $p.number $p.head.sha | ignore
  let rn = fg-api $c post "admin/users/erin/rename" --body {new_username: "erin2"}
  print $"  rename erin -> erin2: HTTP ($rn.status)"
  let up = git-out -C $x.mono rev-parse main
  let content = "renamed" | encode base64
  let we = fg-api $c post $"repos/($c.repo)/contents/platform/fg11-web.txt" --as erin --body {content: $content, message: "platform: by erin2", branch: "layer/platform/main"}
  let we_msg = $we.body | to text
  fg-keep $c $we_msg
  let m = fg-merge $c alice $p.number $p.head.sha
  let pw = random chars --length 24
  ^$x.fj --config $x.ini --work-path $x.fjw admin user create --username erin --email "erin-new@example.invalid" --password $pw --must-change-password=false o+e>| ignore
  let tok = ^$x.fj --config $x.ini --work-path $x.fjw admin user generate-access-token -u erin -t e2e2 --scopes all --raw | str trim
  $tok | save --force ($c.secrets | path join "erin-new.token")
  fg-api $c put $"repos/($c.repo)/collaborators/erin" --body {permission: write} | ignore
  let we2 = fg-api $c post $"repos/($c.repo)/contents/platform/fg11-new.txt" --as erin-new --body {content: $content, message: "platform: by new erin", branch: "layer/platform/main"}
  let we2_msg = $we2.body | to text
  fg-keep $c $we2_msg
  let same = (git-out -C $x.mono rev-parse main) == $up
  print $"  erin2 web edit: HTTP ($we.status), rename refused: ($we_msg =~ 'renames are refused'); merge with only erin2's approval: HTTP ($m.status), approval dropped: ($m.msg =~ 'does not count'); new erin: HTTP ($we2.status), unknown: ($we2_msg =~ 'unknown forge user'); upstream unchanged: ($same)"
  fg-api $c patch $"repos/($c.repo)/pulls/($p.number)" --body {state: closed} | ignore
  [{id: "FG11 rename refused (ID key)", result: (verdict ($we.status != 201 and ($we_msg =~ "renames are refused") and $m.status != 200 and ($m.msg =~ "no approval by an owner of layer platform") and $we2.status != 201 and ($we2_msg =~ "unknown forge user") and $same))}]
}

# FL1: three rounds of a forge merge, two refreshes and a gc started
# together, all in the service sandbox. Each branch refresh holds for 2 s
# before its mirror pushes (`test-refresh-hold`), so the merge's push-back,
# its post-receive refresh, the refreshes and the gc overlap on the locks.
# All finish before a deadline far below the lock timeout, no lock is
# taken over, no lock file is left, the merges land, the tips are right.
def fg-locks [x: record, ca: path] {
  let c = $x.c
  let state = $x.state
  title "FL1 lock stress: forge merge + refresh + refresh + gc at once, three rounds"
  let hold = $state | path join test-refresh-hold
  let rounds = 1..3 | each {|i|
    fg-sync $c alice $ca layer/platform/main
    write ($ca | path join platform $"fl1-($i).txt") $"fl1 ($i)"
    fg-push $c alice $ca $"refs/for/layer/platform/main/fl1-($i)" $"platform: fl1 ($i)" | ignore
    let p = fg-newest-pr $c
    fg-approve $c dave $p.number $p.head.sha | ignore
    sleep 1sec
    "2" | save --force $hold
    let d = $x.fw | path join $"fl1-($i)"
    mkdir $d
    let t0 = date now
    job spawn { svc-run $x refresh --state $state | to nuon | save --force ($d | path join refresh1.nuon) } | ignore
    sleep 300ms
    job spawn { fg-merge $c dave $p.number $p.head.sha | to nuon | save --force ($d | path join merge.nuon) } | ignore
    sleep 300ms
    job spawn { svc-run $x gc --state $state | to nuon | save --force ($d | path join gc.nuon) } | ignore
    job spawn { svc-run $x refresh --state $state | to nuon | save --force ($d | path join refresh2.nuon) } | ignore
    let files = [refresh1 merge gc refresh2] | each {|n| $d | path join $"($n).nuon" }
    for k in 1..1800 { if ($files | all { path exists }) { break }; sleep 100ms }
    sleep 200ms
    rm -f $hold
    let secs = ((date now) - $t0) / 1sec
    let done = $files | all { path exists }
    let rs = if $done { $files | each { open } } else { [] }
    let text = $rs | each {|r| ($r.stderr? | default "") + ($r.msg? | default "") } | str join "\n"
    let took = $text =~ "taking over a stale lock|another process took over"
    let codes = $rs | each {|r| $r.exit_code? | default $r.status? }
    let landed = (git-out -C $x.pub rev-parse layer/platform/main) == $p.head.sha
    let left = held-locks ($state | path join locks)
    print $"  round ($i): all done: ($done) in ($secs | math round --precision 1) s; exits/HTTP: ($codes | str join ' '); merge landed: ($landed); takeovers: ($took); lock files left: ($left | str join ', ')"
    $done and ($codes == [0 200 0 0]) and $landed and (not $took) and ($left | is-empty) and $secs < 180
  }
  let tips = tips-ok $state [$x.pub $x.vlt]
  [{id: "FL1 lock stress: no deadlock, no takeover", result: (verdict (($rounds | all { $in }) and $tips))}]
}

# FV1: revocation through the forge. A push to main closes the product
# layer (readers): the refresh deletes layer/product/main as the bot, the
# forge hook drops the pull request refs of product and runs the gc, and
# no object that only product reached stays in the forge repo. Three pull
# requests of product: p1 is open before the revocation (`forge-gc`
# drops it); the AGit pushes of p2 and p3 stop in their post-receive
# before the check (test point `agit-post-receive`) and `forge-gc` leaves
# both alone (test file `test-skip-sweep`), as if Forgejo wrote their refs
# after it. Then p2's check deletes p2; p3's check is off
# (`test-skip-recheck`): the control, whose ref and objects stay.
def fg-revoke [x: record, rd: path] {
  title "FV1 revocation: product leaves the public allowlist; the bot deletes its ref; its pull requests and objects leave the forge"
  let c = $x.c
  let others = ^git -C $x.pub for-each-ref '--format=%(refname)' | lines | where ($it !~ '^refs/heads/layer/product/') and ($it !~ '^refs/pull/')
  let reach_others = ^git -C $x.pub rev-list --objects ...$others | lines | each { split row " " | first }
  let only = ^git -C $x.pub rev-list --objects refs/heads/layer/product/main | lines | each { split row " " | first } | where $it not-in $reach_others
  let cp = $x.fw | path join alice-product
  fg-git $c alice clone -q -b layer/product/main $"($c.url)root/public.git" $cp
  write ($cp | path join product fv1-1.txt) "fv1 1"
  let r1 = fg-push $c alice $cp refs/for/layer/product/main/fv1-1 "product: fv1 1"
  let p1 = fg-newest-pr $c
  touch ($x.pub | path join test-wait.agit-post-receive)
  let ps = [2 3] | each {|i|
    ^git -C $cp reset -q --hard origin/layer/product/main
    write ($cp | path join product $"fv1-($i).txt") $"fv1 ($i)"
    ^git -C $cp add -A
    ^git -C $cp commit -qm $"product: fv1 ($i)" --no-verify
    let log = $x.fw | path join $"fv1-($i).nuon"
    job spawn { fg-git $c alice -C $cp push origin $"HEAD:refs/for/layer/product/main/fv1-($i)" | complete | to nuon | save-atomic $log } | ignore
    wait-waiting $x.pub agit-post-receive ($i - 1)
    {pr: (fg-newest-pr $c).number, log: $log}
  }
  $"($ps.0.pr) ($ps.1.pr)" | save --force ($x.pub | path join test-skip-sweep)
  $"($ps.1.pr)" | save --force ($x.pub | path join test-skip-recheck)
  let pull = {|n| (^git -C $x.pub rev-parse -q --verify $"refs/pull/($n)/head" | complete | get exit_code) == 0 }
  let nums = [$p1.number $ps.0.pr $ps.1.pr]
  let before = $nums | each {|n| do $pull $n }
  ^git -C $rd pull -q --ff-only
  $"(open --raw ($rd | path join product LAYER.toml) | str trim)\nreaders  = [\"@product-team\"]\n" | save --force ($rd | path join product LAYER.toml)
  ^git -C $rd commit -qam "product: close"
  let p = with-env {LAYER_READERS: "@product-team", LAYER_OWNERS: "@product-team"} { ^git -C $rd push origin HEAD:main | complete }
  let after_gc = $nums | each {|n| do $pull $n }
  rm -f ($x.pub | path join test-wait.agit-post-receive)
  touch ($x.pub | path join test-go.agit-post-receive)
  for q in $ps { wait-file $q.log }
  sleep 200ms
  let pushes = $ps | each {|q| open $q.log }
  let after_check = $nums | each {|n| do $pull $n }
  let msg = ($pushes.0.stderr | str contains $"forge: refs/pull/($ps.0.pr)/head: its layer left this repo during the push; deleted") and not ($pushes | any {|q| $q.stderr =~ "Error:" })
  # The control's ref keeps product objects; then it goes by hand.
  let all0 = ^git -C $x.pub cat-file --batch-all-objects '--batch-check=%(objectname)' | lines
  let control_kept = $only | where $it in $all0 | is-not-empty
  ^git -C $x.pub update-ref -d $"refs/pull/($ps.1.pr)/head"
  ^git -C $x.pub reflog expire --expire=now --all
  ^git -C $x.pub gc -q --prune=now
  glob ($x.pub | path join "test-*") | each {|f| rm -f $f } | ignore
  let refs = ^git -C $x.pub for-each-ref '--format=%(refname)' refs/heads/layer | lines | where ($it =~ '/product/')
  let all = ^git -C $x.pub cat-file --batch-all-objects '--batch-check=%(objectname)' | lines
  let kept = $only | where $it in $all
  let s = store $x.pub (hidden $x.mono)
  print $"  pull requests p1 #($p1.number), p2 #($ps.0.pr), p3 #($ps.1.pr) \(control\): refs before ($before | str join ' '), after forge-gc ($after_gc | str join ' '), after the AGit checks ($after_check | str join ' '); AGit pushes: exit ($pushes | get exit_code | str join ' '); p2 told: ($msg)"
  print $"  upstream push: exit ($p.exit_code); product refs left in the forge: ($refs | length); control kept product objects: ($control_kept); objects only product reached: ($only | length), still in the forge store after the control's ref went: ($kept | length); unreachable objects: ($s.unreachable)"
  let prs_ok = $r1.exit_code == 0 and $before == [true true true] and $after_gc == [false true true] and $after_check == [false false true] and ($pushes | all {|q| $q.exit_code == 0 }) and $msg and $control_kept
  [{id: "FV1 revocation: ref, pull requests and objects leave the forge", result: (verdict ($p.exit_code == 0 and $prs_ok and ($refs | is-empty) and ($only | is-not-empty) and ($kept | is-empty) and $s.unreachable == 0 and (tips-ok $x.state [$x.pub $x.vlt])))}]
}

