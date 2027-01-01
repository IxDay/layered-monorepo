# Layered monorepo: plan

Date: 2026-12-04, status updated 2027-01-01. Sources: `research/jj/`,
`research/google/`, `research/ecosystem/`. Each claim below is backed by a
link in those notes.

## 1. Goal

One repository, shaped as a tree of layers. A developer checks out one layer
(or a few) and works as if it were a small repo. A change that spans several
layers stays one atomic commit.

## 2. Decide first: what is a "layer"?

The research gives two different models. The plan depends on the choice.

| Model | Meaning | Prior art |
|---|---|---|
| **A. Partition** (recommended start) | A layer is a subtree (path prefix). Layers can include other layers (`core` ⊂ `platform` ⊂ `product`). Checkout of layer L = L + the layers it includes. | Sapling sparse profiles with `%include`, Perforce stream components, Josh workspaces, Bazel packages and visibility |
| **B. Overlay** | A higher layer overrides files of a lower layer at the same path (like OCI or OverlayFS). | Perforce `+` view lines, Josh `:[..]` composition, EdenFS overlay (local edits only). No VCS stacks versioned layers like OCI. |

Decision (2026-12-04): both. A first, then B on top of A. Model B has no
tested prior art as a versioned feature, so it gets its own design:

- **Content-agnostic.** The VCS cannot know the file type, so B is one
  generic mechanism for any bytes.
- **Extension points at path level (decided 2026-12-04).** A lower layer
  declares in its `LAYER.toml`:
  - `slots`: paths a higher layer is expected to replace. The lower file is
    a default. A replacement is a planned override: no stale alarm.
  - `dropins`: directories where each layer adds its own files (union, like
    `conf.d/`). Two layers adding the same file name is an error. Order by
    file name (`10-x`, `20-y`), as systemd does.
  - `sealed`: paths that no higher layer may override or whiteout.
  Paths with none of these marks take the explicit copy-on-write rules below.
- **Explicit copy-on-write.** An edit to a lower layer's file goes to that
  layer (reviewed by its OWNERS). An override is created only on purpose
  (`layer override <path>`), so no fork happens by accident. The override
  copies what the view shows, not the file of the owner (decision
  2026-12-26, spec §4.5).
- **Each override records its base.** An override is `(path, from, base,
  content)`: `from` is the layer that gave the visible lower content, and
  `base` is the blob ID of that content. The diff from base to content is
  the patch, so the copy model and the patch model are the same data.
- **Stale override = 3-way merge.** When the lower content changes, rebase
  the override: merge(base, new lower, override). Staleness follows the
  visible chain through `from` (spec §4.4). Text merges as usual. Binary
  files give a conflict. Store conflicts as first-class objects (jj model),
  so a stale override never blocks a checkout.
- **Deletes are whiteouts** with the same `from` and `base` record (OCI
  `.wh.` idea). A whiteout is made only on purpose (`layer whiteout
  <path>`, `jj layer-whiteout <path>`). A delete of a read-only file in a
  layer view is refused (E9).
- **Order:** the higher layer in the include chain wins. Two overrides of
  one path at the same level is an error.

## 3. Design principles taken from the research

1. **One history, one commit number.** A layer is a path prefix, not a repo.
   Cross-layer changes stay atomic. (Piper; Jaspan 2018: visibility is the
   top benefit of a monorepo.)
2. **The layer spec is a versioned file in the tree**, not server state.
   (Sapling profiles, Josh `workspace.josh`. Perforce keeps specs on the
   server, and that is its main weakness.)
3. **Layers compose by include.** A layer spec can include other specs.
   (Sapling `%include`, Perforce components, west recursive imports.)
4. **Checkout costs O(edits), not O(layer).** The final form is a base
   snapshot plus an overlay of local edits. (CitC, EdenFS, jj at Google.)
5. **Ownership and visibility are text files.** OWNERS per directory for
   write control. Build visibility rules stop a lower layer from depending on
   a higher one. (Google OWNERS, Bazel visibility.)
6. **CI always sees the whole tree.** Affected layers come from the
   dependency graph, not from what one developer checked out. (TAP,
   bazel-diff, Nx affected.)

## 4. Phases

Each phase ends with a demo and a go/no-go. Stop after any phase if it is
good enough. Each status block gives the date of its state. The Git
history keeps the dated log of each step. `docs/usage.md` is the user
guide for what is built.

