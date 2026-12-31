#!/usr/bin/env nu
# Review forge spike (docs/review-forge-spike.md, docs/secret-layers.md
# §10 option a1): Forgejo as the web UI for review on ONE audience mirror.
#
#   build   download the Forgejo source (pinned version and SHA-256),
#           check it, and build a native binary with Go from mise
#   run     fixture upstream + audience mirrors (audience-mirror.nu), the
#           public mirror adopted by a local Forgejo, the hook glue below,
#           and the cases FG1-FG10
#   hook pre-receive / hook post-receive
#           the glue that Forgejo runs from `hooks/<name>.d/layer` of the
#           mirror repo: Forgejo's own check first, then the unchanged
#           audience-mirror.nu hooks. A Forgejo merge of an AGit pull
#           request becomes an (a2) topic merge: topic ref, creator record
#           (the PR poster) and approval refs (APPROVED reviews at the
#           head), then `pre-receive` with `review=merge`.
#
# All files live under <repo>/.work.noindex/forge (marker file
# .review-forge-spike). Generated passwords and tokens stay in
# <work>/secrets, mode 0600.

const FORGEJO_VERSION = "17.0.5"
# SHA-256 of forgejo-src-<version>.tar.gz, from the .sha256 file of the
# Forgejo release. Bump it together with FORGEJO_VERSION.
const FORGEJO_SRC_SHA256 = "aa6c032454423cd4d462b5e76ad019903ba0c8ef0beee242a1db1fa3df34c7aa"
# Go from mise (installed with its checksum). go.mod asks for go 1.26.0;
# GOTOOLCHAIN=local keeps Go from fetching the newer toolchain of go.mod.
const GO_VERSION = "1.26.11"
const MARK = ".review-forge-spike"
const ZERO = "0000000000000000000000000000000000000000"
const QUARANTINE = [GIT_DIR GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_QUARANTINE_PATH]
# Forgejo env of a push (modules/repository/env.go). The refresh that a
# merge starts must not carry it into its own pushes.
const FORGE_ENV = [SSH_ORIGINAL_COMMAND GITEA_REPO_NAME GITEA_REPO_USER_NAME GITEA_REPO_ID GITEA_REPO_IS_WIKI GITEA_PUSHER_NAME GITEA_PUSHER_EMAIL GITEA_PUSHER_ID GITEA_KEY_ID GITEA_DEPLOY_KEY_ID GITEA_PR_ID GITEA_PUSH_TRIGGER GITEA_INTERNAL_PUSH GITEA_ROOT_URL GITEA_ACTION_PERM]

def repo-root [] { $env.FILE_PWD | path dirname }

def forge-dir [] { repo-root | path join .work.noindex forge }

# A directory that this script owns: made with the marker, or refused.
def own-dir [dir: path] {
  if ($dir | path exists) {
    if not ($dir | path join $MARK | path exists) { error make {msg: $"($dir) exists and this script did not create it"} }
  } else {
    mkdir $dir
    touch ($dir | path join $MARK)
  }
}

# Shared machine: wait while the load is high, stop when the disk is low.
def budget-check [] {
  loop {
    let load = (^uptime | parse -r 'load averages?: (?<a>[0-9.]+)' | get 0.a | into float)
    let free = ^df -k /System/Volumes/Data | lines | last | split row -r '\s+' | get 3 | into int
    if $free < (50 * 1024 * 1024) { error make {msg: $"disk: ($free / 1024 / 1024) GiB free, under 50 GiB"} }
    if $load < 12 { return }
    print -e $"budget: load ($load), waiting 60 s"
    sleep 60sec
  }
}

# Download the Forgejo source, check its SHA-256 against the pinned value
# (and against the release's .sha256 file), extract it, and build the
# binary to <forge>/bin/forgejo. The download goes to a file first; tar
# runs only after the check.
def "main build" [
  --jobs: int = 4 # go build -p
  --sha256: string # Override the pinned hash (to test that a wrong hash fails)
] {
  let dir = forge-dir
  mkdir ($dir | path dirname)
  own-dir $dir
  let dl = $dir | path join dl
  mkdir $dl
  let name = $"forgejo-src-($FORGEJO_VERSION).tar.gz"
  let tar = $dl | path join $name
  let url = $"https://codeberg.org/forgejo/forgejo/releases/download/v($FORGEJO_VERSION)/($name)"
  if not ($tar | path exists) {
    ^curl -fsSL -A spike-client/1.0 -o $"($tar).part" $url
    mv $"($tar).part" $tar
  }
  let want = $sha256 | default $FORGEJO_SRC_SHA256
  let up = ^curl -fsSL -A spike-client/1.0 $"($url).sha256" | split row " " | first
  if $up != $FORGEJO_SRC_SHA256 { error make {msg: $"the release .sha256 ($up) differs from the pinned hash"} }
  let c = $"($want)  ($name)\n" | ^sh -c $"cd '($dl)' && shasum -a 256 -c -" | complete
  if $c.exit_code != 0 { error make {msg: $"($name): SHA-256 check failed: ($c.stdout | str trim)"} }
  print $"build: ($name): SHA-256 OK"
  let src = $dir | path join src
  if ($src | path exists) { rm -r $src }
  mkdir $src
  ^tar -xzf $tar -C $src
  let top = $src | path join $"forgejo-src-($FORGEJO_VERSION)"
  budget-check
  let out = $dir | path join bin forgejo
  mkdir ($out | path dirname)
  let t0 = date now
  with-env {GOTOOLCHAIN: local, GOFLAGS: "-mod=vendor", CGO_CFLAGS: "-DSQLITE_MAX_VARIABLE_NUMBER=32766", GOCACHE: ($dir | path join gocache), GOPATH: ($dir | path join gopath)} {
    cd $top
    ^mise x $"go@($GO_VERSION)" -- go build -p $jobs -trimpath -tags "bindata sqlite sqlite_unlock_notify" -ldflags $"-X main.Version=($FORGEJO_VERSION) -X main.ForgejoVersion=($FORGEJO_VERSION)" -o $out .
  }
  print $"build: ($out) in ((date now) - $t0)"
  ^$out --version
}

