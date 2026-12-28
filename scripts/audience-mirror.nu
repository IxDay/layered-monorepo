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
#   filtered/     one record per mirrored branch of its last filter runs
#                 (`filter-rows`)
#   locks/        symlink locks; a target records the holder (`with-lock`):
#                 `branch.<branch>` (push-backs to that upstream branch),
#                 `refresh.<branch>` (the refresh of that branch),
#                 `refresh` (a refresh of all branches, config changes),
#                 `mirror.<audience>` (each push to that mirror and its gc),
#                 `josh` (each josh-filter run: its sled cache allows one
#                 process); gc takes them all
#   refresh-req/  one directory per refresh scope (`all`, `branch.<branch>`)
#                 with one file per waiting request (`request-refresh`)
#   inflight/     mirror refs whose push-back is between the upstream push
#                 and the ref update of its receive-pack: refresh skips them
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
# An inflight marker older than this (seconds) is ignored: its push died
# between the hook and the ref update. Env AUDIENCE_MIRROR_INFLIGHT_TIMEOUT.
const INFLIGHT_TIMEOUT = 120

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

def locks [state: path] { $state | path join locks }

# Ref and file name part for a branch name (`/` is not allowed in a file
# name; `release/1.0` and `release/1.0/x` must not clash as refs).
def enc [name: string] { $name | str replace --all "%" "%25" | str replace --all "/" "%2F" }

def branch-lock [state: path, branch: string] { locks $state | path join $"branch.(enc $branch)" }

# The lock of the refresh of one branch, or of all branches (no branch).
def refresh-lock [state: path, branch?: string] {
  locks $state | path join (if $branch == null { "refresh" } else { $"refresh.(enc $branch)" })
}

def mirror-lock [state: path, audience: string] { locks $state | path join $"mirror.(enc $audience)" }

def josh-lock [state: path] { locks $state | path join josh }

# Holder record of this process without `since`: `pid=..;start=..;host=..`.
def holder-prefix [] { $"pid=($nu.pid);start=(proc-start $nu.pid);host=(hostname)" }

# One try to take `lock`. Every 10th try (`tries`) first takes over a stale
# lock. Returns the holder record, or null if another process holds it.
def lock-try [lock: path, prefix: string, tries: int] {
  let me = $"($prefix);since=(now-s)"
  if (try-lock $lock $me) { return $me }
  if $tries mod 10 != 0 { return null }
  let h = read-lock $lock
  if $h == null { return null }
  let why = stale-reason $h
  if $why == null { return null }
  take-over $lock $h $why
  if (try-lock $lock $me) { $me } else { null }
}

def lock-release [lock: path, me: string] {
  if (read-lock $lock) == $me {
    rm -f $lock
  } else {
    print -e $"mirror: lock: another process took over the lock ($lock | path basename) of pid ($nu.pid)"
  }
}

