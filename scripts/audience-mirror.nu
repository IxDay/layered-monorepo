#!/usr/bin/env nu
# Mirror per audience (docs/secret-layers.md §8). An audience is a set of
# principals with the same `layer acl` allowlist. Its mirror is a bare repo
# that holds only the filtered histories of its allowed layers, made with
# the josh-filter CLI. A plain Git HTTP server serves the mirror: no
# josh-proxy and no hidden object behind the reads.
#
# Mirror refs: `refs/heads/layer/<layer id>/<branch>`, one per allowed
# layer and mirrored branch (config `branches`, default `main` and
# `release/*`). A push to one of them is mapped back onto the same upstream
# branch with `josh-filter --reverse` (the mirror's pre-receive hook,
# `push-back`).
#
# State directory (trusted, never served), one per upstream:
#   builder.git   copy of the mirrored upstream branches, the josh cache,
#                 and `refs/filtered/<layer id>/heads/<branch>`
#   config.nuon   {upstream, branches, audiences: [{name, readers, mirror}]}
#   users.tsv     columns `user owners`: the owner names (E10) of each
#                 mirror user, as the host would map them
#   lock          symlink, held by a refresh, a push-back and a gc; its
#                 target records the holder (see `with-lock`)
#
# Tools on PATH: git, josh-filter (mise), layer (`mise run release`).

const MARK = ".audience-mirror"
# Git sets these in a pre-receive hook. They point at the quarantine of
# the push in progress, and must not reach Git calls on other repos.
const QUARANTINE = [GIT_DIR GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_QUARANTINE_PATH]
const ZERO = "0000000000000000000000000000000000000000"
const BRANCHES = [main "release/*"]
# A lock older than this (seconds) is stale, also when its holder lives.
# Env AUDIENCE_MIRROR_LOCK_TIMEOUT overrides it.
const LOCK_TIMEOUT = 600

def builder [state: path] { $state | path join builder.git }

def config [state: path] { open ($state | path join config.nuon) }

def branch-patterns [cfg: record] { $cfg.branches? | default $BRANCHES }

def --wrapped git-out [...args: string] { ^git ...$args | str trim }

def now-s [] { date now | format date "%s" | into int }

def lock-timeout [] { $env.AUDIENCE_MIRROR_LOCK_TIMEOUT? | default $LOCK_TIMEOUT | into int }

def hostname [] { sys host | get hostname }

# Start time of a process as `ps` prints it; "" if it does not run.
def proc-start [pid: int] {
  let r = ^ps -o lstart= -p $pid | complete
  if $r.exit_code == 0 { $r.stdout | str trim } else { "" }
}

def parse-holder [text: string] {
  $text | split row ";" | parse "{k}={v}" | transpose -rd
}

# Target of a lock symlink, or null if there is none.
def read-lock [lock: path] {
  let r = ^readlink $lock | complete
  if $r.exit_code == 0 { $r.stdout | str trim } else { null }
}

# `ln -s` is atomic and fails if the link exists: the lock and the record
# of its holder appear in one step.
def try-lock [lock: path, holder: string] {
  (^ln -s $holder $lock | complete).exit_code == 0
}

# Why the holder of a lock is stale, or null if it may still run.
def stale-reason [holder: string] {
  let h = parse-holder $holder
  let age = (now-s) - ($h.since? | default "0" | into int)
  if $age > (lock-timeout) { return $"held for ($age) s \(timeout (lock-timeout) s\)" }
  if ($h.host? | default "") != (hostname) { return null }
  let pid = $h.pid? | default "0" | into int
  if (proc-start $pid) != ($h.start? | default "") { return $"holder pid ($pid) does not run" }
  null
}

# Remove a stale lock. A second lock (`lock.takeover`) makes sure that
# only one waiter removes it, and only the lock that it found stale.
def take-over [lock: path, holder: string, why: string] {
  let guard = $"($lock).takeover"
  if not (try-lock $guard $"since=(now-s)") {
    let g = read-lock $guard
    if $g != null and ((now-s) - (parse-holder $g | get since? | default "0" | into int)) > 30 {
      rm -f $guard
    }
    return
  }
  if (read-lock $lock) == $holder {
    print -e $"mirror: lock: taking over a stale lock \(($why)\): ($holder)"
    rm -f $lock
  }
  rm -f $guard
}