# ---------------------------------------------------------------------------
# Hook glue. Forgejo sets `core.hooksPath` to its own hooks dir; its
# pre-receive runs every executable in `<that dir>/pre-receive.d/`, then
# every one in `./hooks/pre-receive.d/` of the repo except `gitea`, and
# fails if any failed (modules/git/hook_generate.go). It does not stop at
# the first failure, so this hook runs Forgejo's own check first and stops
# before any side effect when that check fails.

# Forgejo REST call with the token of `as` (a file in the secrets dir).
def api [c: record, method: string, path: string, --as: string = "root", --body: any] {
  let tok = open --raw ($c.secrets | path join $"($as).token") | str trim
  let url = $"($c.url)api/v1/($path)"
  let h = [Authorization $"token ($tok)"]
  let b = $body | default {}
  match $method {
    get => (http get --full --allow-errors -H $h $url)
    post => (http post --full --allow-errors -H $h -t application/json $url $b)
    put => (http put --full --allow-errors -H $h -t application/json $url $b)
    patch => (http patch --full --allow-errors -H $h -t application/json $url $b)
    delete => (http delete --full --allow-errors -H $h $url)
  }
}

def enc [name: string] { $name | str replace --all "%" "%25" | str replace --all "/" "%2F" }

def creator-file [state: path, audience: string, topic: string] {
  $state | path join review (enc $audience) (enc $topic)
}

def merge-file [state: path, pr: int] { $state | path join forge-merge $"($pr).nuon" }

def parse-cmds [input: string] {
  $input | lines | where ($it | is-not-empty) | each { split row " " } | each {|p| {old: $p.0, new: $p.1, ref: $p.2} }
}

# AGit refs: Forgejo's proc-receive makes or updates the pull request.
def is-agit [ref: string] { ($ref | str starts-with "refs/for/") or ($ref | str starts-with "refs/pull/") }

# The (a2) state of a Forgejo merge: drop the topic ref, approval refs,
# creator record and merge record.
def merge-cleanup [c: record, repo: path, m: record] {
  for r in ([$m.topic] ++ $m.approvals) { ^git -C $repo update-ref -d $r | complete | ignore }
  rm -f (creator-file $c.state $c.audience $m.topic) (merge-file $c.state $m.pr)
}

