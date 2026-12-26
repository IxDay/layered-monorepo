#!/usr/bin/env nu
# Cross-client check: the three clients (Phase 1 sparse Git, Phase 2
# josh-proxy clone, Phase 3 jj layer workspace) show the same files for the
# same layer, and the same edit from each client gives the same monorepo
# tree. Results: docs/clients.md. Tools: `mise install` (josh-proxy),
# `mise run release` (layer, jj-layer, example git-http).
#
# Each case (layer x client x mode x edit kind) gets its own bare copy of
# the fixture, served by examples/git-http, with the pre-receive hook.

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

# Spec §4.6: a path owned by `layer` moves to the root.
def remap-path [path: string, layer: string, ids: list<string>] {
  if (owner $path $ids) == $layer and $layer != "." {
    $path | str substring ($"($layer)/" | str length)..
  } else { $path }
}

def remap [rows: list, layer: string, ids: list<string>] {
  $rows | each {|r| $r | update path (remap-path $r.path $layer $ids) } | sort-by path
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

# The edits of each fixture layer, at repo paths (null: none):
# - own: an own file to edit; ov: a contribution that the view shows and
#   that a writable layer made (view path, and the layer that made it);
# - del: an own file to delete;
# - lower: a lower file for an explicit override and a whiteout;
# - rebase: the layer has a stale override with a clean 3-way merge.
const EDITS = {
  core: {own: core/conf.d/10-core.conf, ov: null, del: core/conf.d/10-core.conf, lower: null, rebase: false}
  platform: {own: platform/server.txt, ov: {view: core/config.yaml, by: platform}, del: platform/server.txt, lower: core/conf.d/10-core.conf, rebase: true}
  platform/web: {own: platform/web/app.txt, ov: {view: core/config.yaml, by: platform}, del: platform/web/app.txt, lower: core/config.yaml, rebase: false}
  product: {own: product/main.txt, ov: {view: core/branding/logo.txt, by: product}, del: product/main.txt, lower: core/config.yaml, rebase: false}
}
const KINDS = [edit new delete override whiteout rebase e10]
const OWN_TEXT = "cross-client own edit"
const OV_TEXT = "cross-client contribution edit"
const NEW_TEXT = "cross-client new file"
const NEW_NAME = "cross-client-new.txt"
const E10_LINE = "# cross-client: a LAYER.toml change needs an owner"

# Why a case does not apply, by key. A case with a reason is N/A.
const NA = {
  no-lower: "the layer includes no layer: nothing to override or white out"
  overlay: "an overlay clone hides every .layer/: it cannot create a contribution (docs/josh.md §4, B5-B8) or run `layer` commands (B12)"
  no-stale: "the layer has no stale contribution in the fixture (only platform has one)"
  remap-rebase: "`layer rebase` refuses a remapped clone: it writes repo paths"
}

def na-reason [layer: string, client: string, mode: string, kind: string] {
  let e = $EDITS | get $layer
  match $kind {
    override | whiteout => {
      if $e.lower == null { "no-lower" } else if $mode == overlay { "overlay" } else { null }
    }
    rebase => {
      if not $e.rebase { "no-stale" } else if $mode == overlay { "overlay" } else if $client == josh and $mode == remap { "remap-rebase" } else { null }
    }
    _ => null
  }
}

def ov-repo-path [ov: record] { $"($ov.by)/.layer/tree/($ov.view)" }

# Client path of a repo path: a remapped client moves the own paths of the
# layer to the root (spec §4.6); the others keep repo paths.
def client-path [mode: string, layer: string, path: string, ids: list<string>] {
  if $mode == remap { remap-path $path $layer $ids } else { $path }
}

# Client path of the contribution edit. A model A client (phase1, josh
# filter, josh remap) edits the `.layer/tree/` file; a model B client
# (josh overlay, jj) edits the view path.
def ov-client-path [client: string, mode: string, layer: string, ov, ids: list<string>] {
  if $ov == null { return null }
  match [$client $mode] {
    ["phase1", _] | ["josh", "filter"] | ["josh", "remap"] => (client-path $mode $layer (ov-repo-path $ov) $ids)
    _ => $ov.view
  }
}

def main [
  work?: path # Work directory. Default: .work/cross-client
  --port: int = 8851 # josh-proxy port; the upstream uses port + 1
  --only: string # Only these layers, comma-separated. Default: all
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
  # `layer check` errors (E1-E8), not ownership (E10). The e10 case sets
  # its own owners in its hook.
  $env.LAYER_OWNERS = "@core-team,@platform-team,@web-team,@product-team"

  let up = $work | path join up
  mkdir $up
  let fixture = $work | path join fixture
  ^nu ($root | path join fixtures build.nu) $fixture | ignore
  let mono = $up | path join mono.git
  ^git clone -q --bare $fixture $mono

  let upport = $port + 1
  job spawn { try { ^git-http $up $upport o+e> ($work | path join git-http.log) } } | ignore
  let srv = {work: $work, port: $port, upport: $upport}

  let rows = try {
    wait-for $"http://127.0.0.1:($upport)/mono.git"
    alive $work git-http $"port ($upport)"
    cases $srv $mono (if $only == null { $EDITS | columns } else { $only | split row , })
  } catch {|e|
    stop $work
    error make {msg: $e.msg}
  }
  stop $work
  # One short word per cell; the details of each other cell follow.
  let cols = $KINDS | prepend read
  print ($rows | each {|r| $cols | reduce --fold ($r | select layer client mode) {|k, acc| $acc | insert $k (short $k ($r | get $k)) } } | table --width 250)
  for r in $rows {
    for k in $cols {
      let c = $r | get $k
      if not (($c | str starts-with MATCH) or ($c | str starts-with N/A)) { print $"($r.layer) ($r.client) ($r.mode) ($k): ($c)" }
    }
  }
  print "N/A reasons:"
  $NA | transpose key why | each {|r| print $"  ($r.key): ($r.why)" } | ignore
  let cells = $rows | each {|r| $KINDS | prepend read | each {|k| $r | get $k } } | flatten
  let bad = $cells | where {|c| not ($c | str starts-with MATCH) and not ($c | str starts-with N/A) }
  if ($bad | is-not-empty) {
    print $"($bad | length) cell\(s\) differ or fail"
    exit 1
  }
}

# A short form of a cell: the first word, or the whole N/A or read MATCH.
def short [kind: string, cell: string] {
  if ($cell | str starts-with N/A) or ($kind == read and ($cell | str starts-with MATCH)) { $cell } else { $cell | split row ' ' | first }
}

# The lines of a failed push that name an error code, else the last lines.
def why [err: string] {
  let codes = $err | lines | where ($it =~ 'E[0-9]+\t') | each { str replace -r '^(remote: )+' '' | str trim }
  if ($codes | is-empty) { $err | lines | last 3 | str join ' | ' } else { $codes | uniq | str join ' | ' }
}

def wait-for [url: string] {
  for i in 1..100 {
    if (^git ls-remote $url | complete | get exit_code) == 0 { return }
    sleep 200ms
  }
  error make {msg: $"($url) does not answer"}
}

# Kill the servers this script started (matched by the work dir).
def stop [work: path] {
  ps --long | where name in [git-http josh-proxy] and ($it.command | str contains $work) | each {|p| kill $p.pid } | ignore
}

# Another server on a port also answers: check that ours runs.
def alive [mark: string, name: string, what: string] {
  if (ps --long | where name == $name and ($it.command | str contains $mark) | is-empty) {
    error make {msg: $"($name) did not start \(($what) in use?\): see its log"}
  }
}

# Run `body` with a fresh josh-proxy (own cache) for one layer and mode.
# One shared proxy failed: after the core and platform filter cases, each
# push through some later filters failed in josh-proxy 26.8.28 ("range
# walk: old filtered oid not found", "hook declined"), with or without
# background housekeeping. docs/clients.md §5.
def with-josh [srv: record, group: string, body: closure] {
  let data = $srv.work | path join josh-data $group
  let log = $srv.work | path join $"josh-proxy-($group).log"
  job spawn {
    try { ^josh-proxy --remote $"http://127.0.0.1:($srv.upport)" --local $data --port $srv.port --no-background o+e> $log }
  } | ignore
  let proxy = $"http://127.0.0.1:($srv.port)"
  let r = try {
    wait-for $"($proxy)/mono.git"
    alive $data josh-proxy $"port ($srv.port)"
    do $body $proxy
  } catch {|e| stop $data; error make {msg: $e.msg} }
  stop $data
  # Wait until the port is free for the next proxy.
  for i in 1..100 {
    if (^git ls-remote $"($proxy)/mono.git" | complete | get exit_code) != 0 { break }
    sleep 100ms
  }
  $r
}

def cases [srv: record, mono: path, layers: list<string>] {
  let work = $srv.work
  let ids = layer-ids $mono
  let modes = [[client mode]; [phase1 sparse] [josh filter] [josh remap] [josh overlay] [jj view] [jj remap]]
  let base = tree-rows $mono main
  $layers | each {|layer|
    let a = model-a $mono $layer
    let vdir = $work | path join views ($layer | str replace -a / _)
    must "layer view" { ^layer --repo $mono view $layer --out $vdir } | ignore
    let view = disk $vdir
    # A model A clone (phase1, josh filter, josh remap) has every file of
    # the closure, `.layer/` included (spec §3.3); model B clients show
    # `layer view`.
    let expect = {
      sparse: $a
      filter: $a
      josh-remap: (remap $a $layer $ids)
      overlay: $view
      view: $view
      jj-remap: (remap $view $layer $ids)
    }
    # Reference result of each edit kind: the same change made at repo
    # paths in a full clone, with `layer --layer <L>` for the commands.
    let refs = $KINDS | where {|k| $k != e10 } | each {|k|
      {kind: $k, tree: (reference $work $mono $layer $k)}
    } | append {kind: e10, tree: $base}
    $modes | each {|m|
      let key = if $m.mode == remap { $"($m.client)-remap" } else { $m.mode }
      let id = $"($m.client)-($m.mode)-($layer | str replace -a / _)"
      let group = {|proxy|
        mut row = {layer: $layer, client: $m.client, mode: $m.mode, read: ""}
        for kind in $KINDS {
          let na = na-reason $layer $m.client $m.mode $kind
          if $na != null {
            $row = $row | insert $kind $"N/A ($na)"
            continue
          }
          let r = try {
            one-case $work $mono $proxy $"($id)-($kind)" $layer $m.client $m.mode $kind ($expect | get $key) ($refs | where kind == $kind | first | get tree) $ids
          } catch {|e| print -e $e.rendered; {read: $"ERROR ($e.msg)", result: "ERROR"} }
          if $kind == edit { $row = $row | update read $r.read }
          $row = $row | insert $kind $r.result
        }
        $row
      }
      if $m.client == josh { with-josh $srv $id $group } else { do $group "" }
    }
  } | flatten
}

def reference [work: path, mono: path, layer: string, kind: string] {
  let e = $EDITS | get $layer
  let dir = $work | path join ref $"($layer | str replace -a / _)-($kind)"
  ^git clone -q $mono $dir
  cd $dir
  match $kind {
    edit => {
      write $e.own $OWN_TEXT
      if $e.ov != null { write (ov-repo-path $e.ov) $OV_TEXT }
    }
    new => { write $"($layer)/($NEW_NAME)" $NEW_TEXT }
    delete => { rm $e.del }
    override => {
      if $e.lower != null {
        must "ref layer override" { ^layer override --layer $layer $e.lower } | ignore
        write $"($layer)/.layer/tree/($e.lower)" $OV_TEXT
      }
    }
    whiteout => {
      if $e.lower != null { must "ref layer whiteout" { ^layer whiteout --layer $layer $e.lower } | ignore }
    }
    rebase => {
      if $e.rebase { must "ref layer rebase" { ^layer rebase --layer $layer } | ignore }
    }
  }
  ^git add -A
  ^git commit -qm ref --allow-empty
  tree-rows $dir HEAD
}

# Make the edit `kind` in the client directory (the current directory).
def apply-edit [client: string, mode: string, layer: string, kind: string, ids: list<string>] {
  let e = $EDITS | get $layer
  let cp = {|p| client-path $mode $layer $p $ids }
  match $kind {
    edit => {
      write (do $cp $e.own) $OWN_TEXT
      let ov = ov-client-path $client $mode $layer $e.ov $ids
      if $ov != null { write $ov $OV_TEXT }
    }
    new => { write (do $cp $"($layer)/($NEW_NAME)") $NEW_TEXT }
    delete => { rm (do $cp $e.del) }
    override => {
      if $client == jj {
        must "jj layer-override" { ^jj-layer layer-override $e.lower } | ignore
        write $e.lower $OV_TEXT
      } else {
        must "layer override" { ^layer override $e.lower } | ignore
        write (do $cp $"($layer)/.layer/tree/($e.lower)") $OV_TEXT
      }
    }
    whiteout => {
      if $client == jj {
        must "jj layer-whiteout" { ^jj-layer layer-whiteout $e.lower } | ignore
      } else {
        must "layer whiteout" { ^layer whiteout $e.lower } | ignore
      }
    }
    rebase => {
      if $client == jj {
        must "jj layer-rebase" { ^jj-layer layer-rebase } | ignore
      } else {
        must "layer rebase" { ^layer rebase } | ignore
      }
    }
    e10 => {
      let file = do $cp $"($layer)/LAYER.toml"
      $"(open --raw $file)($E10_LINE)\n" | save --force $file
    }
  }
}

# Commit and push. Returns null, or the error (with the remote output).
def commit-push [client: string] {
  let steps = if $client == jj {
    [
      {|| ^jj-layer commit -m "cross-client edit" }
      {|| ^jj-layer bookmark set main -r "@-" }
      {|| ^jj-layer git push --bookmark main }
    ]
  } else {
    [{|| ^git add -A } {|| ^git commit -qm "cross-client edit" } {|| ^git push -q origin HEAD:main }]
  }
  for s in $steps {
    let r = do $s | complete
    # jj refuses an edit with a warning at snapshot, not an exit code.
    if $r.exit_code != 0 or ($client == jj and ($r.stderr | str contains refused)) {
      return ($r.stderr | str trim)
    }
  }
  null
}

# One case: clone through the client, compare the files with `want`, make
# the edit, push it, and compare the monorepo tree with `ref`.
def one-case [work: path, mono: path, proxy: string, id: string, layer: string, client: string, mode: string, kind: string, want: list, ref: list, ids: list<string>] {
  let upstream = $work | path join up $"($id).git"
  ^git clone -q --bare $mono $upstream
  # The e10 pusher owns no layer: a LAYER.toml change needs an owner.
  let owners = if $kind == e10 { "LAYER_OWNERS=@nobody " } else { "" }
  write ($upstream | path join hooks pre-receive) $"#!/bin/sh\n($owners)exec layer hook pre-receive"
  chmod +x ($upstream | path join hooks pre-receive)
  let dir = $work | path join clients $id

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
  let err = try { apply-edit $client $mode $layer $kind $ids; commit-push $client } catch {|e| $e.msg }
  let tree = compare $ref (tree-rows $upstream main)
  let result = if $kind == e10 {
    if $err == null {
      "DIFF push accepted"
    } else if ($err | str contains "E10") and $tree == MATCH {
      "MATCH (refused, E10)"
    } else {
      $"FAIL (why $err)"
    }
  } else if $err != null {
    $"FAIL (why $err)"
  } else if $kind == edit and ($EDITS | get $layer | get ov) != null {
    $"($tree) \(own+contrib\)"
  } else { $tree }
  {read: $read, result: $result}
}
