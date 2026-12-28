#!/usr/bin/env nu
# Push throughput of the audience mirror on a large repo (T1 at scale,
# docs/secret-layers.md §8.4). Input: a repo from fixtures/gen-large.nu.
# Tools: `mise install` (josh-filter), `cargo build --release -p layer --bins`.
#
# Setup, as in audience-mirror-scale.nu: every layer outside `group0/` is
# secret. The upstream gets `--branches` branches (main, release/b1, ...)
# at the same commit. Two audiences: `pub` (readers "": group0/l0 only)
# and `all` (readers "@secret": every layer). One client per branch clones
# `layer/group0/l0/<branch>` of `pub.git` and pushes over the local
# transport (no HTTP server).
#
# 1. Solo: `--solo` pushes to main, one at a time. Push time and the
#    refresh time (`timing:` line) give the push-back vs refresh split.
# 2. Bench: `--pushes` pushes in all, the clients in parallel, each client
#    in a row on its own branch.
# 3. Check: every push landed, no lock is left, and the refs of `pub.git`
#    and `all.git` equal those of a fresh build from the same upstream.
#
# `--script` selects the audience-mirror.nu under test, for example the
# version before a change (`git show <rev>:scripts/audience-mirror.nu`).

const MARKER = ".audience-mirror-bench"

def ms-since [t0: datetime] { ((date now) - $t0) / 1ms | math round }

# Sum of the stages of each `timing:` line of a refresh.
def refresh-ms [text: string] {
  $text | lines | where ($it =~ "timing: fetch") | parse --regex 'timing: fetch (?<f>\d+) ms, acl (?<a>\d+) ms, filter (?<x>\d+) ms .*push (?<p>\d+) ms' | each {|t| ($t.f | into int) + ($t.a | into int) + ($t.x | into int) + ($t.p | into int) }
}

def push [dir: path, file: string, branch: string, msg: string] {
  $"($msg)\n" | save --force ($dir | path join $file)
  ^git -C $dir commit -qam $msg
  let t0 = date now
  let r = ^git -C $dir push origin $"HEAD:layer/group0/l0/($branch)" | complete
  {ms: (ms-since $t0), ok: ($r.exit_code == 0), refresh: (refresh-ms $r.stderr), err: (if $r.exit_code == 0 { "" } else { $r.stderr })}
}

def refs [repo: path] { ^git -C $repo for-each-ref '--format=%(objectname) %(refname)' | lines }

def build [script: path, name: string, readers: string, mono: path, state: path, out: path] {
  let r = ^nu $script build $name --readers $readers --upstream $mono --state $state --out $out | complete
  if $r.exit_code != 0 { error make {msg: $"build ($name): ($r.stderr)"} }
}

