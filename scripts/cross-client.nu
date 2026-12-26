#!/usr/bin/env nu
# Cross-client check: the three clients (Phase 1 sparse Git, Phase 2
# josh-proxy clone, Phase 3 jj layer workspace) show the same files for the
# same layer, and the same edit from each client gives the same monorepo
# tree. Results: docs/clients.md. Tools: `mise install` (josh-proxy),
# `mise run release` (layer, jj-layer, example git-http).
#
# Each case (layer x client x mode) gets its own bare copy of the fixture,
# served by examples/git-http, with the pre-receive hook installed.

def write [path: path, text: string] {
  mkdir ($path | path dirname)
  $"($text)\n" | save --force $path
}

# Run an external command; stop with its stderr if it fails.
def must [what: string, cmd: closure] {
  let r = do $cmd | complete
  if $r.exit_code != 0 {
    error make {msg: $"($what): exit ($r.exit_code): ($r.stderr | str trim | lines | last 3 | str join ' | ')"}
  }
  $r
}

# Layer IDs of the tree at HEAD (directories with a LAYER.toml).
def layer-ids [repo: path] {
  ^git -C $repo ls-tree -r --name-only HEAD | lines
  | where ($it | path basename) == LAYER.toml
  | each {|p| $p | path dirname | if $in == "" { "." } else { $in } }
}

# The layer that owns a path: the longest layer directory above it.
def owner [path: string, ids: list<string>] {
  $ids | where {|l| $l == "." or ($path | str starts-with $"($l)/") }
  | sort-by { str length } | last
}

# Closure of a layer, read from the LAYER.toml blobs at HEAD (spec §3).
def closure [repo: path, layer: string] {
  mut todo = [$layer]
  mut seen = []
  while ($todo | is-not-empty) {
    let l = $todo | first
    $todo = $todo | skip 1
    if $l in $seen { continue }
    $seen = $seen | append $l
    let file = if $l == "." { "LAYER.toml" } else { $"($l)/LAYER.toml" }
    let inc = ^git -C $repo show $"HEAD:($file)" | from toml | get -o include | default []
    $todo = $todo | append $inc
  }
  $seen
}

# Model A of a layer (spec §3.1): each file at HEAD whose owner is in the
# closure, at its repo path, with its blob ID. Computed here from Git
# objects, not with `layer`, so it is an independent oracle.
def model-a [repo: path, layer: string] {
  let ids = layer-ids $repo
  let cl = closure $repo $layer
  ^git -C $repo ls-tree -r HEAD | lines | parse "{mode} {type} {oid}\t{path}"
  | where {|r| (owner $r.path $ids) in $cl }
  | select path oid
}

# Drop the `.layer/` of each layer except `layer` (a Josh model A filter
# keeps only the `.layer/` of the requested layer, docs/josh.md §2).
def own-dot-layer-only [rows: list, layer: string, ids: list<string>] {
  $rows | where {|r|
    let o = owner $r.path $ids
    $o == $layer or not ($r.path | str starts-with (if $o == "." { ".layer/" } else { $"($o)/.layer/" }))
  }
}

# Spec §4.6: a path owned by `layer` moves to the root.
def remap [rows: list, layer: string, ids: list<string>] {
  $rows | each {|r|
    if (owner $r.path $ids) == $layer and $layer != "." {
      $r | update path ($r.path | str substring ($"($layer)/" | str length)..)
    } else { $r }
  } | sort-by path
}