Scale numbers: synthetic repo with 1M files, 200 layers and a view of
385k files, on a loaded machine (times are upper bounds).

### Phase 0: Model and spec — DONE

Status (2026-12-28): `spec/layers.md` defines `LAYER.toml`, model A
(§3), model B (§4), remap (§4.6), errors (§5) and the server rules
(§8, built). `fixtures/` builds a small monorepo with 5 layers (one is the
secret layer `vault/`). `fixtures/gen-large.nu` builds the large repos.

### Phase 1: Plain Git prototype — DONE

Goal: `layer checkout <name>` with a partial clone, sparse patterns for
the include closure, and hooks that refuse edits to read-only layers.
Phase 1 gives no per-layer history and no remap.

Status (2026-12-30):

- The `layer` CLI has `check`, `view`, `checkout`, `override`,
  `whiteout`, `rebase`, `setup`, `acl`, `josh-filter`, the pre-commit
  hook, `hook pre-receive` and `hook ci` (the server rules on a pull
  request, example `docs/examples/layer-check.yml`).
- `layer status`, `layer diff` and `layer switch` show the layer view in
  a plain Git checkout or a Josh clone, as the jj commands do. `switch`
  is for Phase 1 only (`docs/usage.md` §3.4).
- At 1M files: `check` 0.54 s, `view` 0.78 s, `checkout` 7.6 s (bound
  by Git), `git commit` with the hook 1.0 s (`docs/scale.md`).
- The hooks read only the layer metadata, not the full file list. At
  1M files, CPU: `hook pre-receive` of 1 commit 1.73 s to 0.42 s,
  `hook pre-commit` 0.62 s to 0.24 s (`docs/scale.md`, "Hooks").
- Open: `checkout` uses non-cone patterns (spec §7.3). No test has large
  blobs. History depth is measured: a tree clone grows by 3.08 KB per
  commit at 1M files (`docs/scale.md`, "Tree clone and history depth";
  §5 question 14).
- Tree clone (2026-12-29, spec §3.5, `docs/usage.md` §3.5): `layer
  clone` makes a partial clone with Git's sparse index and no
  directory for a layer that is not checked out. `layer ls` lists the
  layers and their state. `layer enter <path>` checks out one layer and
  fetches only its blobs; the path need not exist on disk. `layer
  leave` undoes it. `mise run e2e-dhh` runs it on the 11 public repos
  of the GitHub org DHHwasRight as one local monorepo: 2,646 files, 79
  layers on 3 levels (org, 11 repos, 67 brocanth crates). Over
  file://: clone 0.52 s with no blob; enter jt 0.28 s (56 files: 54 of
  jt, 2 of the org directory); `layer ls` 0.06 s; enter brocanth 0.30
  s (213 more files, crates stay out); enter one crate 0.29 s (12 more
  files); leave it 0.19 s. Index: 33 KB, 345 entries. A jj layer
  workspace has the same commands (`docs/jj.md` §8, Phase 4 table).
- Tree clone at scale (2026-12-29, `docs/scale.md`, "Tree clone"):
  cone mode (sibling directories leave out a nested layer), a layer
  index per HEAD tree, a state file and a lock per worktree, the
  sparse index (no skeleton on disk), E9 in the pre-commit hook, and
  hooks that follow HEAD moves. At 5,001 layers and 1M files: enter
  0.2-0.3 s (was 1.1-1.3 s), leave 0.2 s (was 1.3 s), `git status`
  0.02 s (was 0.08 s), clone 1.3 s (was 4.0 s); index 454 B after the
  clone and 308 KB after an enter (was 72 MB).

### Phase 2: Per-layer repos with Josh — DONE for model A

Goal: a layer is a normal small Git repo for plain Git clients.

Status (2026-12-28):

- `layer josh-filter <layer> [--remap] [--overlay]` generates the
  filter. Model A works: per-layer clone and history, exact push-back,
  atomic cross-layer commits, the same files as a Phase 1 checkout
  (`docs/clients.md` §3). A remapped clone is a full layer client
  (`docs/josh.md` §8.3).
- josh-proxy serves only the closure objects: a 28% layer clones in
  27 s and 27 MiB, a full clone in 83 s and 94 MiB (26.8.28,
  `docs/josh.md` §7.3). 26.12.4 (pinned by commit) fixes the pack-slot
  bug (`docs/josh.md` §9.5).
