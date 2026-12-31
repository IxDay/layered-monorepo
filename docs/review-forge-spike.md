# Review forge spike (option a1), 2026-12-31

Status: spike done on the fixture. Result: **conditional go** for (a1)
with Forgejo (§6). The forge can be the review UI. It needs the build
steps of §7 before production use.

Update 2026-12-31: the owner took the go. §7 items 1, 2, 4 and 6 are
built as the forge mode of `scripts/audience-mirror.nu`
(`docs/review-forge.md`). The spike script is gone: its build step is
`scripts/review-forge.nu build`, and its cases are group F of
`scripts/audience-mirror-e2e.nu`. The commands below are the spike's.

Question (`docs/secret-layers.md` §10.3, option a1): can a self-hosted
open-source forge be the review web UI for ONE audience mirror, and keep
the rules of option (a2)? The rules: approvals by the owners of each
changed layer, trusted CI, the merge through the push-back with the
author's identity, M1, one history, and no leak of hidden layers.

Script: `scripts/review-forge-spike.nu`. All data stays in
`.work.noindex/forge` (marker file `.review-forge-spike`). Passwords
and tokens are generated per run in `run/secrets` (mode 0600). A run
without `--keep` deletes them.

```sh
mise run release                                  # layer (or pass --bin)
nu scripts/review-forge-spike.nu build            # Forgejo 17.0.5 from source, 1 min
nu scripts/review-forge-spike.nu run [--port 3939] [--bin <dir>] [--keep]
```

## 1. Setup

