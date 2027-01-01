# Review forge (option a1): forge mode, 2026-12-31

Status: built. A forge (Forgejo 17.0.5) serves one audience mirror as
its review web UI. The policy code is the (a2) code in
`scripts/audience-mirror.nu`. This document records the build of the five
production conditions of the spike (`docs/review-forge-spike.md` §6, §7),
the decisions, the tests and the production steps.

Follow-up (2026-12-31): two open risks are closed. (1) Full split: the
mirror service never opens the forge repo; it writes it only through
Forgejo (git over HTTP as a bot user), so the repo config that the forge
user controls cannot act on the service. (2) The service runs in its own
sandbox; the lock code no longer starts `/bin/ps`. Decisions D14-D19.

Follow-up (2027-01-01): revocation deletes the pull request refs of the
revoked layer, also those of an AGit push that runs during the
revocation. Decisions D20-D21.

Follow-up (2027-01-01): a running `forge serve` keeps `serve.lock` for
as long as it runs; before, a second `serve` took it over after the
600 s lock timeout. Every lock holder now refreshes its lock. Decision
D22.

Follow-up (2027-01-01): the CI job `e2e-forge` runs group F on every
pull request, on Linux, with two OS users in place of `sandbox-exec`.
Decision D23.

## 1. How to run

```sh
mise run audience-mirror-forge-e2e        # Forgejo build (once) + e2e group F
# or step by step
mise run release
nu scripts/review-forge.nu build          # Forgejo 17.0.5 from the checked source tarball
nu scripts/audience-mirror-e2e.nu --only F [--forge-port 3939] [--forgejo <bin>]
```

Group F is not in `mise run ci`. On macOS it needs the Forgejo build
(Go, about 1.5 min with 2 jobs) and `sandbox-exec`. The build downloads
`forgejo-src-17.0.5.tar.gz` to a file, checks its SHA-256 against the
pinned value and the release's `.sha256` file, and only then extracts
it. It deletes the source and the Go caches after the build. All files
stay under `.work.noindex/forge`.

On Linux (the CI job `e2e-forge`, D23), `review-forge.nu build`
downloads the official `forgejo-17.0.5-linux-amd64` to a file and
checks it with `sha256sum -c` against the pinned SHA-256 (and the pin
against the release's `.sha256` file) before it installs it. It checks
an installed binary again before each use. Two OS users replace
`sandbox-exec`; they need sudo, so run this on a CI runner only:

```sh
cargo build --release --locked --bin layer --example git-http
nu scripts/review-forge.nu build
nu scripts/forge-users.nu                 # sudo: users lmforge, lmsvc; group lmspool
sudo -u "$(id -un)" env "PATH=$PATH" "HOME=$HOME" MISE_EXEC_AUTO_INSTALL=false sh -c \
  'umask 007 && exec mise x nushell cargo:https://github.com/josh-project/josh.git -- nu scripts/audience-mirror-e2e.nu --only F'
```

Set up a forge for one audience (commands of a host; the e2e does the
same):

```sh
# forge side (the Forgejo user): make the repo in Forgejo (empty, no
# branch protection on layer/**), give the bot user write access, then
nu scripts/audience-mirror.nu forge install --repo <forgejo repos>/<org>/public.git --conf forge.nuon
# service side (the mirror user): fill the forge repo over HTTP as the bot
nu scripts/audience-mirror.nu build public --forge --readers "" \
  --upstream mono.git --state state --out https://<forge>/<org>/public.git \
  --forge-token bot.token
nu scripts/audience-mirror.nu forge serve --state state --spool spool &
```

`forge.nuon` (forge side): `{url, repo, token, spool, audience, bot}`.
`token` is the file of a Forgejo token with scope `read:repository`;
`bot` is the Forgejo user ID of the bot. The bot's token (scope
`write:repository`) is the service's: `build --forge-token` copies it to
`<state>/forge/<audience>.token`. `users.tsv` (state) gets the column
`forge_id`: the Forgejo user ID of each user.

## 2. Design

```
 Forgejo user (forge side)                         mirror user (service side)
 ─────────────────────────                         ──────────────────────────
 Forgejo ── git receive-pack (repo) ──┐            forge serve ── one process per request
   hooks/pre-receive.d/layer (shim)   │              forge handle (clean env)
   forge hook pre-receive:            │                pack -> builder (index-pack --strict)
     1 Forgejo's own check            │                push: push-back per layer ref
     2 PR + reviews by API            │                merge: merge-policy, trusted CI,
     3 pack of the pushed objects ────┼── spool ──>          push-back (author), marker on
     4 wait for the answer   <────────┼── res/ ───          the layer ref
   receive-pack sets the layer ref    │                post-receive: drop marker, refresh (M1)
   forge hook post-receive ───────────┼── spool ──>  refresh: git push over HTTP as the bot
 Forgejo ── git receive-pack (repo) <─┼── HTTP ────  (clean env, token header)
   forge hook: bot push → no request; │
   after a bot delete → gc            │
 never opens: state, builder.git, upstream          never opens: the forge repo, Forgejo data
 sandbox: forge (state denied)                      sandbox: service (writes only its own)
```