# Files on disk (paths and blob IDs), without .git/ and .jj/.
def disk [dir: path] {
  let dir = $dir | path expand
  cd $dir
  let files = glob --no-dir --exclude [.git/** .jj/**] '**/*' | sort
  if ($files | is-empty) { error make {msg: $"($dir) has no files"} }
  # Absolute paths and --no-filters: a directory inside another Git
  # repo (jj workspace, view export) must not use that repo's paths.
  let r = $files | str join "\n" | ^git hash-object --no-filters --stdin-paths | complete
  if $r.exit_code != 0 { error make {msg: $"git hash-object in ($dir): ($r.stderr | str trim)"} }
  $files | each { path relative-to $dir } | zip ($r.stdout | lines) | each {|p| {path: $p.0, oid: $p.1} }
}

# MATCH, or DIFF with the first differing paths: -missing +extra ~content.
def compare [want: list, got: list] {
  let missing = $want | where {|r| $r.path not-in $got.path } | each { $"-($in.path)" }
  let extra = $got | where {|r| $r.path not-in $want.path } | each { $"+($in.path)" }
  let changed = $want | where {|r| $r.path in $got.path and $r not-in $got } | each { $"~($in.path)" }
  let all = $missing | append $extra | append $changed
  if ($all | is-empty) {
    "MATCH"
  } else {
    let n = ($all | length) - 3
    let more = if $n > 0 { $" and ($n) more" } else { "" }
    $"DIFF ($all | first 3 | str join ' ')($more)"
  }
}

def tree-rows [repo: path, rev: string] {
  ^git -C $repo ls-tree -r $rev | lines | parse "{mode} {type} {oid}\t{path}" | select path oid
}

# The edit of each fixture layer: an own file, and a contribution that the
# view of the layer shows and that a writable layer made (null: none).
const EDITS = {
  core: {own: core/conf.d/10-core.conf, ov: null}
  platform: {own: platform/server.txt, ov: {view: core/config.yaml, by: platform}}
  platform/web: {own: platform/web/app.txt, ov: {view: core/config.yaml, by: platform}}
  product: {own: product/main.txt, ov: {view: core/branding/logo.txt, by: product}}
}
const OWN_TEXT = "cross-client own edit"
const OV_TEXT = "cross-client contribution edit"

def ov-repo-path [ov: record] { $"($ov.by)/.layer/tree/($ov.view)" }

# Client path of the contribution edit, or null where the client cannot
# reach the contribution.
def ov-client-path [client: string, mode: string, layer: string, ov] {
  if $ov == null { return null }
  match [$client $mode] {
    ["phase1", _] => (ov-repo-path $ov)
    ["josh", "filter"] => (if $ov.by == $layer { ov-repo-path $ov } else { null })
    ["josh", "remap"] => (if $ov.by == $layer { $".layer/tree/($ov.view)" } else { null })
    _ => $ov.view
  }
}

def own-client-path [mode: string, layer: string, own: string] {
  if $mode == remap { $own | str substring ($"($layer)/" | str length).. } else { $own }
}

def main [
  work?: path # Work directory. Default: .work/cross-client
  --port: int = 8851 # josh-proxy port; the upstream uses port + 1
] {
  let root = $env.FILE_PWD | path dirname
  let work = $work | default ($root | path join .work cross-client) | path expand
  if ($work | path exists) {
    if not ($work | path join .cross-client | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join .cross-client)
  let target = $env.CARGO_TARGET_DIR? | default ($root | path join target)
  $env.PATH = $env.PATH | prepend [($target | path join release) ($target | path join release examples)]
  for tool in [layer jj-layer git-http josh-proxy] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `mise run release`"} }
  }
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "1"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"
  write ($work | path join jj.toml) "[user]\nname = \"t\"\nemail = \"t@example.invalid\""
  $env.JJ_CONFIG = $work | path join jj.toml
  # The pusher owns every layer, so the pre-receive hook refuses only
  # `layer check` errors (E1-E8), not ownership (E10).
  $env.LAYER_OWNERS = "@core-team,@platform-team,@web-team,@product-team"

  let up = $work | path join up
  mkdir $up
  let fixture = $work | path join fixture
  ^nu ($root | path join fixtures build.nu) $fixture | ignore
  let mono = $up | path join mono.git
  ^git clone -q --bare $fixture $mono

  let upport = $port + 1
  job spawn { try { ^git-http $up $upport o+e> ($work | path join git-http.log) } } | ignore
  job spawn {
    try { ^josh-proxy --remote $"http://127.0.0.1:($upport)" --local ($work | path join josh-data) --port $port o+e> ($work | path join josh-proxy.log) }
  } | ignore
  let proxy = $"http://127.0.0.1:($port)"

  let rows = try {
    wait-for $"http://127.0.0.1:($upport)/mono.git"
    wait-for $"($proxy)/mono.git"
    cases $work $mono $proxy
  } catch {|e|
    stop $work
    error make {msg: $e.msg}
  }
  stop $work
  print ($rows | table --expand)
  let bad = $rows | where {|r| not ($r.read | str starts-with MATCH) or not ($r.edit | str starts-with MATCH) }
  if ($bad | is-not-empty) {
    print $"($bad | length) case\(s\) differ"
    exit 1
  }
}

def wait-for [url: string] {
  for i in 1..100 {
    if (^git ls-remote $url | complete | get exit_code) == 0 { return }
    sleep 200ms
  }
  error make {msg: $"($url) does not answer"}
}

# Kill the two servers this script started (matched by the work dir).
def stop [work: path] {
  ps --long | where name in [git-http josh-proxy] and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
}

def cases [work: path, mono: path, proxy: string] {
  let ids = layer-ids $mono
  let layers = $EDITS | columns
  let modes = [[client mode]; [phase1 sparse] [josh filter] [josh remap] [josh overlay] [jj view] [jj remap]]
  # Reference result of each edit: the same files written at repo paths in
  # a full clone. Key: layer, and whether the contribution edit applies.
  let refs = $layers | each {|l|
    [true false] | each {|with_ov| {layer: $l, ov: $with_ov, tree: (reference $work $mono $l $with_ov)} }
  } | flatten
  $layers | each {|layer|
    let a = model-a $mono $layer
    let vdir = $work | path join views ($layer | str replace -a / _)
    must "layer view" { ^layer --repo $mono view $layer --out $vdir } | ignore
    let view = disk $vdir
    let expect = {
      sparse: $a
      filter: (own-dot-layer-only $a $layer $ids)
      josh-remap: (remap (own-dot-layer-only $a $layer $ids) $layer $ids)
      overlay: $view
      view: $view
      jj-remap: (remap $view $layer $ids)
    }
    $modes | each {|m|
      let key = if $m.mode == remap { $"($m.client)-remap" } else { $m.mode }
      let id = $"($m.client)-($m.mode)-($layer | str replace -a / _)"
      let r = try {
        one-case $work $mono $proxy $id $layer $m.client $m.mode ($expect | get $key) $refs
      } catch {|e| print -e $e.rendered; {read: $"ERROR ($e.msg)", edit: ""} }
      {layer: $layer, client: $m.client, mode: $m.mode} | merge $r
    }
  } | flatten
}

def reference [work: path, mono: path, layer: string, with_ov: bool] {
  let e = $EDITS | get $layer
  let dir = $work | path join ref $"($layer | str replace -a / _)-($with_ov)"
  ^git clone -q $mono $dir
  write ($dir | path join $e.own) $OWN_TEXT
  if $with_ov and $e.ov != null { write ($dir | path join (ov-repo-path $e.ov)) $OV_TEXT }
  ^git -C $dir commit -qam ref
  tree-rows $dir HEAD
}

# One case: clone through the client, compare the files with `want`, then
# make the edit, push it, and compare the monorepo tree with the reference.
def one-case [work: path, mono: path, proxy: string, id: string, layer: string, client: string, mode: string, want: list, refs: list] {
  let upstream = $work | path join up $"($id).git"
  ^git clone -q --bare $mono $upstream
  write ($upstream | path join hooks pre-receive) "#!/bin/sh\nexec layer hook pre-receive"
  chmod +x ($upstream | path join hooks pre-receive)
  let dir = $work | path join clients $id
  let e = $EDITS | get $layer
  let own = own-client-path $mode $layer $e.own
  let ov = ov-client-path $client $mode $layer $e.ov

  match $client {
    phase1 => {
      must "git clone" { ^git clone -q --no-checkout $upstream $dir } | ignore
      must "layer checkout" { ^layer --repo $dir checkout $layer } | ignore
    }
    josh => {
      let flags = match $mode { remap => [--remap], overlay => [--overlay], _ => [] }
      let filter = must "layer josh-filter" { ^layer --repo $mono josh-filter ...$flags $layer } | get stdout | str trim
      must "git clone (josh-proxy)" { ^git clone -q $"($proxy)/($id).git($filter).git" $dir } | ignore
      # `layer setup` is for model A clones (docs/josh.md §8.3); an overlay
      # clone gets no hook (its false E9, B12).
      if $mode != overlay {
        let sflags = if $mode == remap { [--remap] } else { [] }
        cd $dir
        must "layer setup" { ^layer setup ...$sflags $layer } | ignore
      }
    }
    jj => {
      let jmono = $work | path join clients $"($id)-mono"
      must "jj git clone" { ^jj-layer git clone --no-colocate $upstream $jmono } | ignore
      let aflags = if $mode == remap { [--remap] } else { [] }
      cd $jmono
      must "jj layer-add" { ^jj-layer layer-add $dir $layer ...$aflags } | ignore
      cd $dir
      must "jj new main" { ^jj-layer new main } | ignore
    }
  }
  let got = disk $dir
  let c = compare $want $got
  let read = if $c == MATCH { $"MATCH \(($got | length) files\)" } else { $c }

  cd $dir
  write $own $OWN_TEXT
  if $ov != null { write $ov $OV_TEXT }
  let pushed = try {
    match $client {
      jj => {
        let c = must "jj commit" { ^jj-layer commit -m "cross-client edit" }
        if ($c.stderr | str contains refused) { error make {msg: ($c.stderr | str trim)} }
        must "jj bookmark set" { ^jj-layer bookmark set main -r "@-" } | ignore
        must "jj git push" { ^jj-layer git push --bookmark main } | ignore
      }
      _ => {
        must "git add" { ^git add -A } | ignore
        must "git commit" { ^git commit -qm "cross-client edit" } | ignore
        must "git push" { ^git push -q origin HEAD:main } | ignore
      }
    }
    null
  } catch {|err| $err.msg }
  let edit = if $pushed != null {
    $"FAIL ($pushed)"
  } else {
    let with_ov = $ov != null
    let ref = $refs | where layer == $layer and ov == $with_ov | first | get tree
    let what = if $e.ov == null { "own" } else if $with_ov { "own+contrib" } else { "own (contrib n/a)" }
    let c = compare $ref (tree-rows $upstream main)
    if $c == MATCH { $"MATCH ($what)" } else { $"($c) ($what)" }
  }
  {read: $read, edit: $edit}
}