def main [
  repo: path # Repo from fixtures/gen-large.nu (not changed)
  --work: path # Work directory; must not exist
  --script: path # audience-mirror.nu under test. Default: scripts/audience-mirror.nu
  --branches: int = 2 # Upstream branches, one client each
  --pushes: int = 8 # Pushes in the bench, spread over the clients
  --solo: int = 2 # Solo pushes to main before the bench
  --bin: path # Directory with layer. Default: <cargo target>/release
  --keep # Keep the work directory
] {
  let root = $env.FILE_PWD | path dirname
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  let bin = $bin | default ($target | path join release) | path expand
  $env.PATH = $env.PATH | prepend $bin
  for tool in [layer josh-filter] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH"} }
  }
  let script = $script | default ($root | path join scripts audience-mirror.nu) | path expand
  let repo = $repo | path expand
  if $work == null { error make {msg: "--work is required"} }
  let work = $work | path expand
  if ($work | path exists) { error make {msg: $"($work) exists; remove it first"} }
  if $pushes mod $branches != 0 { error make {msg: "--pushes must be a multiple of --branches"} }
  mkdir $work
  touch ($work | path join $MARKER)
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "1"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"
  hide-env --ignore-errors LAYER_OWNERS LAYER_READERS

  let res = try {
    let mono = $work | path join mono.git
    ^git clone -q --bare $repo $mono
    let state = $work | path join state
    "#!/bin/sh\nexec layer hook pre-receive\n" | save ($mono | path join hooks pre-receive)
    $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($script)' post-receive '($state)'\n" | save ($mono | path join hooks post-receive)
    chmod +x ($mono | path join hooks pre-receive) ($mono | path join hooks post-receive)
    let tomls = ^git -C $mono ls-tree -r --name-only main | lines | where ($it | str ends-with "/LAYER.toml")
    let body = $tomls | where not ($it | str starts-with "group0/") | each {|p|
      let data = (^git -C $mono show $"main:($p)") + "\nreaders = [\"@secret\"]\n"
      $"M 100644 inline ($p)\ndata ($data | encode utf8 | bytes length)\n($data)\n"
    } | str join
    $"commit refs/heads/main\ncommitter t <t@example.invalid> 1767500000 +0000\ndata 18\nsecret: groups 1-4\nfrom refs/heads/main^0\n($body)" | ^git -C $mono fast-import --quiet
    let bs = [main] ++ (1..<$branches | each {|i| $"release/b($i)" })
    for br in ($bs | skip 1) { ^git -C $mono branch $br main }
    let file = ^git -C $mono ls-tree -r --name-only main -- group0/l0/src/ | lines | first

    let t0 = date now
    build $script pub "" $mono $state ($work | path join pub.git)
    build $script all "@secret" $mono $state ($work | path join all.git)
    let build_s = (ms-since $t0) / 1000
    print $"build: ($build_s) s, all.git ((refs ($work | path join all.git) | length)) refs"

    let clients = $bs | enumerate | each {|b|
      let dir = $work | path join $"c($b.index)"
      ^git clone -q -b $"layer/group0/l0/($b.item)" ($work | path join pub.git) $dir
      {branch: $b.item, dir: $dir}
    }
    $env.AUDIENCE_MIRROR_TIMING = "1"

    let solo = 1..$solo | each {|i|
      let p = push $clients.0.dir $file main $"solo ($i)"
      if not $p.ok { error make {msg: $"solo push ($i): ($p.err)"} }
      print $"solo ($i): ($p.ms) ms, refresh ($p.refresh | str join ', ') ms"
      $p
    }

    # Branch lock holds (scripts with per-branch locks write them).
    touch ($state | path join test-trace)
    let k = $pushes // $branches
    let t0 = date now
    let rows = $clients | par-each --threads $branches {|c|
      1..$k | each {|i| push $c.dir $file $c.branch $"bench ($c.branch) ($i)" | insert branch $c.branch }
    } | flatten
    let wall = (ms-since $t0) / 1000
    rm -f ($state | path join test-trace)
    for r in ($rows | where not ok) { print -e $"push failed on ($r.branch): ($r.err)" }
    let landed = $bs | each {|br| ^git -C $mono log --format=%s $br | lines | where ($it | str starts-with $"bench ($br) ") | length }
    let trace = $state | path join trace.tsv
    let spans = if ($trace | path exists) { open --raw $trace | lines | parse "{b}\t{s}\t{e}" | update s { into int } | update e { into int } } else { [] }
    # Branch lock holds, and refresh rounds (`refresh:<branch>`; scripts
    # with a refresh per branch write them).
    let holds = $spans | where not ($it.b | str starts-with "refresh:") | each {|t| $t.e - $t.s }
    let rspans = $spans | where ($it.b | str starts-with "refresh:")
    let par_refresh = $rspans | each {|x| $rspans | where s <= $x.s and e > $x.s | length } | append 0 | math max
    let rounds = $rows | get refresh | flatten
    let locks = ($state | path join lock | path exists) or (($state | path join locks | path exists) and (ls -a ($state | path join locks) | is-not-empty))

    let check = $work | path join check
    mkdir $check
    build $script pub "" $mono ($check | path join state) ($check | path join pub.git)
    build $script all "@secret" $mono ($check | path join state) ($check | path join all.git)
    let same = [pub all] | all {|m| (refs ($work | path join $"($m).git")) == (refs ($check | path join $"($m).git")) }
    let ok = ($rows | all { get ok }) and ($landed | all {|n| $n == $k }) and not $locks and $same
    let med = {|xs| if ($xs | is-empty) { null } else { $xs | math median | math round } }
    {
      script: ($script | path basename), branches: $branches, pushes: $pushes, ok: $ok
      wall_s: ($wall | math round --precision 1), pushes_per_s: ($pushes / $wall | math round --precision 2)
      median_push_ms: (do $med ($rows | get ms)), max_push_ms: ($rows | get ms | math max)
      solo_push_ms: (do $med ($solo | get ms)), solo_refresh_ms: (do $med ($solo | get refresh | flatten))
      refresh_rounds: ($rounds | length), median_refresh_ms: (do $med $rounds)
      median_lock_hold_ms: (do $med $holds), max_parallel_refresh: $par_refresh
      landed: $landed, locks_left: $locks, refs_equal_fresh_build: $same, build_s: $build_s
    }
  } catch {|e|
    if not $keep { rm -r $work }
    error make {msg: $e.msg}
  }
  if not $keep { rm -r $work }
  print ($res | table --width 160)
  print $"result: ($res | to nuon)"
}
