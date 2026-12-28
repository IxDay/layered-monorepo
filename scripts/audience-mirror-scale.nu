#!/usr/bin/env nu
# Refresh and push-back cost of the audience mirror (docs/secret-layers.md
# §8.7) on a repo from fixtures/gen-large.nu. Tools: `mise install`
# (josh-filter), `cargo build --release -p layer --bins`.
#
# The generated repo has no secret layer. A first commit adds
# `readers = ["@secret"]` to every layer outside `group0/`. Four states,
# one audience each, each with its own builder and josh cache:
#   full    readers "@secret" (every layer), one josh-filter process per
#           layer, no skip: the refresh before the skip and the batch
#   serial  readers "@secret", skips unchanged layers, one josh-filter
#           process per layer: the refresh before the batch
#   all     readers "@secret", skips unchanged layers, one batched
#           josh-filter process
#   pub     readers "" (the public layers)
# Each upstream commit changes one file; the script times `refresh` of
# each state and checks that `full`, `serial` and `all` give the same
# mirror refs. Then it times push-backs through `pub`.

const MARKER = ".audience-mirror-scale"

def secs [run: closure] { (timeit $run) / 1sec | math round --precision 2 }

# Commit file changes to the bare upstream `main` with fast-import.
def commit [repo: path, msg: string, files: list, date: int] {
  let body = $files | each {|f| $"M 100644 inline ($f.path)\ndata ($f.data | encode utf8 | bytes length)\n($f.data)\n" } | str join
  $"commit refs/heads/main\ncommitter t <t@example.invalid> ($date) +0000\ndata ($msg | str length)\n($msg)\nfrom refs/heads/main^0\n($body)" | ^git -C $repo fast-import --quiet
}

# Refresh of one state with the timing line of the script.
def refresh [script: path, state: path] {
  let t0 = date now
  let r = with-env {AUDIENCE_MIRROR_TIMING: "1"} { ^nu $script refresh --state $state | complete }
  if $r.exit_code != 0 { error make {msg: $"refresh failed: ($r.stderr)"} }
  let total = ((date now) - $t0) / 1sec | math round --precision 2
  let t = $r.stderr | lines | where ($it | str starts-with "timing:") | last | parse "timing: fetch {fetch} ms, acl {acl} ms, filter {filter} ms ({refs} refs, {runs} filtered, {procs} josh-filter calls), push {push} ms" | first
  {total_s: $total, fetch_ms: ($t.fetch | into int), acl_ms: ($t.acl | into int), filter_ms: ($t.filter | into int), refs: ($t.refs | into int), runs: ($t.runs | into int), procs: ($t.procs | into int), push_ms: ($t.push | into int)}
}