- **Two processes, separate state.** The forge side has `forge.nuon`,
  the hook token and the spool. It never gets a state path. Every state
  accessor in the script calls `guard-state`; with
  `AUDIENCE_MIRROR_SIDE=forge` (set by `forge hook`) it raises "forge
  side: refused to open a path of the mirror state".
- **Spool.** `req/<id>.nuon` and `req/<id>.pack` (forge side writes),
  `work/` (service takes a request with a rename), `res/<id>.nuon`
  (`{code, stderr}`), `heartbeat` (touched on each poll). A request that
  `serve` does not take in 30 s is withdrawn. A taken request is always
  waited for, because the service may push to the upstream. `serve` runs
  once per spool (`serve.lock`). A thread of `serve` refreshes the lock
  for as long as the process lives (D22), and the loop stops if the lock
  is no longer its own. After a restart it answers the requests left in
  `work/` with a refusal and never runs them again.
- **Objects.** The forge hook packs the pushed commits (`git
  pack-objects --revs`, minus the layer tips of the forge repo) from the
  push quarantine. The service indexes the pack into the builder with
  `git index-pack --strict` and checks connectivity. It never reads the
  forge repo for objects.
- **Merge.** The request carries the pull request (number, base, head,
  poster ID and login), the merger (pusher ID and login) and the
  approvers (APPROVED, not dismissed, `commit_id` = the pushed commit,
  not the poster). The service checks the fast-forward (`new` = head,
  ref = `refs/heads/<base>`), maps every user by ID, and runs
  `merge-policy`, the same function as `review=merge`. Then trusted CI
  and the push-back run with the author's identity. The record is a line
  in `review/ci.tsv` and in `review/forge.tsv` (`time audience pr author
  merger approvers head result`). No (a2) refs are written.
- **Race (condition 2).** The inflight marker names the ref that the
  forge's receive-pack sets: the layer ref. A refresh between the
  upstream push and that update skips the ref. The post-receive drops
  the marker and refreshes the branch. No lock changes.
- **Clean env (condition 3).** `serve` starts each handler with `env -i`
  and an allowlist: PATH of the service, HOME = `<state>/home`,
  `GIT_CONFIG_GLOBAL` = `<state>/gitconfig`, `GIT_CONFIG_NOSYSTEM=1`, and
  the `AUDIENCE_MIRROR_*` switches. The upstream push of every push-back
  (forge or git-http) runs with the same allowlist plus `LAYER_READERS`,
  `LAYER_OWNERS` and `LAYER_MIRROR_PUSHBACK`. Every git call to the forge
  (`forge-git`) runs with the same allowlist, `TMPDIR` in the state, and
  the bot's token as `http.extraHeader` from the env (never in argv),
  `http.followRedirects=false` and no credential helper.
- **Full split (D14).** The forge user owns the forge repo, so it
  controls its `hooks/` and `config`. The service never opens it: it
  reads the forge refs with `git ls-remote <url>` (each name and ID is
  checked) and pushes the refresh from the builder with `git push
  --porcelain --force-with-lease <url>` as the bot. Forgejo's own
  receive-pack writes the repo, runs Forgejo's hooks and updates its
  branch table (FG10). The lease is checked by that receive-pack, so the
  compare-and-swap of the refresh and the inflight marker (FR1) work as
  before. `build --forge` takes the URL and never touches the repo;
  `gc`, `review gc` and `review list` skip forge audiences.
- **Bot pushes in the forge hook.** `forge.nuon` names the bot by its
  Forgejo user ID (required: no bot, no push). A bot push runs Forgejo's
  own check and then returns: it sends no request, because the refresh
  holds `refresh.<branch>` and `mirror.<audience>` while it pushes, and a
  request would wait for that refresh. After a delete by the bot (a layer
  left the allowlist), the post-receive deletes `refs/pull/<n>/*` of each
  pull request whose base layer ref is gone (base from the API with the
  hook token), runs `git reflog expire --expire=now --all` and `git gc
  --prune=now` in the forge's own repo and prints `forge: gc: done`; the
  refresh fails if that line is missing (D16, D20). Forgejo branch
  protection on `layer/**` is off: Forgejo refuses a delete of a
  protected branch even for the bot (D15).
- **AGit push during a revocation (D21).** Forgejo checks the base of a
  pull request and then writes `refs/pull/<n>/head`; the bot's delete and
  its gc can run in between. The post-receive of an AGit push takes the
  forge-side lock of that gc (`<forge repo>/layer-locks/review`) and
  deletes the refs of its own pull requests whose base is gone, then runs
  the gc. Either the gc saw the ref, or the check sees the gone base. The
  lock is the forge's own: the service never takes it, and the two
  forge-side holders take no other lock, so the lock order of the
  service does not change.