- `layer hook pre-receive` refuses new `layer check` errors, and E10
  changes by non-owners. E9 stays a client rule (`docs/josh.md` §8).
- Model B through Josh fails for new, deleted and whited-out files, and
  one case loses an edit (`docs/josh.md` §4). Use jj for model B.
- `mise run cross-client` checks Phase 1, Josh and jj on the fixture.
  All 24 read cases and 131 edit cases match (`docs/clients.md`).
- Secret layers (`docs/secret-layers.md`): the gate in front of
  josh-proxy is a conditional go (§7.4). The mirror per audience is a
  go on the fixture (§8), and it is the chosen design (decided
  2026-12-28, §5 question 3). At 1M files, one `josh-filter -g` process
  filters all changed layers: the refresh after a push to a layer that
  all 200 layers include takes 2.35-2.57 s, down from 22.8-23.5 s
  (§8.8). With one lock and one refresh round per upstream branch, push
  throughput at 1M files with 2-4 branches is 1.3-2.2x the single lock,
  and the refresh of one push is 1.8-2.2 s (§8.4, T1; `docs/scale.md`).
- Real repo (`docs/josh.md` §10, 2026-12-31): on the DHHwasRight
  monorepo with its real history (1,328 commits), a clone through
  josh-proxy takes 1.8-4.0 s with an empty cache and 0.5-1.2 s warm; a
  fetch or a push takes 0.6-2.0 s. The first filter costs 0.1-1.4 s per
  1k commits and grows with the filter parts. A new mapping needs no
  server-side commit (that limit is about `workspace.josh`): it is a
  normal `LAYER.toml` push, and the first clone of the new filter takes
  0.68 s. It changes the filter of each layer whose closure grows (51 of
  79), so those clones get new commit IDs and must rebase to move.
  On one interleaved mainline (each commit carries all repos), only the
  org filter costs more (2.03 s against 1.69 s); the conclusion does not
  change (`docs/josh.md` §10.3.1).
- Open: at 1M, the branch lock hold is
  now 1.7-2.6 s, and the wall-time gain is 1.56-1.95x. The refresh
  (2-4 s) now costs more than the push-back under its lock (§8.4). A
  push still returns only when all mirrors have the commit (decided,
  §5 question 13).

### Phase 3: jj-native layers — DONE

Status (2026-12-28): `jj-layer` (jj 0.48.0 with a `layer` working copy)
shows the live layer view and maps each edit back. It does all model B
cases, also the cases that fail with Josh. Items, in `docs/jj.md`:

| Item | State | Where |
|---|---|---|
| Refusal UX: a refused edit is a warning, `jj layer-restore` clears it | Done | §5 item 1 |
| Conflicted commits in the view | Done | §5 item 2 |
| `jj layer-override`, `jj layer-whiteout` | Done | §5 item 3 |
| Layer in the operation log, `jj layer-switch` is undoable | Done, no jj change | §5 item 4 |
| Incremental view update: O(edits) in the layer code | Done | §5 item 5, §7.5-7.6 |
| Opt-in remap, `layer-diff`, `layer-status`, `layer-file-show` | Done | §5 item 6 |
| Commits from other clients: checked on the server or in CI | Partly: E9 stays a client rule | §5 item 7 |
| Per-layer history: `jj layer-log [-- <path>...]`; the view root is the whole view | Done | §5 item 8, spec §4.6 rule 7 |
| `jj layer-rebase [--accept]` | Done | §5 item 9 |
| Watchman, clone of a clean workspace, parallel first check-out | Done | §7.7-7.9 |
| View trees in a local view store (no tree upload at check-out or switch), gc above 10,000 objects (`jj layer-gc`) | Done | §4 |

Numbers at 1M files (`docs/jj.md` §7, `docs/scale.md`):

- A command without a tree change costs 0.1-0.4 s CPU with watchman,
  4-5 s without it. A snapshot with edits stays below 200 MB.
- The first check-out takes 101 s wall with 8 threads (jj: 591 s).
  `jj layer-add --from` clones a clean workspace in 11.8 s on macOS.
- Open: a switch to a far commit uses jj's one-thread update. The
  upstream requests are drafts; the owner posts them (§5 question 8).

### Phase 4: Server and virtual file system — IN PROGRESS

