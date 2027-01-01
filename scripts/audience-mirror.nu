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
# Review refs (docs/secret-layers.md §10, option a2), in one mirror only:
#   refs/review/layer/<layer id>/<branch>/<topic>   a topic; its creator
#     (REMOTE_USER) alone moves or deletes it. No push-back, no refresh.
#   refs/review-approvals/layer/<layer id>/<branch>/<topic>/<user>  an
#     approval by an owner of a layer that the topic changes, valid at the
#     commit it names.
#   `git push -o review=merge origin :<topic>` merges the topic: approval
#     check per changed layer, push-back with trusted CI (`layer hook ci`),
#     refresh, delete.
#   Each topic push starts audience CI on the topic tip in the background.
#
# Forge mode (option a1, docs/review-forge.md): a forge (Forgejo) serves
# one audience mirror with pull requests. Its hooks (`forge hook`, forge
# OS user, no state access) send each push and merge through a spool to
# the mirror service (`forge serve` / `forge handle`, owns the state). A
# merge runs the same policy as `review=merge` (`merge-policy`). The
# service writes the forge repo only through the forge (git over HTTP as
# the forge bot); it never opens a forge-owned path.
#
# State directory (trusted, never served), one per upstream:
#   builder.git   copy of the mirrored upstream branches, the josh cache,
#                 and `refs/filtered/<layer id>/heads/<branch>`
#   config.nuon   {upstream, branches, audiences: [{name, readers, mirror,
#                 review?}]}; `review` is the review policy of that mirror
#                 (`review-policy`, `review config`)
#   users.tsv     columns `user owners`: the owner names (E10) of each
#                 mirror user, as the host would map them; optional
#                 `forge_id`: the forge user ID (forge mode)
#   home/, gitconfig, tmp/  HOME, global git config and TMPDIR of the
#                 clean env (`clean-env`) of the upstream push, the forge
#                 handler and every git call to a forge
#   forge/        `<audience>.token`: the forge bot's token of a forge
#                 audience (`build --forge-token`)
#   filtered/     one record per mirrored branch of its last filter runs
#                 (`filter-rows`)
#   refreshed/    one record per mirrored branch: per audience, the
#                 upstream commit of the last full push to its mirror, its
#                 time and the layer set of `main` it applied
#                 (`refreshed-save`, read by `health` and `refresh-round`)
#   locks/        symlink locks, each a chain `<name>@<n>` (`lock-try`); a
#                 target records the holder or `free` (`with-lock`):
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
#   review/       `<audience>/<topic ref>`: symlink to the topic creator,
#                 its mtime the last push to the topic or an approval
#                 (`review gc`); `ci.tsv` (CI runs: trusted at merge, audience
#                 on topic pushes), `forge.tsv` (forge merges), `ci-run.log`
#                 (output of background runs) and `ci-notify.tsv` (errors in
#                 hidden layers and the full text of redacted errors, spec §8
#                 rules 10 and 12; never served: it names hidden layers)
#
# Tools on PATH: git, josh-filter (mise), layer (`mise run release`).

const MARK = ".audience-mirror"
# Git sets these in a pre-receive hook. They point at the quarantine of
# the push in progress, and must not reach Git calls on other repos.
const QUARANTINE = [GIT_DIR GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_QUARANTINE_PATH]
const ZERO = "0000000000000000000000000000000000000000"
const BRANCHES = [main "release/*"]
# A lock whose symlink mtime is older than this (seconds) is stale. Its
# holder refreshes the mtime while it runs (`lock-keep`), so only a dead
# or frozen holder goes stale. Env AUDIENCE_MIRROR_LOCK_TIMEOUT.
const LOCK_TIMEOUT = 600
# An inflight marker older than this (seconds) is ignored: its push died
# between the hook and the ref update. Env AUDIENCE_MIRROR_INFLIGHT_TIMEOUT.
const INFLIGHT_TIMEOUT = 120
const REVIEW = "refs/review/"
const APPROVALS = "refs/review-approvals/"
const MERGE_OPTION = "review=merge"

# Path guard of the forge side (`forge hook`): it runs as the forge user,
# which must never open the state (builder.git holds the whole monorepo).
# Every accessor of a state path calls this.
def guard-state [] {
  if ($env.AUDIENCE_MIRROR_SIDE? | default "") == forge {
    error make {msg: "forge side: refused to open a path of the mirror state"}
  }
}

def builder [state: path] { guard-state; $state | path join builder.git }

def config [state: path] { guard-state; open ($state | path join config.nuon) }

# The environment of a git call that must not inherit any setting: the
# upstream push (its receive-pack must run the upstream hook) and the forge
# handler. HOME and the global config are files of the state; no system
# config. `vars`: added variables.
def clean-env [state: path, vars: record] {
  guard-state
  let home = $state | path join home
  mkdir $home
  let gc = $state | path join gitconfig
  if not ($gc | path exists) { touch $gc }
  let tmp = $state | path join tmp
  mkdir $tmp
  let keep = $env | columns | where ($it starts-with AUDIENCE_MIRROR_) | each {|k| {k: $k, v: ($env | get $k | into string)} }
  let path = if ($env.PATH | describe) =~ "^list" { $env.PATH | str join (char esep) } else { $env.PATH }
  let base = {PATH: $path, HOME: $home, TMPDIR: $tmp, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: $gc}
  $keep | reduce --fold $base {|it, acc| $acc | upsert $it.k $it.v } | merge $vars | transpose k v | each {|r| $"($r.k)=($r.v)" }
}

# Git in a mirror of the service (never a forge audience: the service
# never opens a forge repo, see `forge-git`). No hook runs (`-c` beats the
# repo config) and a mirror with alternates is refused (receive-pack would
# run `core.alternateRefsCommand`, and gc could pack foreign objects):
# defence in depth if a host gives the mirror to another user.
def --wrapped git-mirror [mirror: path, ...args] {
  mirror-safe $mirror
  ^git -C $mirror -c core.hooksPath=/dev/null ...$args
}

def mirror-safe [mirror: path] {
  if ($mirror | path join objects info alternates | path exists) {
    error make {msg: $"($mirror): the mirror has objects/info/alternates; refused"}
  }
}

# `--receive-pack` of a push from the builder into a mirror: a local
# transport drops the `-c` options of the client, so they go here.
const MIRROR_RECEIVE_PACK = "--receive-pack=git -c core.hooksPath=/dev/null receive-pack"

# A forge audience (`build --forge`): its `mirror` is the URL of the forge
# repo. The service reads and writes it only through the forge's own
# transport (git over HTTP as the forge bot), so the forge writes its own
# repo and runs its own hooks. No service git opens a forge-owned path or
# reads its config.
def is-forge [a: record] { $a.forge? | default false }

def forge-token-file [state: path, audience: string] { guard-state; $state | path join forge $"(enc $audience).token" }

# Git with the forge bot's token, as `complete` returns it: the clean env
# (no inherited setting) and the token as an HTTP header from the env
# (never in argv, where `ps` shows it). No prompt.
def --wrapped forge-git [state: path, a: record, ...args] {
  let tok = open --raw (forge-token-file $state $a.name) | str trim
  let cfg = [[k v]; [http.extraHeader $"Authorization: token ($tok)"] [http.followRedirects "false"] [credential.helper ""]]
  let vars = $cfg | enumerate | reduce --fold {LC_ALL: C, GIT_TERMINAL_PROMPT: "0", GIT_CONFIG_COUNT: ($cfg | length | into string)} {|e, acc|
    $acc | insert $"GIT_CONFIG_KEY_($e.index)" $e.item.k | insert $"GIT_CONFIG_VALUE_($e.index)" $e.item.v
  }
  ^env -i ...(clean-env $state $vars) git ...$args | complete
}

# Push from the builder to the mirror of audience `a` (`args`: leases and
# refspecs), as `complete` returns it. No push-back runs: a mirror hook
# skips LAYER_MIRROR_REFRESH, the forge hook skips the bot.
def mirror-push [state: path, a: record, args: list] {
  let b = builder $state
  if (is-forge $a) {
    forge-git $state $a -C $b push --porcelain $a.mirror ...$args
  } else {
    with-env {LAYER_MIRROR_REFRESH: "1"} { ^git -C $b push --porcelain $MIRROR_RECEIVE_PACK $a.mirror ...$args | complete }
  }
}

# Write config.nuon in one step. Call it with the lock `refresh` held.
def save-config [state: path, cfg: record] {
  let file = $state | path join config.nuon
  $cfg | to nuon | save --force $"($file).tmp"
  mv --force $"($file).tmp" $file
}

def branch-patterns [cfg: record] { $cfg.branches? | default $BRANCHES }

def --wrapped git-out [...args: string] { ^git ...$args | str trim }

def now-s [] { date now | format date "%s" | into int }

def lock-timeout [] { $env.AUDIENCE_MIRROR_LOCK_TIMEOUT? | default $LOCK_TIMEOUT | into int }

def hostname [] { sys host | get hostname }