- **Service sandbox (D17, D18).** The service runs under its own
  sandbox: writes only to the state, the upstream, the spool and its own
  mirrors; no read of the forge's repos, database or tokens. The lock
  code finds a dead holder with `kill -0` (not the setuid `/bin/ps`,
  which a sandboxed process may not start). The spool is forge data:
  `serve` refuses a request or pack that is not a regular file, or a
  request over 1 MB.
- **Identity (condition 5).** `forge-user` finds the `users.tsv` row by
  `forge_id`. No row, or a pusher ID of 0, is refused. A login that
  differs from the row is a rename and is refused. A renamed or unknown
  approver does not count (a message names it); the merge then fails
  only if too few approvals stay. Forgejo has no setting that stops a
  local user or an admin from renaming (`routers/web/user/setting/profile.go`
  refuses only non-local users; `POST /admin/users/{name}/rename`
  exists), so the hook is the control.

## 3. Decisions

The owner instruction: on a design choice, four reviewers (C1 design fit
and C2 runtime with the repo; F1 correctness and F2 skeptic with a
bundle only), check their evidence, take the recommended option. One
round covered eight questions.

| # | Choice | Taken | Votes | Reason |
|---|---|---|---|---|
| D6 | Channel between the forge user and the mirror service | Spool directory and a dispatcher (`forge serve`), one process per request | all four | Testable without sudo; atomic rename like the existing locks; `exit 1` stays in the handler. `sudo -u` with a fixed command and an HTTP endpoint run by the service stay documented alternatives. |
| D7 | How the service gets the pushed objects | A pack from the forge hook | C1, F1 (F2: cleaner; C2: quarantine paths) | Quarantine paths would make the service run git with `GIT_DIR` in the forge repo (planted hooks, alternates, a symlink swap). A pack checked by `index-pack --strict` is data only. |
| D8 | Form of the forge merge | A direct entry; the policy refactored into `merge-policy` | all four | No temporary (a2) refs, no cleanup on refusal, no clash with `review gc`. The spike plan's "keep the (a2) refs as the record" is replaced by `review/forge.tsv` and `review/ci.tsv`. |
| D9 | Race fix | Inflight marker on the layer ref | all four | No lock change. Holding the mirror lock across the ref update is impossible from a hook, and it would break the lock order. Test with a negative control (FR1n). |
| D10 | Clean env | `env -i` allowlist for the handler and for the upstream push; HOME and global config in the state | all four | HOME was the spike's leak path. A file in the state (not `/dev/null`) for the global config, so a host can add `safe.directory` when users are split (C2, F2). |
| D11 | Service git in the forge repo | `core.hooksPath=/dev/null` on every call, `--receive-pack` for pushes, refuse alternates; production rule documented; a forge-side sync is the later step | C1, C2, F2 (F1: forge-side sync now) | Superseded by D14 (the service no longer runs git in the forge repo). Git has no switch to ignore repo config, so this boundary was partial. |
| D12 | Identity | `forge_id` column; renames and unknown IDs refused; a renamed approver does not count | all four (drop rule: F2) | Dropping an approver only lowers the count, so it adds no risk; a refused pusher, poster or merger fails the push. |
| D13 | Isolation proof without sudo | Forgejo (and every hook) under `sandbox-exec` with the state, upstream and fixture denied; the path guard; a probe from inside the hook; store and output oracles | all four (sandbox is one proof, not the whole proof) | The OS enforces the deny for the whole Forgejo process tree. The guard is defence in depth. The Linux CI job `e2e-forge` is the full proof with two OS users (D23). |

Reviewer facts checked:

- C1, C2: a local transport drops `GIT_CONFIG_PARAMETERS` and
  `GIT_CONFIG_COUNT/KEY/VALUE` for receive-pack, so `git -c
  core.hooksPath=... push <path>` does not reach it. Taken: the option
  goes in `--receive-pack`, as the existing copy step does. HOME and XDG
  still reach it; FE1 uses them.
- F1: "refresh takes `branch.<branch>`, so a delay inside the push-back
  lock hides the race" is wrong. A refresh takes `refresh.<branch>` and
  `mirror.<audience>` only (`refresh-branch`, `request-refresh`). FR1
  shows the refresh running during the delay, and FR1n shows the same
  test failing with the marker elsewhere.
- F1, C2: "a stale marker blocks the ref for ever" is wrong: a marker
  older than `INFLIGHT_TIMEOUT` (120 s, env
  `AUDIENCE_MIRROR_INFLIGHT_TIMEOUT`) is ignored.
- F1: `layer hook ci` (trusted CI) is a static check of paths and
  `LAYER.toml` files; it runs no code from the pushed tree.
- C2 (from memory): "Forgejo has a setting that forbids username
  changes". Not found in the 17.0.5 source (`modules/setting/service.go`).