Goal: a checkout costs O(edits), not O(view), at large scale. Do this
only when the Phase 1-3 checkouts are too slow.

Status (2026-12-30), from `docs/phase4.md` §3, `docs/jj-vfs-eval.md`,
`docs/s3.md`, `docs/scale.md` and `docs/jj.md` §8:

| Step | Decision | Where |
|---|---|---|
| Watchman, workspace clone (`jj layer-add --from`, macOS), parallel first check-out (8 threads) | Go, built | `docs/phase4.md` §3.1, §3.2, §3.4 |
| jj-vfs as the file system | Wait: Linux only, writes need a jj fork. Review each quarter, first 2027-03 | `docs/jj-vfs-eval.md` §4 |
| jj-server as the store | Go as an optional store. No-go as the main store | `docs/jj-vfs-eval.md` §6.7 |
| jj-server state on S3-compatible storage, PostgreSQL with 2 replicas, TokenReview auth, TLS proxy, client retry | Done in a test cluster (below) | `docs/s3.md` §5-10 |
| Tree clone: enter a layer on demand. Git: `layer clone`, `enter`, `leave`, `ls`, sparse index, no skeleton. jj: `jj layer-enter`, `layer-leave`, `layer-ls`. Both: pipelined enter. jj: pruned closure walk, one walk per closure directory | Built. At 1M files and 5,001 layers: Git clone 1.3 s, enter 0.15-0.37 s, leave 0.21 s, index 308 KB after one enter. jj enter 0.21-0.39 s, leave 0.15 s | spec §3.5, `docs/usage.md` §3.5, `docs/scale.md` "Tree clone" to "jj tree clone", `docs/jj.md` §8 |
| Our own VFS (NFS front-end) | Not needed: the target scale (§5 question 4, decided 2026-12-28) does not trigger stage 3 | `docs/phase4.md` §2.c, §3 |

- On jj-server, a layer workspace downloads only closure objects, with
  the same tree IDs as on Git (`crates/jj-layer-server`, own workspace).
- Left: the first check-out of a full view (file writes, bound by the
  APFS create rate). Since 2026-12-30, a `sealed`, `slots`, `dropins` or
  `include` change patches the view (`docs/jj.md` §5 item 5, §8.6.5).
  Only an added or removed `LAYER.toml` and a closure change in a
  remapped view still build the full view.

#### S3-compatible remote state

Goal: the loss of the server disk loses no remote state. Test target:
SeaweedFS 4.59 in kind (`docs/s3.md` §1-4). jj-server and
`jj-layer-server` need no change.

- File contents: jj-server `--blob-store s3`. Tree IDs equal the Git
  backend, and each server blob is an object in the bucket. 8 of 8
  e2e tests pass (`docs/s3.md` §5).
- Metadata: the SQLite file stays on the server disk. Litestream 0.5.21
  replicates it to the same bucket. Lag: median 0.27 s, max 0.68 s.
  Disaster test: delete the server data, restore in 0.07 s, same
  digest for each of 14 tables. A new client checks out the same view
  (`docs/s3.md` §6).
- Deployment: StatefulSet in kind with a Litestream restore init
  container and a sidecar, image from pinned sources. Pod loss: ready
  in 2.5 s. Volume loss: ready in 4.0-5.2 s, restored from the bucket
  with the same rows; replication goes on (`docs/s3.md` §7).
- High availability (postgres mode, the default deploy): jj-server with
  PostgreSQL metadata and S3 blobs, a Deployment with 2 replicas behind
  one Service, a PodDisruptionBudget, no Litestream. Kills and rolling
  restarts: 0 failed client reads or writes. Two clients write through
  two pods at the same time: no lost operation, one op head. A
  PostgreSQL restart: reads are retried, the servers reconnect, same
  data (`docs/s3.md` §9). The SQLite mode stays as an alternative.
- Auth in postgres mode: Kubernetes TokenReview with an allowlist of
  ServiceAccounts. The static token stays as break-glass. TLS ends at an
  Envoy proxy in front of the gRPC port. From client pods, the
  allowlisted account reads and writes. Another account, a wrong
  audience and a client without the CA are refused. A token rotation
  fails no command (`docs/s3.md` §8, "TokenReview and TLS"). The SQLite
  mode keeps the static token only.