def main [
  --work: path # Work directory; must not exist. Default: .work.noindex/audience-mirror-scale
  --files: int = 100000 # Own files in the generated repo
  --layers: int = 50 # Layers in the generated repo
  --seed: int = 1
  --commits: int = 4 # Upstream commits, one refresh of each state each
  --pushes: int = 3 # Push-backs through `pub`
  --verify # `all` also filters each skipped layer and compares the tips
  --no-full # Leave out the `full` state
  --no-serial # Leave out the `serial` state
  --keep # Keep the work directory
  --bin: path # Directory with layer. Default: <cargo target>/release
] {
  let root = $env.FILE_PWD | path dirname
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  let bin = $bin | default ($target | path join release) | path expand
  $env.PATH = $env.PATH | prepend $bin
  for tool in [layer josh-filter] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH"} }
  }
  let script = $root | path join scripts audience-mirror.nu
  let work = $work | default ($root | path join .work.noindex audience-mirror-scale) | path expand
  if ($work | path exists) { error make {msg: $"($work) exists; remove it first"} }
  mkdir $work
  touch ($work | path join $MARKER)
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "1"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"

  let res = try {
    let gen = $work | path join gen
    let gen_s = secs { ^nu ($root | path join fixtures gen-large.nu) $gen --files $files --layers $layers --seed $seed }
    let mono = $work | path join mono.git
    ^git clone -q --bare $gen $mono
    rm -r $gen
    "#!/bin/sh\nexec layer hook pre-receive\n" | save ($mono | path join hooks pre-receive)
    chmod +x ($mono | path join hooks pre-receive)
    let tomls = ^git -C $mono ls-tree -r --name-only main | lines | where ($it | str ends-with "/LAYER.toml")
    let secret = $tomls | where not ($it | str starts-with "group0/")
    let edits = $secret | each {|p| {path: $p, data: ((^git -C $mono show $"main:($p)") + "\nreaders = [\"@secret\"]\n")} }
    commit $mono "secret: groups 1-4" $edits 1767500000
    let n_files = ^git -C $mono ls-tree -r main | lines | length
    print $"repo: ($n_files) files, ($layers) layers, generated in ($gen_s) s; ($secret | length) secret layers"

    let auds = [
      [name, readers, env];
      [full "@secret" {AUDIENCE_MIRROR_NO_SKIP: "1", AUDIENCE_MIRROR_NO_BATCH: "1"}]
      [serial "@secret" {AUDIENCE_MIRROR_NO_BATCH: "1"}]
      [all "@secret" (if $verify { {AUDIENCE_MIRROR_VERIFY_SKIP: "1"} } else { {} })]
      [pub "" {}]
    ] | where {|a| not ($no_full and $a.name == full) and not ($no_serial and $a.name == serial) }
    let refs_of = $auds | where name in [full serial] | get name
    let builds = $auds | each {|a|
      let state = $work | path join $"state-($a.name)"
      let out = $work | path join $"($a.name).git"
      let s = secs { let r = with-env $a.env { ^nu $script build $a.name --readers $a.readers --upstream $mono --state $state --out $out | complete }; if $r.exit_code != 0 { error make {msg: $"build ($a.name): ($r.stderr)"} } }
      let refs = ^git -C $out for-each-ref refs/heads/layer | lines | length
      print $"build ($a.name): ($refs) refs in ($s) s"
      {audience: $a.name, layers: $refs, build_s: $s, mirror_mib: ((du $out | get 0.physical) / 1MiB | math round), builder_mib: ((du ($state | path join builder.git) | get 0.physical) / 1MiB | math round)}
    }
    # Odd commits change a file of group0/l0 (many layers include it), even
    # commits a file of a layer that no layer includes.
    let incs = $tomls | each {|p| ^git -C $mono show $"main:($p)" | from toml | get include } | flatten
    let leaf = $tomls | each { str replace "/LAYER.toml" "" } | where $it not-in $incs | last
    let files = [group0/l0 $leaf] | each {|l| ^git -C $mono ls-tree -r --name-only main -- $"($l)/src/" | lines | first }
    mut rows = []
    for i in 1..$commits {
      let f = $files | get (($i + 1) mod 2)
      let lid = $f | str replace -r '/src/.*' ''
      commit $mono $"edit ($i)" [{path: $f, data: $"edit ($i)\n"}] (1767600000 + $i)
      for a in $auds {
        let r = with-env $a.env { refresh $script ($work | path join $"state-($a.name)") }
        print $"commit ($i) \(($lid)\) refresh ($a.name): ($r | to nuon)"
        $rows = $rows | append ({audience: $a.name, commit: $i, changed: $lid} | merge $r)
      }
      let all = ^git -C ($work | path join all.git) for-each-ref | complete | get stdout
      for n in $refs_of {
        let other = ^git -C ($work | path join $"($n).git") for-each-ref | complete | get stdout
        if $other != $all { error make {msg: $"commit ($i): the refs of ($n).git and all.git differ"} }
      }
    }
    for n in $refs_of { print $"refs of ($n).git = refs of all.git after each commit" }
    # Push-backs through the `pub` mirror, from a clone of group0/l0.
    let clone = $work | path join clone
    ^git clone -q -b layer/group0/l0/main ($work | path join pub.git) $clone
    mut times = []
    for i in 1..$pushes {
      $"push ($i)\n" | save --force ($clone | path join $files.0)
      ^git -C $clone commit -qam $"push ($i)"
      let t0 = date now
      let r = ^git -C $clone push origin HEAD:layer/group0/l0/main | complete
      let s = ((date now) - $t0) / 1sec | math round --precision 2
      if $r.exit_code != 0 { error make {msg: $"push-back failed: ($r.stderr)"} }
      print $"push-back ($i): ($s) s"
      $times = $times | append $s
    }
    {builds: $builds, refresh: $rows, pushes: $times}
  } catch {|e|
    if not $keep { rm -r $work }
    error make {msg: $e.msg}
  }
  if not $keep { rm -r $work }
  print "\nBuild"
  print ($res.builds | table --width 160)
  print "\nRefresh after one upstream commit"
  print ($res.refresh | table --width 160)
  print $"\nPush-back via pub \(s\): ($res.pushes | str join ', ')"
}