def "main hook pre-receive" [conf: path] {
  let input = $in
  let c = open $conf
  let repo = $env.PWD
  # A refresh push from the builder (audience-mirror.nu): no user, no check.
  if ($env.LAYER_MIRROR_REFRESH? | is-not-empty) { return }
  # Forgejo's check lives in its global hooks dir (`core.hooksPath` in the
  # git config under Forgejo's HOME), not in the repo.
  let hooks = ^git config --get core.hooksPath | complete | get stdout | str trim
  if $hooks == "" { print -e "forge: refused: core.hooksPath is not set (not a Forgejo push?)"; exit 1 }
  let g = $input | ^($hooks | path join pre-receive.d gitea) | complete
  if $g.exit_code != 0 {
    print -e ($g.stdout + $g.stderr | str trim)
    print -e "forge: Forgejo's own check refused the push; the layer hook did nothing"
    exit 1
  }
  let mine = parse-cmds $input | where {|x| not (is-agit $x.ref) }
  if ($mine | is-empty) { return }
  let user = $env.GITEA_PUSHER_NAME? | default ""
  let pr = $env.GITEA_PR_ID? | default "0" | into int
  # From here on, Git runs as the mirror service, not as Forgejo: Forgejo's
  # HOME carries `core.hooksPath`, which would make the upstream push run
  # Forgejo's hooks instead of the upstream's own (S1, E10, E12), and the
  # Forgejo env would send upstream commit IDs to Forgejo.
  hide-env --ignore-errors ...$FORGE_ENV
  $env.HOME = $c.home
  if $pr == 0 {
    # A direct push (git client or web edit): the user is the pusher.
    let r = $mine | each {|x| $"($x.old) ($x.new) ($x.ref)" } | str join "\n" | with-env {REMOTE_USER: $user} { ^nu --stdin $c.script pre-receive $c.state $c.audience | complete }
    print -e ($r.stderr | str trim)
    if $r.exit_code != 0 { exit 1 }
    return
  }
  # A Forgejo merge of pull request `pr`, clicked by `user`.
  if ($mine | length) != 1 or not ($mine.0.ref | str starts-with "refs/heads/layer/") {
    print -e "forge: refused: a merge must move one layer ref"
    exit 1
  }
  let x = $mine.0
  let found = api $c get $"repos/($c.repo)/pulls?state=open&limit=50" | get body | where id == $pr
  if ($found | is-empty) { print -e $"forge: refused: pull request id ($pr) not found"; exit 1 }
  let p = $found.0
  let poster = $p.user.login
  # Fast-forward only: the layer ref moves to the reviewed head, no new
  # commit. The head comes from the push, and must equal the PR head.
  let cur = ^git -C $repo rev-parse -q --verify $x.ref | complete | get stdout | str trim
  if $x.new != $p.head.sha or $x.ref != $"refs/heads/($p.base.ref)" or $cur != $x.old {
    print -e "forge: refused: the merge must be a fast-forward of the layer ref to the head of the pull request"
    exit 1
  }
  let topic = $"refs/review/($p.base.ref)/pr-($p.number)"
  let reviews = api $c get $"repos/($c.repo)/pulls/($p.number)/reviews" | get body
  let ok = $reviews | where {|v| $v.state == APPROVED and not ($v.dismissed? | default false) and $v.commit_id == $x.new and $v.user.login != $poster } | get user.login | uniq
  let approvals = $ok | each {|u| $"($topic | str replace 'refs/review/' 'refs/review-approvals/')/($u)" }
  let m = {pr: $pr, number: $p.number, topic: $topic, lref: $x.ref, new: $x.new, poster: $poster, merger: $user, approvals: $approvals}
  # The (a2) state, from objects that the repo has (refs/pull/<n>/head).
  # Git refuses ref writes inside the push quarantine, so they run without it.
  let quarantine = $QUARANTINE | where $it in ($env | columns) | reduce --fold {} {|k, acc| $acc | insert $k ($env | get $k) }
  hide-env --ignore-errors ...$QUARANTINE
  mkdir ($c.state | path join forge-merge)
  $m | to nuon | save --force (merge-file $c.state $pr)
  ^git -C $repo update-ref $topic $x.new $ZERO
  for a in $approvals { ^git -C $repo update-ref $a $x.new }
  let cf = creator-file $c.state $c.audience $topic
  mkdir ($cf | path dirname)
  rm -f $cf
  ^ln -s $poster $cf
  let shown = if ($ok | is-empty) { "none" } else { $ok | str join ", " }
  print -e $"forge: merge of PR #($p.number) by ($user): author ($poster), approvals at the head: ($shown)"
  let env_merge = $quarantine | merge {REMOTE_USER: $user, GIT_PUSH_OPTION_COUNT: "1", GIT_PUSH_OPTION_0: "review=merge"}
  let r = $"($x.new) ($ZERO) ($topic)" | with-env $env_merge { ^nu --stdin $c.script pre-receive $c.state $c.audience | complete }
  print -e ($r.stderr | str trim)
  if $r.exit_code != 0 {
    merge-cleanup $c $repo $m
    exit 1
  }
}

def "main hook post-receive" [conf: path] {
  let input = $in
  let c = open $conf
  let repo = $env.PWD
  if ($env.LAYER_MIRROR_REFRESH? | is-not-empty) { return }
  let pr = $env.GITEA_PR_ID? | default "0" | into int
  # The refresh that this hook starts pushes to the mirrors as plain local
  # pushes, not as pushes of the Forgejo user.
  hide-env --ignore-errors ...$FORGE_ENV
  $env.HOME = $c.home
  let mf = merge-file $c.state $pr
  if $pr != 0 and ($mf | path exists) {
    let m = open $mf
    # Receive-pack set the layer ref. The topic goes as in an (a2) merge:
    # its delete line drops the inflight marker, refreshes the branch (M1),
    # and drops the approvals and the creator record.
    ^git -C $repo update-ref -d $m.topic $m.new
    let r = $"($m.new) ($ZERO) ($m.topic)" | ^nu --stdin $c.script mirror-post-receive $c.state $c.audience | complete
    print -e ($r.stderr | str trim)
    rm -f $mf
    return
  }
  let mine = parse-cmds $input | where {|x| not (is-agit $x.ref) }
  if ($mine | is-empty) { return }
  let r = $mine | each {|x| $"($x.old) ($x.new) ($x.ref)" } | str join "\n" | ^nu --stdin $c.script mirror-post-receive $c.state $c.audience | complete
  print -e ($r.stderr | str trim)
}

# ---------------------------------------------------------------------------
# The run: fixture, mirrors, Forgejo, cases.

def title [text: string] { print $"\n### ($text)" }

def write [path: path, text: string] { $"($text)\n" | save --force $path }

def --wrapped git-out [...args: string] { ^git ...$args | str trim }

def verdict [ok: bool] { if $ok { "PASS" } else { "FAIL" } }