- Client retry: `jj-layer-server` retries reads and content-addressed
  writes for 10 s after a transport failure, an `Unavailable`, or the
  storage `ResourceExhausted` of jj-server (built 2026-12-30). It does
  not retry other server answers, also `Internal` for a database error.
  After a failure, it cuts a
  read attempt at 3 s and drops the pooled channel. The manifests have a
  5 s `preStop` sleep. 10 restarts of one replica: 0 of 1,011 reads
  failed (`docs/s3.md` §8, "Client retry").
- Limits (`docs/s3.md` §8-9):
  - An allowlisted principal can read and write every path. jj-server
    has no path ACLs and no policy gates (§5 question 10).
  - A stolen token works until about 60 s after its `exp`, plus up to
    30 s of the server cache: at most about 11 minutes.
  - The test runs 1 proxy replica. Production needs 2 or more with a
    PodDisruptionBudget, or an existing gRPC ingress. No test restarts a
    server behind the proxy.
  - The plain gRPC port 8080 is open inside the cluster. Production must
    close it to all but the proxy, for example with a NetworkPolicy.
  - One PostgreSQL instance with no replication and no backup. TLS with
    `sslmode=verify-full` is on since 2026-12-31. Production needs a
    managed or replicated PostgreSQL with backups and point-in-time
    recovery (`docs/s3.md` §10). A failover can take longer than the
    10 s retry budget: set `JJ_LAYER_SERVER_RETRY_SECS` above the
    measured failover (§5 question 11: deferred until jj-server has
    production users; kind tests done).
  - Test size: one kind node, a repo of 2,117 files, 2 writing clients,
    about 11k database rows (SQLite mode: a 1.4 MB file). SeaweedFS
    keeps its data in an `emptyDir`.
  - `update_op_heads` and the upstream `jj` CLI have no retry (§5
    question 12).
  - jj-server answers `Internal` (not retried) to a write on a
    PostgreSQL standby and keeps that connection in its pool. Each URL
    of the scripts has `target_session_attrs=read-write`, and the
    scripts refuse a URL without it (`docs/s3.md` §9, "Standby guard"
    and "Limits"). Upstream report drafted.

## 5. Open questions

1. ~~Model A or model B?~~ Answered: both, A first (§2, spec §4.1).
2. ~~Remap~~ Decided 2026-12-30: real paths stay the default. Remap
   stays an opt-in per client in Josh and jj (spec §4.6). Reason: a
   Phase 1 checkout and a tree clone cannot remap, and `jj layer-enter`
   refuses in a remapped view.
3. Secret layers: mostly decided. The design and prototype are done
   (`docs/secret-layers.md`). Decided 2026-12-28: hide file names and
   the existence of a secret layer, with one mirror per audience (the
   built design). Reason: content-only hiding (option c) needs read
   ACLs on a server, and no such server exists. The gate stays
   documented as the alternative. Decided 2026-12-30 (§9 questions 2-4
   there):
   - A public push that breaks a hidden layer is accepted. The owners
     of the hidden layer get a record in the notify log (spec §8 rule
     10, `layer notify`). Reason: a refusal
     tells the pusher that a hidden layer depends on the path, and W1
     already accepts a public change to a file that S overrides.
   - The monorepo upstream is closed to restricted users. It is a
     self-hosted bare repo with a pre-receive hook, not GitHub. Reason:
     the mirror push-back gives `LAYER_READERS` to a local `git push` as
     environment variables, and only a local transport takes them to
     the upstream hook. Restricted users lose host pull requests and CI
     statuses.
   - The commit message leak is accepted, with the message rule and a
     pre-commit and pre-receive warning (W2, spec §8 rule 11). Reason: a split
     commit breaks atomicity. The author and the date leak too.
   - Review path for the pushes of restricted users: review refs on
     the audience mirror, option (a2) of `docs/secret-layers.md` §10.
     Decided 2026-12-30; built (§10.7, e2e RV1-RV18).
     Owner approvals come from the mirror auth. A merge needs an
     approval for each changed layer that the audience may read, with a
     count per mirror or layer and an option to keep approvals when the
     patch-id stays. The merge is the existing push-back, so M1 and one
     history stay. Trusted CI (`layer hook ci`) runs on the
     reverse-filtered candidate before the upstream push; audience CI
     runs on each topic push in the background. `review gc` deletes old
     topics from a timer. Left: a full trusted build.
     Web UI (a1), built 2026-12-31 (`docs/review-forge.md`) after a
     spike with a conditional go (`docs/review-forge-spike.md`):
     Forgejo shows topics as AGit pull requests, and its merge runs the
     (a2) merge policy with the author's identity. The forge mode of
     `audience-mirror.nu` splits the forge side (no state access) from
     the mirror service through a spool; the push-back runs in a clean
     environment; users are keyed on the Forgejo ID. Tests: e2e group F
     (`mise run audience-mirror-forge-e2e`). Follow-up 2026-12-31: full
     split. The service writes the forge repo only through Forgejo (git
     over HTTP as a bot user) and never opens it, so the forge user's
     repo config cannot act on the service. The service runs in its own
     sandbox (the lock code no longer needs `/bin/ps`). Production step:
     two OS users.