# Run `body` with the lock of the state held. The lock is a symlink whose
# target records the holder: `pid=..;start=..;host=..;since=..`. A waiter
# takes over a lock whose holder does not run on this host, or that is
# older than the timeout. The body must be safe to run again after a kill
# at any point (`refresh` and `push-back` are).
def with-lock [state: path, body: closure] {
  let lock = $state | path join lock
  if ($lock | path type) == dir {
    error make {msg: $"($lock) is a directory \(old lock format\): remove it if no refresh or push-back runs"}
  }
  let me = $"pid=($nu.pid);start=(proc-start $nu.pid);host=(hostname);since=(now-s)"
  mut tries = 0
  while not (try-lock $lock $me) {
    if $tries mod 10 == 0 {
      let h = read-lock $lock
      if $h != null {
        let why = stale-reason $h
        if $why != null { take-over $lock $h $why }
      }
    }
    $tries += 1
    sleep 100ms
  }
  let release = {||
    if (read-lock $lock) == $me {
      rm -f $lock
    } else {
      print -e $"mirror: lock: another process took over the lock of pid ($nu.pid)"
    }
  }
  let r = try { do $body } catch {|e|
    do $release
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  do $release
  $r
}

# Test hook for the e2e: if the file `test-pause` names this point, the
# process records its PID in `test-paused.pid` and waits to be killed.
def pause-point [state: path, point: string] {
  let f = $state | path join test-pause
  if ($f | path exists) and ((open --raw $f | str trim) == $point) {
    rm $f
    $"($nu.pid)" | save --force ($state | path join test-paused.pid)
    sleep 10min
  }
}

# Regex for a branch pattern: `*` matches any rest of the name.
def pattern-regex [p: string] {
  "^" + ($p | str replace --all "." "\\." | str replace --all "*" ".*") + "$"
}

# Fetch the mirrored branches of the upstream into the builder. A branch
# that the upstream deleted (or that no pattern matches) leaves it.
def fetch-upstream [state: path, cfg: record] {
  let b = builder $state
  let pats = branch-patterns $cfg
  let specs = $pats | each {|p| $"+refs/heads/($p):refs/heads/($p)" }
  ^git -C $b fetch -q --prune $cfg.upstream ...$specs
  let res = $pats | each {|p| pattern-regex $p }
  for r in (^git -C $b for-each-ref '--format=%(refname:lstrip=2)' refs/heads | lines) {
    if not ($res | any {|x| $r =~ $x }) { ^git -C $b update-ref -d $"refs/heads/($r)" }
  }
}

def branches [state: path] {
  ^git -C (builder $state) for-each-ref '--format=%(refname:lstrip=2)' refs/heads | lines
}

# Layer IDs and filters that `readers` may read at `rev`. An ACL that
# fails gives no layer (fail closed).
def acl [state: path, readers: string, rev: string] {
  let r = ^layer --repo (builder $state) --rev $rev acl $readers --ids | complete
  if $r.exit_code != 0 {
    print -e $"mirror: ($rev): layer acl failed, no layer mirrored: ($r.stderr | lines | first 1 | str join)"
    return []
  }
  $r.stdout | lines | split column "\t" id filter
}

# The refs of each audience: one row per audience, allowed layer and
# mirrored branch. On a branch other than `main`, a layer must also be
# readable on `main` (fail closed: an old branch cannot open a layer that
# `main` closes). Two pairs that give the same mirror ref (a layer ID that
# ends like a branch name) stop the refresh.
def plan [state: path, cfg: record, audiences: list] {
  let bs = branches $state
  let rows = $audiences | each {|a|
    let on_main = if main in $bs { acl $state $a.readers refs/heads/main } else { [] }
    let main_ids = $on_main | each { get id }
    $bs | each {|br|
      let layers = if $br == main { $on_main } else { acl $state $a.readers $"refs/heads/($br)" | where id in $main_ids }
      $layers | each {|l|
        {audience: $a.name, mirror: $a.mirror, id: $l.id, filter: $l.filter, branch: $br,
         src: $"refs/filtered/($l.id)/heads/($br)", dst: $"refs/heads/layer/($l.id)/($br)"}
      }
    } | flatten
  } | flatten
  let dup = $rows | each {|r| $"($r.audience):($r.dst)" } | uniq --repeated
  if ($dup | is-not-empty) {
    error make {msg: $"two layer/branch pairs give the same mirror ref: ($dup | str join ', ')"}
  }
  $rows
}

# Filter one branch of the builder for one layer.
def filter-layer [b: path, row: record] {
  let r = do { cd $b; ^josh-filter $row.filter $"refs/heads/($row.branch)" --update $row.src } | complete
  if $r.exit_code != 0 {
    error make {msg: $"josh-filter ($row.id) ($row.branch): ($r.stderr | str trim)"}
  }
}

# Filtered tips of many rows from one `josh-filter -g` (GraphQL) process,
# as {src, hash}, or null if the query fails. josh-filter 26.8.28 prints
# the tip of its positional filter first, then the JSON; an error in any
# field gives `null` and exit 0. The query uses the same josh cache.
def filter-query [b: path, rows: list] {
  let fields = $rows | enumerate | each {|r|
    $"f($r.index): rev\(at: ($"refs/heads/($r.item.branch)" | to json), filter: ($r.item.filter | to json)\) { hash }"
  }
  let q = $"query { ($fields | str join ' ') }"
  let input = $"refs/heads/($rows.0.branch)"
  let r = do { cd $b; ^josh-filter -g $q ':/' $input --update FILTERED_HEAD } | complete
  if $r.exit_code != 0 { return null }
  let json = $r.stdout | lines | skip until {|l| $l starts-with "{" } | str join "\n"
  let data = try { $json | from json } catch { null }
  if $data == null { return null }
  let hashes = $rows | enumerate | each {|r| $data | get -o $"f($r.index)" | get -o hash }
  if ($hashes | any {|h| $h == null or $h !~ '^[0-9a-f]{40}$' }) { return null }
  $rows | zip $hashes | each {|p| {src: $p.0.src, hash: $p.1} }
}

# Filter many rows. One `josh-filter -g` process per chunk of rows instead
# of one process per row: the start of a process (open the repo, load the
# cache) costs more than the filter of a few new commits. A chunk keeps the
# query far below the argument size limit. If a query fails, its rows run
# one by one, which gives the error of the failing row. A zero tip (the
# filter keeps no commit) leaves the ref as is, as `josh-filter --update`
# does. AUDIENCE_MIRROR_NO_BATCH: one process per row (to compare).
# Returns the number of josh-filter processes.
def filter-batch [b: path, rows: list] {
  if ($rows | is-empty) { return 0 }
  if ($env.AUDIENCE_MIRROR_NO_BATCH? | is-not-empty) {
    for row in $rows { filter-layer $b $row }
    return ($rows | length)
  }
  mut chunks = []
  mut cur = []
  mut size = 0
  for row in $rows {
    if $size > 100000 { $chunks = $chunks | append [$cur]; $cur = []; $size = 0 }
    $cur = $cur | append $row
    $size += ($row.filter | str length) + ($row.branch | str length) + 40
  }
  $chunks = $chunks | append [$cur]
  mut procs = 0
  for chunk in $chunks {
    let tips = filter-query $b $chunk
    $procs += 1
    if $tips == null {
      print -e $"mirror: josh-filter -g failed for ($chunk | length) refs; filtering them one by one"
      for row in $chunk { filter-layer $b $row }
      $procs += ($chunk | length)
      continue
    }
    let updates = $tips | where hash != $ZERO | each {|t| $"update ($t.src) ($t.hash)\n" } | str join
    if ($updates | is-not-empty) { $updates | ^git -C $b update-ref --stdin }
  }
  $procs
}

# Path prefixes of a filter made only of `::<path>` and `:exclude[...]`
# (the form of `layer acl --ids`), or null for any other filter.
def filter-paths [filter: string] {
  let paths = $filter | parse --regex '::(?<p>[^:,\[\]]+)' | get p
  let rest = $filter | str replace --all --regex '::[^:,\[\]]+' '' | str replace --all ':exclude' '' | str replace --all --regex '[:\[\],]' ''
  if ($rest | is-empty) and ($paths | is-not-empty) { $paths | each { str trim --right --char "/" } } else { null }
}

# Paths that the commits `from..to` change, or null if the range is not a
# fast-forward or has a merge (then the filter must run).
def changed-paths [b: path, from: string, to: string] {
  if $from == $to { return [] }
  if (^git -C $b cat-file -e $"($from)^{commit}" | complete).exit_code != 0 { return null }
  if not (is-ancestor $b $from $to) { return null }
  if (^git -C $b rev-list --min-parents=2 $"($from)..($to)" | str trim | is-not-empty) { return null }
  ^git -C $b log --format= --name-only --no-renames $"($from)..($to)" | lines | where ($it | is-not-empty) | uniq
}

# Run josh-filter for each row whose filtered history can change. The file
# `filtered.nuon` records, per filtered ref, the filter and the branch
# commit of its last run. A row is skipped when its filter is the same and
# the new commits are no merges and touch no path of the filter: josh drops
# such commits, so the filtered tip stays the same. The record is written
# after the runs, so a kill leaves an older record and the next refresh
# runs more filters, never fewer. The rows that are not skipped go to one
# batch (`filter-batch`). Returns {runs: filtered rows, procs: josh-filter
# processes}.
def filter-rows [state: path, rows: list] {
  let b = builder $state
  let file = $state | path join filtered.nuon
  # AUDIENCE_MIRROR_NO_SKIP: run every filter (to compare outputs and times).
  let recs = if ($file | path exists) and ($env.AUDIENCE_MIRROR_NO_SKIP? | is-empty) { open $file } else { [] }
  let tips = ^git -C $b for-each-ref "--format=%(refname:lstrip=2) %(objectname)" refs/heads | lines | parse "{branch} {tip}"
  let have = ^git -C $b for-each-ref "--format=%(refname)" refs/filtered | lines
  let verify = $env.AUDIENCE_MIRROR_VERIFY_SKIP? | is-not-empty
  mut ranges = []
  mut run = []
  mut out = []
  for row in $rows {
    let tip = $tips | where branch == $row.branch | get 0.tip
    let rec = $recs | where src == $row.src | get 0?
    let paths = filter-paths $row.filter
    mut skip = false
    if $rec != null and $rec.filter == $row.filter and $paths != null and $row.src in $have {
      let key = $"($rec.from)..($tip)"
      if ($ranges | where key == $key | is-empty) {
        $ranges = $ranges | append {key: $key, paths: (changed-paths $b $rec.from $tip)}
      }
      let changed = $ranges | where key == $key | get 0.paths
      $skip = $changed != null and not ($changed | any {|c| $paths | any {|p| $c == $p or ($c | str starts-with $"($p)/") } })
    }
    if $skip and $verify {
      let check = $row | update src $"refs/verify/($row.id)/heads/($row.branch)"
      filter-layer $b $check
      if (git-out -C $b rev-parse $check.src) != (git-out -C $b rev-parse $row.src) {
        error make {msg: $"skip check: ($row.id) ($row.branch): josh-filter gives another tip"}
      }
      ^git -C $b update-ref -d $check.src
    }
    if not $skip { $run = $run | append $row }
    $out = $out | append {src: $row.src, filter: $row.filter, from: $tip}
  }
  let procs = filter-batch $b $run
  $out | to nuon | save --force $"($file).tmp"
  mv --force $"($file).tmp" $file
  {runs: ($run | length), procs: $procs}
}

# Fetch the upstream, filter each mirrored branch for each layer that an
# audience may read, and push the filtered refs to each mirror. Refs of a
# mirror that are no longer planned (layer left the allowlist, branch
# deleted) are deleted. `skip`: "<mirror>\t<ref>" whose own push is in
# progress (its receive-pack sets the ref). Call it with the lock held. It
# is safe to run again after a kill at any point: every step sets refs to
# the values it computes from the upstream.
def refresh [state: path, --skip: string = ""] {
  let cfg = config $state
  let b = builder $state
  let t0 = date now
  fetch-upstream $state $cfg
  let t1 = date now
  let rows = plan $state $cfg $cfg.audiences
  let t2 = date now
  let todo = $rows | uniq-by id branch
  let done = filter-rows $state $todo
  let srcs = $todo | each { get src }
  for r in (^git -C $b for-each-ref '--format=%(refname)' refs/filtered | lines | where $it not-in $srcs) {
    ^git -C $b update-ref -d $r
  }
  let t3 = date now
  for a in $cfg.audiences {
    let mine = $rows | where audience == $a.name
    let push = $mine | where {|r| $"($a.mirror)\t($r.dst)" != $skip } | each {|r| $"+($r.src):($r.dst)" }
    let dsts = $mine | each { get dst }
    let gone = ^git -C $a.mirror for-each-ref '--format=%(refname)' refs/heads/layer | lines | where $it not-in $dsts
    let specs = $push ++ ($gone | each {|r| $":($r)" })
    if ($specs | is-not-empty) {
      with-env {LAYER_MIRROR_REFRESH: "1"} { ^git -C $b push -q $a.mirror ...$specs }
    }
    # A ref whose branch the upstream deleted needs no gc: its objects
    # were readable. Any other gone ref (a layer left the allowlist) does.
    let bs = branches $state
    let revoked = $gone | where {|r| $bs | any {|br| $r | str ends-with $"/($br)" } }
    if ($revoked | is-not-empty) {
      # A layer left the allowlist: its objects must leave the store too.
      ^git -C $a.mirror reflog expire --expire=now --all
      ^git -C $a.mirror gc -q --prune=now
    }
  }
  if ($env.AUDIENCE_MIRROR_TIMING? | is-not-empty) {
    let ms = {|a, b| ($b - $a) / 1ms | math round }
    print -e $"timing: fetch (do $ms $t0 $t1) ms, acl (do $ms $t1 $t2) ms, filter (do $ms $t2 $t3) ms \(($todo | length) refs, ($done.runs) filtered, ($done.procs) josh-filter calls\), push (do $ms $t3 (date now)) ms"
  }
}

# Create (or update) the mirror of one audience and fill it.
def "main build" [
  audience: string # Audience name
  --readers: string # Reader names of the audience, as for `layer acl` ("" = public layers only)
  --upstream: path # The monorepo, a bare repo on this host
  --state: path # State directory, one per upstream, shared by its mirrors
  --out: path # The bare mirror repo
  --branches: string # Mirrored upstream branches, comma separated, `*` at the end (default: main,release/*)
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
    {upstream: $upstream, branches: $BRANCHES, audiences: []} | save ($state | path join config.nuon)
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
  let entry = {name: $audience, readers: $readers, mirror: $out}
  with-lock $state {
    let cfg = config $state
    let cfg = if $branches == null { $cfg } else { $cfg | upsert branches ($branches | split row "," | str trim | compact --empty) }
    $cfg | update audiences ($cfg.audiences | where name != $audience | append $entry) | save --force ($state | path join config.nuon)
    refresh $state
  }
  let refs = ^git -C $out for-each-ref '--format=%(refname)' refs/heads/layer | lines
  let head = $refs | where ($it | str ends-with "/main") | append $refs
  if ($head | is-not-empty) {
    ^git -C $out symbolic-ref HEAD ($head | first)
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

# Pack the loose objects of each mirror and of the builder. A mirror loses
# its unreachable objects at once (`--prune=now`): a mirror must hold no
# object that its refs do not reach. Runs under the lock, so no push-back
# writes meanwhile. Returns the object counts before and after.
def "main gc" [
  --state: path # State directory
] {
  let state = $state | path expand
  let count = {|dir| ^git -C $dir count-objects -v | lines | parse "{k}: {v}" | transpose -rd | select count in-pack }
  with-lock $state {
    let cfg = config $state
    let repos = $cfg.audiences | each {|a| {name: $a.name, dir: $a.mirror, prune: "now"} } | append {name: builder, dir: (builder $state), prune: "2.weeks.ago"}
    $repos | each {|r|
      let before = do $count $r.dir
      if $r.prune == now { ^git -C $r.dir reflog expire --expire=now --all }
      ^git -C $r.dir gc -q $"--prune=($r.prune)"
      let after = do $count $r.dir
      {repo: $r.name, loose_before: $before.count, packed_before: $before.in-pack, loose_after: $after.count, packed_after: $after.in-pack}
    }
  }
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

def is-ancestor [b: path, a: string, c: string] {
  (^git -C $b merge-base --is-ancestor $a $c | complete).exit_code == 0
}

# Map one pushed filtered commit back onto its upstream branch and push it
# there with the pusher's identity. Returns the refusal messages (none:
# accepted). Messages name no hidden path.
#
# Idempotent, keyed by the pushed commit: if a killed push-back already
# moved the upstream, the filtered tip is the pushed commit (or an
# ancestor of a new push), and the push-back only refreshes the mirrors.
def push-back [state: path, audience: string, mirror: path, user: string, quarantine: record, old: string, new: string, ref: string] {
  let cfg = config $state
  let a = $cfg.audiences | where name == $audience | first
  let b = builder $state
  if $new == $ZERO {
    return [$"($ref): delete refused: a mirror ref cannot delete an upstream branch, which holds other layers too"]
  }
  fetch-upstream $state $cfg
  let row = plan $state $cfg [$a] | where dst == $ref
  if ($row | is-empty) {
    return [$"($ref): not a layer ref of this mirror \(the upstream must have the branch, and the audience must read the layer\)"]
  }
  let row = $row | first
  filter-layer $b $row
  let tip = git-out -C $b rev-parse $row.src
  if $tip == $new {
    print -e $"mirror: ($ref): the upstream already has this commit \(an earlier push-back stopped before the end\)"
    refresh $state --skip $"($mirror)\t($ref)"
    return []
  }
  # The pushed objects are in the quarantine of this push.
  with-env $quarantine { ^git push -q --force $b $"($new):refs/pushback/new" }
  if not (is-ancestor $b $tip $new) {
    let why = if $tip == $old {
      "not a fast-forward"
    } else if (is-ancestor $b $new $tip) {
      "the upstream already has these commits; fetch"
    } else {
      "the mirror was behind the upstream; fetch, rebase and push again"
    }
    if $tip != $old { refresh $state }
    return [$"($ref): ($why)"]
  }
  ^git -C $b update-ref $row.src $new
  let undo = {||
    ^git -C $b update-ref $row.src $tip
    fetch-upstream $state $cfg
  }
  let r = do { cd $b; ^josh-filter --reverse --check-roundtrip $row.filter $"refs/heads/($row.branch)" --update $row.src } | complete
  # josh-filter prints "Roundtrip failed" and exits 0 when the reverse
  # does not map back to the pushed commit: a change outside the filter.
  if $r.exit_code != 0 or ($r.stdout | str trim) !~ '^[0-9a-f]{40}$' {
    do $undo
    let why = if ($r.stdout =~ "Roundtrip failed") {
      $"the push changes paths outside the filter of layer ($row.id)"
    } else {
      $"josh-filter --reverse failed: ($r.stderr | lines | first 1 | str join)"
    }
    return [$"($ref): ($why)"]
  }
  let users = open ($state | path join users.tsv)
  let owners = $users | where user == $user | get owners.0? | default ""
  let env_id = {LAYER_READERS: $a.readers, LAYER_OWNERS: $owners, LAYER_MIRROR_PUSHBACK: "1"}
  let spec = $"refs/heads/($row.branch):refs/heads/($row.branch)"
  let p = with-env $env_id { ^git -C $b push $cfg.upstream $spec | complete }
  $p.stderr | lines | where ($it | str starts-with "remote:") | each { print -e ($in | str replace "remote: " "upstream: ") } | ignore
  if $p.exit_code != 0 {
    do $undo
    return [$"($ref): the upstream refused the push"]
  }
  pause-point $state after-upstream-push
  refresh $state --skip $"($mirror)\t($ref)"
  let tip = git-out -C $b rev-parse $row.src
  if $tip != $new {
    print -e $"mirror: ($ref): the upstream filtered tip ($tip) differs from the pushed commit"
  }
  []
}

def main [] {
  print "usage: nu scripts/audience-mirror.nu build|refresh|gc --help"
}
