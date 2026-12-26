#!/usr/bin/env nu
# Mirror per audience (docs/secret-layers.md §8). An audience is a set of
# principals with the same `layer acl` allowlist. Its mirror is a bare repo
# that holds only the filtered histories of its allowed layers, made with
# the josh-filter CLI. A plain Git HTTP server serves the mirror: no
# josh-proxy and no hidden object behind the reads.
#
# Mirror refs: `refs/heads/layer/<layer id>/main`, one per allowed layer.
# A push to one of them is mapped back onto the upstream `main` with
# `josh-filter --reverse` (the mirror's pre-receive hook, `push-back`).
#
# State directory (trusted, never served), one per upstream:
#   builder.git   copy of the upstream `main`, the josh cache, and
#                 `refs/filtered/<layer id>/main` for each allowed layer
#   config.nuon   {upstream, audiences: [{name, readers, mirror}]}
#   users.tsv     columns `user owners`: the owner names (E10) of each
#                 mirror user, as the host would map them
#   lock/         held by a refresh and by a push-back
#
# Tools on PATH: git, josh-filter (mise), layer (`mise run release`).

const MARK = ".audience-mirror"
# Git sets these in a pre-receive hook. They point at the quarantine of
# the push in progress, and must not reach Git calls on other repos.
const QUARANTINE = [GIT_DIR GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_QUARANTINE_PATH]
const ZERO = "0000000000000000000000000000000000000000"

def builder [state: path] { $state | path join builder.git }

def config [state: path] { open ($state | path join config.nuon) }

def --wrapped git-out [...args: string] { ^git ...$args | str trim }