- Found in the runs: a sandboxed process may not start the setuid
  `/bin/ps`, which the lock code used. So in that round only the forge
  side ran in a sandbox. D17 removed `/bin/ps`; the service now runs in a
  sandbox too, and still with the hostile env (FE1).

Second round (owner instruction of 2026-12-31: close risks (1) and (2)
of §6). Same four reviewers (bundle: the questions, this document, the
script and the e2e group), six questions.

| # | Choice | Taken | Votes | Reason |
|---|---|---|---|---|
| D14 | Full split | The service pushes the refresh to the forge over HTTP as a bot user; it reads the forge refs with `ls-remote`; it never opens the forge repo | all four | (b) "Forgejo pulls" needs a forge-side sync process (a Forgejo pull mirror is read-only: no pull requests) and moves the compare-and-swap out of the state, where the inflight markers are. (c) "git on a copy with the config off" cannot work: receive-pack into the real repo still reads its `config`. (a) keeps the lease, the inflight marker (FR1) and the lock order; Forgejo also keeps its branch table (FG10). |
| D15 | Branch protection on `layer/**` | Off | all four | Forgejo refuses a delete of a protected branch absolutely, and a non-fast-forward unless allowlisted (`routers/private/hook_pre_receive.go`). The bot must delete the ref of a revoked layer. The forge hook already refuses git deletes and non-fast-forwards of users. The API delete runs `git branch -D` with no hook (`services/repository/branch.go`): it removes a ref that the audience may read anyway, and the next refresh restores it (FG9). |
| D16 | Objects of a revoked layer in the forge repo | The forge hook's post-receive of a bot push with a delete runs the gc in the forge's own repo; the refresh checks its `forge: gc: done` line | all four | Runs before the bot push returns, like the old service gc. Forgejo's cron gc has no fixed time; a forge daemon adds a process. |
| D17 | Stale locks without `/bin/ps` | Holder `pid=..;host=..;since=..`; dead only when `kill -0` says "No such process" (C locale); otherwise the timeout | all four (F2 also: a `ps` start-time check on the stale path) | A reused PID only delays a take-over until the timeout; it never makes a second holder. The nushell `ps` costs about 200 ms per call. Nushell has no flock. D22 counts the timeout from the holder's last refresh. |
| D18 | Service sandbox | Writes only to the state, the upstream, the spool and the service's own mirrors (and `/dev`); reads denied for the forge's repos, database, `app.ini`, hook token and the test secrets; `TMPDIR` in the state. The e2e wraps `forge serve`, every service command and the upstream post-receive; the post-receive shim exits first for a push-back (a nested `sandbox-exec` fails) | C1, C2, F1 (F2: route the upstream refresh through `serve` instead) | The post-receive of a push-back does nothing and already runs in the service sandbox. Routing every refresh through `serve` is a larger change; production on Linux uses the OS users of §6 item 1, where `sandbox-exec` does not exist. |
| D19 | Hardening from the review | The bot check in both hooks before any spool I/O; `forge.nuon` must name the bot; the `LAYER_MIRROR_REFRESH` skip of the forge hook is gone; every git call to the forge in a clean env with the token in an env header, no redirects, no credential helper; the `ls-remote` answer is validated; spool files must be regular files (request at most 1 MB) | all four (each item from one or more) | Without the bot check in the post-receive, the refresh would wait for itself until the lock timeout (C1, C2, F1, F2). The refresh inherits the env of its caller (C2: `url.insteadOf`, `http.proxy`), so FE1b tests that. The spool is forge data (F2: a symlink or a FIFO). |

Reviewer facts checked (second round):

- F1: "gc takes the branch refresh locks unsorted, so it can deadlock with
  the round of `main`" is wrong: `known-branches` puts `main` first.
- C1, C2, F1, F2: "a reused PID never lets two holders in" is right, but
  the timeout path takes over a holder that still runs (a gc or a full
  refresh longer than 600 s). This is not new; `docs/secret-layers.md`
  §8 now says so. Fixed in the fourth round: each holder refreshes its
  lock (D22).
- C2 (experiments): in SBPL a later filtered rule beats an earlier one,
  and a filtered allow beats an unfiltered `(deny file-write*)`; rules
  match resolved paths; `mktemp` needs a writable `TMPDIR`. The service
  profile follows this order. Found in the runs: a read deny of a
  directory also blocks `mkdir -p` below it, so the profile allows the
  metadata of that directory.
- F2: "FH1 can never fire" (the keys of the instruction run nothing in a
  bare repo, and the service opens no repo). Taken: FH1 has a positive
  control (the old local transport runs the planted
  `core.alternateRefsCommand` from `include.path` outside the forge), and
  counts the canaries that Forgejo's own git runs during the case.