4. ~~Target scale~~ Decided 2026-12-28: like the 1M test repo, about
   1M files, views of about 400k files, a few agents. Reason: at this
   scale the current work is enough, so Phase 4 needs no VFS (stage 3
   of `docs/phase4.md` §3 is not triggered).
5. ~~Git compatibility~~ Decided 2026-12-30: plain Git stays the main
   path. jj stays an optional client. Reason: questions 14 and 10 force
   it. Plain Git users work in Josh clones (question 14), and jj-server
   credentials go only to principals who may read every layer
   (question 10). Phases 1-2 work with plain `git` and any host.
   `layer hook ci` covers hosts without a pre-receive hook (GitHub),
   but not for secret layers: S3 does not run in CI (spec §8 rule 8).
   `hook ci` redacts hidden layers and applies rule 10 with
   `--author-readers`, but S3 stays a server rule. So
   the upstream of a repo with secret layers must be self-hosted
   (question 3).
6. ~~Developer machines~~ Decided 2026-12-30: a file-watch daemon
   (fsmonitor, watchman) is allowed, not required. No VFS (question 4).
   Windows is out of scope. Reason: `jj-layer` uses `std::os::unix`, and
   CI runs on Ubuntu. Layer workspaces may live anywhere: `jj layer-add`
   sets the watchman root (`docs/phase4.md` §4).
7. ~~`jj layer-log -- .` in a remapped workspace~~ Answered (decided
   2026-12-28): the view root is the whole view in each command that
   takes view paths (spec §4.6 rule 7, `docs/jj.md` §5 item 8).
8. ~~Upstream posts~~ Decided 2026-12-28: the owner posts the jj
   requests (`docs/jj-upstream.md`) and the jj-vfs and jj-server
   questions (`docs/jj-vfs-eval.md` §5) himself. The project posts
   nothing. Reason: the owner speaks for the project upstream. The
   drafts were corrected on 2026-12-28. The Josh post is obsolete
   (question 9).
9. ~~josh-proxy pack-slot bug~~ Answered: fixed in 26.12.4. Run a
   long-lived josh-proxy with `--gc` (`docs/josh.md` §9.5).
10. ~~Production auth for jj-server~~ Decided 2026-12-28: give
    jj-server credentials only to principals who may read every layer,
    for example agent sandbox pods through TokenReview with an
    allowlist of service accounts. Reason: jj-server gives coarse
    whole-repo access to any verified token, and it has no path ACLs
    and no server policy gates, so a write through it skips E10 and E12.
    TLS comes from an ingress (jj-server has none). If OIDC is used,
    its issuer and audience must be private to the deployment. OIDC for
    people waits for upstream path ACLs and policy gates. A static token
    stays break-glass; its rotation restarts the pod, so rotate with 2
    or more replicas (`docs/s3.md` §8).
    Tested 2026-12-28 in kind: TokenReview, allowlist, break-glass token, TLS proxy (`docs/s3.md` §8, "TokenReview and TLS").
