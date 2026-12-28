#!/usr/bin/env nu
# Reproduce the josh-proxy push failure of docs/josh.md §9: one upstream
# (examples/git-http), one josh-proxy, a sequence of clone/edit/push steps.
# Stops at the first refused push, then prints the steps, the josh-proxy
# log lines and the state of the upstream and of the proxy's overlay repo.
# Tools: `mise install` (josh-proxy), `mise run release` (example
# git-http). No `layer` binary: the repo and the filters are plain Git and
# Josh, so the steps work as an upstream report.

# The upstream repo: two commits over a few directories.
const FILES = {
  core/a.txt: "core a"
  core/config.yaml: "port: 8080"
  core/.layer/c.txt: "core layer"
  platform/server.txt: "platform server"
  platform/.layer/tree/core/config.yaml: "port: 9090"
  platform/web/app.txt: "web app"
  product/main.txt: "product main"
}

# Filters by key: the forms that `layer josh-filter` makes for the fixture.
const FILTERS = {
  c: ":[::core/]"
  cr: ":[:/core]"
  co: ":[::core/:exclude[::core/.layer/]]"
  p: ":[::core/,::platform/:exclude[::platform/web/]]"
  pr: ":[::core/,:/platform:exclude[::web/]]"
  w: ":[::core/,::platform/:exclude[::platform/web/],::platform/web/]"
  d: ":/product"
}

# The order of the Josh cases in scripts/cross-client.nu (core and
# platform; "!" = the e10 case, which the upstream hook refuses).
const LONG = "c,c,c,c!,cr,cr,cr,cr!,co,co,co,co!,p,p,p,p,p,p,p!,pr,pr,pr,pr,pr,pr!"

def write [path: path, text: string] {
  mkdir ($path | path dirname)
  $"($text)\n" | save --force $path
}

# A step: "<filter key>[@<repo>][!|~]". Without @, step i uses a new repo
# s<i>. "!": the upstream pre-receive hook of the repo refuses the push.
# "~": clone only, no push.
def parse-step [i: int, s: string] {
  let p = $s | parse -r '^(?<f>[a-z]+)(@(?<r>[a-z0-9]+))?(?<x>[!~])?$'
  if ($p | is-empty) or ($p.0.f not-in ($FILTERS | columns)) {
    error make {msg: $"bad step '($s)': want <filter key>[@repo][!|~], keys: ($FILTERS | columns | str join ' ')"}
  }
  let p = $p.0
  let x = $p.x | default ""
  {text: $s, filter: $p.f, repo: ($p.r | default -e $"s($i)"), reject: ($x == "!"), push: ($x != "~")}
}

def port-free [port: int] {
  (^lsof -nP $"-iTCP:($port)" -sTCP:LISTEN | complete | get stdout | str trim) == ""
}

def wait-port [port: int, what: string, log: path] {
  for i in 1..300 {
    if not (port-free $port) { return }
    sleep 100ms
  }
  error make {msg: $"($what) does not listen on ($port) after 30 s: see ($log)"}
}

# Stop the servers of this run: the work directory is in their command line.
def stop [mark: string] {
  ps --long | where name in [git-http josh-proxy] and ($it.command | str contains $mark) | each {|p| kill $p.pid } | ignore
}

def overlay-packs [work: path] {
  glob ($work | path join josh-data overlay objects pack "*.idx") | length
}

