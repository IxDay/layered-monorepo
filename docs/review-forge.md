# Review forge (option a1): forge mode, 2026-12-31

Status: built. A forge (Forgejo 17.0.5) serves one audience mirror as
its review web UI. The policy code is the (a2) code in
`scripts/audience-mirror.nu`. This document records the build of the five
production conditions of the spike (`docs/review-forge-spike.md` §6, §7),
the decisions, the tests and the production steps.

## 1. How to run

```sh
mise run audience-mirror-forge-e2e        # Forgejo build (once) + e2e group F
# or step by step
mise run release
nu scripts/review-forge.nu build          # Forgejo 17.0.5 from the checked source tarball
nu scripts/audience-mirror-e2e.nu --only F [--forge-port 3939] [--forgejo <bin>]
```

Group F is not in `mise run ci`: it needs the Forgejo build (Go, about
1 min with 2 jobs) and macOS `sandbox-exec`. The build downloads
`forgejo-src-17.0.5.tar.gz` to a file, checks its SHA-256 against the
pinned value and the release's `.sha256` file, and only then extracts
it. It deletes the source and the Go caches after the build. All files
stay under `.work.noindex/forge`.

Set up a forge for one audience (commands of a host; the e2e does the
same):

```sh
# service side (the mirror user): the mirror, flagged as a forge mirror
nu scripts/audience-mirror.nu build public --forge --readers "" \
  --upstream mono.git --state state --out <forgejo repos>/<org>/public.git
nu scripts/audience-mirror.nu forge serve --state state --spool spool &
# forge side (the Forgejo user): adopt the repo in Forgejo, then
nu scripts/audience-mirror.nu forge install --repo <forgejo repos>/<org>/public.git --conf forge.nuon
```

`forge.nuon` (forge side): `{url, repo, token, spool, audience}`. `token`
is the file of a Forgejo token with scope `read:repository`. `users.tsv`
(state) gets the column `forge_id`: the Forgejo user ID of each user.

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
   forge hook post-receive ───────────┼── spool ──>  refresh pushes into the forge repo
                                      │              (no hook runs, no alternates)
 never opens: state, builder.git, upstream          never runs: forge hooks or Forgejo data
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
  once per spool (`serve.lock`). After a restart it answers the requests
  left in `work/` with a refusal and never runs them again.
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
  `LAYER_OWNERS` and `LAYER_MIRROR_PUSHBACK`.
- **Service git in a forge-owned repo.** The forge user owns the repo,
  so it controls its `hooks/` and `config`. Every service git call into
  a mirror runs with `core.hooksPath=/dev/null` (`git-mirror`); a push
  from the builder puts it in `--receive-pack`, because a local
  transport drops the client's `-c` options. A mirror with
  `objects/info/alternates` is refused.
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
| D11 | Service git in the forge repo | `core.hooksPath=/dev/null` on every call, `--receive-pack` for pushes, refuse alternates; production rule documented; a forge-side sync is the later step | C1, C2, F2 (F1: forge-side sync now) | Closes the hooks and alternates paths at low cost. Git has no switch to ignore repo config, so the boundary is partial until the service stops writing into the forge repo (§6 item 3). |
| D12 | Identity | `forge_id` column; renames and unknown IDs refused; a renamed approver does not count | all four (drop rule: F2) | Dropping an approver only lowers the count, so it adds no risk; a refused pusher, poster or merger fails the push. |
| D13 | Isolation proof without sudo | Forgejo (and every hook) under `sandbox-exec` with the state, upstream and fixture denied; the path guard; a probe from inside the hook; store and output oracles | all four (sandbox is one proof, not the whole proof) | The OS enforces the deny for the whole Forgejo process tree. The guard is defence in depth. A Linux CI job with two users is the later full proof. |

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
  `/bin/ps`, which the lock code uses. So only the forge side runs in a
  sandbox; the service runs with the hostile env (FE1).

## 4. How the five conditions are met