- C1: "Forgejo may lock the repo while a user's push is in its
  post-receive, so the bot push of the M1 refresh may hang". Not seen:
  FG1, FG6, FR1 and FL1 pass.
- Not changed (out of scope, from F2): the take-over guard has a
  check-then-remove race after a guard older than 30 s; a forge-side
  `gc --prune=now` can race a concurrent user push into the forge repo
  (the old service gc had the same race: the mirror lock never held off
  Forgejo).

Third round (2027-01-01, owner instruction: no review ref of a revoked
layer may stay, not even after a racing push). Same four reviewers, on
the (a2) race (`docs/secret-layers.md` §10.7) and on the forge path.

| # | Choice | Taken | Votes | Reason |
|---|---|---|---|---|
| D20 | Pull request refs at revocation | The bot's post-receive (`forge-gc`) deletes `refs/pull/<n>/*` of each pull request whose base layer ref is gone, before its gc; the base comes from the API | C2, F1, F2 (C1: the same, in a separate PR) | Before, every pull request of a revoked layer kept its objects in the forge repo for good; that is a larger leak than the race. An error (for example of the API) stops the gc line, so the refresh fails and says so. Git alone cannot tell the base of a pull request: filtered histories of two layers can share no commit, so a merge base proves nothing. |
| D21 | AGit push during a revocation | The post-receive of an AGit push re-checks its own pull requests under a forge-side lock shared with `forge-gc` | C2, F1, F2 | The same shape as the (a2) fix. Only the pull requests of the push: a base that a user deleted through the API (no hook, D15) comes back at the next refresh, and its pull requests must stay. |

Reviewer facts checked (third round):

- C2 (from memory): git passes post-receive the ref that proc-receive
  reports (`refs/pull/<n>/head`), not `refs/for/...`. Not needed: the
  check finds the pull requests of the push by ref or by head commit.
- C2 (from memory): Forgejo closes the pull requests of a deleted base
  branch (async) and keeps `refs/pull/<n>/head`. FV1 shows that the refs
  stay without D20 (the control p3).
- F1, F2: tags of a gone layer also keep objects. Not changed: a user tag
  needs the API (FG9 writes one without the hook); §6 item 5 keeps it.

Fourth round (2027-01-01, owner instruction: a running `forge serve`
keeps its lock; a dead one loses it; a hung one is reported, not
replaced; fix other long-held locks the same way). Found by the health
work: `forge serve` took `serve.lock` once and never renewed `since`, so
after 600 s a second `serve` took over the lock of a live one. Same four
reviewers (bundle: a brief with the options and the lock code).

| # | Choice | Taken | Votes | Reason |
|---|---|---|---|---|
| D22 | Lock of a long holder | The age of a lock is the mtime of its symlink. A thread of the holder (`lock-keep`, a nushell job) touches the symlink every quarter of the timeout (at least each second) while the process lives, and stops when the lock is no longer its own. For every lock: `with-lock`, `request-refresh`, `forge serve`. A waiter judges a lock again under the `.takeover` guard. `serve` stops when its lock is no longer its own. Health: a live holder over the timeout is an action ("keeps the lock: hangs or runs long"); an old heartbeat with a live, refreshed `serve.lock` is an action ("holds serve.lock but hangs: restart it") | serve: C1, F1 (C2: the loop touches the lock; F2: the loop rewrites `since`). Other locks: C1, C2, F1 (F2: leave them) | D17 holds for long holds too: a live holder is never replaced, and a dead or reused PID only delays. A lock refreshed by the loop (C2, F2) replaces a hung `serve` after 600 s, and the owner wants a hung `serve` reported, not replaced. Dead-only for `serve.lock` (option B) blocks for ever on a reused PID after a reboot, or on another host (C1, F1, F2). The same gap existed for gc or a full refresh longer than the timeout (§3 second round). |

| D23 | Linux CI with two OS users | The job `e2e-forge` runs group F on every pull request. `scripts/forge-users.nu` makes `lmforge` (Forgejo and its hooks), `lmsvc` (the service) and the group `lmspool` (both, for the spool). Each side's directories belong to its user, setgid, no access for others. Spool root and `res/` 2750 (`lmsvc:lmspool`), `req/` 2770, `work/` 2700. Umask 027 for the service, 007 for the forge. The harness user is in all three groups (a new login with `sudo -u`, umask 007) and adds `safe.directory=*` only to its own git env. Forgejo: the official linux-amd64 binary, pinned by SHA-256 | C1, C2, F2 (model); C1, F1, F2 (spool root 2750) | The harness reads and writes both sides (about 100 git calls into the forge repo and the upstream, the database, state files). Group read keeps those calls as they are on macOS. It writes files that Forgejo made (hooks, `config`, `gc`) and admin commands as `lmforge`, because Go's fixed modes can drop group write. macOS keeps `sandbox-exec` and the source build. |

Reviewer facts checked (fifth round, D23):