# Whether process `pid` of this host runs: `kill -0` sends no signal.
# Only "No such process" means gone; a pid of another user counts as
# alive. No `ps`: a sandboxed process may not start the setuid /bin/ps.
# Nushell's `kill` hides the error text, so the external one runs.
def proc-alive [pid: int] {
  if $pid <= 0 { return false }
  let r = with-env {LC_ALL: C} { ^kill -0 $pid | complete }
  $r.exit_code == 0 or not ($r.stderr =~ "No such process")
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

# Seconds since the holder last refreshed `lock` (the mtime of the
# symlink itself), or null if the lock is gone.
def lock-age [lock: path] {
  try { (now-s) - (ls -a $lock | get 0.modified | format date "%s" | into int) } catch { null }
}

# Why the holder of a lock is stale, or null if it may still run.
def stale-reason [lock: path, holder: string] {
  let h = parse-holder $holder
  let age = lock-age $lock
  if $age == null { return null }
  if $age > (lock-timeout) { return $"not refreshed for ($age) s \(timeout (lock-timeout) s\)" }
  if ($h.host? | default "") != (hostname) { return null }
  let pid = $h.pid? | default "0" | into int
  if not (proc-alive $pid) { return $"holder pid ($pid) does not run" }
  null
}

# A lock `<dir>/<name>` is a chain of symlinks `<name>@<n>` (D23). The
# entry with the highest n is the state of the lock: its target is the
# holder record, or `free`. Each change of state (take, take over,
# release) creates entry n+1 with `ln -s`, which fails if the entry
# exists: of two processes that act on the same state, exactly one wins.
# No step removes the newest entry, so no step checks a lock and then
# removes it by name. Old entries (n-2 and lower) are removed.

# The entries of the chain of `lock`, as {n, path}.
def lock-chain [lock: path] {
  let dir = $lock | path dirname
  let pre = $"($lock | path basename)@"
  let names = try { ls -a $dir | get name | each { path basename } } catch { [] }
  $names | where {|b| ($b starts-with $pre) and (($b | str substring ($pre | str length)..) =~ '^[0-9]+$') } | each {|b|
    {n: ($b | str substring ($pre | str length).. | into int), path: ($dir | path join $b)}
  }
}

def lock-at [lock: path, n: int] { $"($lock)@($n)" }

# The state of `lock`: {n, path, holder}. n is 0 and the holder `free` if
# the chain is empty; the holder is null if the entry went meanwhile (an
# old entry that a newer step removed: look again).
def lock-state [lock: path] {
  let top = lock-chain $lock | sort-by n | last
  if $top == null { return {n: 0, path: null, holder: free} }
  {n: $top.n, path: $top.path, holder: (read-lock $top.path)}
}

# Whether entry `n` of `lock` is still the newest: it exists, and no
# newer entry does.
def lock-held [lock: path, n: int] {
  let c = lock-chain $lock
  ($c | where n == $n | is-not-empty) and ($c | where n > $n | is-empty)
}

# Create entry `n` of `lock` with target `rec`. Returns whether this call
# created it. Then remove the entries n-2 and lower: no process holds
# them, and a process that reads one that goes sees null and looks again.
def lock-step [lock: path, n: int, rec: string] {
  if (^ln -sn $rec (lock-at $lock $n) | complete).exit_code != 0 { return false }
  for e in (lock-chain $lock | where n <= ($n - 2)) { rm -f $e.path }
  true
}

def locks [state: path] { guard-state; $state | path join locks }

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

# Holder record of this process without `since`: `pid=..;host=..`. A
# reused pid looks alive, but the dead holder no longer refreshes its
# lock, so the lock waits for the timeout: a delay, never two holders.
def holder-prefix [] { $"pid=($nu.pid);host=(hostname)" }

# One try to take `lock`. A free lock: create the next entry. A held one:
# every 10th try (`tries`), if its holder is stale, create the next entry
# over it (a take-over). Then look again: an entry that is not the newest
# (a slow process made an old one again after it was removed) is no hold,
# and goes. Returns the entry number that this process holds, or null.
def lock-try [lock: path, prefix: string, tries: int] {
  let s = lock-state $lock
  if $s.holder == null { return null }
  let n = $s.n + 1
  let me = $"($prefix);since=(now-s)"
  let why = if $s.holder == free { null } else {
    if $tries mod 10 != 0 { return null }
    let why = stale-reason $s.path $s.holder
    if $why == null { return null }
    wait-point ($lock | path dirname | path dirname) lock-judged
    $why
  }
  if not (lock-step $lock $n $me) { return null }
  if not (lock-held $lock $n) { rm -f (lock-at $lock $n); return null }
  if $why != null { print -e $"mirror: lock: taking over a stale lock \(($why)\): ($s.holder)" }
  $n
}

# Keep `lock` fresh while this process holds it: a thread touches its own
# entry (never a file named by its target) every quarter of the timeout,
# at least each second, so a holder that runs longer than the timeout
# keeps its lock. It stops when the entry is no longer the newest, and
# dies with the process. Returns its job ID for `lock-release`.
def lock-keep [lock: path, me: int] {
  let every = [1 ((lock-timeout) // 4)] | math max | into duration --unit sec
  job spawn {
    loop {
      sleep $every
      if not (lock-held $lock $me) { break }
      try { touch --no-deref (lock-at $lock $me) }
    }
  }
}

# Stop the thread of `lock-keep`, then release: create the next entry,
# `free`. It exists already if another process took the lock over.
# `job kill` can fail for a job that ends meanwhile.
def lock-release [lock: path, me: int, keeper: int] {
  try { job kill $keeper }
  if not (lock-step $lock ($me + 1) free) {
    print -e $"mirror: lock: another process took over the lock ($lock | path basename) of pid ($nu.pid)"
  }
}

# Run `body` with `lock` held. The newest entry of the lock records the
# holder: `pid=..;host=..;since=..`; `lock-keep` refreshes its mtime.
# A waiter takes over a lock whose holder does not run on this host, or
# that nobody refreshed for the timeout. The body must be safe to run
# again after a kill at any point (`refresh` and `push-back` are).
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
  let k = lock-keep $lock $me
  let r = try { do $body } catch {|e|
    lock-release $lock $me $k
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  lock-release $lock $me $k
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
# busy server lets others in). A request that arrives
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
    let k = lock-keep $lock $me
    try {
      let reqs = ls $dir | get name
      if ($reqs | is-not-empty) {
        if $branch == null { refresh-all $state } else { refresh-round $state $branch }
        rm -f ...$reqs
      }
    } catch {|e|
      lock-release $lock $me $k
      print -e $e.rendered
      error make {msg: $e.msg}
    }
    lock-release $lock $me $k
  }
}

def inflight-file [state: path, mirror: path, ref: string] {
  guard-state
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

# Test hook for the e2e: if the file `test-fail-round` names this branch,
# its refresh round fails after the fetch (as a failed ACL or plan step).
def fail-point [state: path, branch: string] {
  let f = $state | path join test-fail-round
  if ($f | path exists) and ((open --raw $f | str trim) == $branch) {
    error make {msg: $"test-fail-round: the round of ($branch) fails"}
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
    # Write, then rename: the e2e must not read a half-written PID.
    let f = $state | path join test-paused.pid
    $"($nu.pid)" | save --force $"($f).tmp"
    mv -f $"($f).tmp" $f
    sleep 10min
  }
}

# Test hook for the e2e: while the file `test-wait.<point>` exists, each
# process that reaches the point creates `test-waiting.<point>.<pid>` and
# waits until the file `test-go.<point>` exists (at most 2 min), then
# creates `test-passed.<point>.<pid>`.
def wait-point [state: path, point: string] {
  if not ($state | path join $"test-wait.($point)" | path exists) { return }
  touch ($state | path join $"test-waiting.($point).($nu.pid)")
  let go = $state | path join $"test-go.($point)"
  for _ in 1..1200 {
    if ($go | path exists) { break }
    sleep 100ms
  }
  touch ($state | path join $"test-passed.($point).($nu.pid)")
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
# layer ID that ends like a branch name) stops the refresh. Returns {rows,
# acl}: `acl` maps each audience to `acl-digest` of its layer IDs on `main`.
def plan [state: path, cfg: record, branch: string, main_ref: string, has_main: bool, known: list] {
  let per = $cfg.audiences | each {|a|
    let on_main = if $has_main { acl $state $a.readers $main_ref } else { [] }
    let main_ids = $on_main | each { get id }
    let layers = if $branch == main { $on_main } else { acl $state $a.readers $"refs/heads/($branch)" | where id in $main_ids }
    let rows = $layers | each {|l|
      {audience: $a.name, mirror: $a.mirror, id: $l.id, filter: $l.filter, branch: $branch,
       src: $"refs/filtered/($l.id)/heads/($branch)", dst: $"refs/heads/layer/($l.id)/($branch)"}
    }
    {audience: $a.name, rows: $rows, acl: (acl-digest $main_ids)}
  }
  let rows = $per | each { get rows } | flatten
  let dup = $rows | where {|r| (ref-branch $r.dst $known) != $branch } | each {|r| $"($r.audience):($r.dst)" } | uniq
  if ($dup | is-not-empty) {
    error make {msg: $"two layer/branch pairs give the same mirror ref: ($dup | str join ', ')"}
  }
  {rows: $rows, acl: ($per | each {|p| {$p.audience: $p.acl} } | reduce --fold {} {|it, acc| $acc | merge $it })}
}

# Digest of the layer IDs open on `main` for an audience: the ACL state
# that gates every branch (`refreshed-save`, `health`).
def acl-digest [ids: list] { ["acl-v1"] ++ ($ids | sort | uniq) | str join "\n" | hash sha256 }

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

def refreshed-file [state: path, branch: string] { $state | path join refreshed $"(enc $branch).nuon" }

# Record that the mirror of `audience` reflects upstream commit `upstream`
# of `branch` now (`health`). `refreshed/<branch>.nuon` maps each audience
# to {upstream, at, acl, main, acl_at}: `acl` is the `acl-digest` of the
# layers on `main` that the round applied, `main` the `main` commit it
# read, `acl_at` the time `acl` last changed. Only the round of the
# branch writes it (lock `refresh.<branch>`), after the push to that
# mirror; the write is atomic.
def refreshed-save [state: path, branch: string, audience: string, upstream: string, acl: string, main: any] {
  let f = refreshed-file $state $branch
  mkdir ($f | path dirname)
  let old = try { open $f } catch { {} }
  let prev = $old | get -o $audience
  let now = now-s
  let acl_at = if ($prev | get -o acl) == $acl { $prev | get -o acl_at | default $now } else { $now }
  let tmp = $"($f).($nu.pid).tmp"
  $old | upsert $audience {upstream: $upstream, at: $now, acl: $acl, main: $main, acl_at: $acl_at} | to nuon | save --force $tmp
  mv --force $tmp $f
}

# The layer refs of the mirror of audience `a` as {ref, oid}. A forge
# mirror is read through the forge (`ls-remote`); its answer is forge
# data, so a malformed name or ID fails the call.
def mirror-refs [state: path, a: record] {
  if not (is-forge $a) {
    return (git-mirror $a.mirror for-each-ref '--format=%(refname) %(objectname)' refs/heads/layer | lines | parse "{ref} {oid}")
  }
  let r = forge-git $state $a ls-remote --heads $a.mirror
  if $r.exit_code != 0 { error make {msg: $"forge ($a.name): ls-remote failed: ($r.stderr | str trim)"} }
  let refs = $r.stdout | lines | where ($it | is-not-empty) | parse "{oid}\t{ref}" | where ($it.ref | str starts-with "refs/heads/layer/") | select ref oid
  if not ($refs | all {|x| $x.oid =~ '^[0-9a-f]{40}$' and $x.ref =~ '^refs/heads/layer/[A-Za-z0-9._/-]+$' and not ($x.ref | str contains "..") }) {
    error make {msg: $"forge ($a.name): ls-remote returned a malformed ref"}
  }
  $refs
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
  let seen = $cfg.audiences | each {|a| {mirror: $a.mirror, refs: (mirror-refs $state $a)} }
  let known = known-branches $state $cfg | append $branch | uniq
  let main_ref = if $branch == main { "refs/heads/main" } else { $"refs/refresh/(enc $branch)/main" }
  let up = fetch-branch $state $cfg $branch $main_ref
  fail-point $state $branch
  let reflects = if $up.exists { git-out -C $b rev-parse $"refs/heads/($branch)" } else { null }
  let t1 = date now
  let planned = if $up.exists { plan $state $cfg $branch $main_ref $up.main $known } else { {rows: [], acl: {}} }
  let rows = $planned.rows
  let main_at = if $up.main { git-out -C $b rev-parse $main_ref } else { null }
  let t2 = date now
  let todo = $rows | uniq-by id
  let done = filter-rows $state $branch $todo
  delay-point $state refresh-before-push
  hold-point $state
  wait-point $state refresh-held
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
    let r = with-lock (mirror-lock $state $a.name) { push-mirror $state $a $branch $known $old $mine $busy $up.exists }
    $left += $r.left
    if $up.exists and not $r.partial { refreshed-save $state $branch $a.name $reflects ($planned.acl | get $a.name) $main_at }
  }
  if not $up.exists and $left == 0 {
    for r in ([$"refs/heads/($branch)" $main_ref] | uniq) {
      if (^git -C $b rev-parse -q --verify $r | complete).exit_code == 0 { ^git -C $b update-ref -d $r }
    }
    rm -f (filtered-file $state $branch) (refreshed-file $state $branch)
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
# skipped. Call it with the lock of the mirror held. Returns {left: the
# number of deletes skipped, partial: whether a ref was skipped or lost
# its lease (the mirror may lack a planned ref)}.
def push-mirror [state: path, a: record, branch: string, known: list, old: list, mine: list, busy: list, exists: bool] {
  let lease = {|dst| $"--force-with-lease=($dst):($old | where ref == $dst | get 0?.oid | default '')" }
  let dsts = $mine | each { get dst }
  let gone = mirror-refs $state $a | each { get ref } | where {|r| $r not-in $dsts and (ref-branch $r $known) == $branch }
  let planned = $mine | each {|r| {src: $r.src, dst: $r.dst} } | append ($gone | each {|g| {src: "", dst: $g} })
  let push = $planned | where {|r| $"($a.mirror)\t($r.dst)" not-in $busy }
  let p = if ($push | is-empty) { {exit_code: 0, stdout: "", stderr: ""} } else {
    let args = ($push | each {|r| do $lease $r.dst }) ++ ($push | each {|r| $"($r.src):($r.dst)" })
    mirror-push $state $a $args
  }
  let left = $gone | where {|g| $"($a.mirror)\t($g)" in $busy } | length
  let partial = ($push | length) < ($planned | length) or $p.exit_code != 0
  if $p.exit_code != 0 {
    # A rejected ref that a push changed since the read is a race that
    # this refresh loses on purpose; any other rejection is an error.
    let now = mirror-refs $state $a
    let failed = $p.stdout | lines | where ($it starts-with "!") | each {|l| $l | split row "\t" | get 1 | split row ":" | last }
    let real = $failed | where {|d| ($now | where ref == $d | get 0?.oid) == ($old | where ref == $d | get 0?.oid) }
    if ($failed | is-empty) or ($real | is-not-empty) {
      error make {msg: $"push to ($a.mirror) failed: ($p.stderr | str trim) ($real | str join ', ')"}
    }
    print -e $"mirror: refresh: ($failed | length) ref\(s\) of ($a.name) changed by a push meanwhile; left as is"
  }
  # A forge mirror has no review refs, and its gc after a delete runs in
  # the forge hook (`forge-gc`) before the bot push returns.
  if (is-forge $a) {
    # `--porcelain` flags a deleted ref with "-".
    let deleted = $p.stdout | lines | any {|l| $l starts-with "-\t" }
    if $deleted and not ($p.stderr | str contains "forge: gc: done") {
      error make {msg: $"forge ($a.name): no gc after a delete \(is the forge hook installed?\): ($p.stderr | str trim)"}
    }
    return {left: $left, partial: $partial}
  }
  # Review refs of a layer ref that the mirror no longer has go before the
  # gc, else they keep its objects (§10.5 rule 2). All branches: a review
  # push killed before its post-receive check (`review-revoked`) can leave
  # one of another branch.
  let stale = drop-revoked $state $a.name $a.mirror
  # A ref of a deleted branch needs no gc: its objects were readable. A
  # gone ref of a branch that stays (a layer left the allowlist) does: its
  # objects must leave the store too.
  let revoked = $stale | where {|r| $exists or (ref-branch $r.lref $known) != $branch }
  if ($exists and ($gone | is-not-empty)) or ($revoked | is-not-empty) {
    wait-point $state revoke-before-gc
    git-mirror $a.mirror reflog expire --expire=now --all
    git-mirror $a.mirror gc -q --prune=now
  }
  {left: $left, partial: $partial}
}

# One refresh round of a branch (`request-refresh`). If the layers on
# `main` changed, every other branch gets a round too, each under its own
# lock (taken after the lock of `main`: the lock order). Else a round of
# `main` still runs the round of each branch whose record holds another
# layer set of `main` (`acl-behind`: its round after a change failed). A
# failed branch round does not stop the others; the round fails at the end.
def refresh-round [state: path, branch: string] {
  let r = refresh-branch $state $branch
  if $branch != main { return }
  let cfg = config $state
  let others = known-branches $state $cfg | where $it != main
  let todo = if $r.acl_changed { $others } else { $others | where {|br| acl-behind $state $cfg $br } }
  if ($todo | is-empty) { return }
  if $r.acl_changed {
    print -e "mirror: refresh: the layers on main changed; refreshing the other branches"
  } else {
    print -e $"mirror: refresh: ($todo | str join ', ') applied an older layer set of main; refreshing them"
  }
  let failed = $todo | each {|br|
    try { with-lock (refresh-lock $state $br) { refresh-branch $state $br } | ignore; null } catch {|e| $"($br): ($e.msg)" }
  } | compact
  if ($failed | is-not-empty) { error make {msg: $"refresh of other branches failed: ($failed | str join '; ')"} }
}

# Whether the record of `branch` holds, for an audience, another layer set
# of `main` than the record of `main` (see `acl-lag`).
def acl-behind [state: path, cfg: record, branch: string] {
  let m = try { open (refreshed-file $state main) } catch { null }
  let e = try { open (refreshed-file $state $branch) } catch { null }
  if $m == null or $e == null { return false }
  $cfg.audiences.name | any {|a|
    let want = $m | get -o $a | get -o acl
    let have = $e | get -o $a
    $want != null and $have != null and ($have | get -o acl) != $want
  }
}

# A round for each known branch, each under its own lock, then the delete
# of mirror refs that belong to no known branch (left by an older state).
# Call it with the lock `refresh` held.
def refresh-all [state: path] {
  let cfg = config $state
  # The mirror refs are read before the branch list: a ref of a new branch
  # that a round sets meanwhile belongs to a branch that the list has.
  let seen = $cfg.audiences | each {|a| {a: $a, refs: (mirror-refs $state $a)} }
  let known = known-branches $state $cfg
  for br in $known {
    with-lock (refresh-lock $state $br) { refresh-branch $state $br } | ignore
  }
  let busy = inflight $state
  for s in $seen {
    let orphans = $s.refs | where {|r| (ref-branch $r.ref $known) == null and $"($s.a.mirror)\t($r.ref)" not-in $busy }
    if ($orphans | is-empty) { continue }
    let args = ($orphans | each {|r| $"--force-with-lease=($r.ref):($r.oid)" }) ++ ($orphans | each {|r| $":($r.ref)" })
    let p = with-lock (mirror-lock $state $s.a.name) { mirror-push $state $s.a $args }
    if $p.exit_code != 0 { print -e $"mirror: refresh: delete of refs of no branch in ($s.a.name): ($p.stderr | str trim)" }
  }
}

# Create (or update) the mirror of one audience and fill it.
def "main build" [
  audience: string # Audience name
  --readers: string # Reader names of the audience, as for `layer acl` ("" = public layers only)
  --upstream: path # The monorepo, a bare repo on this host
  --state: path # State directory, one per upstream, shared by its mirrors
  --out: string # The bare mirror repo; with --forge the URL of the forge repo
  --branches: string # Mirrored upstream branches, comma separated, `*` at the end (default: main,release/*)
  --forge # The mirror is the repo of a forge (`forge hook`, `forge serve`), filled over HTTP as the forge bot; a rebuild must pass it again
  --forge-token: path # With --forge: file of the bot's token (write access to the forge repo), copied into the state
] {
  if $readers == null or $upstream == null or $state == null or $out == null {
    error make {msg: "build needs --readers, --upstream, --state and --out"}
  }
  let upstream = $upstream | path expand
  let state = $state | path expand
  let url = $out =~ '^https?://'
  if $forge and not $url { error make {msg: "with --forge, --out is the URL of the forge repo (http:// or https://)"} }
  if $url and not $forge { error make {msg: "a URL as --out needs --forge"} }
  let out = if $forge { $out } else { $out | path expand }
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
  if $forge {
    # The forge made the repo and owns it: the service never opens it, it
    # only pushes to it as the bot (`mirror-push`).
    let tf = forge-token-file $state $audience
    if $forge_token != null {
      mkdir ($tf | path dirname)
      open --raw $forge_token | str trim | save --force $tf
      ^chmod 600 $tf
    }
    if not ($tf | path exists) { error make {msg: "build --forge needs --forge-token (the forge bot's token)"} }
  } else {
    if ($out | path exists) {
      if not ($out | path join $MARK | path exists) {
        error make {msg: $"refusing to use ($out): this script did not create it"}
      }
    } else {
      ^git init -q --bare $out
      touch ($out | path join $MARK)
    }
    # `git push -o review=merge` (review refs) needs push options.
    ^git -C $out config receive.advertisePushOptions true
    let script = $env.CURRENT_FILE
    for h in [[name, cmd]; [pre-receive $"pre-receive '($state)' '($audience)'"] [post-receive $"mirror-post-receive '($state)' '($audience)'"]] {
      $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($script)' ($h.cmd)\n" | save --force ($out | path join hooks $h.name)
      chmod +x ($out | path join hooks $h.name)
    }
  }
  with-lock (refresh-lock $state) {
    let cfg = config $state
    let cfg = if $branches == null { $cfg } else { $cfg | upsert branches ($branches | split row "," | str trim | compact --empty) }
    # A rebuild keeps the review policy; the forge flag must not change.
    let prev = $cfg.audiences | where name == $audience | get -o 0 | default {}
    let old = $prev.review?
    if ($prev | is-not-empty) and ($prev.forge? | default false) != $forge { error make {msg: $"audience ($audience): --forge must match its first build"} }
    let entry = {name: $audience, readers: $readers, mirror: $out} | merge (if $old == null { {} } else { {review: $old} }) | merge (if $forge { {forge: true} } else { {} })
    save-config $state ($cfg | update audiences ($cfg.audiences | where name != $audience | append $entry))
  }
  request-refresh $state
  let a = config $state | get audiences | where name == $audience | first
  let refs = mirror-refs $state $a | get ref
  # The forge sets its default branch itself (first push to an empty repo).
  if not $forge {
    let head = $refs | where ($it | str ends-with "/main") | append $refs
    if ($head | is-not-empty) {
      ^git -C $out symbolic-ref HEAD ($head | first)
    }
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
      # Review refs of a revoked layer that a killed review push left go
      # before the gc (`review-revoked`).
      for a in ($cfg.audiences | where {|a| not (is-forge $a) }) { drop-revoked $state $a.name $a.mirror | ignore }
      # A forge repo is the forge's: its gc runs in the forge hook.
      let repos = $cfg.audiences | where {|a| not (is-forge $a) } | each {|a| {name: $a.name, dir: $a.mirror, prune: "now"} } | append {name: builder, dir: (builder $state), prune: "2.weeks.ago"}
      $repos | each {|r|
        let before = do $count $r.dir
        if $r.prune == now {
          git-mirror $r.dir reflog expire --expire=now --all
          git-mirror $r.dir gc -q --prune=now
        } else {
          ^git -C $r.dir gc -q $"--prune=($r.prune)"
        }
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

# Mirror post-receive hook: receive-pack has set the pushed refs. First,
# a review ref of a layer that a refresh revoked during the push goes
# (`review-revoked`). Then it drops the inflight markers of the pushed
# refs and refreshes the upstream branch of each (the branch from the
# marker; without one, the branch that ends the ref; else all branches).
# The client waits for it, so all mirrors have the commit when its push
# returns (M1). A review ref needs no refresh, except a merged topic (its
# inflight marker). Then a deleted topic loses its approvals and its
# creator record, and a moved topic its approvals of other commits (with
# `keepOnSamePatch`, an approval of the same patch moves to the new tip).
# A created or moved topic gets audience CI in the background
# (`review-ci-start`).
def "main mirror-post-receive" [state: path, audience?: string] {
  let input = $in
  if ($env.LAYER_MIRROR_REFRESH? | is-not-empty) { return }
  let mirror = $env.PWD
  hide-env --ignore-errors ...$QUARANTINE
  let cmds = $input | lines | where ($it | is-not-empty) | each { split row " " } | each {|p| {new: $p.1, ref: $p.2} }
  let revoked = if $audience == null { [] } else { review-revoked $state $audience $mirror $cmds }
  post-receive-refresh $state $mirror $cmds
  let topics = $cmds | where {|c| ($c.ref | str starts-with $REVIEW) and $c.ref not-in $revoked }
  if ($topics | is-empty) { return }
  let a = if $audience == null { null } else { config $state | get audiences | where name == $audience | get -o 0 }
  let keep = $a != null and (review-policy $a).keepOnSamePatch
  for c in $topics {
    let stale = approvals $mirror $c.ref | where oid != $c.new
    let kept = if $keep and $c.new != $ZERO and ($stale | is-not-empty) { review-keep $mirror $c.ref $c.new $stale } else { [] }
    review-drop $state $audience $mirror ($stale | where ref not-in $kept)
    if $c.new == $ZERO and $audience != null { rm -f (creator-file $state $audience $c.ref) }
    if $c.new != $ZERO and $a != null { review-ci-start $state $a.name $c.ref $c.new }
  }
}

# The refresh part of a mirror post-receive, for the commands `cmds`
# ({new, ref}) that receive-pack has set.
def post-receive-refresh [state: path, mirror: path, cmds: list] {
  let marked = $cmds | each {|c| {ref: $c.ref, branch: (inflight-branch $state $mirror $c.ref)} }
  for c in $cmds { inflight-remove $state $mirror $c.ref }
  let marked = $marked | where {|m| $m.branch != null or not (is-review $m.ref) }
  if ($marked | is-not-empty) {
    let known = if ($marked | any {|m| $m.branch == null }) { upstream-branches (config $state) } else { [] }
    let bs = $marked | each {|m| if $m.branch != null { $m.branch } else { ref-branch $m.ref $known | default "" } }
    if ($bs | any {|br| $br == "" }) {
      request-refresh $state
    } else {
      for br in ($bs | uniq) { request-refresh $state $br }
    }
  }
}

# Revocation next to a review push. The pre-receive checks a review ref
# under the mirror lock, but receive-pack writes it after the hook. A
# refresh that revokes the layer in between (it deletes the layer ref,
# reads and drops the review refs, and runs the gc under the same lock)
# does not see the ref. So, if this push wrote a review ref, the
# post-receive takes the mirror lock and deletes each review ref whose
# layer ref is gone, with its creator record, and runs the gc. Either the
# refresh saw the ref, or this check sees the gone layer ref. It runs
# first in the post-receive, with no other lock held, and prints after
# the gc. Returns the refs deleted.
def review-revoked [state: path, audience: string, mirror: path, cmds: list] {
  if not ($cmds | any {|c| $c.new != $ZERO and (is-review $c.ref) }) { return [] }
  # Test hook for the e2e (negative control): the file skips this check.
  if ($state | path join test-no-recheck | path exists) { return [] }
  let gone = with-lock (mirror-lock $state $audience) {
    let gone = drop-revoked $state $audience $mirror | get ref
    if ($gone | is-not-empty) {
      git-mirror $mirror reflog expire --expire=now --all
      git-mirror $mirror gc -q --prune=now
    }
    $gone
  }
  for r in $gone { print -e $"mirror: review: ($r): its layer left this mirror during the push; deleted" }
  $gone
}

# Delete the review refs of a mirror whose layer ref is gone, and the
# creator records of such topics (a push whose ref write failed after
# its check leaves one: no post-receive runs). Call it with the mirror
# lock held; the caller runs the gc. Returns the refs deleted as {ref,
# oid, lref}.
def drop-revoked [state: path, audience: string, mirror: path] {
  let have = git-mirror $mirror for-each-ref '--format=%(refname)' refs/heads/layer | lines
  let gone = review-refs $mirror | where {|r| $r.lref != "" and $r.lref not-in $have }
  review-drop $state $audience $mirror $gone
  for f in (revoked-records $state $audience $have) { rm -f $f }
  $gone
}

# Creator records of `audience` whose topic's layer ref is not in `have`.
def revoked-records [state: path, audience: string, have: list] {
  creator-records $state $audience | get name | where {|f|
    let t = parse-topic ($f | path basename | str replace --all "%2F" "/" | str replace --all "%25" "%")
    $t != null and $t.lref not-in $have
  }
}

# keepOnSamePatch (§10.5 rule 3): move each approval ({ref, oid, user}) of
# an older tip whose patch-id equals the patch-id of the new tip to the
# new tip. Returns the refs that moved.
def review-keep [mirror: path, topic: string, new: string, stale: list] {
  let lref = parse-topic $topic | get lref
  let want = topic-patch $mirror $lref $new
  if $want == null { return [] }
  $stale | where {|p| (topic-patch $mirror $lref $p.oid) == $want } | each {|p|
    let u = git-mirror $mirror update-ref $p.ref $new $p.oid | complete
    if $u.exit_code != 0 { return null }
    print -e $"mirror: review: the approval of ($p.user) stays: same patch-id"
    $p.ref
  } | compact
}

# Patch-id of a topic commit: of the diff from its merge base with the
# layer ref to the commit (the whole topic, so a rebase keeps it). Null
# without a merge base or for an empty diff.
def topic-patch [mirror: path, lref: string, commit: string] {
  let mb = ^git -C $mirror merge-base $lref $commit | complete
  if $mb.exit_code != 0 { return null }
  let p = ^git -C $mirror diff-tree -p -r --no-renames ($mb.stdout | str trim) $commit | ^git -C $mirror patch-id --stable | str trim
  if ($p | is-empty) { null } else { $p | split row " " | first }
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
  let n = $env.GIT_PUSH_OPTION_COUNT? | default "0" | into int
  let opts = if $n == 0 { [] } else { 0..($n - 1) | each {|i| $env | get -o $"GIT_PUSH_OPTION_($i)" | default "" } }
  let cmds = $input | lines | where ($it | is-not-empty) | each { split row " " }
  let rs = $cmds | each {|p|
    if (is-review $p.2) {
      review-cmd $state $audience $mirror $user $quarantine $opts $p.0 $p.1 $p.2
    } else {
      push-back $state $audience $mirror $user $quarantine $p.0 $p.1 $p.2
    }
  }
  if not (receive-end $state $mirror ($cmds | each { get 2 }) $rs) { exit 1 }
  if ($cmds | any {|p| is-review $p.2 }) { wait-point $state review-unlocked }
}

# Print the refusals of the results `rs` of one push (refs `refs`). If there
# is one, Git sets no ref and runs no post-receive: a ref of this push that
# reached the upstream comes from the refresh of its branch, and a topic
# that this push created does not exist (its creator record goes). Returns
# whether the push is accepted.
def receive-end [state: path, mirror: path, refs: list, rs: list] {
  let errors = $rs | each { get errors } | flatten
  for e in $errors { print -e $"mirror: ($e)" }
  if ($errors | is-empty) { return true }
  for c in ($rs | each { get -o claim } | compact) { rm -f $c }
  for r in $refs { inflight-remove $state $mirror $r }
  for br in ($rs | where refresh | each { get branch } | uniq) { request-refresh $state $br }
  false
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
#
# A review merge passes `--mark` (the topic ref: the ref that this push's
# receive-pack sets, so the inflight marker and the post-receive refresh
# go with it) and `--ci` (trusted CI on the upstream candidate). A forge
# merge passes no `--mark`: the forge's receive-pack sets the layer ref.
def push-back [state: path, audience: string, mirror: path, user: string, quarantine: record, old: string, new: string, ref: string, --mark: string, --ci: closure, --imported: string] {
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
  # `imported`: the forge handler already put the objects in the builder,
  # kept by that ref (`forge-import`).
  let b = builder $state
  let tc = date now
  let keep = if $imported != null { $imported } else {
    let k = $"refs/pushback-in/($nu.pid)-(random int 0..1000000000)"
    with-env $quarantine { ^git push -q "--receive-pack=git -c receive.autogc=false receive-pack" $b $"($new):($k)" }
    $k
  }
  mut res: any = null
  for c in $cands {
    let tw = date now
    let r = with-lock (branch-lock $state $c.branch) {
      let t0 = date now
      wait-point $state branch-locked
      let r = push-back-branch $state $cfg $a $mirror $user $old $new $ref ($mark | default $ref) $ci $c.branch $c.id [{stage: copy, t: $tc} {stage: wait, t: $tw}]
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
# `mark`: the ref of the inflight marker. `ci`: null, or a closure that
# gets the upstream tip and the candidate and returns refusal messages.
def push-back-branch [state: path, cfg: record, a: record, mirror: path, user: string, old: string, new: string, ref: string, mark: string, ci: any, branch: string, id: string, ts: list] {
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
    inflight-add $state $mirror $mark $branch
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
  let up_tip = git-out -C $b rev-parse $base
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
  # The reverse filter wrote the upstream candidate to `base`.
  if $ci != null {
    $ts = $ts | append {stage: ci, t: (date now)}
    let errs = do $ci $up_tip (git-out -C $b rev-parse $base)
    if ($errs | is-not-empty) { return {errors: $errs, refresh: false} }
  }
  let env_id = {LAYER_READERS: $a.readers, LAYER_OWNERS: (user-owners $state $user), LAYER_MIRROR_PUSHBACK: "1"}
  # From here a refresh can see the new upstream tip: it must leave the
  # mirror ref to this push's receive-pack.
  let mark = test-mark $state $mark
  inflight-add $state $mirror $mark $branch
  $ts = $ts | append {stage: upstream, t: (date now)}
  # The upstream hook (S1, E10, E12) must run: no inherited setting
  # (core.hooksPath, GIT_CONFIG_*, a forge env) may reach receive-pack.
  let p = ^env -i ...(clean-env $state $env_id) git -C $b push $cfg.upstream $"($base):refs/heads/($branch)" | complete
  $p.stderr | lines | where ($it | str starts-with "remote:") | each { print -e ($in | str replace "remote: " "upstream: ") } | ignore
  if $p.exit_code != 0 {
    inflight-remove $state $mirror $mark
    return {errors: [$"($ref): the upstream refused the push"], refresh: false}
  }
  timing-line $"push-back ($branch)" ($ts | append {stage: end, t: (date now)})
  pause-point $state after-upstream-push
  delay-point $state after-upstream-push
  {errors: [], refresh: false}
}

# Test hook for the e2e (negative control of the race test): if the file
# `test-mark-ref` holds a ref name, the inflight marker names that ref
# instead of `mark`.
def test-mark [state: path, mark: string] {
  let f = $state | path join test-mark-ref
  if ($f | path exists) { open --raw $f | str trim } else { $mark }
}

def is-review [ref: string] { ($ref | str starts-with $REVIEW) or ($ref | str starts-with $APPROVALS) }

# {lref, topic} of a topic ref `refs/review/layer/<id>/<branch>/<topic>`
# (lref: the layer ref `refs/heads/layer/<id>/<branch>`), or null.
def parse-topic [ref: string] {
  if not ($ref | str starts-with $"($REVIEW)layer/") { return null }
  let parts = $ref | str substring ($REVIEW | str length).. | split row "/"
  let topic = $parts | last
  if ($parts | length) < 4 or $topic !~ '^[A-Za-z0-9][A-Za-z0-9._-]*$' { return null }
  {lref: $"refs/heads/($parts | drop 1 | str join '/')", topic: $topic}
}

# {lref, topic, topic_ref, user} of an approval ref
# `refs/review-approvals/layer/<id>/<branch>/<topic>/<user>`, or null.
def parse-approval [ref: string] {
  if not ($ref | str starts-with $"($APPROVALS)layer/") { return null }
  let parts = $ref | str substring ($APPROVALS | str length).. | split row "/"
  let topic_ref = $"($REVIEW)($parts | drop 1 | str join '/')"
  let t = parse-topic $topic_ref
  if ($parts | length) < 5 or $t == null { return null }
  $t | insert topic_ref $topic_ref | insert user ($parts | last)
}

# Object ID of a ref, or null.
def ref-oid [repo: path, ref: string] {
  let r = ^git -C $repo rev-parse -q --verify $ref | complete
  if $r.exit_code == 0 { $r.stdout | str trim } else { null }
}

# The approval refs of a topic as {ref, oid, user}.
def approvals [mirror: path, topic: string] {
  let prefix = $"($APPROVALS)($topic | str substring ($REVIEW | str length)..)/"
  git-mirror $mirror for-each-ref '--format=%(refname) %(objectname)' $prefix | lines | parse "{ref} {oid}"
  | where {|r| not ($r.ref | str substring ($prefix | str length).. | str contains "/") }
  | insert user {|r| $r.ref | split row "/" | last }
}

# All review refs of a mirror as {ref, oid, lref}.
def review-refs [mirror: path] {
  git-mirror $mirror for-each-ref '--format=%(refname) %(objectname)' $REVIEW $APPROVALS | lines | parse "{ref} {oid}" | each {|r|
    let p = if ($r.ref | str starts-with $REVIEW) { parse-topic $r.ref } else { parse-approval $r.ref }
    $r | insert lref ($p.lref? | default "")
  }
}

# Delete review refs ({ref, oid}) from a mirror, each only at its value;
# a deleted topic loses its creator record.
def review-drop [state: path, audience: any, mirror: path, refs: list] {
  for r in $refs {
    let d = git-mirror $mirror update-ref -d $r.ref $r.oid | complete
    if $d.exit_code != 0 { print -e $"mirror: review: ($r.ref) not deleted: ($d.stderr | str trim)" }
    if $audience != null and ($r.ref | str starts-with $REVIEW) { rm -f (creator-file $state $audience $r.ref) }
  }
}

# The creator record of a topic: a symlink whose target is the user. The
# state is trusted and never served, so no user can forge it; the commit
# metadata of the topic could be forged.
def creator-file [state: path, audience: string, topic: string] {
  guard-state
  $state | path join review (enc $audience) (enc $topic)
}

def creator [state: path, audience: string, topic: string] { read-lock (creator-file $state $audience $topic) }

# The owner names (E10) of a mirror user, as `users.tsv` maps them.
def user-owners [state: path, user: string] {
  guard-state
  open ($state | path join users.tsv) | where user == $user | get owners.0? | default ""
}

# Owner names of layer `id` at builder rev `rev`: the `owners` of its
# LAYER.toml and of each layer whose directory holds it, up to the root
# (as `Repo::resolved_owners`). From the builder, never from a pushed
# commit.
def layer-owners [state: path, id: string, rev: string] {
  let parts = $id | split row "/"
  let dirs = 1..($parts | length) | each {|i| $parts | first $i | str join "/" } | append "." | uniq
  $dirs | each {|d|
    let file = if $d == "." { "LAYER.toml" } else { $"($d)/LAYER.toml" }
    let r = ^git -C (builder $state) show $"($rev):($file)" | complete
    if $r.exit_code != 0 { [] } else { try { $r.stdout | from toml | get -o owners | default [] } catch { [] } }
  } | flatten | uniq
}

# Does mirror user `user` own layer `id` on `branch` (upstream copy in the
# builder)?
def owns [state: path, user: string, id: string, branch: string] {
  let need = layer-owners $state $id $"refs/heads/($branch)"
  user-owners $state $user | split row -r '[,\s]+' | compact --empty | any {|o| $o in $need }
}

# {id, branch} of a layer ref, from the branches in the builder, or null.
def layer-branch [state: path, lref: string] {
  let br = ref-branch $lref (branches $state)
  if $br == null { null } else { {id: (ref-id $lref $br), branch: $br} }
}

def refuse [ref: string, why: string] { {errors: [$"($ref): ($why)"], refresh: false} }

def accept [] { {errors: [], refresh: false} }

# One pushed review ref (topic or approval). It reads only the mirror and
# the state: no upstream contact, except for a merge. The checks run with
# the mirror lock held, and an accepted command marks its topic as used
# (`review-touch`). `review gc` deletes old topics under the same lock, so
# it never deletes a topic between the check and the ref update. A merge
# runs its push-back after the lock (lock order: branch before mirror).
def review-cmd [state: path, audience: string, mirror: path, user: string, quarantine: record, opts: list, old: string, new: string, ref: string] {
  let a = config $state | get audiences | where name == $audience | first
  if $user == "" { return (refuse $ref "a review ref needs an authenticated user") }
  let r = with-lock (mirror-lock $state $a.name) {
    let r = review-check $state $a $mirror $user $opts $quarantine $old $new $ref
    if ($r.errors | is-empty) { delay-point $state review-locked }
    $r
  }
  if "merge" not-in ($r | columns) { return $r }
  let owner = $r.merge.owner
  let lref = $r.merge.lref
  let ci = {|up, cand| review-ci $state $a $ref $owner $up $cand }
  let layer_old = ref-oid $mirror $lref | default $ZERO
  push-back $state $a.name $mirror $owner $quarantine $layer_old $old $lref --mark $ref --ci $ci
}

# The checks of `review-cmd`, with the mirror lock held. A merge that
# passes returns `merge: {owner, lref}` for the push-back.
def review-check [state: path, a: record, mirror: path, user: string, opts: list, quarantine: record, old: string, new: string, ref: string] {
  if ($ref | str starts-with $APPROVALS) { return (review-approve $state $a $mirror $user $old $new $ref) }
  let t = parse-topic $ref
  if $t == null { return (refuse $ref "not a review ref: use refs/review/layer/<layer id>/<branch>/<topic>; a topic has letters, digits, '.', '_' and '-'") }
  let base = ref-oid $mirror $t.lref
  if $base == null { return (refuse $ref "not a review ref of this mirror (the audience must read the layer on that branch)") }
  let cur = ref-oid $mirror $ref
  # receive-pack sets the ref only at the old value of the command; a
  # mismatch is a topic that a merge or `review gc` changed meanwhile.
  if ($cur | default $ZERO) != $old { return (refuse $ref "the topic moved or was deleted; fetch it again") }
  let owner = creator $state $a.name $ref
  if $new == $ZERO {
    if $MERGE_OPTION in $opts { return (review-merge-check $state $a $mirror $user $old $ref $t $owner) }
    if $owner != $user { return (refuse $ref "only the user who created the topic can delete it") }
    return (accept)
  }
  let exists = $cur != null
  if $exists and $owner != $user { return (refuse $ref "only the user who created the topic can move it") }
  if not $exists and $owner != null and $owner != $user { return (refuse $ref "the topic name is in use; choose another") }
  let d = with-env $quarantine { ^git -C $mirror merge-base --is-ancestor $base $new | complete }
  if $d.exit_code != 0 { return (refuse $ref $"the topic must descend from ($t.lref | str replace 'refs/heads/' ''); fetch and rebase") }
  if $exists or $owner == $user {
    review-touch $state $a.name $ref
    return (accept)
  }
  # Create the record atomically: of two pushes that create the topic, one
  # wins here.
  let file = creator-file $state $a.name $ref
  mkdir ($file | path dirname)
  if not (try-lock $file $user) and (creator $state $a.name $ref) != $user {
    return (refuse $ref "the topic name is in use; choose another")
  }
  accept | insert claim $file
}

# Mark a topic as used now: the mtime of its creator record (`review gc`).
def review-touch [state: path, audience: string, topic: string] {
  let f = creator-file $state $audience $topic
  if (read-lock $f) != null { ^touch -h $f }
}

# The review policy of a mirror: the `review` record of its audience entry
# in config.nuon over the defaults, which are the rules before the policy
# existed. `layers` maps a layer ID to {requiredApprovals} for that layer.
def review-policy [a: record] {
  let p = {requiredApprovals: 1, keepOnSamePatch: false, layers: {}} | merge ($a.review? | default {})
  let counts = [$p.requiredApprovals] ++ ($p.layers | values | each {|l| $l.requiredApprovals? | default 1 })
  if ($counts | any {|n| ($n | describe) != int or $n < 1 }) or ($p.keepOnSamePatch | describe) != bool {
    error make {msg: $"review policy of ($a.name): requiredApprovals must be integers of 1 or more, keepOnSamePatch a bool"}
  }
  $p
}

def required-approvals [policy: record, id: string] {
  $policy.layers | transpose id v | where id == $id | get -o 0.v.requiredApprovals | default $policy.requiredApprovals
}

# Layers whose approvals a merge needs: the topic layer, then each other
# layer that the topic changes in the projected view, sorted. A changed
# path belongs to the deepest directory above it that has a LAYER.toml in
# the builder copy of the branch (never in the topic). Only layers that
# the audience may read count: the view has no other path, and hidden
# owners use the notify log. Null if the ACL fails.
def review-layers [state: path, a: record, mirror: path, lref: string, lb: record, tip: string] {
  let mb = ^git -C $mirror merge-base $lref $tip | complete
  let raw = if $mb.exit_code == 0 {
    ^git -C $mirror diff-tree -r -z --no-renames --name-only ($mb.stdout | str trim) $tip
  } else {
    ^git -C $mirror ls-tree -r -z --name-only $tip
  }
  let paths = $raw | split row (char nul) | where ($it | is-not-empty)
  let dirs = $paths | each {|p|
    let parts = $p | split row "/" | drop 1
    if ($parts | is-empty) { [] } else { 1..($parts | length) | each {|i| $parts | first $i | str join "/" } }
  } | flatten | uniq
  let rev = $"refs/heads/($lb.branch)"
  let layers = if ($dirs | is-empty) { [] } else {
    let types = $dirs | each {|d| $"($rev):($d)/LAYER.toml" } | str join "\n" | ^git -C (builder $state) cat-file '--batch-check=%(objecttype)' | lines
    $dirs | zip $types | where {|p| $p.1 == blob } | each {|p| $p.0 }
  }
  let changed = $paths | each {|p| $layers | where {|d| $p starts-with $"($d)/" } | sort-by {|d| $d | str length } | last 1 } | flatten | uniq
  let readable = acl $state $a.readers $rev
  if ($readable | is-empty) { return null }
  let ids = $readable | get id
  [$lb.id] ++ ($changed | where {|id| $id in $ids and $id != $lb.id } | sort)
}

# An approval: only by the user that ends the ref, an owner of a layer
# that the topic changes (`review-layers`) who is not the author, at the
# current tip of the topic. A user deletes only an own approval.
def review-approve [state: path, a: record, mirror: path, user: string, old: string, new: string, ref: string] {
  let t = parse-approval $ref
  if $t == null { return (refuse $ref "not an approval ref: use refs/review-approvals/layer/<layer id>/<branch>/<topic>/<user>") }
  if $t.user != $user { return (refuse $ref "an approval ref must end with your own user name") }
  if (ref-oid $mirror $ref | default $ZERO) != $old { return (refuse $ref "the approval moved; fetch it again") }
  if $new == $ZERO { return (accept) }
  let tip = ref-oid $mirror $t.topic_ref
  if $tip == null { return (refuse $ref "no such topic in this mirror") }
  if (creator $state $a.name $t.topic_ref) == $user { return (refuse $ref "the author of a topic cannot approve it") }
  if $new != $tip { return (refuse $ref "approve the current tip of the topic; fetch it again") }
  let lb = layer-branch $state $t.lref
  if $lb == null { return (refuse $ref "the branch of the topic is not mirrored") }
  let ids = review-layers $state $a $mirror $t.lref $lb $tip
  if $ids == null { return (refuse $ref "the layers of the topic branch cannot be read; try again later") }
  if not ($ids | any {|id| owns $state $user $id $lb.branch }) {
    return (refuse $ref $"only an owner of layer ($ids | str join ' or ') can approve")
  }
  review-touch $state $a.name $t.topic_ref
  accept
}

# The merge check (`git push -o review=merge origin :<topic>`), by the
# author or an owner of the topic layer. For each layer of `review-layers`
# it needs `required-approvals` approvals at the topic tip by owners of
# that layer who are not the author. One approval counts for each layer
# that its user owns. Then `review-cmd` runs the push-back of the tip to
# the layer ref, with the author's identity, and trusted CI on the
# upstream candidate before the upstream push. Git deletes the topic; the
# post-receive refreshes the branch (M1) and deletes the approvals.
def review-merge-check [state: path, a: record, mirror: path, user: string, old: string, ref: string, t: record, owner: any] {
  if $owner == null { return (refuse $ref "the topic has no creator record") }
  let lb = layer-branch $state $t.lref
  if $lb == null { return (refuse $ref "the branch of the topic is not mirrored") }
  let valid = approvals $mirror $ref | where {|p| $p.oid == $old } | get user
  let errs = merge-policy $state $a $mirror $user $owner $t.lref $lb $old $valid
  if ($errs | is-not-empty) { return {errors: ($errs | each {|m| $"($ref): ($m)" }), refresh: false} }
  review-touch $state $a.name $ref
  accept | insert merge {owner: $owner, lref: $t.lref}
}

# The merge policy, shared by the (a2) merge and the forge merge: `user`
# (the merger) is the author or an owner of the topic layer; for each layer
# of `review-layers`, `required-approvals` approvers who own that layer and
# are not the author. `approvers`: users who approved commit `tip`. Returns
# the refusal messages.
def merge-policy [state: path, a: record, repo: path, user: string, owner: string, lref: string, lb: record, tip: string, approvers: list] {
  if $user != $owner and not (owns $state $user $lb.id $lb.branch) {
    return [$"only the author or an owner of layer ($lb.id) can merge"]
  }
  let ids = review-layers $state $a $repo $lref $lb $tip
  if $ids == null { return ["the layers of the topic branch cannot be read; try again later"] }
  let policy = review-policy $a
  let valid = $approvers | uniq | where {|u| $u != $owner } | each {|u| {user: $u} }
  let at = $tip | str substring 0..11
  $ids | each {|id|
    let need = required-approvals $policy $id
    let have = $valid | where {|p| owns $state $p.user $id $lb.branch } | length
    if $have >= $need {
      null
    } else if $have == 0 {
      $"no approval by an owner of layer ($id) at commit ($at)" + (if $need > 1 { $" \(needs ($need)\)" } else { "" })
    } else {
      $"layer ($id) needs ($need) approvals by owners who are not the author; it has ($have) at commit ($at)"
    }
  } | compact
}

# Append one CI run to `review/ci.tsv`: `time audience topic author head
# result kind ms`. kind: `merge` (trusted CI on the upstream candidate;
# head is the candidate) or `topic` (audience CI on the topic tip in the
# mirror). Lines before the kind column are merge runs.
def ci-log [state: path, audience: string, topic: string, author: string, head: string, code: int, kind: string, ms: int] {
  let dir = $state | path join review
  mkdir $dir
  let result = if $code == 0 { "pass" } else { $"fail \(exit ($code)\)" }
  let at = date now | date to-timezone UTC | format date "%Y-%m-%dT%H:%M:%SZ"
  $"($at)\t($audience)\t($topic)\t($author)\t($head)\t($result)\t($kind)\t($ms)\n" | save --append ($dir | path join ci.tsv)
}

def ci-rows [state: path] {
  let log = $state | path join review ci.tsv
  if not ($log | path exists) { return [] }
  open --raw $log | lines | where ($it | is-not-empty) | each {|l|
    let c = $l | split row "\t"
    {time: $c.0, audience: $c.1, topic: $c.2, author: $c.3, head: $c.4, result: $c.5, kind: ($c | get -o 6 | default merge), ms: ($c | get -o 7)}
  }
}

def ms-since [t0: datetime] { ((date now) - $t0) / 1ms | math round }

# Trusted CI on the upstream candidate (§10): `layer hook ci` in the
# builder with the author's identity. Errors that the candidate adds in a
# layer that the audience cannot read do not fail it; they go to
# `review/ci-notify.tsv` (spec §8 rule 10). An error that the output
# shows redacted fails it, and its full text goes to the same file (kind
# `refused`, rule 12). Each run adds a `merge` line
# to `review/ci.tsv`. The output drops the commit column: it holds
# upstream commit IDs. Returns the refusal messages.
def review-ci [state: path, a: record, topic: string, author: string, up: string, cand: string] {
  let dir = $state | path join review
  mkdir $dir
  let t0 = date now
  let r = ^layer --repo (builder $state) hook ci --base $up --head $cand --author-readers $a.readers --author-owners (user-owners $state $author) --notify-out ($dir | path join ci-notify.tsv) | complete
  ci-log $state $a.name $topic $author $cand $r.exit_code merge (ms-since $t0)
  if $r.exit_code == 0 { return [] }
  let out = $r.stdout | lines | where ($it | is-not-empty) | each {|l|
    let c = $l | split row "\t"
    if ($c | length) == 5 { $c | drop nth 3 | str join "\t" } else { $l }
  }
  [$"($topic): trusted CI failed; nothing was pushed"] ++ ($out | each {|l| $"ci: ($l)" })
}

# Start audience CI on a topic tip (`review ci-run`) in the background, so
# the push does not wait for it. `sh` detaches the run: its output goes to
# `review/ci-run.log`, not to the hook pipes, which receive-pack reads
# until they close. It also closes descriptors 3-9: Git can give a hook
# an extra copy of such a pipe without close-on-exec.
def review-ci-start [state: path, audience: string, topic: string, head: string] {
  let dir = $state | path join review
  mkdir $dir
  let log = $dir | path join ci-run.log
  ^sh -c 'log=$1; shift; exec 3<&- 4<&- 5<&- 6<&- 7<&- 8<&- 9<&-; nohup "$@" </dev/null >>"$log" 2>&1 &' sh $log $nu.current-exe $env.CURRENT_FILE review ci-run --state $state --audience $audience --topic $topic --head $head
}

# Audience CI on a topic tip (started by the mirror post-receive):
# `layer hook ci` in the mirror from the layer ref to the tip, with the
# audience readers and the owners of the author. The mirror holds only
# what the audience reads, so the run sees no hidden layer. Adds a
# `topic` line to `review/ci.tsv`, or nothing if the topic moved or went
# before the run started. The merge still runs trusted CI.
def "main review ci-run" [
  --state: path # State directory
  --audience: string # Audience name
  --topic: string # Topic ref
  --head: string # Topic tip to check
] {
  let state = $state | path expand
  let a = config $state | get audiences | where name == $audience | first
  if (is-forge $a) or (ref-oid $a.mirror $topic) != $head { return }
  let author = creator $state $a.name $topic
  let t = parse-topic $topic
  if $author == null or $t == null { return }
  let t0 = date now
  let r = ^layer --repo $a.mirror hook ci --base $t.lref --head $head --author-readers $a.readers --author-owners (user-owners $state $author) | complete
  ci-log $state $a.name $topic $author $head $r.exit_code topic (ms-since $t0)
  if $r.exit_code != 0 {
    print -e $"review ci-run ($audience) ($topic) ($head): exit ($r.exit_code)"
    print -e ($r.stdout + $r.stderr | str trim)
  }
}

# Creator records of one audience as {name, modified}: the record path and
# the last use of its topic.
def creator-records [state: path, audience: string] {
  let dir = $state | path join review (enc $audience)
  if not ($dir | path exists) { return [] }
  ls -a $dir | select name modified
}

# The review topics of one audience mirror: creator, tip, approvals at the
# tip (valid) and at other commits (stale), the approvals that each
# required layer has and needs (`<layer> <have>/<need>`), the last use,
# audience CI at the tip (`pending` while it runs) and the last trusted CI
# result. `--nuon`: print NUON (for scripts).
def "main review list" [
  --state: path # State directory
  --audience: string # Audience name
  --nuon # Print NUON instead of a table
] {
  let state = $state | path expand
  let a = config $state | get audiences | where name == $audience | first
  if (is-forge $a) { error make {msg: $"audience ($audience) has a forge: its pull requests are the review list"} }
  let policy = review-policy $a
  let ci = ci-rows $state | where audience == $a.name
  let recs = creator-records $state $a.name
  ^git -C $a.mirror for-each-ref '--format=%(refname) %(objectname)' $REVIEW | lines | parse "{ref} {oid}" | each {|t|
    let ps = approvals $a.mirror $t.ref
    let who = creator $state $a.name $t.ref
    let valid = $ps | where {|p| $p.oid == $t.oid and $p.user != $who }
    let lref = parse-topic $t.ref | get -o lref
    let lb = if $lref == null { null } else { layer-branch $state $lref }
    let ids = if $lb == null { null } else { review-layers $state $a $a.mirror $lref $lb $t.oid }
    let need = $ids | default [] | each {|id|
      $"($id) ($valid | where {|p| owns $state $p.user $id $lb.branch } | length)/(required-approvals $policy $id)"
    }
    let rows = $ci | where topic == $t.ref
    {
      topic: ($t.ref | str substring ($REVIEW | str length)..)
      creator: $who
      tip: ($t.oid | str substring 0..11)
      approved_by: ($ps | where oid == $t.oid | get user)
      stale: ($ps | where oid != $t.oid | get user)
      approvals: $need
      last_use: ($recs | where name == (creator-file $state $a.name $t.ref) | get -o 0.modified)
      topic_ci: ($rows | where kind == topic and head == $t.oid | last 1 | get -o 0.result | default pending)
      ci: ($rows | where kind == merge | last 1 | get -o 0.result)
    }
  } | if $nuon { to nuon } else { $in }
}

# Delete stale review topics: no push to the topic and no approval for
# `--older-than` days (the mtime of the creator record), with their
# approvals and creator records. Also approvals of no topic, topics with
# no creator record, and creator records of no topic that are as old (a
# push that a refusal or a kill stopped). Each mirror is done with its
# mirror lock held; a topic push touches the record under the same lock
# (`review-cmd`), so a topic in use is never deleted. Safe to run from a
# timer and again. Objects of a deleted topic stay until the next `gc`;
# the audience may read them. Prints one row per deleted ref or record.
def "main review gc" [
  --state: path # State directory
  --older-than: int # Days without a push or an approval
  --audience: string # Only this audience (default: all)
] {
  if $state == null or $older_than == null or $older_than < 0 {
    error make {msg: "review gc needs --state and --older-than <days> (0 or more)"}
  }
  let state = $state | path expand
  let cutoff = (date now) - ($older_than * 1day)
  config $state | get audiences | where {|a| ($audience == null or $a.name == $audience) and not (is-forge $a) } | each {|a|
    with-lock (mirror-lock $state $a.name) { review-gc-mirror $state $a $cutoff }
  } | flatten
}

def review-gc-mirror [state: path, a: record, cutoff: datetime] {
  let plan = review-gc-plan $state $a $cutoff
  review-drop $state $a.name $a.mirror $plan.drop
  for r in $plan.lone { rm -f $r.name }
  ($plan.drop | each {|r| {audience: $a.name, deleted: $r.ref} }) ++ ($plan.lone | each {|r| {audience: $a.name, deleted: $"record ($r.name | path basename)"} })
}

# What `review gc` deletes in the mirror of audience `a`, read only:
# {drop: review refs as {ref, oid}, lone: creator records of no topic}.
def review-gc-plan [state: path, a: record, cutoff: datetime] {
  let recs = creator-records $state $a.name
  let topics = ^git -C $a.mirror for-each-ref '--format=%(refname) %(objectname)' $REVIEW | lines | parse "{ref} {oid}"
  let old = $topics | where {|t|
    let r = $recs | where name == (creator-file $state $a.name $t.ref)
    ($r | is-empty) or ($r.0.modified < $cutoff)
  }
  let names = $topics | get ref
  let orphans = review-refs $a.mirror | where {|r| ($r.ref | str starts-with $APPROVALS) and ((parse-approval $r.ref | get -o topic_ref) not-in $names) }
  let drop = ($old | each {|t| approvals $a.mirror $t.ref | select ref oid | append {ref: $t.ref, oid: $t.oid} } | flatten) ++ ($orphans | select ref oid)
  let paths = $topics | each {|t| creator-file $state $a.name $t.ref }
  {drop: $drop, lone: ($recs | where {|r| $r.name not-in $paths and $r.modified < $cutoff })}
}

# Show or set the review policy of one mirror (`review-policy`), stored in
# its audience entry of config.nuon. `--layer`: set the count of that
# layer only. `--clear`: back to the defaults (of the layer with
# `--layer`). Prints the policy.
def "main review config" [
  --state: path # State directory
  --audience: string # Audience name
  --required-approvals: int # Approvals by owners per required layer (default 1)
  --keep-on-same-patch: any # `true`: keep approvals when a push keeps the patch-id; `false` (default): drop them
  --layer: string # Set --required-approvals for this layer ID only
  --clear # Remove the settings (of --layer, if given)
] {
  let state = $state | path expand
  if $required_approvals != null and $required_approvals < 1 { error make {msg: "--required-approvals must be 1 or more"} }
  if $layer != null and $keep_on_same_patch != null { error make {msg: "--keep-on-same-patch is per mirror, not per layer"} }
  let keep = if $keep_on_same_patch == null { null } else { $keep_on_same_patch | into string }
  if $keep not-in [null "true" "false"] { error make {msg: "--keep-on-same-patch must be true or false"} }
  with-lock (refresh-lock $state) {
    let cfg = config $state
    let a = $cfg.audiences | where name == $audience | get -o 0
    if $a == null { error make {msg: $"no audience ($audience)"} }
    mut r = $a.review? | default {}
    if $layer == null {
      if $clear { $r = {} }
      if $required_approvals != null { $r = $r | upsert requiredApprovals $required_approvals }
      if $keep != null { $r = $r | upsert keepOnSamePatch ($keep == "true") }
    } else {
      mut ls = $r.layers? | default {}
      if $clear { $ls = $ls | reject -o $layer }
      if $required_approvals != null { $ls = $ls | upsert $layer {requiredApprovals: $required_approvals} }
      $r = $r | upsert layers $ls
    }
    let r = $r
    review-policy ($a | upsert review $r) | ignore
    let entry = if ($r | is-empty) { $a | reject -o review } else { $a | upsert review $r }
    save-config $state ($cfg | update audiences ($cfg.audiences | each {|x| if $x.name == $audience { $entry } else { $x } }))
    review-policy $entry
  }
}

# ---------------------------------------------------------------------------
# Forge mode (docs/review-forge.md, docs/secret-layers.md §10.7, option a1):
# a forge (Forgejo) serves one audience mirror as its repo, with pull
# requests and reviews. Two processes with separate state:
#
#   forge side    `forge hook pre-receive|post-receive <forge.nuon>`, run by
#                 a shim in the forge repo's `hooks/<name>.d/layer` as the
#                 forge OS user. It runs the forge's own check, reads the
#                 pull request and its reviews by API, packs the pushed
#                 objects, and sends a request to the spool. It never opens
#                 the state (`guard-state`).
#   service side  `forge serve --state S --spool P`, the mirror service
#                 (owns the state): it takes each request and runs `forge
#                 handle` for it in a clean environment. The handler does
#                 the push-back, the merge policy and the refresh. The
#                 refresh writes the forge repo only through the forge
#                 (git over HTTP as the forge bot, `mirror-push`); the
#                 service never opens a forge-owned path.
#
# Spool `P`: `req/<id>.nuon` (+ `req/<id>.pack`) written by the forge side,
# taken by `serve` with a rename to `work/`, answered in `res/<id>.nuon`
# ({code, stderr}). `heartbeat` is touched by `serve` on each poll.
# forge.nuon (forge side): {url, repo, token (file of a read:repository
# token), spool, audience, bot (the forge user ID of the bot)}. users.tsv
# gets a column `forge_id`: the forge user ID of each user (a rename is
# refused). The bot's token (write access) is in the state
# (`forge/<audience>.token`, `build --forge-token`).

# Forgejo env of a push (modules/repository/env.go). None of it may reach
# the service.
const FORGE_ENV = [SSH_ORIGINAL_COMMAND GITEA_REPO_NAME GITEA_REPO_USER_NAME GITEA_REPO_ID GITEA_REPO_IS_WIKI GITEA_PUSHER_NAME GITEA_PUSHER_EMAIL GITEA_PUSHER_ID GITEA_KEY_ID GITEA_DEPLOY_KEY_ID GITEA_PR_ID GITEA_PUSH_TRIGGER GITEA_INTERNAL_PUSH GITEA_ROOT_URL GITEA_ACTION_PERM]
# A request that `serve` has not taken after this long is withdrawn.
const FORGE_TAKE_TIMEOUT = 30sec
# `forge hook` refuses at once when the heartbeat is older than this.
const FORGE_HEARTBEAT_MAX = 15sec
# A request that `serve` took is waited for at most this long (seconds;
# forge.nuon `wait_max`): the lock timeout plus 300 s (D23). Forgejo's
# git timeouts and any proxy in front of it must allow more.
const FORGE_WAIT_MAX = 900
# While it waits, the hook writes a progress line this often (seconds;
# forge.nuon `progress`), so that a proxy keeps the connection.
const FORGE_PROGRESS = 15
# Largest pack that a forge push may send to the service (forge.nuon
# `pack_max` for the hook, `forge serve --pack-max` for the service).
const FORGE_PACK_MAX = 1GiB

def parse-cmds [input: string] {
  $input | lines | where ($it | is-not-empty) | each { split row " " } | each {|p| {old: $p.0, new: $p.1, ref: $p.2} }
}

# AGit refs: the forge's proc-receive makes or updates the pull request.
def is-agit [ref: string] { ($ref | str starts-with "refs/for/") or ($ref | str starts-with "refs/pull/") }

# Forgejo REST GET with the hook token.
def forge-api [c: record, path: string] {
  let tok = open --raw $c.token | str trim
  let r = http get --full --allow-errors -H [Authorization $"token ($tok)"] $"($c.url)api/v1/($path)"
  if $r.status != 200 { error make {msg: $"forge API ($path): HTTP ($r.status)"} }
  $r.body
}

# Test hook for the e2e (isolation): if AUDIENCE_MIRROR_FORGE_PROBE names
# a file, report whether this forge-side process can read it.
def forge-probe [] {
  let p = $env.AUDIENCE_MIRROR_FORGE_PROBE? | default ""
  if $p == "" { return }
  let ok = try { open --raw $p | ignore; true } catch { false }
  print -e $"forge: probe: (if $ok { 'readable' } else { 'denied' })"
}

# Forgejo's own pre-receive check. Forgejo runs every hook of
# `pre-receive.d` and does not stop at the first failure, so the layer
# hook runs it first and stops before any side effect when it fails.
def forgejo-check [input: string] {
  let hooks = ^git config --get core.hooksPath | complete | get stdout | str trim
  if $hooks == "" { print -e "forge: refused: core.hooksPath is not set (not a Forgejo push?)"; exit 1 }
  let g = $input | ^($hooks | path join pre-receive.d gitea) | complete
  if $g.exit_code != 0 {
    print -e ($g.stdout + $g.stderr | str trim)
    print -e "forge: Forgejo's own check refused the push; the layer hook did nothing"
    exit 1
  }
}

# A Forgejo merge of pull request id `pr`: the pull request, and the
# approvers of the pushed commit (APPROVED, not dismissed, at that commit,
# not the poster).
def forge-pr [c: record, pr: int, mine: list] {
  if ($mine | length) != 1 or not ($mine.0.ref | str starts-with "refs/heads/layer/") {
    print -e "forge: refused: a merge must move one layer ref"
    exit 1
  }
  let x = $mine.0
  mut found = []
  for page in 1..20 {
    let ps = forge-api $c $"repos/($c.repo)/pulls?state=open&limit=50&page=($page)"
    $found = $ps | where id == $pr
    if ($found | is-not-empty) or ($ps | length) < 50 { break }
  }
  if ($found | is-empty) { print -e $"forge: refused: pull request id ($pr) not found"; exit 1 }
  let p = $found.0
  let reviews = forge-api $c $"repos/($c.repo)/pulls/($p.number)/reviews?limit=50"
  let ok = $reviews | where {|v| $v.state == APPROVED and not ($v.dismissed? | default false) and $v.commit_id == $x.new and $v.user.id != $p.user.id }
  {
    kind: merge
    pr: {number: $p.number, base: $p.base.ref, head: $p.head.sha, poster: {id: $p.user.id, login: $p.user.login}}
    approvers: ($ok | each {|v| {id: $v.user.id, login: $v.user.login} } | uniq-by id)
  }
}

# Pack the objects of the pushed commits that the layer refs of the forge
# repo do not have, from the push quarantine (the hook env). The service
# never reads the forge repo for them. Returns the pack file, or null.
def forge-pack [cmds: list, file: path] {
  let news = $cmds | where new != $ZERO | get new
  if ($news | is-empty) { return null }
  let tips = ^git for-each-ref '--format=%(objectname)' refs/heads/layer | lines
  let olds = $cmds | where old != $ZERO | get old
  let revs = $news ++ ($tips ++ $olds | uniq | each {|t| $"^($t)" })
  $revs | str join "\n" | ^git pack-objects --revs --stdout -q | save --raw --force $file
  $file
}

# Send one request to the mirror service and wait for its answer
# ({code, stderr}). A request that `serve` has not taken in time is
# withdrawn. A taken request is waited for at most `wait_max` seconds:
# the service may push to the upstream, so after that the result is not
# known. The hook then refuses (pre-receive) and leaves `req/<id>.timeout`
# in the spool, which `health --spool` reports until an operator removes
# it.
def forge-send [c: record, req: record, pack: any] {
  let sp = $c.spool
  let hb = $sp | path join heartbeat
  let alive = ($hb | path exists) and ((date now) - (ls $hb | get 0.modified)) < $FORGE_HEARTBEAT_MAX
  if not $alive {
    if $pack != null { rm -f $pack }
    return {code: 1, stderr: "forge: refused: the mirror service does not run (no heartbeat)"}
  }
  let id = $req.id
  if $pack != null { mv --force $pack ($sp | path join req $"($id).pack") }
  let rq = $sp | path join req $"($id).nuon"
  $req | to nuon | save --force $"($rq).tmp"
  mv --force $"($rq).tmp" $rq
  let res = $sp | path join res $"($id).nuon"
  let wait_max = $c.wait_max? | default $FORGE_WAIT_MAX | into int
  let every = $c.progress? | default $FORGE_PROGRESS | into int | into duration --unit sec
  let t0 = date now
  mut taken: any = null
  mut told = $t0
  loop {
    if ($res | path exists) { return (open $res) }
    let now = date now
    if ($rq | path exists) {
      if ($now - $t0) > $FORGE_TAKE_TIMEOUT and (^rm $rq | complete).exit_code == 0 {
        rm -f ($sp | path join req $"($id).pack")
        return {code: 1, stderr: $"forge: refused: the mirror service did not take the request in ($FORGE_TAKE_TIMEOUT / 1sec) s \(busy or stopped\). Push again later."}
      }
    } else if $taken == null {
      $taken = $now
    } else if ($now - $taken) > ($wait_max * 1sec) {
      touch ($sp | path join req $"($id).timeout")
      # An answer that came at the last moment wins over the refusal.
      if ($res | path exists) {
        rm -f ($sp | path join req $"($id).timeout")
        return (open $res)
      }
      let text = if $req.kind == post-receive {
        $"forge: no answer from the mirror service in ($wait_max) s \(request ($id)\). The forge has this change. The refresh of the mirrors can be incomplete: health shows it."
      } else {
        $"forge: refused: no answer from the mirror service in ($wait_max) s \(request ($id)\). The upstream can have this change. Check the upstream before you push again."
      }
      return {code: 1, stderr: $text}
    }
    if ($now - $told) > $every {
      print -e $"forge: waiting for the mirror service \((($now - $t0) / 1sec | math round) s\)"
      $told = $now
    }
    sleep 50ms
  }
}

# Forge-side hook (the forge OS user). A direct push to a layer ref and a
# merge of a pull request go to the mirror service; AGit refs stay with the
# forge. The post-receive waits for the refresh (M1). A push of the mirror
# bot (`bot` in forge.nuon, matched on the forge user ID) is a refresh of
# the service: it sends no request, because that refresh holds its locks
# while it pushes and a request would wait for it. After a delete by the
# bot, the post-receive runs the gc (`forge-gc`).
def "main forge hook" [
  name: string # pre-receive or post-receive
  conf: path # forge.nuon of the forge side
] {
  $env.AUDIENCE_MIRROR_SIDE = "forge"
  let input = $in
  let c = open $conf
  let bot = try { $c.bot? | default 0 | into int } catch { 0 }
  if $bot <= 0 { print -e "forge: refused: forge.nuon has no bot (the forge user ID of the mirror bot)"; exit 1 }
  if $name == pre-receive { forgejo-check $input }
  let pusher = {id: ($env.GITEA_PUSHER_ID? | default "0" | into int), login: ($env.GITEA_PUSHER_NAME? | default "")}
  if $pusher.id == $bot {
    if $name == post-receive and (parse-cmds $input | any {|x| $x.new == $ZERO }) { forge-gc $c }
    return
  }
  forge-probe
  let cmds = parse-cmds $input
  if $name == post-receive and ($cmds | any {|x| (is-agit $x.ref) and $x.new != $ZERO }) { forge-agit-revoked $c $cmds }
  let mine = $cmds | where {|x| not (is-agit $x.ref) }
  if ($mine | is-empty) { return }
  let pr = $env.GITEA_PR_ID? | default "0" | into int
  let id = $"($nu.pid)-(random chars --length 16)"
  let req = if $name == post-receive { {kind: post-receive} } else if $pr == 0 { {kind: push} } else { forge-pr $c $pr $mine }
  let req = $req | merge {id: $id, audience: $c.audience, cmds: $mine, pusher: $pusher}
  let pack = if $name == pre-receive { forge-pack $mine ($c.spool | path join req $"($id).pack.tmp") } else { null }
  let pack_max = $c.pack_max? | default $FORGE_PACK_MAX | into filesize
  if $pack != null and (ls $pack | get 0.size) > $pack_max {
    rm -f $pack
    print -e $"forge: refused: the push sends more than ($pack_max) of new objects. Split the push."
    exit 1
  }
  let r = forge-send $c $req $pack
  if ($r.stderr | is-not-empty) { print -e $r.stderr }
  if $r.code != 0 and $name == pre-receive { exit 1 }
}

# The gc of the forge repo after the bot deleted a layer ref (the layer
# left the allowlist): the pull request refs of each gone layer ref go
# (`forge-drop-revoked`), then the objects that no ref reaches leave at
# once, in the forge's own repo, before the bot push returns. The service
# checks the line "forge: gc: done"; an error before it fails the refresh.
# A tag that reaches them keeps them (docs/review-forge.md §6).
def forge-gc [c: record] {
  let r = with-lock (forge-review-lock) {
    let gone = forge-drop-revoked $c sweep
    {gone: $gone, e: (^git reflog expire --expire=now --all | complete), g: (^git gc -q --prune=now | complete)}
  }
  for p in $r.gone { print -e $"forge: revoked: deleted ($p)" }
  if $r.e.exit_code == 0 and $r.g.exit_code == 0 {
    print -e "forge: gc: done"
  } else {
    print -e $"forge: gc: failed: ($r.e.stderr | str trim) ($r.g.stderr | str trim)"
  }
}

# An AGit push next to a revocation. Forgejo checks the base of a pull
# request and then writes `refs/pull/<n>/head`; a bot delete of that base
# and its `forge-gc` can run in between. So the post-receive of an AGit
# push takes the lock of `forge-gc` and deletes the refs of each pull
# request of this push (`cmds`: by number, or by head commit) whose base
# layer ref is gone, then runs the gc: either `forge-gc` saw the ref, or
# this check sees the gone base. Other pull requests stay: a base that a
# user deleted through the API (no hook) comes back at the next refresh.
def forge-agit-revoked [c: record, cmds: list] {
  wait-point (^git rev-parse --absolute-git-dir | str trim) agit-post-receive
  let mine = $cmds | where {|x| (is-agit $x.ref) and $x.new != $ZERO }
  let gone = with-lock (forge-review-lock) {
    let gone = forge-drop-revoked $c recheck --heads ($mine | get new) --pulls ($mine | get ref)
    if ($gone | is-not-empty) {
      ^git reflog expire --expire=now --all
      ^git gc -q --prune=now
    }
    $gone
  }
  for p in $gone { print -e $"forge: ($p): its layer left this repo during the push; deleted" }
}

# The lock of the pull request refs of the forge repo (forge side; the
# service never sees it). Taken only by `forge-gc` and
# `forge-agit-revoked`, which hold no other lock.
def forge-review-lock [] { ^git rev-parse --absolute-git-dir | str trim | path join layer-locks review }

# Delete the refs `refs/pull/<n>/*` of each pull request whose base is a
# layer ref that the forge repo no longer has. The base comes from the
# forge API (read token); a pull request that the API does not list stays.
# With `--heads`/`--pulls`, only the pull requests with one of these head
# commits or refs. Call it with `forge-review-lock` held. Returns the refs
# deleted. `point`: the e2e test file `test-skip-<point>` lists pull
# request numbers that this call leaves alone (it forces a race).
def forge-drop-revoked [c: record, point: string, --heads: list, --pulls: list] {
  let refs = ^git for-each-ref '--format=%(refname) %(objectname)' refs/pull | lines | parse "{ref} {oid}"
  | insert n {|r| $r.ref | parse --regex '^refs/pull/(?<n>[0-9]+)/' | get -o 0.n }
  | where n != null
  if ($refs | is-empty) { return [] }
  let have = ^git for-each-ref '--format=%(refname)' refs/heads/layer | lines
  mut prs = []
  for page in 1..1000 {
    let ps = forge-api $c $"repos/($c.repo)/pulls?state=all&limit=50&page=($page)"
    # A pull request with no base in the answer is left alone; a closed
    # one whose head ref went has no head.
    $prs = $prs ++ ($ps | where {|p| ($p.base?.ref? | is-not-empty) } | each {|p| {n: ($p.number | into string), base: $"refs/heads/($p.base.ref)", head: ($p.head?.sha? | default "")} })
    if ($ps | length) < 50 { break }
  }
  let prs = if $heads == null { $prs } else {
    let named = $refs | where ref in $pulls | get n
    $prs | where {|p| $p.head in $heads or $p.n in $named }
  }
  let skip_file = ^git rev-parse --absolute-git-dir | str trim | path join $"test-skip-($point)"
  let skip = if ($skip_file | path exists) { open --raw $skip_file | split row -r '\s+' | compact --empty } else { [] }
  let gone = $refs | where {|r|
    let b = $prs | where n == $r.n | get -o 0.base
    $b != null and ($b starts-with "refs/heads/layer/") and $b not-in $have and $r.n not-in $skip
  }
  for r in $gone { ^git update-ref -d $r.ref $r.oid }
  $gone | get ref
}

# Write the forge-side shims into the forge repo: `hooks/<name>.d/layer`
# for pre-receive and post-receive.
def "main forge install" [
  --repo: path # The forge repo (made by the forge; the forge side writes the shims)
  --conf: path # forge.nuon of the forge side
] {
  for name in [pre-receive post-receive] {
    let d = $repo | path join hooks $"($name).d"
    mkdir $d
    let f = $d | path join layer
    $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($env.CURRENT_FILE)' forge hook ($name) '($conf | path expand)'\n" | save --force $f
    chmod +x $f
  }
}

# The mirror service of a forge: take each request of the spool and run
# `forge handle` for it, one process per request (in parallel), in a clean
# environment (`clean-env`: PATH of this process, HOME and git config of
# the state, nothing else). One `serve` per spool (`serve.lock`). Requests
# left in `work/` by a killed `serve` are answered with a refusal, never
# run again. The file `stop` in the spool ends it. A thread keeps the lock
# fresh (`lock-keep`) for as long as the process lives, so no second
# `serve` replaces a live one, also a hung one: `health` reports that by
# the age of `heartbeat`, which only the loop touches. The loop checks
# each second that the lock is still its own, and stops if not. At most
# `--jobs` handlers run at once; further requests wait in `req/`, and the
# hook withdraws one that is not taken in time. A pack over `--pack-max`
# is refused before the import.
def "main forge serve" [
  --state: path # State directory
  --spool: path # Spool directory shared with the forge side
  --poll: duration = 50ms # Poll interval
  --jobs: int = 4 # Most `forge handle` processes at once
  --pack-max: filesize # Largest pack of a request (default 1GiB)
] {
  let state = $state | path expand
  let sp = $spool | path expand
  let pack_max = $pack_max | default $FORGE_PACK_MAX
  if $jobs < 1 { error make {msg: "forge serve: --jobs must be 1 or more"} }
  for d in [req work res] { mkdir ($sp | path join $d) }
  let lock = $sp | path join serve.lock
  let me = lock-try $lock (holder-prefix) 0
  if $me == null { error make {msg: $"another forge serve holds ($lock)"} }
  let k = lock-keep $lock $me
  for f in (glob ($sp | path join work "*.nuon")) {
    let id = $f | path basename | str replace ".nuon" ""
    forge-answer $sp $id {code: 1, stderr: "mirror: forge: the mirror service stopped during this request; check the upstream before you push again"}
  }
  let script = $env.CURRENT_FILE
  let envs = clean-env $state {}
  mut swept = date now
  mut checked = date now
  loop {
    touch ($sp | path join heartbeat)
    if ($sp | path join stop | path exists) { rm -f ($sp | path join stop); break }
    if ((date now) - $checked) > 1sec {
      if not (lock-held $lock $me) { error make {msg: $"forge serve: another process took over ($lock); stopped"} }
      $checked = date now
    }
    for f in (glob ($sp | path join req "*.nuon")) {
      if (job list | where description? == handle | length) >= $jobs { break }
      let id = $f | path basename | str replace ".nuon" ""
      let w = $sp | path join work $"($id).nuon"
      if (^mv $f $w | complete).exit_code != 0 { continue }
      let pk = $sp | path join req $"($id).pack"
      let wp = $sp | path join work $"($id).pack"
      if ($pk | path expand --no-symlink | path type) != null and (^mv $pk $wp | complete).exit_code != 0 {
        rm -f $pk
        forge-answer $sp $id {code: 1, stderr: "mirror: forge: refused: the mirror service could not take the pack of the request. Push again."}
        continue
      }
      # The spool is forge data: only regular files of a sane size (no
      # symlink to a state file, no FIFO).
      let bad = [$w $wp] | where {|p| ($p | path expand --no-symlink | path type) not-in [null file] }
      if ($bad | is-not-empty) or (ls $w | get 0.size) > 1MB {
        forge-answer $sp $id {code: 1, stderr: "mirror: forge: refused: the request is not a regular file of a sane size"}
        continue
      }
      if ($wp | path exists) and (ls $wp | get 0.size) > $pack_max {
        forge-answer $sp $id {code: 1, stderr: $"mirror: forge: refused: the pack of the push is larger than ($pack_max). Split the push."}
        continue
      }
      print -e $"forge serve: request ($id)"
      job spawn --description handle {
        let r = ^env -i ...$envs $nu.current-exe $script forge handle --state $state $w | complete
        forge-answer $sp $id {code: $r.exit_code, stderr: ($r.stderr | str trim)}
      } | ignore
    }
    if ((date now) - $swept) > 10sec {
      ls ($sp | path join res) | where {|r| ((date now) - $r.modified) > 2min } | each {|r| rm -f $r.name } | ignore
      $swept = date now
    }
    sleep $poll
  }
  lock-release $lock $me $k
}

def forge-answer [sp: path, id: string, r: record] {
  if ($sp | path join req $"($id).timeout" | path exists) {
    print -e $"forge serve: request ($id): exit ($r.code) after the hook stopped waiting \(req/($id).timeout\)"
  }
  let f = $sp | path join res $"($id).nuon"
  $r | to nuon | save --force $"($f).tmp"
  mv --force $"($f).tmp" $f
  rm -f ($sp | path join work $"($id).nuon") ($sp | path join work $"($id).pack")
}

# The mirror user of a forge user {id, login}: the users.tsv row with that
# `forge_id`. Returns {user} or {error}. A login that differs from the row
# (a rename) is refused.
def forge-user [state: path, who: record] {
  guard-state
  let id = try { $who.id | into int } catch { 0 }
  if $id <= 0 { return {error: "no forge user ID (an internal or deploy-key push)"} }
  let rows = open ($state | path join users.tsv)
  if "forge_id" not-in ($rows | columns) { return {error: "users.tsv has no forge_id column"} }
  let row = $rows | where {|r| ($r.forge_id | default "" | into string) == ($id | into string) }
  if ($row | is-empty) { return {error: $"unknown forge user ID ($id) \(login ($who.login)\)"} }
  if $row.0.user != $who.login {
    return {error: $"forge user ID ($id) is now ($who.login), users.tsv names ($row.0.user): renames are refused"}
  }
  {user: $row.0.user}
}

# Index the pack of a request into the builder (fsck checks, no hook) and
# keep each pushed commit with a private ref. Returns the keep refs, one
# per command ("" for a delete).
def forge-import [state: path, pack: path, cmds: list] {
  let b = builder $state
  if ($pack | path exists) {
    let r = open --raw $pack | ^git -C $b index-pack --stdin --strict | complete
    if $r.exit_code != 0 { error make {msg: $"the pushed pack is not valid: ($r.stderr | lines | first 1 | str join)"} }
  }
  $cmds | each {|x|
    if $x.new == $ZERO { "" } else {
      let c = ^git -C $b rev-list --objects $x.new --not --all | complete
      if $c.exit_code != 0 { error make {msg: $"($x.ref): the mirror service lacks objects of the push; fetch and push again"} }
      let k = $"refs/pushback-in/($nu.pid)-(random int 0..1000000000)"
      ^git -C $b update-ref $k $x.new
      $k
    }
  }
}

# One line of `review/forge.tsv`: `time audience pr author merger
# approvers head result`.
def forge-log [state: path, audience: string, pr: int, author: string, merger: string, approvers: list, head: string, result: string] {
  let dir = $state | path join review
  mkdir $dir
  let at = date now | date to-timezone UTC | format date "%Y-%m-%dT%H:%M:%SZ"
  $"($at)\t($audience)\t($pr)\t($author)\t($merger)\t($approvers | str join ',')\t($head)\t($result)\n" | save --append ($dir | path join forge.tsv)
}

def valid-cmds [cmds: list] {
  $cmds | all {|x| ($x.old? | default "") =~ '^[0-9a-f]{40}$' and ($x.new? | default "") =~ '^[0-9a-f]{40}$' and ($x.ref? | default "") =~ '^refs/[A-Za-z0-9._/-]+$' and not ($x.ref | str contains "..") }
}

# The merge of a forge pull request (service side). As the (a2) merge:
# the merger is the author or an owner of the layer; `merge-policy` with
# the approvers of the pushed commit; trusted CI and the push-back with the
# author's identity. The inflight marker names the layer ref, the ref that
# the forge's receive-pack sets (a refresh between the upstream push and
# that update must leave it).
def forge-merge [state: path, a: record, q: record, keeps: list] {
  let n = $q.pr.number | into int
  let label = $"refs/pull/($n)/head"
  if ($q.cmds | length) != 1 { return (refuse $label "a merge must move one layer ref") }
  let x = $q.cmds.0
  if $x.new != $q.pr.head or $x.ref != $"refs/heads/($q.pr.base)" {
    return (refuse $label "the merge must be a fast-forward of the layer ref to the head of the pull request")
  }
  let author = forge-user $state $q.pr.poster
  let merger = forge-user $state $q.pusher
  if ($author.error? | is-not-empty) { return (refuse $label $"author: ($author.error)") }
  if ($merger.error? | is-not-empty) { return (refuse $label $"merger: ($merger.error)") }
  let mapped = $q.approvers | each {|v| forge-user $state $v | insert login $v.login }
  for v in ($mapped | where {|m| $m.error? | is-not-empty }) { print -e $"mirror: forge: the approval of ($v.login) does not count: ($v.error)" }
  let approvers = $mapped | where {|m| $m.error? | is-empty } | get -o user | default []
  let lb = layer-branch $state $x.ref
  if $lb == null { return (refuse $label "the branch of the pull request is not mirrored") }
  let flt = $"refs/filtered/($lb.id)/heads/($lb.branch)"
  let errs = merge-policy $state $a (builder $state) $merger.user $author.user $flt $lb $x.new $approvers
  if ($errs | is-not-empty) {
    forge-log $state $a.name $n $author.user $merger.user $approvers $x.new "refused"
    return {errors: ($errs | each {|m| $"($label): ($m)" }), refresh: false}
  }
  let ci = {|up, cand| review-ci $state $a $label $author.user $up $cand }
  let r = push-back $state $a.name $a.mirror $author.user {} $x.old $x.new $x.ref --ci $ci --imported $keeps.0
  forge-log $state $a.name $n $author.user $merger.user $approvers $x.new (if ($r.errors | is-empty) { "merged" } else { "refused" })
  $r
}

# Run one spool request (started by `serve`). Prints the messages for the
# forge user; exit 1 refuses the push.
def "main forge handle" [
  --state: path # State directory
  req: path # The request file in the spool's `work/`
] {
  let state = $state | path expand
  pause-point $state forge-handle-start
  hide-env --ignore-errors ...($env | columns | where {|k| ($k starts-with GIT_) or ($k starts-with GITEA_) or $k in $FORGE_ENV })
  let q = open $req
  let a = config $state | get audiences | where name == ($q.audience? | default "") | get -o 0
  if $a == null or not ($a.forge? | default false) { print -e "mirror: forge: refused: the audience has no forge"; exit 1 }
  if not (valid-cmds ($q.cmds? | default [])) { print -e "mirror: forge: refused: malformed request"; exit 1 }
  let cmds = $q.cmds
  if $q.kind == post-receive {
    post-receive-refresh $state $a.mirror ($cmds | each {|x| {new: $x.new, ref: $x.ref} })
    return
  }
  let pack = $req | str replace --regex '\.nuon$' '.pack'
  let keeps = try { forge-import $state $pack $cmds } catch {|e| print -e $"mirror: ($e.msg)"; exit 1 }
  let rs = if $q.kind == merge {
    [(forge-merge $state $a $q $keeps)]
  } else if $q.kind == push {
    let who = forge-user $state $q.pusher
    if ($who.error? | is-not-empty) {
      [(refuse "push" $who.error)]
    } else {
      $cmds | enumerate | each {|e|
        let x = $e.item
        if not ($x.ref | str starts-with "refs/heads/layer/") {
          refuse $x.ref "only layer refs; for review open a pull request: git push origin HEAD:refs/for/<layer ref without refs/heads/>/<topic>"
        } else {
          push-back $state $a.name $a.mirror $who.user {} $x.old $x.new $x.ref --imported ($keeps | get $e.index)
        }
      }
    }
  } else {
    [(refuse "request" $"unknown kind ($q.kind)")]
  }
  let b = builder $state
  for k in ($keeps | where ($it | is-not-empty)) { ^git -C $b update-ref -d $k | complete | ignore }
  if not (receive-end $state $a.mirror ($cmds | get ref) $rs) { exit 1 }
}

# Health (`health`, docs/secret-layers.md §8.2 Operations). Read only: no
# lock, no mkdir, no write, no fetch, no call to a forge. It does not use
# `inflight` (deletes old markers) or `mirror-refs` of a forge (`clean-env`
# writes). It prints no upstream commit ID and never reads ci-notify.tsv,
# filtered/ or forge/*.token.

# Test hook files that change the behavior of the service.
const TEST_FILES = [test-no-recheck test-pause test-delay test-refresh-hold test-trace test-mark-ref test-fail-round]

# Printable text: a control character of user or forge data becomes "?".
def printable [s: any] { $s | into string | str replace --all --regex '[\x00-\x1f\x7f]' '?' }

def health-item [severity: string, check: string, subject: any, detail: any] {
  {severity: $severity, check: $check, subject: (printable $subject), detail: (printable $detail)}
}

def age-s [t: datetime] { ((date now) - $t) / 1sec | math floor }

# Entries of a directory, symlinks not followed, as {name, type,
# modified}; [] if it is not a directory (or vanishes meanwhile).
def entries [dir: path] {
  if ($dir | path type) != dir { return [] }
  try { ls -a $dir | select name type modified } catch { [] }
}

# Locks with a live holder, as their file names (`refresh.main`).
def live-locks [state: path] {
  lock-names (locks $state) | where chain | each {|l|
    let s = lock-state ((locks $state) | path join $l.name)
    if $s.holder not-in [null free] and (stale-reason $s.path $s.holder) == null { $l.name }
  } | compact
}

# The names in a lock directory: one row {name, chain: true} per lock
# chain (`<name>@<n>`), and {name, chain: false} for each other entry (a
# lock of an older version, or a file that is no lock).
def lock-names [dir: path] {
  entries $dir | each {|e|
    let b = $e.name | path basename
    let m = $b | parse --regex '^(?<name>.+)@[0-9]+$'
    if ($m | is-empty) { {name: $b, chain: false} } else { {name: $m.0.name, chain: true} }
  } | uniq
}

# Pending refresh scopes (`all`, `branch.<enc branch>`).
def pending-scopes [state: path] {
  entries ($state | path join refresh-req) | where type == dir | where {|d| entries $d.name | is-not-empty } | get name | each { path basename }
}

# Per audience and mirrored branch: the upstream commit that the last
# successful round pushed to the mirror (`refreshed-save`) against the
# upstream tip. `behind`: commits of the tip that the mirror lacks (at most
# 10000). `lag_s`: seconds since the upstream ref changed (mtime of its
# loose ref file: the last push, server time; else the round's time).
# Returns {rows, items}.
def health-mirrors [state: path, cfg: record, max_lag: int, busy: record] {
  let up = $cfg.upstream
  let pats = branch-patterns $cfg | each {|p| pattern-regex $p }
  let heads = ^git -C $up for-each-ref '--format=%(refname:lstrip=2) %(objectname)' refs/heads | lines | parse "{branch} {oid}" | where {|h| $pats | any {|x| $h.branch =~ $x } }
  let bs = $heads.branch | append (branches $state) | uniq
  let main_file = refreshed-file $state main
  let main_rec = if ($main_file | path exists) { try { open $main_file } catch { null } } else { null }
  mut rows = []
  mut items = []
  for br in $bs {
    let f = refreshed-file $state $br
    let rec = if ($f | path exists) { try { open $f } catch { null } } else { {} }
    if $rec == null {
      $items = $items | append (health-item action refresh $br $"($f | path basename) in refreshed/ cannot be read; run refresh")
      continue
    }
    let tip = $heads | where branch == $br | get -o 0.oid
    let active = ("refresh" in $busy.locks) or ($"refresh.(enc $br)" in $busy.locks) or ("all" in $busy.scopes) or ($"branch.(enc $br)" in $busy.scopes)
    for a in $cfg.audiences {
      let e = $rec | get -o $a.name
      let at = if $e == null { null } else { $e.at * 1_000_000_000 | into datetime }
      let row = {audience: $a.name, branch: $br, refreshed: $at, behind: null, lag_s: null, status: ok}
      if $tip == null {
        let sev = if $active { "notice" } else { "action" }
        $items = $items | append (health-item $sev refresh $"($a.name) ($br)" "the upstream deleted the branch; the mirror still has it (run refresh)")
        $rows = $rows | append ($row | update status deleted)
        continue
      }
      if $e == null {
        let sev = if $active { "notice" } else { "action" }
        $items = $items | append (health-item $sev refresh $"($a.name) ($br)" "no successful refresh recorded (new audience, branch or state: run refresh)")
        $rows = $rows | append ($row | update status "no record")
        continue
      }
      let acl_active = ("refresh" in $busy.locks) or ("refresh.main" in $busy.locks) or ($"refresh.(enc $br)" in $busy.locks)
      let lag_acl = if $br == main { null } else { acl-lag $up $e ($main_rec | get -o $a.name) $max_lag $acl_active }
      let row = if $lag_acl == null { $row } else {
        $items = $items | append (health-item $lag_acl.sev refresh $"($a.name) ($br)" $"applied an older layer set of main than the mirror of main \(it can still serve a layer that main closed\) for ($lag_acl.lag) s \(max ($max_lag) s\); run refresh")
        $row | update status "acl behind"
      }
      if $e.upstream == $tip { $rows = $rows | append $row; continue }
      let known = (^git -C $up cat-file -e $"($e.upstream)^{commit}" | complete).exit_code == 0
      let ff = $known and (^git -C $up merge-base --is-ancestor $e.upstream $tip | complete).exit_code == 0
      let behind = if $known { ^git -C $up rev-list --count --max-count=10000 $"($e.upstream)..($tip)" | str trim | into int } else { null }
      # A moved ref of the files backend is a loose file; else (reftable)
      # the round's time, an upper bound: no action while a round may run.
      let ref_file = $up | path join refs heads $br
      let loose = ($ref_file | path type) == file
      let since = if $loose { ls $ref_file | get 0.modified } else { $at }
      let lag = [0 (age-s $since)] | math max
      let what = if not $known { "reflects a commit that the upstream no longer has" } else if not $ff { $"behind ($behind) commit\(s\); the upstream branch was rewritten" } else { $"behind ($behind) commit\(s\)" }
      let sev = if $lag >= $max_lag and ($loose or not $active) { "action" } else { "notice" }
      $items = $items | append (health-item $sev refresh $"($a.name) ($br)" $"($what) for ($lag) s \(max ($max_lag) s\); last refresh ($at | format date '%Y-%m-%dT%H:%M:%S%z')")
      $rows = $rows | append ($row | merge {behind: $behind, lag_s: $lag, status: behind})
    }
  }
  {rows: $rows, items: $items}
}

# The ACL lag of a branch other than `main`: its record `e` against the
# record `m` of `main` for the same audience. A round of the branch gates
# its layers by the layers on `main` (`plan`); if it applied another set
# than the last round of `main` (`acl`), it can still serve a layer that
# `main` closed. Lag: seconds since `main` took its set (`acl_at`). No
# item if `main` has no set recorded (its row shows that), or if the round
# read a newer `main` than the record of `main` (`main` lags; its row
# shows that). A record from before this check has no `acl`: it counts as
# another set. Returns null or {sev, lag}.
def acl-lag [up: path, e: record, m: any, max_lag: int, active: bool] {
  let want = $m | get -o acl
  if $want == null or ($e | get -o acl) == $want { return null }
  let read = $e | get -o main
  if $read != null and $read != $m.upstream and (is-ancestor $up $m.upstream $read) { return null }
  let lag = [0 ((now-s) - ($m | get -o acl_at | default (now-s)))] | math max
  {sev: (if $lag >= $max_lag and not $active { "action" } else { "notice" }), lag: $lag}
}

# Each layer ref of a mirror (not a forge) against its filtered ref in the
# builder. A difference while a round, a push-back or a push to the mirror
# may run is a notice; else the round that should repair it did not run.
# Prints only the mirror ref.
def health-drift [state: path, cfg: record, busy: record, marks: list] {
  let b = builder $state
  let want = ^git -C $b for-each-ref '--format=%(refname) %(objectname)' refs/filtered | lines | parse "{ref} {oid}"
  let known = branches $state
  $cfg.audiences | where {|a| not (is-forge $a) } | each {|a|
    git-mirror $a.mirror for-each-ref '--format=%(refname) %(objectname)' refs/heads/layer | lines | parse "{ref} {oid}" | each {|r|
      let br = ref-branch $r.ref $known
      let src = if $br == null { null } else { $"refs/filtered/(ref-id $r.ref $br)/heads/($br)" }
      let oid = $want | where ref == $src | get -o 0.oid
      if $oid == $r.oid { null } else {
        let active = $br != null and (($"refresh.(enc $br)" in $busy.locks) or ($"branch.(enc $br)" in $busy.locks) or ("refresh" in $busy.locks) or ($"mirror.(enc $a.name)" in $busy.locks) or ($"branch.(enc $br)" in $busy.scopes) or ("all" in $busy.scopes) or ($marks | any {|m| $m.mirror == $a.mirror and $m.ref == $r.ref }))
        let why = if $br == null { "belongs to no mirrored branch" } else if $oid == null { "has no filtered history in the builder" } else { "differs from the filtered history of the builder" }
        health-item (if $active { "notice" } else { "action" }) drift $"($a.name) ($r.ref | str replace 'refs/heads/' '')" $"the mirror ref ($why); run refresh"
      }
    } | compact
  } | flatten
}

# Locks, inflight markers, refresh requests and test hook files.
def health-state [state: path, max_wait: int] {
  let now = date now
  let locks = lock-names (locks $state) | each {|l|
    let name = $l.name
    if not $l.chain { return (health-item action lock $name "not a lock of this version (a lock chain is <name>@<n>): stop the process of an older version, then remove it") }
    let s = lock-state ((locks $state) | path join $name)
    let h = $s.holder
    if $h in [null free] { return null }
    # Stale (dead, or not refreshed for the timeout): the next waiter
    # takes it over, so it heals itself. Held for longer than the timeout
    # and still refreshed: a live holder keeps it, and nobody takes it
    # over, also when it hangs.
    let why = stale-reason $s.path $h
    let hold = parse-holder $h
    let age = (now-s) - ($hold.since? | default "0" | into int)
    if $why != null {
      health-item notice lock $name $"stale: ($why); the next waiter takes it over \(a killed holder: check its log\)"
    } else if $age > (lock-timeout) {
      health-item action lock $name $"held by pid ($hold.pid? | default '?') for ($age) s, over the timeout of (lock-timeout) s; it keeps the lock: the holder hangs or runs long"
    } else if $age > 60 {
      health-item notice lock $name $"held by pid ($hold.pid? | default '?') for ($age) s \(timeout (lock-timeout) s\)"
    }
  } | compact
  let timeout = $env.AUDIENCE_MIRROR_INFLIGHT_TIMEOUT? | default $INFLIGHT_TIMEOUT | into int
  let marks = entries ($state | path join inflight) | each {|e|
    let m = try { open --raw $e.name | from nuon } catch { null }
    if $m == null { {mirror: "", ref: "", age: (age-s $e.modified), bad: true} } else { {mirror: $m.mirror, ref: $m.ref, age: ((now-s) - $m.since), bad: false} }
  }
  let inflight = $marks | where {|m| $m.bad or $m.age > $timeout } | each {|m|
    let subject = if $m.bad { "unreadable marker" } else { $"($m.mirror | path basename) ($m.ref | str replace 'refs/heads/' '')" }
    health-item notice inflight $subject $"left for ($m.age) s by a push-back that died; the next refresh ignores it"
  }
  let reqs = entries ($state | path join refresh-req) | where type == dir | each {|d|
    entries $d.name | each {|f|
      let age = age-s $f.modified
      if $age <= $max_wait * 60 { return null }
      let pid = $f.name | path basename | split row "-" | first | into int
      let scope = $d.name | path basename
      if (proc-alive $pid) {
        health-item action request $scope $"pid ($pid) waits for a refresh for ($age) s; a round does not finish \(see the locks and the refresh log\)"
      } else {
        health-item notice request $scope $"left for ($age) s by pid ($pid), which does not run; the next round removes it"
      }
    } | compact
  } | flatten
  let tests = entries $state | where {|e| let n = $e.name | path basename; $n in $TEST_FILES or ($n starts-with "test-wait.") } | each {|e|
    health-item action test ($e.name | path basename) "a test hook file changes the service; remove it"
  }
  {items: ($locks ++ $inflight ++ $reqs ++ $tests), marks: ($marks | where {|m| not $m.bad and $m.age <= $timeout })}
}

# Review state of each mirror that is not a forge.
def health-review [state: path, cfg: record, busy: record, since: datetime, gc_days: int] {
  let ci = ci-rows $state
  $cfg.audiences | where {|a| not (is-forge $a) } | each {|a|
    let have = git-mirror $a.mirror for-each-ref '--format=%(refname)' refs/heads/layer | lines
    let refs = review-refs $a.mirror
    let topics = $refs | where ($it.ref | str starts-with $REVIEW)
    let locked = $"mirror.(enc $a.name)" in $busy.locks
    let gone = $refs | where {|r| $r.lref != "" and $r.lref not-in $have } | each {|r|
      health-item (if $locked { "notice" } else { "action" }) review $"($a.name) ($r.ref)" "its layer ref is gone: the ref keeps revoked objects; run gc"
    }
    let stale = $topics | each {|t|
      let old = approvals $a.mirror $t.ref | where oid != $t.oid | get user
      if ($old | is-empty) { null } else {
        health-item notice review $"($a.name) ($t.ref)" $"approval\(s\) at an older commit: ($old | str join ', ') \(a push whose post-receive did not finish\)"
      }
    } | compact
    let fails = $ci | where audience == $a.name | group-by --to-table {|r| $"($r.topic) ($r.kind)" } | each {|g| $g.items | last } | where {|r| ($r.result starts-with fail) and ((try { $r.time | into datetime } catch { $since }) >= $since) } | each {|r|
      health-item notice ci $"($a.name) ($r.topic)" $"($r.kind) CI ($r.result) at ($r.time), author ($r.author)"
    }
    let plan = review-gc-plan $state $a ((date now) - ($gc_days * 1day))
    let recs = creator-records $state $a.name
    let old_topics = $plan.drop | where ($it.ref | str starts-with $REVIEW)
    let very_old = $old_topics | any {|t| $recs | where name == (creator-file $state $a.name $t.ref) | any {|r| $r.modified < ((date now) - (2 * $gc_days * 1day)) } }
    let gc = if ($plan.drop | is-empty) and ($plan.lone | is-empty) { [] } else {
      let sev = if $very_old { "action" } else { "notice" }
      let why = if $very_old { $"; some are older than ($gc_days * 2) days: does the review gc timer run?" } else { "" }
      [(health-item $sev review-gc $a.name $"review gc --older-than ($gc_days) would delete ($old_topics | length) topic\(s\), ($plan.drop | length) ref\(s\) in all and ($plan.lone | length) record\(s\)($why)")]
    }
    $gone ++ $stale ++ $fails ++ $gc
  } | flatten
}

# Forge mode: the spool (forge data: only names, types and mtimes, no file
# is opened) and the refused merges of forge.tsv.
def health-forge [state: path, cfg: record, spool: any, since: datetime] {
  let forges = $cfg.audiences | where {|a| is-forge $a }
  let log = $state | path join review forge.tsv
  let refused = if ($log | path exists) {
    open --raw $log | lines | where ($it | is-not-empty) | each {|l| $l | split row "\t" } | where {|c| ($c | length) >= 8 and $c.7 == refused and ((try { $c.0 | into datetime } catch { $since }) >= $since) } | each {|c|
      health-item notice forge $"($c.1) pull ($c.2)" $"merge refused at ($c.0): author ($c.3), merger ($c.4)"
    }
  } else { [] }
  if ($forges | is-empty) and $spool == null { return $refused }
  if $spool == null {
    return ($refused | append (health-item notice forge ($forges | get name | str join ", ") "forge audience: pass --spool to check the mirror service"))
  }
  let sp = $spool | path expand
  mut items = $refused
  for d in [req work res] {
    let p = $sp | path join $d
    if ($p | path type) != dir { $items = $items | append (health-item action forge $"spool ($d)" "not a directory") }
  }
  # serve.lock: a live holder refreshes it (`lock-keep`) and keeps it,
  # also when its loop hangs; only the loop touches the heartbeat.
  let s = lock-state ($sp | path join serve.lock)
  let h = if $s.holder in [null free] { null } else { $s.holder }
  let pid = if $h == null { 0 } else { parse-holder $h | get -o pid | default "0" | into int }
  let why = if $h == null { null } else { stale-reason $s.path $h }
  if $why != null { $items = $items | append (health-item action forge "serve.lock" $"stale: ($why); the next forge serve takes it over") }
  let hb = entries $sp | where ($it.name | path basename) == heartbeat
  let hb_max = ($FORGE_HEARTBEAT_MAX / 1sec) * 4
  let hb_age = if ($hb | is-empty) { null } else { age-s $hb.0.modified }
  if $hb_age == null or $hb_age > $hb_max {
    let what = if $hb_age == null { "no heartbeat" } else { $"no heartbeat for ($hb_age) s" }
    let who = if $h != null and $why == null { $"forge serve pid ($pid) holds serve.lock but hangs: restart it" } else { "forge serve does not run" }
    $items = $items | append (health-item action forge "heartbeat" $"($what): ($who); the forge refuses pushes")
  }
  let take = $FORGE_TAKE_TIMEOUT / 1sec
  for d in [req work] {
    for e in (entries ($sp | path join $d)) {
      let n = $e.name | path basename
      if $e.type != file {
        $items = $items | append (health-item action forge $"($d)/($n)" $"a ($e.type) in the spool: only regular files are valid")
        continue
      }
      let age = age-s $e.modified
      if $d == req and ($n ends-with ".timeout") {
        let id = $n | str replace --regex '\.timeout$' ""
        $items = $items | append (health-item action forge $"req/($n)" $"the hook of request ($id) got no answer in time and told the pusher so \(($age) s ago\). The upstream can have the change: check it and the serve log, then remove this file")
        continue
      }
      if $d == req and ($n ends-with ".pack.tmp") and $age > $take {
        $items = $items | append (health-item notice forge $"req/($n)" $"left for ($age) s by a hook that stopped; remove it")
        continue
      }
      if not ($n ends-with ".nuon") { continue }
      if $d == req and $age > $take {
        $items = $items | append (health-item action forge $"req/($n)" $"not taken for ($age) s: forge serve does not take requests")
      } else if $d == work and $age > (lock-timeout) {
        $items = $items | append (health-item notice forge $"work/($n)" $"in progress for ($age) s")
      }
    }
  }
  $items
}

# Hooks and alternates of each mirror (not a forge): without its hooks a
# push to the mirror does not reach the upstream (no M1).
def health-hooks [state: path, cfg: record] {
  $cfg.audiences | where {|a| not (is-forge $a) } | each {|a|
    let hooks = [pre-receive post-receive] | where {|h|
      let f = $a.mirror | path join hooks $h
      not (($f | path type) == file and (open --raw $f | str contains $"'($state)'"))
    } | each {|h| health-item action hooks $"($a.name) ($h)" "missing, or for another state: run build again" }
    let alt = if ($a.mirror | path join objects info alternates | path exists) { [(health-item action hooks $a.name "the mirror has objects/info/alternates; the service refuses it")] } else { [] }
    $hooks ++ $alt
  } | flatten
}

# What an operator must know to run the mirrors of one state, read only
# (docs/secret-layers.md §8.2 Operations). Run it on the mirror host as
# the operator: the output names audiences, branches, users, topics and
# the layers of each mirror's refs, and counts upstream commits that may
# be in hidden layers. It prints no upstream commit ID. The last line is
# the summary, with counts only. Exit 0: ok (notices allowed); 1: an
# item needs action; 2: a check could not run.
def "main health" [
  --state: path # State directory
  --spool: path # Forge mode: the spool of `forge serve`
  --max-lag: int = 300 # Seconds a mirror may lag behind the upstream before it needs action
  --max-wait: int = 5 # Minutes a refresh request may wait before it needs action
  --since: int = 24 # Hours of CI and forge merge failures to show
  --gc-days: int = 30 # Days of `review gc --older-than` (the timer's value)
  --nuon # Print one NUON record {summary, exit, mirrors, items}
  --quiet # Print only the summary line (also no error text on stderr)
] {
  if $state == null { error make {msg: "health needs --state"} }
  let state = $state | path expand
  let cfg = try {
    if not ($state | path join $MARK | path exists) { error make {msg: "not a mirror state directory"} }
    config $state
  } catch {|e|
    print $"health: error: 0 action\(s\), 0 notice\(s\), 1 error\(s\)"
    if not $quiet { print -e $"health: ($state): ($e.msg)" }
    exit 2
  }
  let since_t = (date now) - ($since * 1hr)
  # A failed check is an `error` item with a fixed text: the error of a
  # git call on the builder could name a hidden layer. The text goes to
  # stderr (not with --quiet).
  let fail = {|check, e|
    if not $quiet { print -e $"health: ($check): ($e.msg)" }
    [(health-item error $check "" "the check failed (see stderr)")]
  }
  let run = {|check, body| try { do $body } catch {|e| do $fail $check $e } }
  let st = try { health-state $state $max_wait } catch {|e| {items: (do $fail state $e), marks: []} }
  let busy = {locks: (live-locks $state), scopes: (pending-scopes $state)}
  let m = try { health-mirrors $state $cfg $max_lag $busy } catch {|e| {rows: [], items: (do $fail refresh $e)} }
  let items = $m.items ++ (do $run drift { health-drift $state $cfg $busy $st.marks }) ++ $st.items ++ (do $run review { health-review $state $cfg $busy $since_t $gc_days }) ++ (do $run forge { health-forge $state $cfg $spool $since_t }) ++ (do $run hooks { health-hooks $state $cfg })
  let n = {|s| $items | where severity == $s | length }
  let errors = do $n error
  let actions = do $n action
  let code = if $errors > 0 { 2 } else if $actions > 0 { 1 } else { 0 }
  let word = [ok action error] | get $code
  let summary = $"health: ($word): ($actions) action\(s\), (do $n notice) notice\(s\), ($errors) error\(s\)"
  if $nuon {
    print ({summary: $summary, exit: $code, mirrors: $m.rows, items: $items} | to nuon)
  } else {
    if not $quiet {
      if ($m.rows | is-not-empty) { print ($m.rows | table --width 160) }
      if ($items | is-not-empty) { print ($items | sort-by {|i| [error action notice] | enumerate | where item == $i.severity | get 0.index } | table --width 160) }
    }
    print $summary
  }
  exit $code
}

def main [] {
  print "usage: nu scripts/audience-mirror.nu build|refresh|gc|health|review list|review config|review gc|forge hook|forge install|forge serve|forge handle --help"
}