| # | Condition | Built | Test |
|---|---|---|---|
| 1 | Forge mode in `audience-mirror.nu`; thin shim | `forge hook`, `forge install`, `forge serve`, `forge handle`; the shim is two lines of `#!/bin/sh` | FG0-FG11 |
| 2 | Race between the upstream push and the ref update | Marker on the layer ref | FR1 (refresh during a 5 s delay after the upstream push: the ref stays, the merge lands); FR1n (marker on another ref: the refresh moves the ref, the merge fails with the commit upstream) |
| 3 | Clean env for the push-back | `env -i` allowlist (`clean-env`) | FE1: the service runs with HOME, XDG, `GIT_CONFIG_*` and `GIT_CONFIG_PARAMETERS` all set to accept-all hooks with a canary. FG1 and FG7 are still refused by E10, and no canary appears. Control: the same env on a plain push skips the upstream hook and the sealed edit lands. |
| 4 | Forgejo cannot read `builder.git` | Two processes, separate state, spool, pack transfer, path guard; production: two users (§6) | FI1: a probe from inside the forge hook cannot read `state/config.nuon`; `cat` from the Forgejo sandbox fails; the guard refuses a state accessor; no forge output holds an upstream commit ID or the state path. FG8: no hidden object in the forge repo, no upstream commit ID in `forgejo.db`. FI2: hooks planted in the forge repo never run from service git; a planted alternates file is refused. |
| 5 | Users keyed on the Forgejo ID; renames refused | `forge_id`, `forge-user` | FG11: the admin renames erin; her web edit is refused ("renames are refused"), her approval does not count, the merge fails; a new user named erin (new ID) is refused ("unknown forge user") |

## 5. Results (run 2026-12-31, all pass)

| Case | Check | Result |
|---|---|---|
| FG0 | Adopt (204), settings, branch protection, `forge install` shims | PASS |
| FG1 | Direct pushes: alice's sealed edit refused by the upstream (E10); carol's lands; M1 | PASS |
| FG2 | AGit pull request; diff = `git diff`; no branch; upstream unchanged | PASS |
| FG3 | Merge with no approval: refused | PASS |
| FG4 | A core owner's approval does not count for platform | PASS |
| FG5 | Approval of an older head does not count | PASS |
| FG6 | carol cannot merge; erin merges: lands, layer ref = head, M1, CI author alice, `forge.tsv` line | PASS |
| FG7 | Trusted CI with the author's identity: alice's sealed edit refused, carol's lands | PASS |
| FG7b | A pull request that adds the hidden vault layer to `include`: trusted CI fails with a redacted E11 (no `vault` in the output); the full text goes to `review/ci-notify.tsv` as one `refused` record (spec §8 rule 12), as RV9b for `review=merge` | PASS |
| FG8 | Forge repo: 92 objects, 0 hidden; 0 upstream commit IDs in `forgejo.db` | PASS |
| FG9 | Web edit lands through the hook; new branch refused; delete blocked; tag written without the hook | PASS (tag: INFO) |
| FG10 | Branch API = Git; Forgejo's branch table stale (4 of 4) | INFO |
| FR1, FR1n | Race and its negative control | PASS |
| FE1 | Hostile env | PASS |
| FI1, FI2 | Isolation | PASS |
| FG11 | Renames | PASS |

A merge that lands takes 4.1-6.0 s (FG6 and FG7, three runs) on the
loaded test host (load 11-15), like the spike (4.0-5.3 s). A refused
merge returns in 1.3-2.5 s (FR1n waits for its 5 s test delay).

## 6. Production steps (not done on the test machine)

1. **Two OS users.** Forgejo runs as `forgejo`; `forge serve` runs as
   `mirror`, which owns the state and the upstream (mode 0700). The spool
   is group-owned: `forgejo` may write `req/` and read `res/`; only
   `mirror` writes `work/` and `res/`. `forge.nuon` and the hook token
   belong to `forgejo`. Run `serve` from a service unit with a fixed
   PATH of directories that `mirror` owns.
2. **`safe.directory`.** With two users, git refuses the service's calls
   into the forge repo ("dubious ownership"). Add `safe.directory = <forge
   repo>` to `<state>/gitconfig` (the global config of the clean env).
3. **The forge repo stays a partial boundary.** The service still runs
   git in the forge repo for the refresh (with no hook and no
   alternates). Repo config keys that git reads there stay under the
   forge user's control. The full fix: the service keeps its own mirror,
   and a forge-side process fetches from it (or the service pushes to
   Forgejo over HTTP as a bot user, which also keeps Forgejo's branch
   table in sync, FG10).
4. **Trust.** The forge is trusted for identity, as `git http-backend`
   with `REMOTE_USER` is today: a compromised Forgejo can claim any user
   and any approval. The split protects the secrecy of the hidden layers
   and the service process, not the integrity of approvals.
5. **Spike §7 items 3, 5, 7, 8 stay open:** Forgejo settings as code
   (protected tags, one organization per audience), the branch table sync,
   CI status on the PR, and Linux packaging (official binary or container
   by digest). Revocation must also delete `refs/tags/*` and
   `refs/pull/*` of a gone layer before `gc --prune=now`.
6. **Linux CI.** A GitHub job with two users and the forge group would
   prove the user split (runners have sudo). Not added.