- C1, F1, F2: with a spool root of 2770 the forge can rename `res/` and
  write its own answers, or plant a symlink that the service then
  writes. Taken: the root is 2750 (`lmsvc:lmspool`); the harness writes
  `stop` as `lmsvc`.
- F2: with umask 007 the service makes answers that the forge can
  write. Taken: the service runs with umask 027. The upstream, which the
  harness and the service both write, gets `core.sharedRepository =
  group`.
- C1, C2, F2: `sudo` resets `PATH`, and glibc drops `TMPDIR` before a
  setuid program. CI showed more: the runner's sudo (sudo-rs) ignores
  `-E`, so the first run passed FE1 with no hostile env in the service.
  Taken: the wrapper passes every string variable of the caller through
  `env -i` (so FE1 keeps its hostile `HOME`, FI1 its probe variable).
  The upstream post-receive goes through the same wrapper (the `fg-as`
  subcommand of the e2e).
- C1, C2, F2: `kill` of a process of another user fails. Taken: `fg-stop`
  kills a Forgejo that its `sudo` left through `sudo kill`.
- C1: the work directories were 0770 under umask 007. Taken: `o+x` on
  `.work.noindex`, the work directory and the forge directory.
- C1, C2: Forgejo writes `app.ini` back. Taken: on Linux `app.ini` is in
  the forge user's work path; the e2e checks the exit code of `migrate`.
- C1: FG11 runs admin commands during the run. Taken: all Forgejo admin
  commands run as `lmforge`.
- C2: `mise x` installs every missing tool, and the service cannot use
  mise shims with its clean `HOME`. Taken: `mise x` names its tools, with
  `MISE_EXEC_AUTO_INSTALL=false`, and puts the real tool paths first.
- C1, C2, F1, F2: cache the Forgejo marker with the binary; restore on
  every run, save only on main; check the hash of a cached binary again.
  Taken. F1: `persist-credentials: false` on checkout, because the side
  users pass through `$HOME`. Taken.
- Canaries (FH1, FI2): on Linux the side is the OS user (`id -un`);
  Forgejo may make `app.ini` 0600, so the file test cannot tell the
  harness from the forge.
- Not taken (F1): take the harness out of the groups and do every read
  through `sudo -u`. That changes about 100 calls of the cases; the group
  model keeps them as on macOS, and the harness is test code, not a side.
- Not taken (F1, F2): the first `build vault` as `lmsvc`. `build` makes
  the state, and the state's parent is the harness's work directory. The
  build is setup, not a case (C1, C2); every later service command runs
  as `lmsvc`.
- Not taken: FH1's refresh outside the service sandbox. On Linux the OS
  user is the sandbox, and only `lmsvc` can read the bot token in the
  state, so that refresh runs as `lmsvc`. macOS still runs it outside.
- Not taken (F2): `hidepid` on `/proc`. Argv holds no token (the token
  is in the env header, D19); the runner is a test machine.

Reviewer facts checked (fourth round):

- C2 (experiments, nushell 0.117 on macOS): a job keeps running while the
  main thread runs an external, `complete` or `sleep`; all jobs end with
  the process (normal end, `exit`, an uncaught error); `touch
  --no-deref` sets the symlink's own mtime and creates nothing on a
  missing path (it raises, so the thread stops); `ls -a <symlink>` gives
  the symlink's own mtime. Checked again here (manual `serve` run: the
  lock 7 s old by `since`, mtime 1 s old).
- C2: `try`/`catch` does not end a job, and `job kill` can raise for a
  job that ends meanwhile. Taken: `lock-release` kills the thread in a
  `try` before the `rm`, on the normal and on the error path.
- C2, F1: `take-over` compared only the target, so it could remove a
  lock that its holder refreshed after the first look (a frozen holder
  that woke up). Taken: the waiter judges the lock again under the guard.
- F1, F2: a `serve` whose lock went to another process must stop.
  Taken: the loop checks the lock each second (K5).
- Not taken (F1): a boot ID in the holder record and a waiter that
  watches a lock for a full timeout before it takes it over (against a
  frozen holder or clock skew). A frozen holder can still lose its lock
  (SIGSTOP, a host that sleeps for longer than the timeout); §8.2 of
  `docs/secret-layers.md` says so. The guard breaker race of the second
  round stays out of scope.
- Not taken (F2): leave the other locks. A gc or a full refresh over the
  timeout had the same double-holder bug.
- Cost: an upgrade from a version that judges by `since` can take over a
  lock of a new holder; stop all hooks, timers and `serve` first.

Runs (D22, two runs each, the second after a rebase with a fresh
`layer` build): all non-forge groups, 61 of 61 PASS (the 58 earlier
cases and K5, K6, H8); group F, 26 PASS and the FG9 tag INFO, FL1 rounds
in 9.2-11.2 s with no take-over. Main's script with the new e2e (groups K
and H): K5, K6 and H8 fail, as do K3 and K4 (they now expect the new
text "not refreshed for").