# Run `body` with `lock` held. The lock is a symlink whose target records
# the holder: `pid=..;start=..;host=..;since=..`. A waiter takes over a
# lock whose holder does not run on this host, or that is older than the
# timeout. The body must be safe to run again after a kill at any point
# (`refresh` and `push-back` are).
def with-lock [lock: path, body: closure, --poll: duration = 100ms] {
  mkdir ($lock | path dirname)
  let prefix = holder-prefix
  mut tries = 0
  mut me = lock-try $lock $prefix $tries
  while $me == null {
    $tries += 1
    sleep $poll
    $me = lock-try $lock $prefix $tries
  }
  let me = $me
  let r = try { do $body } catch {|e|
    lock-release $lock $me
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  lock-release $lock $me
  $r
}

# Run one josh-filter command in the builder under the josh lock, as
# `complete` returns it. josh-filter keeps its cache in a sled database
# that one process opens at a time: a second process fails at once.
def --wrapped josh [state: path, ...args] {
  let b = builder $state
  with-lock --poll 20ms (josh-lock $state) { do { cd $b; ^josh-filter ...$args } | complete }
}

# Ask for a refresh of the mirrors and wait until a refresh round that
# started after the request has finished. `branch`: refresh that mirrored
# branch only (a push-back or an upstream push changed it); none: all
# branches (`build`, `refresh`). Each scope has its own lock
# (`refresh.<branch>`, or `refresh` for all), so rounds of different
# branches run at the same time. Requests of one scope that wait together
# share one round: each request is a file in `refresh-req/<scope>/`. The
# process that gets the lock runs one round for all files that exist when
# it starts, removes them and releases the lock (one round per hold, so a
# busy server never outlives the lock timeout). A request that arrives
# during a round waits for the next one. A killed server leaves the lock,
# which a waiter takes over.
def request-refresh [state: path, branch?: string] {
  let scope = if $branch == null { "all" } else { $"branch.(enc $branch)" }
  let dir = $state | path join refresh-req $scope
  mkdir $dir
  let mine = $dir | path join $"($nu.pid)-(random int 0..1000000000)"
  touch $mine
  let lock = refresh-lock $state $branch
  mkdir (locks $state)
  let prefix = holder-prefix
  mut tries = 0
  while ($mine | path exists) {
    let me = lock-try $lock $prefix $tries
    if $me == null {
      $tries += 1
      sleep 50ms
      continue
    }
    try {
      let reqs = ls $dir | get name
      if ($reqs | is-not-empty) {
        if $branch == null { refresh-all $state } else { refresh-round $state $branch }
        rm -f ...$reqs
      }
    } catch {|e|
      lock-release $lock $me
      print -e $e.rendered
      error make {msg: $e.msg}
    }
    lock-release $lock $me
  }
}

def inflight-file [state: path, mirror: path, ref: string] {
  $state | path join inflight ($"($mirror)\t($ref)" | hash sha256)
}

# Mark a mirror ref as set by a push in progress: its receive-pack sets
# the ref after the hook, with a check of the old value. A refresh that
# set the ref first would make that update (and the push) fail. The
# marker also records the upstream branch, for the post-receive refresh.
def inflight-add [state: path, mirror: path, ref: string, branch: string] {
  mkdir ($state | path join inflight)
  {mirror: $mirror, ref: $ref, branch: $branch, since: (now-s)} | to nuon | save --force (inflight-file $state $mirror $ref)
}

# The upstream branch in the inflight marker of a mirror ref, or null.
def inflight-branch [state: path, mirror: path, ref: string] {
  let f = inflight-file $state $mirror $ref
  if not ($f | path exists) { return null }
  try { open --raw $f | from nuon | get -o branch } catch { null }
}

def inflight-remove [state: path, mirror: path, ref: string] {
  rm -f (inflight-file $state $mirror $ref)
}

# "<mirror>\t<ref>" of each push in progress. A marker older than the
# timeout belongs to a push that died; it is removed.
def inflight [state: path] {
  let dir = $state | path join inflight
  if not ($dir | path exists) { return [] }
  let timeout = $env.AUDIENCE_MIRROR_INFLIGHT_TIMEOUT? | default $INFLIGHT_TIMEOUT | into int
  ls $dir | get name | each {|f|
    let m = try { open --raw $f | from nuon } catch { null }
    if $m == null or ((now-s) - $m.since) > $timeout {
      rm -f $f
      null
    } else {
      $"($m.mirror)\t($m.ref)"
    }
  } | compact
}

# Test hook for the e2e: append `<name>\t<start ms>\t<end ms>` to
# `trace.tsv` if the file `test-trace` exists. Name: `<branch>` for a
# branch lock hold, `refresh:<branch>` for a branch refresh round.
def trace [state: path, branch: string, t0: datetime] {
  if ($state | path join test-trace | path exists) {
    let ms = {|t| $t | format date "%s%3f" }
    $"($branch)\t(do $ms $t0)\t(do $ms (date now))\n" | save --append ($state | path join trace.tsv)
  }
}

# Test hook for the e2e: if the file `test-delay` holds `<point>
# <seconds>`, the process removes it, creates `test-delayed` and sleeps.
def delay-point [state: path, point: string] {
  let f = $state | path join test-delay
  if not ($f | path exists) { return }
  let d = open --raw $f | str trim | split row " "
  if $d.0 == $point {
    rm -f $f
    touch ($state | path join test-delayed)
    sleep ($d.1 | into int | into duration --unit sec)
  }
}

# Test hook for the e2e: if the file `test-refresh-hold` holds `<seconds>`,
# each branch refresh sleeps that long before its mirror pushes.
def hold-point [state: path] {
  let f = $state | path join test-refresh-hold
  if ($f | path exists) { sleep (open --raw $f | str trim | into int | into duration --unit sec) }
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

# Fetch one mirrored branch of the upstream into the builder, and `main`
# into `main_ref` (for the ACL; the branch itself if it is `main`).
# Returns {exists, main}: whether the upstream has the branch (and a
# pattern matches it), and whether it has `main`.
def fetch-branch [state: path, cfg: record, branch: string, main_ref: string] {
  let b = builder $state
  if not (branch-patterns $cfg | any {|p| $branch =~ (pattern-regex $p) }) { return {exists: false, main: false} }
  let heads = ^git ls-remote --heads $cfg.upstream | lines | parse "{oid}\t{ref}" | get ref
  if $"refs/heads/($branch)" not-in $heads { return {exists: false, main: false} }
  let has_main = "refs/heads/main" in $heads
  let specs = [$"+refs/heads/($branch):refs/heads/($branch)"] ++ (if $has_main and $branch != main { [$"+refs/heads/main:($main_ref)"] } else { [] })
  ^git -C $b fetch -q --no-write-fetch-head --no-auto-gc $cfg.upstream ...$specs
  {exists: true, main: $has_main}
}

def branches [state: path] {
  ^git -C (builder $state) for-each-ref '--format=%(refname:lstrip=2)' refs/heads | lines
}

# Branches to refresh: those in the builder (a deleted one must leave the
# mirrors) and the mirrored branches of the upstream. `main` first, then
# sorted: the order in which locks of several branches are taken.
def known-branches [state: path, cfg: record] {
  let bs = branches $state | append (upstream-branches $cfg) | uniq
  ($bs | where $it == main) ++ ($bs | where $it != main | sort)
}

# The branch of a mirror ref `refs/heads/layer/<layer id>/<branch>`: the
# longest of `known` that ends the ref after a non-empty layer ID, or null.
def ref-branch [ref: string, known: list] {
  let rest = $ref | str replace "refs/heads/layer/" ""
  $known | where {|br| ($rest | str ends-with $"/($br)") and ($rest | str length) > (($br | str length) + 1) } | sort-by -r {|br| $br | str length } | get -o 0
}

# Layer ID of a mirror ref of `branch`.
def ref-id [ref: string, branch: string] {
  $ref | str replace "refs/heads/layer/" "" | str substring 0..(-2 - ($branch | str length))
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

# The refs of one mirrored branch: one row per audience and allowed layer.
# On a branch other than `main`, a layer must also be readable on `main`
# (`main_ref`; fail closed: an old branch cannot open a layer that `main`
# closes). A planned ref that another known branch would also claim (a
# layer ID that ends like a branch name) stops the refresh.
def plan [state: path, cfg: record, branch: string, main_ref: string, has_main: bool, known: list] {
  let rows = $cfg.audiences | each {|a|
    let on_main = if $has_main { acl $state $a.readers $main_ref } else { [] }
    let main_ids = $on_main | each { get id }
    let layers = if $branch == main { $on_main } else { acl $state $a.readers $"refs/heads/($branch)" | where id in $main_ids }
    $layers | each {|l|
      {audience: $a.name, mirror: $a.mirror, id: $l.id, filter: $l.filter, branch: $branch,
       src: $"refs/filtered/($l.id)/heads/($branch)", dst: $"refs/heads/layer/($l.id)/($branch)"}
    }
  } | flatten
  let dup = $rows | where {|r| (ref-branch $r.dst $known) != $branch } | each {|r| $"($r.audience):($r.dst)" } | uniq
  if ($dup | is-not-empty) {
    error make {msg: $"two layer/branch pairs give the same mirror ref: ($dup | str join ', ')"}
  }
  $rows
}

# Filter one branch of the builder for one layer.
def filter-layer [state: path, row: record] {
  let input = $row.input? | default $"refs/heads/($row.branch)"
  let r = josh $state $row.filter $input --update $row.src
  if $r.exit_code != 0 {
    error make {msg: $"josh-filter ($row.id) ($row.branch): ($r.stderr | str trim)"}
  }
}

# Filtered tips of many rows from one `josh-filter -g` (GraphQL) process,
# as {src, hash}, or null if the query fails. josh-filter 26.8.28 prints
# the tip of its positional filter first, then the JSON; an error in any
# field gives `null` and exit 0. The query uses the same josh cache.
def filter-query [state: path, rows: list] {
  let fields = $rows | enumerate | each {|r|
    $"f($r.index): rev\(at: ($"refs/heads/($r.item.branch)" | to json), filter: ($r.item.filter | to json)\) { hash }"
  }
  let q = $"query { ($fields | str join ' ') }"
  let input = $"refs/heads/($rows.0.branch)"
  let r = josh $state -g $q ':/' $input --update FILTERED_HEAD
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
def filter-batch [state: path, rows: list] {
  let b = builder $state
  if ($rows | is-empty) { return 0 }
  if ($env.AUDIENCE_MIRROR_NO_BATCH? | is-not-empty) {
    for row in $rows { filter-layer $state $row }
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
    let tips = filter-query $state $chunk
    $procs += 1
    if $tips == null {
      print -e $"mirror: josh-filter -g failed for ($chunk | length) refs; filtering them one by one"
      for row in $chunk { filter-layer $state $row }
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

# Record file of the filter runs of one branch.
def filtered-file [state: path, branch: string] { $state | path join filtered $"(enc $branch).nuon" }

# Run josh-filter for each row (all of one branch) whose filtered history
# can change. The file `filtered/<branch>.nuon` records, per filtered ref,
# the filter and the branch commit of its last run. A row is skipped when
# its filter is the same and the new commits are no merges and touch no
# path of the filter: josh drops such commits, so the filtered tip stays
# the same. The record is written after the runs, so a kill leaves an
# older record and the next refresh runs more filters, never fewer. The
# rows that are not skipped go to one batch (`filter-batch`). A filtered
# ref of the old record that is no longer planned is deleted. Returns
# {runs: filtered rows, procs: josh-filter processes}.
def filter-rows [state: path, branch: string, rows: list] {
  let b = builder $state
  let file = filtered-file $state $branch
  mkdir ($file | path dirname)
  let old = if ($file | path exists) { open $file } else { [] }
  # AUDIENCE_MIRROR_NO_SKIP: run every filter (to compare outputs and times).
  let recs = if ($env.AUDIENCE_MIRROR_NO_SKIP? | is-empty) { $old } else { [] }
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
      filter-layer $state $check
      if (git-out -C $b rev-parse $check.src) != (git-out -C $b rev-parse $row.src) {
        error make {msg: $"skip check: ($row.id) ($row.branch): josh-filter gives another tip"}
      }
      ^git -C $b update-ref -d $check.src
    }
    if not $skip { $run = $run | append $row }
    $out = $out | append {src: $row.src, filter: $row.filter, from: $tip}
  }
  let procs = filter-batch $state $run
  let srcs = $rows | each { get src }
  for r in ($old | each { get src } | where $it not-in $srcs and $it in $have) {
    ^git -C $b update-ref -d $r
  }
  $out | to nuon | save --force $"($file).tmp"
  mv --force $"($file).tmp" $file
  {runs: ($run | length), procs: $procs}
}

# The layer refs of a mirror as {ref, oid}.
def mirror-refs [mirror: path] {
  ^git -C $mirror for-each-ref '--format=%(refname) %(objectname)' refs/heads/layer | lines | parse "{ref} {oid}"
}

# Refresh one mirrored branch: fetch it into the builder, filter it for
# each layer that an audience may read there, and push the filtered refs
# `layer/<id>/<branch>` to each mirror. A mirror ref of the branch that is
# no longer planned is deleted; if its layer left an allowlist, a gc
# removes its objects from that mirror. A branch that the upstream deleted
# (or that no pattern matches) leaves the mirrors, then the builder.
#
# Call it with the lock of the branch held (`refresh.<branch>`, see
# `request-refresh`). Rounds of different branches run at the same time:
# they share no builder ref and no record. Their josh-filter runs take the
# josh lock. Their pushes to one mirror and its gc take the lock of that
# mirror, because a gc with `--prune=now` must not run during a push to
# the same mirror. Push-backs run meanwhile. It is safe to run again after
# a kill at any point: every step sets refs to the values it computes from
# the upstream, and the builder ref of a deleted branch goes last.
#
# Two rules keep it safe next to push-backs. (1) It does not touch a ref
# with an inflight marker: that push's receive-pack sets the ref, and
# then asks for a refresh. (2) Each mirror push is a compare-and-swap
# against the mirror refs read before the fetch: a ref that a push set
# meanwhile is newer than this refresh, so it is left as is (that push
# asks for a refresh of its own). Two rounds of one branch never overlap,
# so no round leaves a ref to a round that read an older upstream.
#
# Returns {acl_changed}: on `main`, whether the layers of an audience on
# `main` changed. The other branches then need a round too, because a
# layer on another branch must also be readable on `main`.
def refresh-branch [state: path, branch: string] {
  let cfg = config $state
  let b = builder $state
  let t0 = date now
  let seen = $cfg.audiences | each {|a| {mirror: $a.mirror, refs: (mirror-refs $a.mirror)} }
  let known = known-branches $state $cfg | append $branch | uniq
  let main_ref = if $branch == main { "refs/heads/main" } else { $"refs/refresh/(enc $branch)/main" }
  let up = fetch-branch $state $cfg $branch $main_ref
  let t1 = date now
  let rows = if $up.exists { plan $state $cfg $branch $main_ref $up.main $known } else { [] }
  let t2 = date now
  let todo = $rows | uniq-by id
  let done = filter-rows $state $branch $todo
  delay-point $state refresh-before-push
  hold-point $state
  let t3 = date now
  let busy = inflight $state
  mut left = 0
  mut acl_changed = false
  for a in $cfg.audiences {
    let old = $seen | where mirror == $a.mirror | get 0?.refs | default []
    let mine = $rows | where audience == $a.name
    if $branch == main {
      let before = $old | each { get ref } | where {|r| (ref-branch $r $known) == main } | each {|r| ref-id $r main } | sort
      $acl_changed = $acl_changed or ($before != ($mine | each { get id } | sort))
    }
    $left += with-lock (mirror-lock $state $a.name) { push-mirror $state $a $branch $known $old $mine $busy $up.exists }
  }
  if not $up.exists and $left == 0 {
    for r in ([$"refs/heads/($branch)" $main_ref] | uniq) {
      if (^git -C $b rev-parse -q --verify $r | complete).exit_code == 0 { ^git -C $b update-ref -d $r }
    }
    rm -f (filtered-file $state $branch)
  }
  if ($env.AUDIENCE_MIRROR_TIMING? | is-not-empty) {
    let ms = {|a, b| ($b - $a) / 1ms | math round }
    print -e $"timing: fetch (do $ms $t0 $t1) ms, acl (do $ms $t1 $t2) ms, filter (do $ms $t2 $t3) ms \(($todo | length) refs, ($done.runs) filtered, ($done.procs) josh-filter calls\), push (do $ms $t3 (date now)) ms, branch ($branch)"
  }
  trace $state $"refresh:($branch)" $t0
  {acl_changed: $acl_changed}
}

# Push the planned rows `mine` of one branch to the mirror of audience `a`,
# and delete its refs of that branch that are no longer planned. Each ref
# has a lease on its value in `old`; refs in `busy` (inflight) are
# skipped. Call it with the lock of the mirror held. Returns the number of
# deletes skipped.
def push-mirror [state: path, a: record, branch: string, known: list, old: list, mine: list, busy: list, exists: bool] {
  let b = builder $state
  let lease = {|dst| $"--force-with-lease=($dst):($old | where ref == $dst | get 0?.oid | default '')" }
  let dsts = $mine | each { get dst }
  let gone = mirror-refs $a.mirror | each { get ref } | where {|r| $r not-in $dsts and (ref-branch $r $known) == $branch }
  let push = $mine | each {|r| {src: $r.src, dst: $r.dst} } | append ($gone | each {|g| {src: "", dst: $g} }) | where {|r| $"($a.mirror)\t($r.dst)" not-in $busy }
  if ($push | is-not-empty) {
    let args = ($push | each {|r| do $lease $r.dst }) ++ ($push | each {|r| $"($r.src):($r.dst)" })
    let p = with-env {LAYER_MIRROR_REFRESH: "1"} { ^git -C $b push --porcelain $a.mirror ...$args | complete }
    if $p.exit_code != 0 {
      # A rejected ref that a push changed since the read is a race that
      # this refresh loses on purpose; any other rejection is an error.
      let now = mirror-refs $a.mirror
      let failed = $p.stdout | lines | where ($it starts-with "!") | each {|l| $l | split row "\t" | get 1 | split row ":" | last }
      let real = $failed | where {|d| ($now | where ref == $d | get 0?.oid) == ($old | where ref == $d | get 0?.oid) }
      if ($failed | is-empty) or ($real | is-not-empty) {
        error make {msg: $"push to ($a.mirror) failed: ($p.stderr | str trim) ($real | str join ', ')"}
      }
      print -e $"mirror: refresh: ($failed | length) ref\(s\) of ($a.name) changed by a push meanwhile; left as is"
    }
  }
  # A ref of a deleted branch needs no gc: its objects were readable. A
  # gone ref of a branch that stays (a layer left the allowlist) does: its
  # objects must leave the store too.
  if $exists and ($gone | is-not-empty) {
    ^git -C $a.mirror reflog expire --expire=now --all
    ^git -C $a.mirror gc -q --prune=now
  }
  $gone | where {|g| $"($a.mirror)\t($g)" in $busy } | length
}

# One refresh round of a branch (`request-refresh`). If the layers on
# `main` changed, every other branch gets a round too, each under its own
# lock (taken after the lock of `main`: the lock order).
def refresh-round [state: path, branch: string] {
  let r = refresh-branch $state $branch
  if $r.acl_changed {
    print -e "mirror: refresh: the layers on main changed; refreshing the other branches"
    for br in (known-branches $state (config $state) | where $it != main) {
      with-lock (refresh-lock $state $br) { refresh-branch $state $br } | ignore
    }
  }
}

# A round for each known branch, each under its own lock, then the delete
# of mirror refs that belong to no known branch (left by an older state).
# Call it with the lock `refresh` held.
def refresh-all [state: path] {
  let cfg = config $state
  # The mirror refs are read before the branch list: a ref of a new branch
  # that a round sets meanwhile belongs to a branch that the list has.
  let seen = $cfg.audiences | each {|a| {a: $a, refs: (mirror-refs $a.mirror)} }
  let known = known-branches $state $cfg
  for br in $known {
    with-lock (refresh-lock $state $br) { refresh-branch $state $br } | ignore
  }
  let busy = inflight $state
  for s in $seen {
    let orphans = $s.refs | where {|r| (ref-branch $r.ref $known) == null and $"($s.a.mirror)\t($r.ref)" not-in $busy }
    if ($orphans | is-empty) { continue }
    let args = ($orphans | each {|r| $"--force-with-lease=($r.ref):($r.oid)" }) ++ ($orphans | each {|r| $":($r.ref)" })
    let p = with-lock (mirror-lock $state $s.a.name) {
      with-env {LAYER_MIRROR_REFRESH: "1"} { ^git -C (builder $state) push --porcelain $s.a.mirror ...$args | complete }
    }
    if $p.exit_code != 0 { print -e $"mirror: refresh: delete of refs of no branch in ($s.a.name): ($p.stderr | str trim)" }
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
  for h in [[name, cmd]; [pre-receive $"pre-receive '($state)' '($audience)'"] [post-receive $"mirror-post-receive '($state)'"]] {
    $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($script)' ($h.cmd)\n" | save --force ($out | path join hooks $h.name)
    chmod +x ($out | path join hooks $h.name)
  }
  let entry = {name: $audience, readers: $readers, mirror: $out}
  with-lock (refresh-lock $state) {
    let cfg = config $state
    let cfg = if $branches == null { $cfg } else { $cfg | upsert branches ($branches | split row "," | str trim | compact --empty) }
    let file = $state | path join config.nuon
    $cfg | update audiences ($cfg.audiences | where name != $audience | append $entry) | to nuon | save --force $"($file).tmp"
    mv --force $"($file).tmp" $file
  }
  request-refresh $state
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
  request-refresh ($state | path expand)
}

# Run `body` with each lock of `locks` held, taken in list order.
def with-locks [locks: list, body: closure] {
  if ($locks | is-empty) { return (do $body) }
  with-lock ($locks | first) { with-locks ($locks | skip 1) $body }
}

# Pack the loose objects of each mirror and of the builder. A mirror loses
# its unreachable objects at once (`--prune=now`): a mirror must hold no
# object that its refs do not reach. Runs under all locks (lock order:
# `refresh`, `refresh.<branch>` with `main` first, `branch.<branch>`,
# `mirror.<audience>`), so no refresh or push-back writes meanwhile. The
# mirror locks also hold off the round of a branch that is new since the
# list. Returns the object counts before and after.
def "main gc" [
  --state: path # State directory
] {
  let state = $state | path expand
  let count = {|dir| ^git -C $dir count-objects -v | lines | parse "{k}: {v}" | transpose -rd | select count in-pack }
  with-lock (refresh-lock $state) {
    let cfg = config $state
    let bs = known-branches $state $cfg
    let all = ($bs | each {|br| refresh-lock $state $br }) ++ ($bs | sort | each {|br| branch-lock $state $br }) ++ ($cfg.audiences | each { get name } | sort | each {|n| mirror-lock $state $n })
    with-locks $all {
      # Copy refs of push-backs (`push-back`): a killed one leaves its ref.
      # A live one keeps its objects anyway: the builder prunes only
      # objects older than two weeks.
      let b = builder $state
      let stale = ^git -C $b for-each-ref '--format=delete %(refname)' refs/pushback-in | str trim
      if ($stale | is-not-empty) { $"($stale)\n" | ^git -C $b update-ref --stdin }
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
}

# Upstream post-receive hook: after a direct push, refresh each pushed
# branch that the mirrors carry (a deleted branch leaves them). A
# push-back asks for its refresh in the mirror's post-receive.
def "main post-receive" [state: path] {
  let input = $in
  if ($env.LAYER_MIRROR_PUSHBACK? | is-not-empty) { return }
  hide-env --ignore-errors ...$QUARANTINE
  let res = branch-patterns (config $state) | each {|p| pattern-regex $p }
  let refs = $input | lines | where ($it | is-not-empty) | each { split row " " | get 2 }
  for br in ($refs | where ($it | str starts-with "refs/heads/") | each { str replace "refs/heads/" "" } | uniq) {
    if ($res | any {|x| $br =~ $x }) { request-refresh $state $br }
  }
}

# Mirror post-receive hook: receive-pack has set the pushed refs. Drop
# their inflight markers and refresh the upstream branch of each (the
# branch from the marker; without one, the branch that ends the ref; else
# all branches). The client waits for it, so all mirrors have the commit
# when its push returns (R1).
def "main mirror-post-receive" [state: path] {
  let input = $in
  if ($env.LAYER_MIRROR_REFRESH? | is-not-empty) { return }
  let mirror = $env.PWD
  hide-env --ignore-errors ...$QUARANTINE
  let refs = $input | lines | where ($it | is-not-empty) | each { split row " " | get 2 }
  let marked = $refs | each {|r| {ref: $r, branch: (inflight-branch $state $mirror $r)} }
  for r in $refs { inflight-remove $state $mirror $r }
  let known = if ($marked | any {|m| $m.branch == null }) { upstream-branches (config $state) } else { [] }
  let bs = $marked | each {|m| if $m.branch != null { $m.branch } else { ref-branch $m.ref $known | default "" } }
  if ($bs | any {|br| $br == "" }) {
    request-refresh $state
  } else {
    for br in ($bs | uniq) { request-refresh $state $br }
  }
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
  let cmds = $input | lines | where ($it | is-not-empty) | each { split row " " }
  mut errors = []
  mut refresh = []
  for p in $cmds {
    let r = push-back $state $audience $mirror $user $quarantine $p.0 $p.1 $p.2
    $errors = $errors ++ $r.errors
    if $r.refresh { $refresh = $refresh | append $r.branch }
  }
  for e in $errors { print -e $"mirror: ($e)" }
  if ($errors | is-not-empty) {
    # Git sets no ref and runs no post-receive. A ref of this push that
    # reached the upstream comes from the refresh of its branch.
    for p in $cmds { inflight-remove $state $mirror $p.2 }
    for br in ($refresh | uniq) { request-refresh $state $br }
    exit 1
  }
}

# With AUDIENCE_MIRROR_TIMING: print `timing: <label>: <stage> <ms> ms,
# ...`, one entry per stage of `ts` ({stage, t} at the start of each
# stage; the last entry ends the previous stage).
def timing-line [label: string, ts: list] {
  if ($env.AUDIENCE_MIRROR_TIMING? | is-empty) { return }
  let parts = $ts | window 2 | each {|p| $"($p.0.stage) ((($p.1.t - $p.0.t) / 1ms) | math round) ms" }
  print -e $"timing: ($label): ($parts | str join ', ')"
}

def is-ancestor [b: path, a: string, c: string] {
  (^git -C $b merge-base --is-ancestor $a $c | complete).exit_code == 0
}

# Upstream branches that the mirrors carry.
def upstream-branches [cfg: record] {
  let res = branch-patterns $cfg | each {|p| pattern-regex $p }
  ^git ls-remote --heads $cfg.upstream | lines | parse "{oid}\t{ref}" | get ref | str replace "refs/heads/" "" | where {|br| $res | any {|x| $br =~ $x } }
}

# Map one pushed filtered commit back onto its upstream branch and push it
# there with the pusher's identity. Returns {errors, refresh, branch}: the
# refusal messages (none: accepted), whether the mirrors need a refresh
# of the upstream branch `branch` now. Messages name no hidden path.
#
# Push-backs to different upstream branches run at the same time: each
# holds the lock of its branch only, and works on private builder refs
# (`refs/pushback/<branch>/`). The refresh runs later, outside the lock
# (`mirror-post-receive`).
def push-back [state: path, audience: string, mirror: path, user: string, quarantine: record, old: string, new: string, ref: string] {
  if $new == $ZERO {
    return {errors: [$"($ref): delete refused: a mirror ref cannot delete an upstream branch, which holds other layers too"], refresh: false}
  }
  let cfg = config $state
  let a = $cfg.audiences | where name == $audience | first
  let prefix = "refs/heads/layer/"
  # The branch is the end of the ref: `layer/<layer id>/<branch>`. Both may
  # hold `/`, so each upstream branch that ends the ref is a candidate.
  let cands = if ($ref | str starts-with $prefix) {
    let rest = $ref | str substring ($prefix | str length)..
    upstream-branches $cfg | where {|br| $rest | str ends-with $"/($br)" } | each {|br| {branch: $br, id: ($rest | str substring 0..(-2 - ($br | str length)))} }
  } else { [] }
  if ($cands | is-empty) { return (not-a-layer-ref $ref) }
  # The pushed objects are in the quarantine of this push. The copy only
  # adds objects to the builder, so it runs before the lock. Its ref is
  # private to this push (pushes of one branch copy at the same time) and
  # keeps the objects from a gc until the push-back ends; nothing reads
  # it. No auto gc: it cannot write refs inside the quarantine environment.
  let b = builder $state
  let tc = date now
  let keep = $"refs/pushback-in/($nu.pid)-(random int 0..1000000000)"
  with-env $quarantine { ^git push -q "--receive-pack=git -c receive.autogc=false receive-pack" $b $"($new):($keep)" }
  mut res: any = null
  for c in $cands {
    let tw = date now
    let r = with-lock (branch-lock $state $c.branch) {
      let t0 = date now
      let r = push-back-branch $state $cfg $a $mirror $user $old $new $ref $c.branch $c.id [{stage: copy, t: $tc} {stage: wait, t: $tw}]
      trace $state $c.branch $t0
      $r
    }
    if $r != null { $res = $r | insert branch $c.branch; break }
  }
  ^git -C $b update-ref -d $keep
  $res | default (not-a-layer-ref $ref)
}

def not-a-layer-ref [ref: string] {
  {errors: [$"($ref): not a layer ref of this mirror \(the upstream must have the branch, and the audience must read the layer\)"], refresh: false}
}

# The push-back of one ref to one upstream branch, with the lock of that
# branch held. Null if the audience may not read layer `id` there.
#
# Idempotent, keyed by the pushed commit: if a killed push-back already
# moved the upstream, the filtered tip is the pushed commit (or an
# ancestor of a new push), and the push-back only refreshes the mirrors.
def push-back-branch [state: path, cfg: record, a: record, mirror: path, user: string, old: string, new: string, ref: string, branch: string, id: string, ts: list] {
  let b = builder $state
  mut ts = $ts | append {stage: fetch, t: (date now)}
  let w = $"refs/pushback/(enc $branch)"
  let base = $"($w)/base"
  let main_ref = if $branch == main { $base } else { $"($w)/main" }
  let specs = [$"+refs/heads/($branch):($base)"] ++ (if $branch == main { [] } else { [$"+refs/heads/main:($main_ref)"] })
  let f = ^git -C $b fetch -q --no-write-fetch-head --no-auto-gc $cfg.upstream ...$specs | complete
  if $f.exit_code != 0 { return null }
  $ts = $ts | append {stage: acl, t: (date now)}
  # As in `plan`: a layer on another branch must also be readable on main.
  # The two ACLs are independent reads, so they run at the same time.
  let acls = if $branch == main { [(acl $state $a.readers $main_ref)] } else { [$main_ref $base] | par-each --keep-order {|r| acl $state $a.readers $r } }
  let on_main = $acls.0
  let layers = if $branch == main { $on_main } else { $acls.1 | where id in ($on_main | get id) }
  let layer = $layers | where id == $id
  if ($layer | is-empty) { return null }
  let row = {id: $id, filter: $layer.0.filter, branch: $branch, input: $base, src: $"($w)/filtered"}
  $ts = $ts | append {stage: filter, t: (date now)}
  ^git -C $b update-ref -d $row.src
  filter-layer $state $row
  let tip = git-out -C $b rev-parse $row.src
  if $tip == $new {
    print -e $"mirror: ($ref): the upstream already has this commit \(an earlier push-back stopped before the end\)"
    inflight-add $state $mirror $ref $branch
    return {errors: [], refresh: false}
  }
  $ts = $ts | append {stage: check, t: (date now)}
  if not (is-ancestor $b $tip $new) {
    let why = if $tip == $old {
      "not a fast-forward"
    } else if (is-ancestor $b $new $tip) {
      "the upstream already has these commits; fetch"
    } else {
      "the mirror was behind the upstream; fetch, rebase and push again"
    }
    return {errors: [$"($ref): ($why)"], refresh: ($tip != $old)}
  }
  ^git -C $b update-ref $row.src $new
  $ts = $ts | append {stage: reverse, t: (date now)}
  let r = josh $state --reverse --check-roundtrip $row.filter $row.input --update $row.src
  # josh-filter prints "Roundtrip failed" and exits 0 when the reverse
  # does not map back to the pushed commit: a change outside the filter.
  if $r.exit_code != 0 or ($r.stdout | str trim) !~ '^[0-9a-f]{40}$' {
    let why = if ($r.stdout =~ "Roundtrip failed") {
      $"the push changes paths outside the filter of layer ($row.id)"
    } else {
      $"josh-filter --reverse failed: ($r.stderr | lines | first 1 | str join)"
    }
    return {errors: [$"($ref): ($why)"], refresh: false}
  }
  let users = open ($state | path join users.tsv)
  let owners = $users | where user == $user | get owners.0? | default ""
  let env_id = {LAYER_READERS: $a.readers, LAYER_OWNERS: $owners, LAYER_MIRROR_PUSHBACK: "1"}
  # From here a refresh can see the new upstream tip: it must leave the
  # mirror ref to this push's receive-pack.
  inflight-add $state $mirror $ref $branch
  $ts = $ts | append {stage: upstream, t: (date now)}
  let p = with-env $env_id { ^git -C $b push $cfg.upstream $"($base):refs/heads/($branch)" | complete }
  $p.stderr | lines | where ($it | str starts-with "remote:") | each { print -e ($in | str replace "remote: " "upstream: ") } | ignore
  if $p.exit_code != 0 {
    inflight-remove $state $mirror $ref
    return {errors: [$"($ref): the upstream refused the push"], refresh: false}
  }
  timing-line $"push-back ($branch)" ($ts | append {stage: end, t: (date now)})
  pause-point $state after-upstream-push
  {errors: [], refresh: false}
}

def main [] {
  print "usage: nu scripts/audience-mirror.nu build|refresh|gc --help"
}