11. ~~High availability~~ Answered (decided 2026-12-28): jj-server on
    PostgreSQL with 2+ replicas; tested in kind with 0 failed client
    commands during kills and rollouts (`docs/s3.md` §9). Production
    database: still deferred (decided 2026-12-30) until jj-server has
    production users. Reason: no user needs it now. The kind tests for
    it are done (2026-12-31, `docs/s3.md` §9, "Production tests"):
    TLS with `sslmode=verify-full` (a wrong CA and a wrong host name
    are refused); a full pool (`POSTGRES_MAX_CONNS=1`) gives
    `ResourceExhausted`, which the client retries, and a hold past the
    budget fails cleanly; `update_op_heads` fails cleanly and passes on
    a rerun; one PostgreSQL instance is back in about 2 s after a
    restart, and in 15 to 26 s after repeated crashes (kubelet
    back-off). Recommended for production clients:
    `JJ_LAYER_SERVER_RETRY_SECS` = 1.5 times the measured failover, at
    least 30 s.
    More kind tests done (2026-12-31, `docs/s3.md` §9, "Connection
    parameters" and "Replicated failover"): `connect_timeout=5` (with
    keepalives, `tcp_user_timeout=10` and
    `target_session_attrs=read-write`) removes the 30 s create timeout
    after a PostgreSQL pod delete (recovery 31 s -> 5.8 s). A replicated
    failover with CloudNativePG (primary + synchronous replica, TLS
    `verify-full`), 3 counted drill runs: recovery after a switchover
    5.5-5.9 s, after a kill of the primary pod 20.3-21.0 s, after a
    network partition of the primary 80.3-86.3 s (CNPG's 30 s status
    timeout and 15 s lease); 0 lost writes, the same rows on both
    instances, one op head. Recommended `JJ_LAYER_SERVER_RETRY_SECS` for
    production clients with this setup: 130 s (1.5 times the longest
    failover); a drill run with 130 s had no failed read.
    The last kind tests are done (2026-12-31, `docs/s3.md` §9, "Three
    instances, node loss, backups and PITR"), on kind with 3 worker
    nodes: 3 instances, `ANY 1`, `dataDurability: required`, failover
    quorum. Recovery: switchover 6.7-8.2 s, kill 24.1-24.5 s, partition
    59.5-84.8 s, loss of the node of the primary (`docker kill`) 72.4-80.7 s;
    one standby cut off: no failed write; both standbys cut off: writes
    stop (reads go on) and one write fails with `DeadlineExceeded` while
    its commit stays on the primary only. 0 lost writes, the same rows on
    all instances. Backups with the Barman Cloud Plugin to their own
    bucket with their own keys: a restore to a time T into a new cluster
    equals the recorded state at T (all rows, refs and trees through
    jj-server), and a restore to the end of the archive has the later
    writes. A physical restore keeps the `system_identifier`, so
    clients must do a full index sync after it. The retry budget stays
    130 s. The production checklist (instances, durability, backup
    schedule, retention, PITR runbook, alerts) is in `docs/s3.md` §10.
    Production itself still waits for users.
    The plan for then is `docs/s3.md` §10: a dedicated cloud-managed
    PostgreSQL, or a Kubernetes PostgreSQL operator, with PITR,
    `sslmode=verify-full`, the connection rule, the URL parameters, one
    measured failover, and `JJ_LAYER_SERVER_RETRY_SECS` above that
    failover time. The client retries the storage `ResourceExhausted` of
    a full pool (built, `docs/s3.md` §8, "Storage overload").
    `target_session_attrs=read-write` is required in `POSTGRES_URL`, not
    a tuning: jj-server answers `Internal` (not retried) to a write on a
    standby. The scripts set it in each URL and refuse a URL without it
    (2027-01-01, `docs/s3.md` §9, "Standby guard").
12. Client retry after a rollout: partly answered. `jj-layer-server`
    retries reads and content-addressed writes
    (`crates/jj-layer-server/src/retry.rs`, `docs/s3.md` §8, "Client
    retry") after a transport failure, an `Unavailable`, or the storage
    `ResourceExhausted` of a full pool (built 2026-12-30). It does not
    retry any other status that the server sends, also `Internal` for a
    database error. Open: the upstream `jj` CLI of jj-server has no
    retry, and `update_op_heads` is not retried (it is not a
    compare-and-swap).
13. ~~Mirror push speed~~ Decided 2026-12-28: a push returns only when
    all mirrors have the commit (M1 in `docs/secret-layers.md` §8.2).
    Reason: an early return breaks case A2 (the refs of a newly secret
    layer are gone when the push returns) and the C3 remedy "fetch,
    rebase and push again", and it leaves refresh requests with no
    waiter. More speed only through changes that keep M1 (a batched
    queue, a compare-and-swap push, a lower fixed cost per refresh),
    and only if a push-rate target needs it (§8.6 item 1 there).
14. ~~Scale path past 1M files~~ Decided 2026-12-29: Git stays the
    source of truth now. For Google size (billions of files, millions
    of commits), jj-server is the planned store, and plain Git users
    work in per-layer Josh clones. Reason: a tree clone (`git clone
    --filter=blob:none`) leaves out blobs but downloads every commit
    and tree of all history. At about 1M files and a short history
    this is fine (`docs/scale.md`, "Tree clone": 30 MB of trees); tree
    data grows with history (spec §7.5).
    Measured 2027-01-01 (`docs/scale.md`, "Tree clone and history
    depth"): at 1M files, a tree clone grows by 3.08 KB per commit
    (`.git` = 33.8 MB + 3.08 KB × N; 343 MB at 100k commits). Enter,
    status, `git log` and the fetch and merge of one commit stay flat up
    to 100k commits; only the first clone grows (26 s at 100k). By the
    formula: 3.1 GB at 1M commits, 31 GB at 10M. The server-side store
    becomes necessary when the clone passes 5 GB (about 7 minutes at
    100 Mbit/s): at about 1.6M commits on the measured history, about
    0.5M with 3× the directories per commit. Below about 0.5M commits,
    the tree clone is enough.
    Status 2026-12-30: a tree clone has no on-disk skeleton. A layer
    that is not entered has no directory, so Git keeps its sparse index
    (spec §7.3; repro in `docs/scale.md`, "Git 2.56: a directory inside
    a sparse directory entry").
    At 1M files the index is 454 B after the clone and 308 KB after one
    enter (was 72 MB). `git status` takes 0.02 s. A jj layer workspace
    enters layers too (`docs/jj.md` §8). The entered set is in the
    operation log. An enter fetches only the blobs of its closure. Other
    jj reads of blobs outside the set fail (`docs/jj.md` §8.3). At 1M
    files, enter of the org layer, a middle repo and a crate, then leave
    of the crate: jj 0.21, 0.22, 0.39 and 0.15 s; Git 0.15, 0.24, 0.37
    and 0.21 s (`docs/scale.md`, "jj tree clone"; `docs/jj.md` §8.6.4).
15. Secret layers: who maps a user to `readers` names? Is it the same
    source as `owners` (`docs/josh.md` §8.4 question 1)? Moved from
    `docs/secret-layers.md` §9 question 5.
16. Secret layers: are secret layers always leaves (nothing public above
    them, which R1 gives), or must a secret layer sit in the middle of
    the tree? Moved from `docs/secret-layers.md` §9 question 6.

## 6. Where to read more

| Topic | File |
|---|---|
| User guide: clients, overrides, server hooks, mise tasks | `docs/usage.md` |
| Layer spec: file format, models A and B, remap, errors, server rules | `spec/layers.md` |
| Phase 1 scale test, jj-layer scale summary, mirror throughput, tree clone | `docs/scale.md` |
| Phase 2: Josh filters, josh-proxy, server hooks, pack-slot limit | `docs/josh.md` |
| Cross-client check: Phase 1, Josh and jj | `docs/clients.md` |
| Phase 3: jj layer working copy, view store (§4), limits (§5), scale (§7) | `docs/jj.md` |
| Secret layers: threat model, gate, mirror per audience | `docs/secret-layers.md` |
| Phase 4: checkout cost at scale, watchman, clone, parallel writes | `docs/phase4.md` |
| jj-vfs and jj-server evaluation, jj-server spike | `docs/jj-vfs-eval.md` |
| S3 test environment, jj-server on S3, Litestream, kind, auth, client retry, PostgreSQL | `docs/s3.md` |
| Drafts: jj requests, josh-proxy bug report | `docs/jj-upstream.md`, `docs/josh-upstream.md` |
| jj backends, working copy, sparse v2, op log, Google's use | `research/jj/README.md` |
| HN / lobste.rs / GitHub threads about jj | `research/jj/discussions.md` |
| Piper, CitC, OWNERS, Fig, TAP, Copybara, Perforce views | `research/google/README.md` |
| Papers (Jaspan 2018, Henderson 2017, Spanner...) | links in `research/google/sources.md` |
| Sapling, EdenFS, Scalar, Josh, splitters, Pijul, Perforce streams | `research/ecosystem/README.md` |
| Comparison table and top-3 prior art | `research/ecosystem/README.md` §6-7 |
| Saved source pages and papers | not in the repo (copyright); URLs in `research/*/sources.md` |