## 4. How the five conditions are met

| # | Condition | Built | Test |
|---|---|---|---|
| 1 | Forge mode in `audience-mirror.nu`; thin shim | `forge hook`, `forge install`, `forge serve`, `forge handle`; the shim is two lines of `#!/bin/sh` | FG0-FG11 |
| 2 | Race between the upstream push and the ref update | Marker on the layer ref | FR1 (refresh during a 5 s delay after the upstream push: the ref stays, the merge lands); FR1n (marker on another ref: the refresh moves the ref, the merge fails with the commit upstream) |
| 3 | Clean env for the push-back | `env -i` allowlist (`clean-env`) | FE1: the service runs with HOME, XDG, `GIT_CONFIG_*` and `GIT_CONFIG_PARAMETERS` all set to accept-all hooks with a canary. FG1 and FG7 are still refused by E10, and no canary appears. Control: the same env on a plain push skips the upstream hook and the sealed edit lands. |
| 4 | Forgejo cannot read `builder.git` | Two processes, separate state, spool, pack transfer, path guard; production: two users (§6) | FI1: a probe from inside the forge hook cannot read `state/config.nuon`; `cat` from the Forgejo sandbox fails; the guard refuses a state accessor; no forge output holds an upstream commit ID or the state path. FG8: no hidden object in the forge repo, no upstream commit ID in `forgejo.db`. Full split (D14): FH1 (a hostile repo config runs nothing in the service; positive control on the old transport), FI2 (planted hooks and alternates never act in the service), FS1 (the service sandbox denies the forge's files; the old transport fails in it). |
| 5 | Users keyed on the Forgejo ID; renames refused | `forge_id`, `forge-user` | FG11: the admin renames erin; her web edit is refused ("renames are refused"), her approval does not count, the merge fails; a new user named erin (new ID) is refused ("unknown forge user") |

## 5. Results (run 2026-12-31, all pass)

| Case | Check | Result |
|---|---|---|
| FG0 | Forgejo makes the repo (201), settings, `forge install` shims (in the forge sandbox); `build --forge` in the service sandbox fills it over HTTP as the bot; all refs = filtered tips; the token is in the state | PASS |
| FG1 | Direct pushes: alice's sealed edit refused by the upstream (E10); carol's lands; M1 | PASS |
| FG2 | AGit pull request; diff = `git diff`; no branch; upstream unchanged | PASS |
| FG3 | Merge with no approval: refused | PASS |
| FG4 | A core owner's approval does not count for platform | PASS |
| FG5 | Approval of an older head does not count | PASS |
| FG6 | carol cannot merge; erin merges: lands, layer ref = head, M1, CI author alice, `forge.tsv` line | PASS |
| FG7 | Trusted CI with the author's identity: alice's sealed edit refused, carol's lands | PASS |
| FG7b | A pull request that adds the hidden vault layer to `include`: trusted CI fails with a redacted E11 (no `vault` in the output); the full text goes to `review/ci-notify.tsv` as one `refused` record (spec §8 rule 12), as RV9b for `review=merge` | PASS |
| FG8 | Forge repo: 99 objects, 0 hidden; 0 upstream commit IDs in `forgejo.db` | PASS |
| FG9 | Web edit lands through the hook; new branch refused; git delete refused ("delete refused"); API delete (no hook, no protection) removes the ref and the next refresh restores it, upstream unchanged; tag written without the hook | PASS (tag: INFO) |
| FG10 | Branch API = Git and Forgejo's branch table = Git (0 of 4 stale): the bot pushes through Forgejo | PASS |
| FR1, FR1n | Race and its negative control, the refresh over HTTP into the repo whose receive-pack waits in the hook | PASS |
| FE1 | Hostile env | PASS |
| FE1b | A hostile HTTP env (`url.<forge>.insteadOf` and `http.proxy` to a dead port) on a refresh and on the upstream post-receive: the forge ref moves (control: `ls-remote` with that env fails) | PASS |
| FI1, FI2 | Isolation; hooks and alternates planted in the forge repo: 0 run in the service | PASS |
| FH1 | Hostile forge repo config (`core.fsmonitor`, `core.hooksPath`, filters, `core.sshCommand`, `include.path` with `core.alternateRefsCommand`, pager, editor, askPass, credential helper, gpg, diff): control (old local transport) runs `alternateRefsCommand` outside the forge; the service (upstream push, refresh outside and inside its sandbox, gc) runs 0 canaries; Forgejo's own git runs 6 (its repo, its sandbox); refs = filtered tips | PASS |
| FS1 | Service sandbox: forge config, `forgejo.db` and the hook token unreadable, the forge repo unwritable, the state readable and writable; the old transport fails in it (exit 128); the sandboxed `serve` handled 20 requests | PASS |
| FB1 | A bot push moves the forge ref with 0 spool requests; a wrong bot ID: the refresh is refused ("unknown forge user") in 2.1 s; fixed: the next refresh lands | PASS |
| FG11 | Renames | PASS |
| FL1 | 3 rounds of a forge merge + 2 refreshes + gc at once (2 s hold in each branch refresh): all done in 9.8-11.6 s (two runs), merges land, no take-over, no lock file left | PASS |
| K5 (D22, group K, no Forgejo) | Lock timeout 4 s. `serve` A holds `serve.lock` for more than 5 s by `since`, its mtime at most 2 s old; `serve` B is refused ("another forge serve holds") and the lock target stays A's. After SIGKILL of A, `serve` C takes over at once ("holder pid <A> does not run"). A foreign lock put in C's place: C stops ("another process took over") and leaves it. Main's script fails this case: B takes over A's lock | PASS |
| K6 (D22, group K) | Lock timeout 4 s, 7 s hold in each branch refresh: a second `refresh` waits 15.7 s for the first and takes nothing over; both exit 0, no lock file left. Main's script fails: the second takes over | PASS |
| H8 (D22, group H) | Spool with a `serve.lock` of a live PID, 3600 s old by `since`, fresh mtime, and an old heartbeat: action "forge serve pid <pid> holds serve.lock but hangs: restart it", no `serve.lock` item. The same lock not refreshed (mtime 2020): action "stale: not refreshed for ..." and "forge serve does not run". Main's script fails: it says "does not run" for the live holder | PASS |
| FV1 | Revocation: product leaves the public allowlist; the bot deletes its ref; `forge-gc` deletes the ref of the open pull request p1; the AGit pushes of p2 and p3 wait in their post-receive and `forge-gc` leaves them (test file), then p2's check deletes p2 (exit 0, message); p3 with its check off (control) keeps its ref and product objects; after the control's ref goes, 47 objects only product reached, 0 left in the forge; 0 unreachable objects | PASS |

A merge that lands takes 5.0-7.3 s (FG6 and FG7, three runs) on the
loaded test host (load 9-12); the first build took 4.1-6.0 s. The
refresh now pushes over HTTP through Forgejo's hooks. A refused merge
returns in 1.3-2.3 s (FR1n waits for its 5 s test delay).

## 6. Production steps (not done on the test machine)

1. **Two OS users.** Forgejo runs as `forgejo`; `forge serve` runs as
   `mirror`, which owns the state and the upstream (mode 0700). The spool
   is group-owned: `forgejo` may write `req/` and read `res/`; only
   `mirror` writes `work/` and `res/`. `forge.nuon` and the hook token
   belong to `forgejo`. Run `serve` from a service unit with a fixed
   PATH of directories that `mirror` owns. Sandbox the unit as the e2e
   does with `sandbox-exec` (D18), for example with systemd
   `ProtectSystem=strict`, `ReadWritePaths=` the state, the upstream and
   the spool, and `InaccessiblePaths=` the Forgejo data. The upstream
   post-receive (a refresh) runs as the user that pushes to the upstream;
   give it the same limits.
2. **Bot user.** A Forgejo user with write access to the audience repos
   only (no admin), a token with scope `write:repository`, its user ID in
   `forge.nuon` (`bot`). The service keeps the token in
   `<state>/forge/<audience>.token` (mode 0600) and sends it only to the
   forge URL (no redirects). No branch protection on `layer/**` (D15);
   protect tags instead (item 5). The service runs no git in the forge
   repo, so it needs no `safe.directory` entry.
3. **Closed: the forge repo boundary** (risk (1) of the first build).
   The service no longer opens the forge repo (D14); FH1 shows that a
   hostile repo config runs nothing in the service. What stays: Forgejo
   reads its own repo config, so the forge user can break or refuse its
   own writes (the refresh then fails and says so); the forge is trusted
   for its own repo. A forge-side `gc --prune=now` after a revocation can
   race a user push into the forge repo at the same moment (the old
   service gc had the same race).
4. **Trust.** The forge is trusted for identity, as `git http-backend`
   with `REMOTE_USER` is today: a compromised Forgejo can claim any user
   and any approval. The split protects the secrecy of the hidden layers
   and the service process, not the integrity of approvals.
5. **Spike §7 items 3, 7, 8 stay open:** Forgejo settings as code
   (protected tags, one organization per audience), CI status on the PR,
   and Linux packaging (a container by digest; the CI job uses the
   official binary, pinned by SHA-256, D23). Item 5
   (the branch table sync) is done: the bot pushes through Forgejo
   (FG10). Revocation deletes `refs/pull/*` of a gone layer before the
   gc (D20, D21; FV1). It must also delete `refs/tags/*` of a gone layer:
   not built (protect tags instead, item 2).
6. **Linux CI.** Done: the job `e2e-forge` runs the forge group on every
   pull request with the two OS users of item 1 (`lmforge`, `lmsvc`) in
   place of `sandbox-exec` (D23).