- **Forge.** Forgejo 17.0.5, the current release. Forgejo publishes no
  macOS binary (only linux-amd64, linux-arm64, linux-arm-6 and the
  source). `build` downloads `forgejo-src-17.0.5.tar.gz` to a file,
  checks its SHA-256 against the pinned value (which equals the
  release's `.sha256` file), and only then extracts it. A wrong hash
  stops the step (tested with `--sha256 000...`). The tarball holds
  `vendor/` and the built web assets, so the build needs only Go
  1.26.11 from mise (`GOTOOLCHAIN=local`) and clang. Build time: 56 s,
  `-p 4`. Tags: `bindata sqlite sqlite_unlock_notify`. No Docker.
- **Fixture.** As `scripts/audience-mirror-e2e.nu`: the fixture
  upstream with `layer hook pre-receive` and the refresh hook, a
  builder, and two mirrors: `public` (readers `""`) and `vault`
  (readers `@vault-team`). The public mirror is built at
  `<forgejo repo root>/root/public.git`, and Forgejo adopts it (API
  `POST /admin/unadopted/root/public`). The vault mirror stays a plain
  bare repo; it shows the M1 refresh of another mirror.
- **Users.** Forgejo users `alice`, `carol`, `dave`, `erin` (and the
  admin `root`). Each is a collaborator with write access. `users.tsv`
  maps the same names: alice and erin `@platform-team`, carol
  `@core-team`, dave both.
- **Repo settings.** Only the merge style `fast-forward-only`. Wiki,
  releases, projects, packages and Actions off
  (`DISABLED_REPO_UNITS` and the repo API). Branch protection on
  `layer/**` (push allowed, no delete). Registration off,
  sign-in needed to view, SSH off.
- **Glue.** `hooks/pre-receive.d/layer` and `hooks/post-receive.d/layer`
  in the mirror repo call `review-forge-spike.nu hook pre-receive` /
  `hook post-receive`. The glue calls the **unchanged**
  `scripts/audience-mirror.nu` hooks (§3). The hook reads pull requests
  and reviews with a separate token of scope `read:repository`.

## 2. Decisions taken by review

The owner instruction says: on a design choice, four reviewers (C1 design
fit and C2 runtime with the repo; F1 correctness and F2 skeptic with a
bundle only), check their evidence, take the recommended option. One
round covered five choices. The evidence was checked in the Forgejo
17.0.5 source and in the runs.

| # | Choice | Taken | Votes | Reason |
|---|---|---|---|---|
| D1 | How to run Forgejo on macOS arm64 | Native build from the checked source tarball | C1, C2, F1 (F2: Docker) | Hooks run on the host with the same `nu`, `git`, `josh-filter` and `layer` as the e2e. Docker needs Linux builds of `layer` and `josh-filter`, or a bridge to the host. Gitea darwin would test another product. F2's point (production isolation) goes to §7 item 6. |
| D2 | How a topic becomes a pull request | AGit: `git push origin HEAD:refs/for/layer/<id>/<branch>/<topic>` | all four | Forgejo makes the PR with head `refs/pull/<n>/head` and no branch in `refs/heads`, so the refresh and `mirror-refs` do not see it. The poster is the pusher. |
| D3 | Where approvals and policy live; how the merge runs the push-back | Translate at merge time into (a2) state, then call the unchanged `audience-mirror.nu pre-receive` with `review=merge` | all four | One policy engine (owners per changed layer, counts, trusted CI, push-back with the author's identity). Forgejo's own required approvals and CODEOWNERS do not know `LAYER.toml` owners per layer. A forge mode inside `audience-mirror.nu` is the clean long-term form (§7 item 1). |
| D4 | Order of Forgejo's check and our hook | Our hook runs Forgejo's check first and stops when it fails | all four | Forgejo's hook runner runs every hook and does not stop at the first failure (`modules/git/hook_generate.go`). Our hook pushes upstream, so it must not run after a refusal. Forgejo's check is read-only (`routers/private/hook_pre_receive.go`), so the double run is safe. |
| D5 | Refresh pushes into the Forgejo repo | `ONLY_ALLOW_PUSH_IF_GITEA_ENVIRONMENT_SET = false`; accept a stale branch table; a resync is a later step | C2, F1, F2 (C1: `GITEA_INTERNAL_PUSH` in the refresh, a script change) | Refresh pushes have no Forgejo env, and Forgejo refuses them by default (`cmd/hook.go`). The stale part is shown in FG10. |

Reviewer facts corrected during the spike:

- C2: Forgejo sets a global `core.hooksPath` under its own HOME
  (`modules/git/git.go`). So Forgejo's check is
  `<forgejo HOME>/hooks/pre-receive.d/gitea`, not a file in the repo.
  Adopt does not rewrite the repo's own `hooks/pre-receive`; Forgejo
  pushes skip it, local pushes (the refresh) still run it. Confirmed in
  FG0.
- C1: the a2 inflight marker of a forge merge names the topic ref, not
  the layer ref that receive-pack sets. A refresh between the upstream
  push and the ref update can make the merge push fail after the
  upstream has the commit. Not hit in the runs; a fix is §7 item 1.
- F1: take the head from the push, not from the API, and count only
  reviews whose `commit_id` is the head. Done: the glue refuses unless
  the pushed commit equals the PR head and the old value equals the
  layer ref.

## 3. Flow

```
alice: git push origin HEAD:refs/for/layer/platform/main/f1
  Forgejo proc-receive: PR #1, head refs/pull/1/head (no branch)
reviewers: "Approve" in the web UI (review state APPROVED at a commit)
any user: "Merge" (fast-forward only)
  Forgejo: temp clone, git push <head>:refs/heads/layer/platform/main
    env GITEA_PUSHER_NAME=<merger>, GITEA_PR_ID=<id>
  pre-receive.d/layer (glue):
    1. Forgejo's own check (pre-receive.d/gitea); stop if it fails
    2. drop the Forgejo env, set HOME back to the service HOME
    3. PR by id (API): poster, base, head; refuse unless the push is a
       fast-forward of the layer ref to the PR head
    4. write the (a2) state: topic refs/review/layer/platform/main/pr-1
       at the head, creator record = poster, approval refs for each
       APPROVED review at the head by a user who is not the poster
    5. audience-mirror.nu pre-receive, stdin "<head> 0000 <topic>",
       REMOTE_USER=<merger>, push option review=merge
       -> owners per changed layer, policy, trusted CI, push-back with
          the poster's owners (LAYER_OWNERS), upstream hook S1/E10/E12
    6. refused: delete the (a2) state, exit 1 (Forgejo shows the
       `remote:` lines as the merge error)
  receive-pack sets the layer ref (the head: no new commit)
  post-receive.d/layer: delete the topic ref, then
    audience-mirror.nu mirror-post-receive "<head> 0000 <topic>"
    -> refresh of the branch, all mirrors (M1), approvals dropped
  Forgejo marks PR #1 merged
```

A direct push to a layer ref through Forgejo (git client or web edit)
calls `audience-mirror.nu pre-receive` with `REMOTE_USER` =
`GITEA_PUSHER_NAME`. (a2) review refs pushed with plain Git also work
through Forgejo the same way.

## 4. Results (run 2026-12-31, all pass)

| Case | Check | Result |
|---|---|---|
| FG0 | Adopt (204); settings; hooks in `hooks/pre-receive.d/`. The repo's own `hooks/pre-receive` stays, Forgejo pushes skip it. | PASS |
| FG1 | Direct push through Forgejo: alice (`@platform-team`) edits sealed `core/LICENSE`: the upstream refuses (E10, "pusher owns @platform-team"). carol (`@core-team`) does the same: it lands; all mirrors at the filtered tips when the push returns. | PASS |
| FG2 | AGit push makes PR #1 by alice, base `layer/platform/main`, head = the pushed commit, `refs/pull/1/head` only. The PR diff (API `.diff`) equals `git diff` in the mirror. Upstream and layer ref unchanged. | PASS |
| FG3 | Merge with no approval: HTTP 409, "no approval by an owner of layer platform", upstream unchanged, no (a2) refs left, PR open. | PASS |
| FG4 | carol (core only) approves: the merge is still refused for layer platform. | PASS |
| FG5 | erin approves h1, alice pushes h2 to the PR: Forgejo marks both reviews `stale`; the merge at h2 is refused (the approvals name h1). | PASS |
| FG6 | erin approves h2. carol merges: refused ("only the author or an owner of layer platform can merge"). erin merges: HTTP 200 in 4.0-4.7 s; upstream has the change; the layer ref is h2 (no new commit); all mirrors at the filtered tips when the API call returns (M1); the trusted CI record names author **alice**, not the merger; PR merged; no review ref left. | PASS |
| FG7 | Author identity at the merge: alice's topic that edits `core/LICENSE`, approved and merged by dave (a core owner): refused by trusted CI (E10, "author owns @platform-team"), nothing upstream. carol's topic with the same edit, approved and merged by dave: lands (4.1-5.3 s). | PASS |
| FG8 | Forgejo repo store: 92 objects, 0 vault objects, 0 monorepo commits, 0 monorepo root trees; no ref names vault; `vault` and the 8 upstream commit IDs appear neither in `forgejo.db` nor in the Forgejo logs. | PASS |
| FG9 | Web edit (contents API) on `layer/platform/main`: 201, goes through the hook, lands upstream. New branch `side`: 500, refused by the hook (not a layer ref). Delete `layer/platform/main`: 403 (branch protection). Tag `t1` via API: 201, **written without the hook**. | PASS (tag: see §5) |
| FG10 | An upstream push moves `layer/core/main`. The branch API reads Git and is right. In Forgejo's branch table, 4 of 4 rows differ from Git after the run (the refs that refreshes moved). | INFO (see §5) |

A refused merge returns in 1.3-3.0 s. A merge that lands takes 4.0-5.3 s (two runs)
on the loaded fixture host (load 10-14): Forgejo's temp clone plus the
(a2) merge (1.9-2.6 s in §10.7, RV8).

## 5. What did not work, and fixes

1. **Forgejo's `core.hooksPath` reached the upstream push (found and
   fixed).** The first runs let alice's sealed edit land upstream: the
   push-back's `git push` to the upstream inherited Forgejo's HOME, so
   receive-pack ran Forgejo's global hooks instead of the upstream's
   `layer hook pre-receive`. S1, E10 and E12 did not run. Forgejo's
   post-receive also got the upstream push and logged an upstream
   commit ID (`gitRepo.GetCommit(<id>) ... object does not exist`).
   Fix in the glue: drop the Forgejo env and set HOME to the service
   HOME before it calls `audience-mirror.nu`. After the fix: FG1 and
   FG7 refuse, and FG8 finds no upstream commit ID. Rule for any host:
   the push-back must not inherit a global `core.hooksPath` (§7 item 2).
2. **"Please try again later" (HTTP 405).** Forgejo runs its conflict
   check again after each refused merge, push to the PR, and review.
   While it runs, a merge is refused. A UI user clicks again; the
   script retries for up to 30 s (1-4 refusals, up to 2.4 s).
3. **Refs that Forgejo writes without hooks.** Tags from the API or UI
   (FG9), `refs/pull/<n>/head`, and branch delete and rename. Branch
   protection on `layer/**` blocks delete and rename. Tags and
   `refs/pull/*` hold only commits that are already in the mirror, so
   they leak nothing. A tag keeps objects after a revocation:
   `refs/tags/*` must go before `gc --prune=now` (§10.5 rule 2), and
   tag creation must be off (protected tags, `*` for nobody).
4. **Forgejo's branch table goes stale (FG10).** Refresh pushes have no
   Forgejo env, so Forgejo does not update its branch table. The branch
   API and the PR diff read Git and are right. The branch list page and
   "recently pushed" can be old. The policy never reads it.
5. **Merger identity is not the author.** The merge push carries the
   merger (`GITEA_PUSHER_NAME`) and no author. The glue reads the poster
   from the API by `GITEA_PR_ID`. This works, but it trusts Forgejo's
   database for the author, as (a2) trusts the creator record.

## 6. Answers and go/no-go

1. **PR view and approvals: yes.** AGit makes one PR per topic with the
   projected diff, from a plain `git push`, with no branch per topic
   (FG2). Forgejo stores approvals with the commit they name, and marks
   them stale after a push (FG5). The hook reads them by API and maps
   them to (a2) approval refs at merge time. Only reviews at the exact
   head count, and the (a2) owner check decides (FG3-FG6).
2. **Merge runs our push-back with the author's identity: yes.** The
   fast-forward merge push runs our pre-receive. The glue turns it into
   an (a2) merge: owners per changed layer, policy, trusted CI, then the
   push-back with the poster's owners (FG6, FG7). A refusal stops the
   Forgejo merge and shows our message. M1 holds: the post-receive
   refresh ends before the merge API call returns (FG6). One history
   holds: fast-forward only, the layer ref is the reviewed commit, and
   the upstream is still the only source.
3. **Leaks: nothing of hidden layers in the forge (FG8)**, after the fix
   of §5 item 1. The forge holds only the audience mirror. New attack
   surface: a web app with accounts, sessions and tokens (the hook token
   needs only `read:repository`); a site admin can act as any user and
   change a PR poster; Forgejo writes some refs without hooks (§5 item
   3). Most important: the hooks run as the Forgejo OS user, and the
   push-back needs `builder.git`, a full copy of the monorepo. A remote
   code execution in Forgejo would read every hidden layer. This is the
   same trust as `git http-backend` today, but with a much larger
   program in front.
4. **Identity: Forgejo login = `REMOTE_USER` = the `users.tsv` user.**
   Direct pushes use `GITEA_PUSHER_NAME` (FG1, FG9), merges use the PR
   poster for the push-back and the merger for the "who may merge"
   check (FG6). Logins can be renamed: map by `GITEA_PUSHER_ID` and the
   user ID of the API, or forbid renames (§7 item 4).

**Go/no-go: conditional GO.** The forge can serve as the review UI of
one audience mirror with the (a2) rules: all ten cases pass, and the
policy engine stays the tested (a2) code. The conditions are the steps
of §7 items 1-6. Without item 6 (Forgejo cannot read `builder.git`), the
forge adds a large program to the trusted base of the hidden layers.
Until then, (a2) stays the review path, and a forge is safe only for an
audience whose hidden-layer exposure is acceptable to the owner.

## 7. Build plan (if the owner takes the go)

1. **Forge mode in `audience-mirror.nu`** instead of the spike glue: a
   merge entry that takes the topic head, the author and the approvers
   from the caller, and sets the inflight marker on the layer ref that
   receive-pack sets (C1 risk). Test it in the e2e with a fake forge
   caller. Keep the (a2) refs as the record.
2. **Clean environment for the push-back.** Run the upstream push with
   a fixed environment (PATH, HOME of the mirror service, the
   `LAYER_*` variables), not the hook's environment. Add an e2e case:
   a global `core.hooksPath` in the hook env must not skip the upstream
   hook.
3. **Forgejo settings as code**: fast-forward only; wiki, releases,
   packages, projects, Actions off; registration off; sign-in to view;
   branch protection `layer/**`; protected tags for nobody; one
   organization per audience mirror, one Forgejo per audience.
   Revocation also deletes `refs/tags/*` and `refs/pull/*` of a gone
   layer, and closes its PRs.
4. **Identity**: create Forgejo users from the same directory as
   `users.tsv` (or OIDC); forbid renames; check `GITEA_PUSHER_ID`
   against the API user ID in the hook; refuse a user who is not in
   `users.tsv`.
5. **Forgejo DB sync** after a refresh: a refresh push with the env of a
   bot user, or the admin task that syncs branches. Cosmetic; the policy
   does not need it.
6. **Isolation of the builder** (F2): run Forgejo and its hooks as a user
   that cannot read the state dir. The hook passes the push to a small
   push-back service (the existing `audience-mirror.nu` under the mirror
   user, through `sudo` with a fixed command or a socket). The service
   reads the quarantine objects and does the rest. Spike this before
   production.
7. **CI in the forge**: audience CI as a commit status on the PR head
   (from `review ci-run`); trusted CI stays in the merge hook. Forgejo
   Actions stay off unless their runners are audience runners.
8. Linux packaging: the official linux-arm64/amd64 binary or container,
   pinned by digest; the spike's source build was only for macOS.

## 8. Cleanup

`run` stops the Forgejo process that it started (its job, then only a
`forgejo` process whose command names this run's `app.ini`) and, without
`--keep`, deletes `run/`. After the spike, `.work.noindex/forge` was
deleted (source, Go cache, binary). Only this document and the script
stay.