# git as a Forgejo user: its token from a credential store file.
def --wrapped git-as [c: record, user: string, ...args: string] {
  ^git -c credential.helper= -c $"credential.helper=store --file=($c.secrets | path join $'($user).cred')" ...$args
}

# Hidden objects in the upstream: each tree and blob under vault/, every
# monorepo commit and root tree (as in audience-mirror-e2e.nu).
def hidden [mono: path] {
  let commits = ^git -C $mono rev-list --all | lines
  {
    vault: ($commits | each {|c| ^git -C $mono ls-tree -r -t $c -- vault | lines | parse "{mode} {type} {oid}\t{path}" | get oid } | flatten | uniq)
    commits: $commits
    roots: (^git -C $mono log --all --format=%T | lines | uniq)
  }
}

def store [dir: path, h: record] {
  let all = ^git -C $dir cat-file --batch-all-objects '--batch-check=%(objectname)' | lines
  {
    objects: ($all | length)
    vault_objects: ($all | where $it in $h.vault | length)
    mono_commits: ($all | where $it in $h.commits | length)
    mono_roots: ($all | where $it in $h.roots | length)
  }
}

# Each layer ref of each mirror equals its filtered ref in the builder.
def tips-ok [state: path, mirrors: list] {
  let b = $state | path join builder.git
  let want = ^git -C $b for-each-ref '--format=%(objectname) %(refname:lstrip=2)' refs/filtered | lines | parse "{oid} {name}" | update name { str replace "/heads/" "/" }
  $mirrors | all {|m|
    let have = ^git -C $m for-each-ref '--format=%(objectname) %(refname:lstrip=3)' refs/heads/layer | lines | parse "{oid} {name}"
    ($have | is-not-empty) and ($have | all {|r| ($want | where name == $r.name and oid == $r.oid | is-not-empty) })
  }
}

def review-left [repo: path] {
  ^git -C $repo for-each-ref '--format=%(refname)' refs/review/ refs/review-approvals/ | lines
}

def ci-last [state: path] {
  let f = $state | path join review ci.tsv
  if not ($f | path exists) { return {} }
  let l = open --raw $f | lines | where ($it | is-not-empty) | last | split row "\t"
  {audience: $l.1, topic: $l.2, author: $l.3, result: $l.5, kind: ($l | get -o 6 | default merge)}
}

# Commit all changes in `dir` and push HEAD to `ref` as `user`.
def push-as [c: record, user: string, dir: path, ref: string, msg: string, ...opts: string] {
  ^git -C $dir add -A
  ^git -C $dir commit -qm $msg
  let r = git-as $c $user -C $dir push ...$opts origin $"HEAD:($ref)" | complete
  print $"  push ($user) ($ref): exit ($r.exit_code)"
  $r.stderr | lines | where ($it =~ 'mirror:|upstream:|forge:|rejected|E[0-9]+|pull') | each {|l| print $"    ($l)" } | ignore
  $r
}

def newest-pr [c: record] {
  api $c get $"repos/($c.repo)/pulls?state=all&sort=newest&limit=1" | get body | first
}

def approve [c: record, user: string, n: int, sha: string] {
  let r = api $c post $"repos/($c.repo)/pulls/($n)/reviews" --as $user --body {event: APPROVED, body: "ok", commit_id: $sha}
  print $"  review APPROVED by ($user) on #($n) at ($sha | str substring 0..7): HTTP ($r.status)"
  $r
}

# Click "merge" (fast-forward only) as `user`; returns status, message, ms.
def merge-pr [c: record, user: string, n: int, sha: string] {
  # Forgejo refuses a merge while its conflict check runs ("Please try
  # again later", HTTP 405). The check runs again after each refused
  # merge, a push to the PR and a review. Retry for up to 30 s.
  let tw = date now
  mut r = {}
  mut tries = 0
  mut t0 = date now
  loop {
    $tries += 1
    $t0 = date now
    $r = api $c post $"repos/($c.repo)/pulls/($n)/merge" --as $user --body {Do: "fast-forward-only", head_commit_id: $sha}
    let busy = $r.status == 405 and (($r.body | to text) =~ "try again later")
    if not $busy or ((date now) - $tw) > 30sec { break }
    sleep 250ms
  }
  let r = $r
  let ms = ((date now) - $t0) / 1ms | math round
  if $tries > 1 { print $"  ($tries - 1) refusal\(s\) 'Please try again later' during Forgejo's mergeable check, ((((date now) - $tw) / 1ms) | math round) ms in all" }
  let msg = if ($r.body | describe) =~ record { $r.body.message? | default "" } else { $r.body | into string }
  print $"  merge #($n) by ($user): HTTP ($r.status) in ($ms) ms"
  let shown = $msg | lines | where ($it =~ 'mirror:|upstream:|forge:|E[0-9]+')
  let shown = if ($shown | is-empty) and $r.status != 200 { $msg | lines | first 2 } else { $shown }
  $shown | each {|l| print $"    ($l | str trim)" } | ignore
  {status: $r.status, msg: $msg, ms: $ms}
}