# Run `body` with the lock of the state held. `mkdir` is atomic: one
# process makes the directory, the others wait.
def with-lock [state: path, body: closure] {
  let lock = $state | path join lock
  mut tries = 0
  while (^mkdir $lock | complete).exit_code != 0 {
    $tries += 1
    if $tries > 1200 {
      error make {msg: $"($lock) held for 2 min: remove it if no refresh or push-back runs"}
    }
    sleep 100ms
  }
  let r = try { do $body } catch {|e|
    rm -r $lock
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  rm -r $lock
  $r
}

# Layer IDs and filters that `readers` may read, at the builder's `main`.
def allowed [state: path, readers: string] {
  ^layer --repo (builder $state) --rev main acl $readers --ids | lines | split column "\t" id filter
}

# Filter the builder's `main` for one layer into refs/filtered/<id>/main.
def filter-layer [b: path, layer: record] {
  let r = do { cd $b; ^josh-filter $layer.filter refs/heads/main --update $"refs/filtered/($layer.id)/main" } | complete
  if $r.exit_code != 0 {
    error make {msg: $"josh-filter ($layer.id): ($r.stderr | str trim)"}
  }
}

# Fetch the upstream `main`, filter it for each layer that an audience may
# read, and push the filtered refs to each mirror. `skip`:
# "<mirror>\t<ref>" whose own push is in progress (its receive-pack sets
# the ref). Call it with the lock held.
def refresh [state: path, --skip: string = ""] {
  let cfg = config $state
  let b = builder $state
  ^git -C $b fetch -q $cfg.upstream "+refs/heads/main:refs/heads/main"
  let per = $cfg.audiences | each {|a| $a | insert layers (allowed $state $a.readers) }
  for l in ($per | get layers | flatten | uniq-by id) {
    filter-layer $b $l
  }
  for a in $per {
    let refs = $a.layers | each {|l| {src: $"refs/filtered/($l.id)/main", dst: $"refs/heads/layer/($l.id)/main"} }
    let push = $refs | where {|r| $"($a.mirror)\t($r.dst)" != $skip } | each {|r| $"+($r.src):($r.dst)" }
    let dsts = $refs | each { get dst }
    let gone = ^git -C $a.mirror for-each-ref '--format=%(refname)' refs/heads/layer | lines | where $it not-in $dsts
    let specs = $push ++ ($gone | each {|r| $":($r)" })
    if ($specs | is-not-empty) {
      with-env {LAYER_MIRROR_REFRESH: "1"} { ^git -C $b push -q $a.mirror ...$specs }
    }
    if ($gone | is-not-empty) {
      # A layer left the allowlist: its objects must leave the store too.
      ^git -C $a.mirror reflog expire --expire=now --all
      ^git -C $a.mirror gc -q --prune=now
    }
  }
}

# Create (or update) the mirror of one audience and fill it.
def "main build" [
  audience: string # Audience name
  --readers: string # Reader names of the audience, as for `layer acl` ("" = public layers only)
  --upstream: path # The monorepo, a bare repo on this host
  --state: path # State directory, one per upstream, shared by its mirrors
  --out: path # The bare mirror repo
] {
  if $readers == null or $upstream == null or $state == null or $out == null {
    error make {msg: "build needs --readers, --upstream, --state and --out"}
  }
  let upstream = $upstream | path expand
  let state = $state | path expand
  let out = $out | path expand
  if ($state | path exists) {
    if not ($state | path join $MARK | path exists) {
      error make {msg: $"($state) exists and is not a mirror state directory"}
    }
    if (config $state).upstream != $upstream {
      error make {msg: $"($state) belongs to another upstream"}
    }
  } else {
    mkdir $state
    touch ($state | path join $MARK)
    ^git init -q --bare (builder $state)
    {upstream: $upstream, audiences: []} | save ($state | path join config.nuon)
    "user\towners\n" | save ($state | path join users.tsv)
  }
  if ($out | path exists) {
    if not ($out | path join $MARK | path exists) {
      error make {msg: $"refusing to use ($out): this script did not create it"}
    }
  } else {
    ^git init -q --bare $out
    touch ($out | path join $MARK)
  }
  let script = $env.CURRENT_FILE
  let hook = $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($script)' pre-receive '($state)' '($audience)'\n"
  $hook | save --force ($out | path join hooks pre-receive)
  chmod +x ($out | path join hooks pre-receive)
  let cfg = config $state
  let entry = {name: $audience, readers: $readers, mirror: $out}
  $cfg | update audiences ($cfg.audiences | where name != $audience | append $entry) | save --force ($state | path join config.nuon)
  with-lock $state { refresh $state }
  let refs = ^git -C $out for-each-ref '--format=%(refname)' refs/heads/layer | lines
  if ($refs | is-not-empty) {
    ^git -C $out symbolic-ref HEAD ($refs | first)
  }
  $refs
}

# Refresh all mirrors from the upstream (for a polling job).
def "main refresh" [
  --state: path # State directory
] {
  let state = $state | path expand
  with-lock $state { refresh $state }
}

# Upstream post-receive hook: refresh all mirrors after a direct push. A
# push-back refreshes itself.
def "main post-receive" [state: path] {
  if ($env.LAYER_MIRROR_PUSHBACK? | is-not-empty) { return }
  hide-env --ignore-errors ...$QUARANTINE
  with-lock $state { refresh $state }
}

# Mirror pre-receive hook: map each pushed layer ref back onto the upstream
# (push-back). Exit 1 refuses the push; the mirror ref then stays.
def "main pre-receive" [state: path, audience: string] {
  let input = $in
  if ($env.LAYER_MIRROR_REFRESH? | is-not-empty) { return }
  let mirror = $env.PWD
  let names = $env | columns
  let quarantine = $QUARANTINE | where $it in $names | reduce --fold {} {|k, acc| $acc | insert $k ($env | get $k) }
  hide-env --ignore-errors ...$QUARANTINE
  # The mirror's own auth: git-http (or the host) sets REMOTE_USER.
  let user = $env.REMOTE_USER? | default ""
  mut errors = []
  for line in ($input | lines | where ($it | is-not-empty)) {
    let p = $line | split row " "
    let e = with-lock $state { push-back $state $audience $mirror $user $quarantine $p.0 $p.1 $p.2 }
    $errors = $errors ++ $e
  }
  for e in $errors { print -e $"mirror: ($e)" }
  if ($errors | is-not-empty) { exit 1 }
}

# Map one pushed filtered commit back onto the upstream `main` and push it
# there with the pusher's identity. Returns the refusal messages (none:
# accepted). Messages name no hidden path.
def push-back [state: path, audience: string, mirror: path, user: string, quarantine: record, old: string, new: string, ref: string] {
  let cfg = config $state
  let a = $cfg.audiences | where name == $audience | first
  let b = builder $state
  if $new == $ZERO { return [$"($ref): delete refused"] }
  ^git -C $b fetch -q $cfg.upstream "+refs/heads/main:refs/heads/main"
  let layer = allowed $state $a.readers | where {|l| $"refs/heads/layer/($l.id)/main" == $ref }
  if ($layer | is-empty) { return [$"($ref): not a layer ref of this mirror"] }
  let layer = $layer | first
  let fref = $"refs/filtered/($layer.id)/main"
  filter-layer $b $layer
  if (git-out -C $b rev-parse $fref) != $old {
    refresh $state
    return [$"($ref): the mirror was behind the upstream; fetch, rebase and push again"]
  }
  # The pushed objects are in the quarantine of this push.
  with-env $quarantine { ^git push -q --force $b $"($new):($fref)" }
  let undo = {||
    ^git -C $b update-ref $fref $old
    ^git -C $b fetch -q $cfg.upstream "+refs/heads/main:refs/heads/main"
  }
  if (^git -C $b merge-base --is-ancestor $old $new | complete).exit_code != 0 {
    do $undo
    return [$"($ref): not a fast-forward"]
  }
  let r = do { cd $b; ^josh-filter --reverse --check-roundtrip $layer.filter refs/heads/main --update $fref } | complete
  # josh-filter prints "Roundtrip failed" and exits 0 when the reverse
  # does not map back to the pushed commit: a change outside the filter.
  if $r.exit_code != 0 or ($r.stdout | str trim) !~ '^[0-9a-f]{40}$' {
    do $undo
    let why = if ($r.stdout =~ "Roundtrip failed") {
      $"the push changes paths outside the filter of layer ($layer.id)"
    } else {
      $"josh-filter --reverse failed: ($r.stderr | lines | first 1 | str join)"
    }
    return [$"($ref): ($why)"]
  }
  let users = open ($state | path join users.tsv)
  let owners = $users | where user == $user | get owners.0? | default ""
  let env_id = {LAYER_READERS: $a.readers, LAYER_OWNERS: $owners, LAYER_MIRROR_PUSHBACK: "1"}
  let p = with-env $env_id { ^git -C $b push $cfg.upstream refs/heads/main:refs/heads/main | complete }
  $p.stderr | lines | where ($it | str starts-with "remote:") | each { print -e ($in | str replace "remote: " "upstream: ") } | ignore
  if $p.exit_code != 0 {
    do $undo
    return [$"($ref): the upstream refused the push"]
  }
  refresh $state --skip $"($mirror)\t($ref)"
  let tip = git-out -C $b rev-parse $fref
  if $tip != $new {
    print -e $"mirror: ($ref): the upstream filtered tip ($tip) differs from the pushed commit"
  }
  []
}

def main [] {
  print "usage: nu scripts/audience-mirror.nu build|refresh --help"
}
