#!/usr/bin/env nu
# Mirror per audience (docs/secret-layers.md §8): cases G1'-G6', a 30-push
# loop and the refresh of the other mirrors. Tools: `mise install`
# (josh-filter), `cargo build --release` (layer, example git-http).
#
# Upstream: a bare fixture repo on disk with `layer hook pre-receive` and
# the refresh as post-receive. Two audiences: `public` (readers "") and
# `vault` (readers "@vault-team"). examples/git-http serves only the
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
  work?: path # Work directory. Default: .work/audience-mirror-e2e
  --port: int = 8901 # git-http port for the mirrors
  --bin: path # Directory with layer and examples/git-http. Default: target/release
  --loop: int = 30 # Pushes in the loop case
] {
  let root = $env.FILE_PWD | path dirname
  let work = $work | default ($root | path join .work audience-mirror-e2e) | path expand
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
  write ($mono | path join hooks post-receive) $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($script)' post-receive '($state)'"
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
  "user\towners\nalice\t@platform-team\ncarol\t@core-team\nbob\t@vault-team\n" | save --force ($state | path join users.tsv)
  let auth = $work | path join auth.txt
  "alice /public.git\ncarol /public.git\nbob /vault.git\n" | save $auth

  let job = job spawn { try { ^git-http $mirrors $port --auth $auth o+e> ($work | path join git-http.log) } }
  let base = $"127.0.0.1:($port)"
  let res = try {
    wait-for $"http://bob:x@($base)/vault.git"
    cases $work $base $mono $state $pub $vlt $loop
  } catch {|e|
    stop $job $work
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  stop $job $work
  title "Results"
  print ($res | table --width 160)
}

# Stop the git-http job of this run, then any git-http left on this work
# dir (a child of that job).
def stop [job: int, work: path] {
  job kill $job
  ps --long | where name == git-http and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
}

def cases [work: path, base: string, mono: path, state: path, pub: path, vlt: path, n: int] {
  let alice = $"http://alice:x@($base)/public.git"
  let carol = $"http://carol:x@($base)/public.git"
  let bob = $"http://bob:x@($base)/vault.git"
  mut results = []

  let h = hidden $mono
  print $"\nhidden objects in the upstream: vault ($h.vault | length), commits ($h.commits | length), root trees ($h.roots | length)"

  title "G1' alice clones platform from the public mirror; whole store check"
  let clone = $work | path join alice
  ^git clone -q -b layer/platform/main $alice $clone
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
  let cc = $work | path join carol
  ^git clone -q -b layer/core/main $carol $cc
  cd $cc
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
  let rd = $work | path join reader
  ^git clone -q $mono $rd
  cd $rd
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
  let lock_left = $state | path join lock | path exists
  let subjects = ^git -C $mono log --format=%s -n 3 main | lines
  let tips_ok = ([[m, id]; [$pub platform] [$pub core] [$vlt platform]] | all {|t|
    (git-out -C $t.m rev-parse $"layer/($t.id)/main") == (git-out -C ($state | path join builder.git) rev-parse $"refs/filtered/($t.id)/main")
  })
  # Each push lands, or is refused as "behind" (the other push changed its
  # filtered history first). Never both refused, never a stale mirror.
  let ok_rows = $rows | all {|r| $r.exit == 0 or ($r.refusal =~ "behind") }
  let landed = $rows | where exit == 0 | get who
  let in_up = $landed | all {|w| if $w == alice { "platform: concurrent" in $subjects } else { "core: conf" in $subjects } }
  print $"  lock left: ($lock_left); mirror refs = filtered tips: ($tips_ok); landed: ($landed | str join ', ')"
  $results = $results | append {id: "C1 concurrent", result: (verdict ($ok_rows and ($landed | is-not-empty) and $in_up and not $lock_left and $tips_ok))}
  ^git fetch -q
  ^git reset -q --hard origin/layer/platform/main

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
  ^nu $script build vault --readers "" --upstream $mono --state $state --out $vlt | ignore
  let refs = ^git -C $vlt for-each-ref '--format=%(refname:short)' | lines
  let s = store $vlt $h
  print $"  vault.git refs: ($refs | str join ', ')"
  print ($s | table --width 160)
  $results = $results | append {id: "A1 revocation", result: (verdict ((clean $s) and not ("layer/vault/main" in $refs)))}
  $results
}