def pr-state [c: record, n: int] {
  let p = api $c get $"repos/($c.repo)/pulls/($n)" | get body
  {state: $p.state, merged: $p.merged}
}

def --wrapped forgejo [fj: path, ini: path, fjw: path, ...a: string] { ^$fj --config $ini --work-path $fjw ...$a }

def wait-http [url: string] {
  for i in 1..150 {
    let ok = try { (http get --full --allow-errors $url).status == 200 } catch { false }
    if $ok { return }
    sleep 200ms
  }
  error make {msg: $"($url) does not answer"}
}

def "main run" [
  --port: int = 3939 # Forgejo HTTP port (127.0.0.1)
  --bin: path # Directory with the `layer` release binary. Default: target/release
  --keep # Keep the work dir (Forgejo is always stopped)
] {
  budget-check
  let root = repo-root
  let forge = forge-dir
  let fj = $forge | path join bin forgejo
  if not ($fj | path exists) { error make {msg: "no Forgejo binary: run `nu scripts/review-forge-spike.nu build` first"} }
  let work = $forge | path join run
  if ($work | path exists) {
    if not ($work | path join $MARK | path exists) { error make {msg: $"refusing to delete ($work): this script did not create it"} }
    rm -r $work
  }
  own-dir $work
  let bin = $bin | default ($root | path join target release) | path expand
  $env.PATH = $env.PATH | prepend [$bin]
  for tool in [layer josh-filter git nu] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `mise run release`"} }
  }
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "1"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"
  $env.GIT_TERMINAL_PROMPT = "0"
  hide-env --ignore-errors LAYER_OWNERS LAYER_READERS

  # Upstream, state and two audience mirrors (as audience-mirror-e2e.nu).
  # The public mirror sits where Forgejo looks for repos of user `root`.
  let am = $root | path join scripts audience-mirror.nu
  let mono = $work | path join up mono.git
  mkdir ($work | path join up)
  ^nu ($root | path join fixtures build.nu) ($work | path join fixture) | ignore
  ^git clone -q --bare ($work | path join fixture) $mono
  let state = $work | path join state
  write ($mono | path join hooks pre-receive) "#!/bin/sh\nexec layer hook pre-receive"
  write ($mono | path join hooks post-receive) $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($am)' post-receive '($state)'"
  chmod +x ($mono | path join hooks pre-receive) ($mono | path join hooks post-receive)
  let repos = $work | path join repos
  mkdir ($repos | path join root) ($work | path join mirrors)
  let pub = $repos | path join root public.git
  let vlt = $work | path join mirrors vault.git
  ^nu $am build public --readers "" --upstream $mono --state $state --out $pub | ignore
  ^nu $am build vault --readers "@vault-team" --upstream $mono --state $state --out $vlt | ignore
  "user\towners\nalice\t@platform-team\ncarol\t@core-team\ndave\t@platform-team,@core-team\nerin\t@platform-team\nbob\t@vault-team\n" | save --force ($state | path join users.tsv)

  # Forgejo: config, database, users, tokens.
  let secrets = $work | path join secrets
  mkdir $secrets
  chmod 700 $secrets
  let fjw = $work | path join fj
  mkdir $fjw
  let url = $"http://127.0.0.1:($port)/"
  let ini = $work | path join app.ini
  [
    "APP_NAME = review-forge-spike"
    "RUN_MODE = prod"
    $"WORK_PATH = ($fjw)"
    "[database]" "DB_TYPE = sqlite3" $"PATH = ($fjw)/forgejo.db"
    "[repository]" $"ROOT = ($repos)" "DISABLED_REPO_UNITS = repo.wiki,repo.ext_wiki,repo.releases,repo.packages,repo.actions,repo.projects"
    "[server]" "HTTP_ADDR = 127.0.0.1" $"HTTP_PORT = ($port)" $"ROOT_URL = ($url)" "DISABLE_SSH = true" "OFFLINE_MODE = true"
    "[security]" "INSTALL_LOCK = true" "ONLY_ALLOW_PUSH_IF_GITEA_ENVIRONMENT_SET = false"
    "[service]" "DISABLE_REGISTRATION = true" "REQUIRE_SIGNIN_VIEW = true"
    "[mailer]" "ENABLED = false"
    "[actions]" "ENABLED = false"
    "[log]" "MODE = file" $"ROOT_PATH = ($fjw)/log" "LEVEL = Info"
  ] | str join "\n" | save $ini
  forgejo $fj $ini $fjw migrate o+e>| ignore
  let users = [root alice carol dave erin]
  for u in $users {
    let pw = random chars --length 24
    $pw | save --force ($secrets | path join $"($u).pw")
    let admin = if $u == root { [--admin] } else { [] }
    forgejo $fj $ini $fjw admin user create ...$admin --username $u --email $"($u)@example.invalid" --password $pw --must-change-password=false o+e>| ignore
    let tok = forgejo $fj $ini $fjw admin user generate-access-token -u $u -t spike --scopes all --raw | str trim
    $tok | save --force ($secrets | path join $"($u).token")
    $"http://($u):($tok)@127.0.0.1:($port)\n" | save --force ($secrets | path join $"($u).cred")
  }
  # The hook reads pull requests and reviews only.
  let hook_tok = forgejo $fj $ini $fjw admin user generate-access-token -u root -t hook --scopes read:repository --raw | str trim
  $hook_tok | save --force ($secrets | path join hook.token)
  ^chmod 600 ...(ls $secrets | get name)
  let c = {url: $url, repo: "root/public", state: $state, audience: public, script: $am, secrets: $secrets, home: $env.HOME}
  let conf = $work | path join forge.nuon
  $c | to nuon | save $conf

  let log = $fjw | path join web.log
  let job = job spawn { ^$fj --config $ini --work-path $fjw web o+e> $log }
  let res = try {
    wait-http $"($url)api/healthz"
    cases $c $conf $fj $work $mono $state $pub $vlt
  } catch {|e|
    job kill $job
    print -e $e.rendered
    error make {msg: $e.msg}
  }
  job kill $job
  sleep 1sec
  let left = ps --long | where {|p| $p.name =~ forgejo and ($p.command | str contains $ini) }
  for p in $left { kill $p.pid }
  title "Results"
  print ($res | table --width 160)
  if not $keep { rm -r $work }
}