# One run of `steps` on a fresh upstream and a fresh josh-proxy. Returns
# the step results and the index of the first failed step (or null).
def run-seq [work: path, port: int, steps: list<record>, --quiet, --keep-going, --repack: int = 0] {
  if ($work | path exists) {
    if not ($work | path join .josh-proxy-repro | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join .josh-proxy-repro)
  let up = $work | path join up
  let seed = $work | path join seed
  mkdir $up $seed
  cd $seed
  ^git init -q -b main
  $FILES | transpose path text | each {|f| write $f.path $f.text } | ignore
  ^git add -A
  ^git commit -qm one
  write core/a.txt "core a v2"
  ^git commit -qam two
  for r in ($steps | get repo | uniq) {
    ^git clone -q --bare $seed ($up | path join $"($r).git")
  }
  for s in ($steps | where reject) {
    let hook = $up | path join $"($s.repo).git" hooks pre-receive
    write $hook "#!/bin/sh\necho 'refused by the upstream hook'\nexit 1"
    chmod +x $hook
  }

  let upport = $port + 1
  for p in [$port $upport] {
    if not (port-free $p) { error make {msg: $"port ($p) is in use"} }
  }
  let ghlog = $work | path join git-http.log
  let jlog = $work | path join josh-proxy.log
  job spawn { try { ^git-http $up $upport o+e> $ghlog } } | ignore
  job spawn {
    try { ^josh-proxy --remote $"http://127.0.0.1:($upport)" --local ($work | path join josh-data) --port $port --no-background o+e> $jlog }
  } | ignore
  let proxy = $"http://127.0.0.1:($port)"
  let res = try {
    wait-port $upport git-http $ghlog
    wait-port $port josh-proxy $jlog
    mut out = []
    mut failed: any = null
    for it in ($steps | enumerate) {
      let s = $it.item
      let i = $it.index
      let dir = $work | path join clients $"($i)"
      let url = $"($proxy)/($s.repo).git($FILTERS | get $s.filter).git"
      let c = ^git clone -q $url $dir | complete
      mut row = {step: $i, text: $s.text, repo: $s.repo, result: "", detail: "", commit: ""}
      if $c.exit_code != 0 {
        $row = $row | merge {result: "CLONE FAIL", detail: ($c.stderr | lines | str join " | ")}
      } else if not $s.push {
        $row.result = "cloned"
      } else {
        cd $dir
        let file = ^git ls-files | lines | first
        $"step ($i)\n" | save --append $file
        ^git commit -qam $"step ($i)"
        $row.commit = ^git rev-parse HEAD | str trim
        let p = ^git push origin HEAD:main | complete
        let ok = if $s.reject {
          $p.exit_code != 0 and ($p.stderr | str contains "refused by the upstream hook")
        } else { $p.exit_code == 0 }
        let result = if not $ok { "PUSH FAIL" } else if $s.reject { "refused by the upstream hook, as expected" } else { "pushed" }
        $row = $row | merge {result: $result, detail: ($p.stderr | lines | where ($it =~ "^remote:|rejected") | str join "\n")}
      }
      let bad = $row.result =~ FAIL
      $out = $out | append $row
      if not $quiet { print $"  ($i) ($s.text) ($s.repo): ($row.result) [overlay packs: (overlay-packs $work)]" }
      if $bad and $failed == null { $failed = $i }
      if $bad and not $keep_going { break }
      if $repack > 0 and ($i + 1) mod $repack == 0 {
        cd ($work | path join josh-data overlay)
        ^git repack -a -d -q --keep-unreachable
      }
    }
    {steps: $out, failed: $failed}
  } catch {|e| stop $work; print -e $e.rendered; error make {msg: $e.msg} }
  stop $work
  $res | insert log $jlog
}

# Josh log lines that matter here, without the long span fields.
def log-lines [log: path] {
  open --raw $log | lines
  | where ($it =~ 'WARN|ERROR|old filtered|slotmap')
  | each { str replace -r ' http\.request\.method=.*$' '' | str substring 0..299 }
}

# After a refused push: did it land upstream, and is the pushed commit on
# disk in the proxy's overlay repo?
def evidence [work: path, row: record, log: path, accepted: int] {
  let landed = open --raw $log | lines | where ($it =~ "-> main status=0") | length
  print $"  pushes that josh-proxy sent upstream: ($landed); pushes the clients saw accepted: ($accepted)"
  cd ($work | path join up $"($row.repo).git")
  print $"  upstream ($row.repo) main: (^git log -1 --format=%s main | str trim)"
  if $row.commit != "" {
    cd ($work | path join josh-data overlay)
    let t = ^git cat-file -t $row.commit | complete
    print $"  pushed commit ($row.commit) in the overlay repo on disk: (if $t.exit_code == 0 { 'yes' } else { 'no' })"
  }
  print $"  overlay pack indices: (overlay-packs $work)"
}

# Drop each step that the failure does not need, front to back. The
# failing step stays last.
def reduce [work: path, port: int, steps: list<record>, fail: int] {
  mut seq = $steps | first ($fail + 1)
  mut i = 0
  while $i < (($seq | length) - 1) {
    let cand = $seq | drop nth $i
    let r = run-seq $work $port $cand --quiet
    let need = $r.failed != (($cand | length) - 1)
    print $"  without step ($i) \(($seq | get $i | get text)\): first failed step (($r.failed | default none)) of ($cand | length): (if $need { 'needed' } else { 'not needed' })"
    if $need { $i = $i + 1 } else { $seq = $cand }
  }
  $seq
}

def main [
  seq?: string # Steps, comma-separated: <filter key>[@repo][!|~]. Default: the cross-client order
  --work: path # Work directory. Default: .work.noindex/josh-proxy-repro
  --port: int = 8781 # josh-proxy port; the upstream uses port + 1
  --reduce # Then remove each step that the failure does not need
  --keep-going # Do not stop at the first failed step
  --runs: int = 1 # Run the sequence this many times (determinism)
  --repack: int = 0 # Experiment: `git repack -a -d --keep-unreachable` the overlay repo after every N steps
] {
  let root = $env.FILE_PWD | path dirname
  let work = $work | default ($root | path join .work.noindex josh-proxy-repro) | path expand
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  $env.PATH = $env.PATH | prepend [($target | path join release examples)]
  for tool in [git-http josh-proxy] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `mise run release`"} }
  }
  load-env {
    GIT_AUTHOR_NAME: t
    GIT_AUTHOR_EMAIL: t@example.invalid
    GIT_COMMITTER_NAME: t
    GIT_COMMITTER_EMAIL: t@example.invalid
    GIT_CONFIG_COUNT: "1"
    GIT_CONFIG_KEY_0: commit.gpgsign
    GIT_CONFIG_VALUE_0: "false"
  }
  let seq = $seq | default $LONG
  let steps = $seq | split row , | enumerate | each {|s| parse-step $s.index $s.item }
  print "filters:"
  $FILTERS | transpose k f | each {|r| print $"  ($r.k) = ($r.f)" } | ignore

  mut fails: list<any> = []
  for n in 1..$runs {
    print $"run ($n): ($seq)"
    let r = run-seq $work $port $steps --keep-going=$keep_going --repack $repack
    $fails = $fails | append $r.failed
    if $r.failed == null { print "  no failed step"; continue }
    let f = $r.steps | get $r.failed
    print $"FIRST FAILED STEP: ($f.step) ($f.text) ($FILTERS | get ($f.text | str replace -r '[@!~].*' '')):"
    $f.detail | lines | each { print $"  ($in)" } | ignore
    print $"steps up to it: ($r.steps | first ($r.failed + 1) | get text | str join ,)"
    evidence $work $f $r.log ($r.steps | where result == pushed | length)
    print "josh-proxy log:"
    log-lines $r.log | each { print $"  ($in)" } | ignore
  }
  if $runs > 1 { print $"first failed step per run: ($fails | each { default '-' } | str join ' ')" }
  let fail = $fails | last
  if $reduce and $fail != null {
    print "reduce:"
    let min = reduce $work $port $steps $fail
    print $"minimal sequence: ($min | get text | str join ,)"
  }
  if $fail != null { exit 1 }
}