def cases [c: record, conf: path, fj: path, work: path, mono: path, state: path, pub: path, vlt: path] {
  mut results = []
  let script = $env.CURRENT_FILE
  let h = hidden $mono

  title "FG0 Forgejo adopts the public mirror; settings; the layer hooks"
  let before = open --raw ($pub | path join hooks pre-receive) | lines | first 3 | str join " | "
  let r = api $c post "admin/unadopted/root/public"
  print $"  adopt: HTTP ($r.status)"
  let after = open --raw ($pub | path join hooks pre-receive) | lines | first 3 | str join " | "
  print $"  repo hooks/pre-receive before: ($before)"
  print $"  repo hooks/pre-receive after:  ($after)"
  for u in [alice carol dave erin] { api $c put $"repos/($c.repo)/collaborators/($u)" --body {permission: write} | ignore }
  let s = api $c patch $"repos/($c.repo)" --body {has_wiki: false, has_releases: false, has_projects: false, has_packages: false, has_actions: false, allow_merge_commits: false, allow_rebase: false, allow_rebase_explicit: false, allow_squash_merge: false, allow_fast_forward_only_merge: true, allow_rebase_update: false, default_merge_style: "fast-forward-only"}
  print $"  settings: HTTP ($s.status)"
  let bp = api $c post $"repos/($c.repo)/branch_protections" --body {rule_name: "layer/**", enable_push: true}
  print $"  branch protection layer/**: HTTP ($bp.status)"
  for name in [pre-receive post-receive] {
    let f = $pub | path join hooks $"($name).d" layer
    $"#!/bin/sh\nexec '($nu.current-exe)' --stdin '($script)' hook ($name) '($conf)'\n" | save --force $f
    chmod +x $f
  }
  let ls = ls ($pub | path join hooks pre-receive.d) | get name | path basename | str join ", "
  print $"  hooks/pre-receive.d: ($ls)"
  $results = $results | append {id: "FG0 adopt + hooks", result: (verdict ($r.status in [200 201 204] and $s.status == 200))}

  let ca = $work | path join alice
  git-as $c alice clone -q -b layer/platform/main $"($c.url)root/public.git" $ca
  let cc = $work | path join carol
  git-as $c carol clone -q -b layer/core/main $"($c.url)root/public.git" $cc

  title "FG1 direct pushes through Forgejo: identity from the Forgejo user (E10 on sealed core/LICENSE)"
  write ($ca | path join core LICENSE) "license by alice"
  let ra = push-as $c alice $ca layer/platform/main "core: license by alice"
  ^git -C $ca reset -q --hard HEAD~1
  write ($cc | path join core LICENSE) "license by carol"
  let up0 = git-out -C $mono rev-parse main
  let rc = push-as $c carol $cc layer/core/main "core: license by carol"
  let landed = (git-out -C $mono show main:core/LICENSE) == "license by carol"
  let m1 = tips-ok $state [$pub $vlt]
  print $"  alice refused: ($ra.exit_code != 0); carol landed upstream: ($landed); all mirrors at the filtered tips when the push returned: ($m1)"
  $results = $results | append {id: "FG1 direct push, identity", result: (verdict ($ra.exit_code != 0 and $rc.exit_code == 0 and $landed and $m1))}
  git-as $c alice -C $ca pull -q --ff-only

  title "FG2 alice opens a pull request with AGit: refs/for/layer/platform/main/f1"
  let up = git-out -C $mono rev-parse main
  let lref = git-out -C $pub rev-parse layer/platform/main
  write ($ca | path join platform f1.txt) "f1 v1"
  let r = push-as $c alice $ca refs/for/layer/platform/main/f1 "platform: f1"
  let h1 = git-out -C $ca rev-parse HEAD
  let p = newest-pr $c
  let n = $p.number
  let diff_forge = api $c get $"repos/($c.repo)/pulls/($n).diff" | get body | lines | where ($it | str starts-with "+") | where ($it !~ '^\+\+\+')
  let diff_git = ^git -C $pub diff $"($lref)...($h1)" | lines | where ($it | str starts-with "+") | where ($it !~ '^\+\+\+')
  let heads = ^git -C $pub for-each-ref '--format=%(refname)' refs/heads | lines | where ($it !~ '^refs/heads/layer/')
  let same = (git-out -C $mono rev-parse main) == $up and (git-out -C $pub rev-parse layer/platform/main) == $lref
  print $"  PR #($n) by ($p.user.login): base ($p.base.ref), head ($p.head.sha | str substring 0..7); refs/pull/($n)/head = ((git-out -C $pub rev-parse $'refs/pull/($n)/head') | str substring 0..7)"
  print $"  PR diff = git diff of the mirror: ($diff_forge == $diff_git) \(($diff_forge | length) added lines\); upstream and layer ref unchanged: ($same); new branches: ($heads | length)"
  $results = $results | append {id: "FG2 AGit pull request", result: (verdict ($r.exit_code == 0 and $p.user.login == alice and $p.head.sha == $h1 and $diff_forge == $diff_git and $same and ($heads | is-empty)))}

  title "FG3 alice merges with no approval: refused, nothing upstream"
  let m = merge-pr $c alice $n $h1
  let ok = $m.status != 200 and ($m.msg =~ "no approval by an owner of layer platform") and (git-out -C $mono rev-parse main) == $up and (review-left $pub | is-empty) and (pr-state $c $n).state == open
  $results = $results | append {id: "FG3 merge, no approval", result: (verdict $ok)}

  title "FG4 carol (core owner only) approves; the merge needs a platform owner"
  approve $c carol $n $h1 | ignore
  let m = merge-pr $c alice $n $h1
  let ok = $m.status != 200 and ($m.msg =~ "no approval by an owner of layer platform") and (git-out -C $mono rev-parse main) == $up
  $results = $results | append {id: "FG4 non-owner approval", result: (verdict $ok)}

  title "FG5 erin approves h1; alice pushes h2 to the pull request; the merge refuses the old approval"
  approve $c erin $n $h1 | ignore
  write ($ca | path join platform f1.txt) "f1 v2"
  push-as $c alice $ca refs/for/layer/platform/main/f1 "platform: f1 v2" | ignore
  let h2 = git-out -C $ca rev-parse HEAD
  let rv = api $c get $"repos/($c.repo)/pulls/($n)/reviews" | get body | select user.login state commit_id stale | update commit_id { str substring 0..7 }
  print ($rv | table)
  let m = merge-pr $c alice $n $h2
  let ok = $m.status != 200 and ($m.msg =~ "no approval by an owner of layer platform") and (git-out -C $mono rev-parse main) == $up
  $results = $results | append {id: "FG5 stale approval", result: (verdict $ok)}

  title "FG6 erin approves h2; carol (not author, not platform owner) merges: refused; erin merges: lands with alice's identity"
  approve $c erin $n $h2 | ignore
  let mc = merge-pr $c carol $n $h2
  let m = merge-pr $c erin $n $h2
  let m1 = tips-ok $state [$pub $vlt]
  let ci = ci-last $state
  let st = pr-state $c $n
  let landed = (git-out -C $mono show main:platform/f1.txt) == "f1 v2"
  let lr = (git-out -C $pub rev-parse layer/platform/main) == $h2
  print $"  carol refused: ($mc.status != 200) \(($mc.msg | lines | where ($it =~ 'mirror:') | first 1 | str join)\)"
  print $"  landed upstream: ($landed); layer ref = h2 \(fast-forward, no new commit\): ($lr); mirrors at the filtered tips when the merge returned: ($m1)"
  print $"  trusted CI record: ($ci | to nuon); PR state: ($st | to nuon); review refs left: (review-left $pub | length)"
  let ok = $mc.status != 200 and ($mc.msg =~ "only the author or an owner") and $m.status == 200 and $landed and $lr and $m1 and $ci.author == alice and $ci.result == pass and $st.merged and (review-left $pub | is-empty)
  $results = $results | append {id: "FG6 merge lands, M1, author identity", result: (verdict $ok)}

  title "FG7 identity of the author at the merge: sealed core/LICENSE"
  git-as $c alice -C $ca pull -q --ff-only
  git-as $c carol -C $cc pull -q --ff-only
  let dd = $work | path join dave
  git-as $c dave clone -q -b layer/core/main $"($c.url)root/public.git" $dd
  let up = git-out -C $mono rev-parse main
  write ($ca | path join core LICENSE) "license via alice topic"
  push-as $c alice $ca refs/for/layer/platform/main/lic "core: license via alice" | ignore
  let pa = newest-pr $c
  approve $c dave $pa.number $pa.head.sha | ignore
  let ma = merge-pr $c dave $pa.number $pa.head.sha
  let a_ok = $ma.status != 200 and (git-out -C $mono rev-parse main) == $up and (review-left $pub | is-empty)
  print $"  alice's topic, approved and merged by dave \(core owner\): refused: ($a_ok)"
  write ($cc | path join core LICENSE) "license via carol topic"
  push-as $c carol $cc refs/for/layer/core/main/lic2 "core: license via carol" | ignore
  let pc = newest-pr $c
  approve $c dave $pc.number $pc.head.sha | ignore
  let mc = merge-pr $c dave $pc.number $pc.head.sha
  let c_ok = $mc.status == 200 and (git-out -C $mono show main:core/LICENSE) == "license via carol topic"
  print $"  carol's topic, approved and merged by dave: lands: ($c_ok)"
  $results = $results | append {id: "FG7 author identity (E10)", result: (verdict ($a_ok and $c_ok))}

  title "FG8 leaks: the Forgejo repo and its database"
  let s = store $pub $h
  let db = $work | path join fj forgejo.db
  let vault_rows = ^grep -c -a "vault" $db | complete | get stdout | str trim
  let refs = ^git -C $pub for-each-ref '--format=%(refname)' | lines | where ($it =~ vault)
  print $"  forge repo store: ($s | to nuon)"
  print $"  'vault' in forgejo.db: ($vault_rows) lines; refs that name vault: ($refs | length)"
  $results = $results | append {id: "FG8 no hidden object", result: (verdict ($s.vault_objects == 0 and $s.mono_commits == 0 and $s.mono_roots == 0 and $s.objects > 0 and ($refs | is-empty)))}

  title "FG9 Forgejo features that write refs: web edit, new branch, delete, tag"
  let up = git-out -C $mono rev-parse main
  let content = "web edit" | encode base64
  let we = api $c post $"repos/($c.repo)/contents/platform/web.txt" --as alice --body {content: $content, message: "platform: web edit", branch: "layer/platform/main"}
  let we_up = (^git -C $mono show main:platform/web.txt | complete | get stdout | str trim) == "web edit"
  let nb = api $c post $"repos/($c.repo)/branches" --as alice --body {new_branch_name: "side", old_ref_name: "layer/platform/main"}
  let nb_ref = (^git -C $pub rev-parse -q --verify refs/heads/side | complete).exit_code == 0
  let del = api $c delete $"repos/($c.repo)/branches/layer/platform/main" --as alice
  let del_ref = (^git -C $pub rev-parse -q --verify refs/heads/layer/platform/main | complete).exit_code == 0
  let tg = api $c post $"repos/($c.repo)/tags" --as alice --body {tag_name: "t1", target: "layer/platform/main"}
  let tg_ref = (^git -C $pub rev-parse -q --verify refs/tags/t1 | complete).exit_code == 0
  let rows = [
    [case, http, effect];
    ["web edit on layer/platform/main", $we.status, $"upstream has it: ($we_up)"]
    ["new branch side", $nb.status, $"ref exists: ($nb_ref)"]
    ["delete layer/platform/main", $del.status, $"ref still there: ($del_ref)"]
    ["tag t1", $tg.status, $"ref exists: ($tg_ref)"]
  ]
  print ($rows | table)
  $results = $results | append {id: "FG9 web edit via push-back", result: (verdict ($we.status == 201 and $we_up))}
  $results = $results | append {id: "FG9 no stray branch, no delete", result: (verdict ((not $nb_ref) and $del_ref))}
  $results = $results | append {id: "FG9 tag via API", result: (if $tg_ref { "INFO: written without the layer hook" } else { "INFO: no tag" })}

  title "FG10 an upstream push moves layer/core/main; what Forgejo's database shows"
  let rd = $work | path join reader
  ^git clone -q $mono $rd
  write ($rd | path join core fg10.txt) "fg10"
  ^git -C $rd add -A
  ^git -C $rd commit -qm "core: fg10"
  with-env {LAYER_OWNERS: "@core-team", LAYER_READERS: ""} { ^git -C $rd push -q origin HEAD:main }
  let git_tip = git-out -C $pub rev-parse layer/core/main
  let api_tip = api $c get $"repos/($c.repo)/branches/layer/core/main" | get body | get -o commit.id | default ""
  # The branch table of Forgejo's database (branch list, "recently pushed").
  let rows = open ($work | path join fj forgejo.db) | query db "select name, commit_id from branch"
  let git_refs = ^git -C $pub for-each-ref '--format=%(refname:lstrip=2) %(objectname)' refs/heads/layer | lines | parse "{name} {oid}"
  let stale = $git_refs | where {|g| ($rows | where name == $g.name and commit_id == $g.oid | is-empty) } | get name
  print $"  git: ($git_tip | str substring 0..7); branch API \(reads git\): ($api_tip | str substring 0..7)"
  print $"  branch table rows that differ from git: ($stale | length) of ($git_refs | length) \(($stale | str join ', ')\)"
  $results = $results | append {id: "FG10 branch API after refresh", result: (if $git_tip == $api_tip { "INFO: in sync" } else { "INFO: stale" })}
  $results = $results | append {id: "FG10 branch table after refresh", result: (if ($stale | is-empty) { "INFO: in sync" } else { $"INFO: ($stale | length) stale" })}

  $results
}

def main [] { print "usage: nu scripts/review-forge-spike.nu build | run [--port N] [--bin DIR] [--keep]" }
