# jj-vfs and jj-server: fit with the layer working copy, 2026-12-27

Question: can the `layer` working copy (Phase 3) use jj-vfs as its file
system and jj-server as its store, instead of the VFS and server that
`docs/phase4.md` §2.c-2.e would make us build?

Short answer: not today. jj-vfs runs on Linux only, and its writable
mode needs `jj-daemon`, which lives in a personal fork of jj and runs a
subset of jj commands. Our working copy cannot plug into that path
without changes on their side. But the jjfsd protocol between the FUSE
daemon and the VCS side uses tree IDs only, so it fits our view tree
well. jj-server is on jj-lib 0.48.0, the same as us, and its store can
go under our working copy now. Recommendation: wait for jj-vfs (watchman
and the template clone of `docs/phase4.md` §3 first), measure jj-server
as our store in a short spike, and ask the maintainers the questions of
§5.

Spike result (§6): `jj-layer` runs on jj-server (as `jj-layer-server`,
a separate crate), with the same tree IDs as the Git backend, and a layer workspace reads
only closure objects. Go as an optional store; not yet as the main one.

Status of external facts: checked on 2026-12-27 with `gh api` and the
web. Each external fact has a link. "Estimate" marks a number that
nobody measured. §1-§5: no code was cloned or run. §6: measured.

## 1. What each project is today

### 1.1 Summary

| | jj-vfs | jj-server |
|---|---|---|
| Repo | [jj-vcs/jj-vfs](https://github.com/jj-vcs/jj-vfs) | [jj-vcs/jj-server](https://github.com/jj-vcs/jj-server) |
| Created | 2026-07-01 ([API](https://api.github.com/repos/jj-vcs/jj-vfs)) | 2026-06-10 ([API](https://api.github.com/repos/jj-vcs/jj-server)) |
| License | Apache-2.0 ([LICENSE](https://github.com/jj-vcs/jj-vfs/blob/main/LICENSE)) | Apache-2.0 ([LICENSE](https://github.com/jj-vcs/jj-server/blob/main/LICENSE)); contributions need a CLA ([README](https://github.com/jj-vcs/jj-server#documentation)) |
| Status | "proof-of-concept and under active development"; no stability guarantees ([README](https://github.com/jj-vcs/jj-vfs#project-status)) | "under active development"; wire protocol and database schemas change without migrations ([README](https://github.com/jj-vcs/jj-server#project-status)) |
| Releases | None; crates have `publish = false` ([Cargo.toml](https://github.com/jj-vcs/jj-vfs/blob/main/Cargo.toml)) | None; `jj-server-lib` has `publish = false` ([lib/Cargo.toml](https://github.com/jj-vcs/jj-server/blob/main/lib/Cargo.toml)) |
| jj version | `jj-lib = "0.48.0"` ([Cargo.toml](https://github.com/jj-vcs/jj-vfs/blob/main/Cargo.toml)) | `jj-lib = "0.48.0"` ([lib/Cargo.toml](https://github.com/jj-vcs/jj-server/blob/main/lib/Cargo.toml)) |
| Platforms | Read-only FUSE on Linux on `main`; macOS and Windows "Planned" ([README](https://github.com/jj-vcs/jj-vfs#project-status)). The workspace builds on macOS, but no test runs there and CI has no macOS job ([PR #388](https://github.com/jj-vcs/jj-vfs/pull/388)) | Client and caching daemon on Linux and macOS (Unix socket) and Windows (loopback TCP) ([roadmap](https://github.com/jj-vcs/jj-server/blob/main/docs/roadmap.md#local-caching-daemon)) |
| Commits, 2026-09-27 to 2026-12-27 | 211, by 7 authors; top: pashadia 104, aeugen 48, vadimvpopov 33 ([commits](https://github.com/jj-vcs/jj-vfs/commits/main)) | 242, by 6 people and dependabot; top: DanielSperry 77, vadimvpopov 42, aeugen 37 ([commits](https://github.com/jj-vcs/jj-server/commits/main)) |
| Open PRs | 100 open, 129 merged ([PRs](https://github.com/jj-vcs/jj-vfs/pulls)) | 42 open, 182 merged ([PRs](https://github.com/jj-vcs/jj-server/pulls)) |
| Owner | The jj-vcs org. Source files carry a "Copyright 2026 Google LLC" header ([jjfsd.proto](https://github.com/jj-vcs/jj-vfs/blob/main/crates/jjfsd-proto/proto/jjfsd/v1alpha/jjfsd.proto)) | Same org. One top author lists Google as company ([profile](https://github.com/DanielSperry)) |

Four top authors appear in both logs: the two projects move together.

### 1.2 jj-vfs architecture

Target design ([design.md](https://github.com/jj-vcs/jj-vfs/blob/main/docs/design.md)):

- **jjfsd** (the FUSE daemon) owns the mount, the inodes and the writes
  that no snapshot has seen. It has no VCS logic. It links `jj_lib` only
  for the `.gitignore` matcher
  ([jjfsd README](https://github.com/jj-vcs/jj-vfs/blob/main/crates/jjfsd/README.md)).
- **jj-daemon** owns the repository, the operation log and the commits,
  and runs a "VFS working copy" on jj-lib. It lives in the fork
  [pashadia/jj](https://github.com/pashadia/jj) (`daemon/`), not in
  jj-vcs/jj. jj-vfs CI builds the fork at a pinned commit
  ([ci/jj-fork-rev](https://github.com/jj-vcs/jj-vfs/blob/main/ci/jj-fork-rev)).
- **The jj CLI is a thin client** in a jj-daemon workspace. It sends
  typed requests to jj-daemon. Supported today: `log`, `status`,
  `op log`, `file show`, `new`, `edit`, `describe`, `commit`,
  `file untrack` and a few more. "Other commands fail with 'not
  supported in jj-daemon workspaces yet'. They never fall back to stock
  jj" ([daemon README](https://github.com/pashadia/jj/blob/main/daemon/README.md#what-runs-through-jj-daemon)).
- The design calls the split into two processes "the candidate to be
  reverted" ([design.md, Process Topology](https://github.com/jj-vcs/jj-vfs/blob/main/docs/design.md#process-topology)).

How the VFS gets trees and blobs: jjfsd calls the `VfsObjects` gRPC
service of jj-daemon: `ReadTree` (paged), `StatFile`, `ReadFile`
(ranged stream), `WriteFile`, `ReadSymlink`, `WriteSymlink`. IDs are
opaque bytes that the backend mints. Each read also names the "origin
path" of the object, for routing and access control
([jjfsd.proto](https://github.com/jj-vcs/jj-vfs/blob/main/crates/jjfsd-proto/proto/jjfsd/v1alpha/jjfsd.proto)).
Directories hydrate on first access (`HydratingDirectoryBackend`), and a
`stat` of an unhydrated directory costs nothing
([core README](https://github.com/jj-vcs/jj-vfs/blob/main/crates/core_vfs_reimpl/README.md)).

How edits are captured: writes go to local staging files and an
in-memory dirty set. jj-daemon sends `SnapshotRequest` on the `Control`
stream. jjfsd uploads dirty files with `WriteFile` and answers with
`ChangedEntry` items (path -> file ID, symlink, moved tree, or delete)
relative to `base_root_tree_id`. jj-daemon writes the commit, then sends
`CheckoutRequest(root_tree_id, keep_entries_after_gen)`, which swaps the
root tree and retires the dirty entries that the snapshot saw. A
checkout from a command (`jj new`) has no `keep_entries_after_gen` and
fails with `DIRTY` if jjfsd holds a write
([jjfsd.proto](https://github.com/jj-vcs/jj-vfs/blob/main/crates/jjfsd-proto/proto/jjfsd/v1alpha/jjfsd.proto)).
jj-daemon also takes background snapshots when jjfsd reports
`WorkspaceDirty` (`throttle.rs`), and flattens conflicts into plain
files with markers before jjfsd sees them (`flatten.rs`)
([daemon README](https://github.com/pashadia/jj/blob/main/daemon/README.md#the-vfs-protocol-demo-3)).

Plug-in point in jj: jj-daemon has its own `WorkingCopy` type
(`jj_daemon`, `src/vfs/working_copy.rs`) and marks the repo store as
`jj_daemon`, so stock jj refuses the directory
([daemon README](https://github.com/pashadia/jj/blob/main/daemon/README.md)).
It is not a jj `Backend`.

Known gaps: no inode eviction on `forget` (fits CI, not long-lived
workstations), Linux-only types
([core README, Known Gaps](https://github.com/jj-vcs/jj-vfs/blob/main/crates/core_vfs_reimpl/README.md#known-gaps));
no write-ahead log, so a jjfsd crash moves unsnapshotted writes to a
`lost-*` folder
([jjfsd README](https://github.com/jj-vcs/jj-vfs/blob/main/crates/jjfsd/README.md#writes-and-snapshots));
open correctness bugs in the core, for example rename onto a non-empty
directory ([#156](https://github.com/jj-vcs/jj-vfs/issues/156)), fsync
that flushes nothing ([#162](https://github.com/jj-vcs/jj-vfs/issues/162)),
`O_APPEND` ignored ([#179](https://github.com/jj-vcs/jj-vfs/issues/179)).
A core rewrite is in review "[do not merge before the team agrees]"
([PR #397](https://github.com/jj-vcs/jj-vfs/pull/397)).

### 1.3 jj-server architecture

- A gRPC server keeps commits, trees, files and the operation log.
  Metadata: SQLite, PostgreSQL or Cloud Spanner. Contents: local disk,
  S3 or Cloud Storage ([README](https://github.com/jj-vcs/jj-server#storage-options)).
- The client is "upstream jj with remote storage backends plugged in":
  `JjServerBackend` (commits, trees, files), plus op store, op heads
  store and index store. Each is a jj-lib trait
  ([design.md, Pluggable Storage Backends](https://github.com/jj-vcs/jj-server/blob/main/docs/design.md#pluggable-storage-backends)).
  The CLI registers them with `StoreFactories::add_jj_server()`
  ([cli/src/main.rs](https://github.com/jj-vcs/jj-server/blob/main/cli/src/main.rs)).
- Its working copy `JjServerWorkingCopy` delegates to jj's
  `LocalWorkingCopy` (so files are written to disk as usual) and syncs
  the workspace record (commit, trees, sparse patterns) to the server
  ([design.md](https://github.com/jj-vcs/jj-server/blob/main/docs/design.md)).
- A per-user caching daemon (on by default) keeps an L1 memory cache
  (256 MiB) and an L2 disk cache (10 GiB) of immutable objects
  ([design.md](https://github.com/jj-vcs/jj-server/blob/main/docs/design.md)).
- A workspace opens without a clone. At open, the client catches up a
  local commit index with all new commits of the project (commit
  metadata, not trees) ([design.md, Life of a Command](https://github.com/jj-vcs/jj-server/blob/main/docs/design.md)).
- Git-compatible SHA-1 hashes; `import-git` and a read-only
  `export-git` ([README](https://github.com/jj-vcs/jj-server#git-compatibility-and-migration)).
- Planned, not built: path restrictions and ACLs, server policy gates,
  continuous Git bridge, jj-vfs integration
  ([roadmap](https://github.com/jj-vcs/jj-server/blob/main/docs/roadmap.md)).

## 2. Fit with the layer working copy

Recall (`docs/jj.md` §4, §7.5): the commit tree is the whole repo. Our
working copy builds a **view tree** (a normal jj tree in the store,
written by `view_tree`/`patch_view`) from the closure, and lets jj's
`TreeState` keep the disk equal to it. A snapshot diffs disk against
view, maps edits with `write_back` (or refuses them), and writes repo
changes into the commit tree.

### 2.1 Layer view on jj-vfs

What fits:

| Our need | jj-vfs today | Fit |
|---|---|---|
| Show the view, not the commit tree | `CheckoutRequest` takes any root tree ID; jjfsd never sees commits | Good: we send the view tree ID |
| Get view edits at snapshot | `SnapshotResult` gives path -> file ID against the base tree | Good: this is the input of `write_back`, without our disk diff |
| O(edits) snapshot and check-out | Only dirty entries are walked; a checkout swaps the root | Good: removes both O(view) costs of `docs/phase4.md` §1 |
| Remap (view paths differ from repo paths) | jjfsd sees view paths only; origin paths are view paths | Good: `layer::remap` stays on our side |
| Reads by path for routing or ACL | Every read names its origin path | Good for secret layers later (PLAN.md §5, question 3) |

What does not fit:

1. **No place for our working copy.** In the jj-vfs model, jj-daemon
   owns the working copy and the CLI is a thin client with a subset of
   commands. Our binary is stock `jj-cli` plus a working-copy type and
   five `layer-*` commands. Neither plugs into jj-daemon.
2. **Refused edits disappear.** After a snapshot, jj-daemon sends a
   checkout with `keep_entries_after_gen`, and jjfsd drops every dirty
   entry the snapshot saw. A refused edit is not in the new commit, so
   the mount would show the view content again: the user's bytes vanish
   from the mount without a warning at the next command. Today the disk
   keeps a refused edit, and each snapshot reports it again (`docs/jj.md`
   §4). `keep_paths` exists, but only for `jj file untrack`: it turns
   the entry into an ignored overlay file that is never uploaded
   ([jjfsd.proto, CheckoutRequest](https://github.com/jj-vcs/jj-vfs/blob/main/crates/jjfsd-proto/proto/jjfsd/v1alpha/jjfsd.proto)).
   We need "keep these entries dirty on top of the new tree".
3. **Background snapshots.** jj-daemon snapshots on `WorkspaceDirty`,
   outside a command. A refusal there has no command to print to. The
   daemon already keeps notices for the next command
   ([daemon README](https://github.com/pashadia/jj/blob/main/daemon/README.md)),
   so refusals could use the same path.
4. **Conflicts.** jj-daemon flattens a conflicted tree into a synthetic
   tree with markers, and parses the markers of a saved conflicted file
   ([daemon README](https://github.com/pashadia/jj/blob/main/daemon/README.md)).
   Our view keeps conflict terms (`docs/jj.md` §5, item 2). The view
   would go through the same flattening, so this fits if the hook of
   item 1 runs before the flattening.
5. **`.layer/` and metadata conflicts.** These are rules of the view
   build and of `write_back`. They need no VFS change.

Two ways to make it fit:

| | A. A projection hook in jj-daemon | B. Our own daemon behind jjfsd |
|---|---|---|
| Idea | jj-daemon gets a trait: commit tree -> served tree, and served-tree edits -> repo edits or refusals. Our layer code implements it. | We serve `VfsObjects` and `VfsControl` from our own small daemon on top of our store, and keep stock jj plus our `layer` working copy. The working copy asks the daemon for snapshots and check-outs instead of `TreeState`. |
| Their side | The hook; a "keep dirty" field in `CheckoutRequest`; refusals as notices | The "keep dirty" field; a stable protocol (`v1alpha` today); jjfsd accepts a daemon that is not jj-daemon |
| Our side | Port `layer` logic into the hook; lose our CLI commands until jj-daemon runs them | A daemon with 8 RPCs over `Store`, a VFS mode in `wc.rs`; all jj commands keep working |
| Effort (estimate) | Depends on upstream; 2-4 weeks on our side | 4-8 weeks to a Linux prototype |
| Risk | jj-daemon is in a fork and may be "reverted" into one process | We follow a protocol that changes each week |

B matches the jj-vfs principle "API-first and VCS-agnostic"
([README](https://github.com/jj-vcs/jj-vfs#architectural-principles)),
and jjfsd opens no repository. Both need the jj-lib versions to
match: jjfsd refuses a daemon built with another jj-lib
([jjfsd README](https://github.com/jj-vcs/jj-vfs/blob/main/crates/jjfsd/README.md)).

### 2.2 jj-server as our store

The layer working copy reads through `Store` only (`docs/jj.md` §4,
API table), so it works on any jj `Backend`. Steps:

- Our binary registers `add_jj_server()` next to the Git backend. The
  factories come from `jj-server-lib`, a Git dependency (not on
  crates.io), pinned at a commit on jj-lib 0.48, as the jj-daemon fork
  does ([fork Cargo.toml](https://github.com/pashadia/jj/blob/main/Cargo.toml)).
- Our `layer` working copy replaces `JjServerWorkingCopy`. The server
  then gets no workspace record. jj-daemon does the same (it loads
  the jj-server working copy as a local one)
  ([daemon README](https://github.com/pashadia/jj/blob/main/daemon/README.md)).

What we read, and what jj-server fetches:

| Our read | Objects | Partial fetch |
|---|---|---|
| `LAYER.toml` of the closure, by path | Trees on the path, 1 blob each | Yes: per-object reads, cached by the daemon |
| Closure trees (prefix matcher, `docs/jj.md` §7.5) | Trees of closure layers only | Yes |
| `.layer/tree/` and `contrib.toml` blobs | Blobs of the closure | Yes |
| View tree written at each check-out | New tree objects | Writes go to the server; jj-server-lib stages small objects in memory until a publish ([daemon README](https://github.com/pashadia/jj/blob/main/daemon/README.md)). Unknown: are view trees uploaded, though no commit names them? |
| First check-out with `TreeState` | Every blob of the view | No gain: O(view) download plus O(view) writes |

So jj-server alone cuts clone time and local store size (like the josh
layer clone of Phase 2b, `docs/josh.md` §7), not the write or stat cost.
With a VFS (2.1), a check-out becomes O(files read).

Other points:

- **Enforcement.** Phase 2b enforces layer rules in a Git pre-receive
  hook. jj-server has no hook yet; "server policy gates" are planned
  ([roadmap](https://github.com/jj-vcs/jj-server/blob/main/docs/roadmap.md#fine-grained-acls-audit-logs-and-approval-gates)).
  Until then, only the client checks the rules.
- **Git path.** `export-git` is read-only and manual; a continuous Git
  bridge is planned. Phase 1-2 Git clients need a Git host, so jj-server
  is a second source of truth until the bridge exists.

## 3. Risks

| Risk | Detail | Weight |
|---|---|---|
| macOS | jj-vfs: Linux FUSE only; no macOS test or CI ([PR #388](https://github.com/jj-vcs/jj-vfs/pull/388), [PR #240](https://github.com/jj-vcs/jj-vfs/pull/240)). Our scale numbers come from macOS machines (`docs/phase4.md` §1). The README lists macOS as planned; an NFS endpoint is an open issue ([#51](https://github.com/jj-vcs/jj-vfs/issues/51)) | High |
| Maturity | Both: no release, schemas and protocols change without migrations. jj-vfs: core rewrite pending (#397), open core bugs (#156, #162, #179), no WAL | High |
| Upstream direction | jj-daemon is in a personal fork; the thin-client CLI is not in jj-vcs/jj; the two-process split may be reverted. A custom working copy has no documented place in the target design | High for 2.1 A, medium for B |
| jj version lock | Today all three use jj-lib 0.48.0, as we do (`crates/jj-layer/Cargo.toml` pins `=0.48.0`). jjfsd refuses a daemon with another jj-lib. Each jj bump needs a matching bump of `jj-server-lib`, the fork and us, at the same time | Medium |
| Our model | Refused edits and background snapshots change user-visible behavior (2.1 items 2-3) | Medium, needs a protocol change |
| Bus factor | Two to four people write most commits (§1.1) | Medium |

## 4. Recommendation

**Wait for jj-vfs; evaluate jj-server now; build no VFS of our own
yet.** Keep `docs/phase4.md` §3 stages 1-2 (watchman, template clone):
they work on macOS and do not depend on either project.

Concrete next step (1 week, Linux or macOS, no VFS):

1. A spike branch: `jj-layer` registers jj-server's store factories
   (Git dependency at a commit on jj-lib 0.48). Run jj-server with
   SQLite and local disk in a container (as its README shows), import
   the 100k and 1M fixture repos with `import-git`.
2. Run `jj-scale.nu` steps against it: `layer-add`, first `new main`,
   `status`. Record bytes and objects fetched (the daemon has counters,
   [roadmap](https://github.com/jj-vcs/jj-server/blob/main/docs/roadmap.md#local-caching-daemon)),
   and check that the tree IDs of `one` and `hundred` equal the Git
   backend run.
3. Send the questions of §5 (after the owner agrees).

Go / no-go for jj-server as the store (after the spike):

| Check | Go if |
|---|---|
| Same output | Same tree IDs as the Git backend for the scripted commits |
| Download | `layer-add` plus the view build fetch only closure objects (no tree outside the closure) |
| Tests | e2e tests pass with the jj-server backend and `JJ_LAYER_VERIFY_VIEW=1` |
| Version | `jj-server-lib` follows jj releases within 4 weeks |

Go / no-go to build on jj-vfs (review each quarter, first 2027-03):

| Check | Go if |
|---|---|
| macOS | A macOS transport on `main` with tests in CI |
| Writes | Writable workspaces on `main`, with a crash-safe overlay |
| Protocol | jjfsd accepts a daemon other than jj-daemon (way B), or jj-daemon gets a projection hook (way A); and the protocol has a stable version |
| Refusals | A way to keep refused entries dirty after a snapshot checkout |
| Scale | Snapshot with no edits under 0.3 s and check-out under 1 s at 1M / 385k view |

Build our own (NFS front-end, `docs/phase4.md` §2.c) only if PLAN.md §5
question 4 needs a VFS, the macOS check above still fails, and watchman
plus the clone do not meet the target.

Contribute: yes, at the protocol, not in their core. The "keep dirty"
field and a documented non-jj-daemon server are small, general changes.
A refused edit is also what a read-only path or a path ACL needs, so the
field is not layer-specific. jj-server needs a CLA (§1.1).

## 5. Questions for the maintainers (draft, not posted)

1. Is jj-daemon going to move into jj-vcs/jj, or stay a separate
   project? Will the thin-client CLI support custom subcommands and
   custom working-copy types?
2. Is a second implementation of `jjfsd.v1alpha` (a daemon that is not
   jj-daemon) a goal? When do you expect a stable version of the
   protocol?
3. Would you accept a `CheckoutRequest` field that keeps given dirty
   entries on top of the new tree (an edit the VCS side refuses, for
   example a read-only path)? Or do you prefer another way?
4. Could jj-daemon take a hook that maps the commit tree to the served
   tree and maps edits back (our layer view, or a path-remapped
   subtree), before conflict flattening?
5. What is the macOS plan: FSKit, macFUSE, or NFS? Is there a date or a
   person on it?
6. Dropped (do not send): our view trees stay in a local store, so the
   upload of trees that no commit names no longer happens (§6.4).
7. jj-server: will path ACLs restrict reads per path for a user (a
   secret layer must be unreadable, by name and by content, for a user
   outside its readers)? And will server policy gates allow a check per
   changed path at publish time (our layer write rules, today a Git
   pre-receive hook)? Today any verified token gives access to the
   whole repo (`docs/s3.md` §8).
8. Do you plan to publish `jj-server-lib` and `jjfsd-proto` to
   crates.io, and to follow each jj release?
9. jj-server-lib has no retry setting for a direct connection. We wrap
   its four stores in a client retry (`crates/jj-layer-server/src/retry.rs`,
   `docs/s3.md` §8, "Client retry"). Would you accept a retry setting in
   jj-server-lib (retried statuses, a time budget), so that the `jj`
   CLI also gets through a server restart?

## 6. Spike results: jj-server as the store, 2026-12-27

The spike ran with a cargo feature `jj-server` in `crates/jj-layer`. The
merged code is a separate crate instead (§6.8): a Git dependency in the
root `Cargo.lock`, even behind a feature that is off, can make every
default build fetch the jj-server source. The rows below are the spike
measurements; the code that made them is the same.

Question: can `jj-layer` keep its repo on jj-server, and what does a
layer workspace download?

Short answer: yes. `jj-layer-server` (the `jj-layer` CLI plus the
jj-server store) opens a repo on a local jj-server (SQLite and a disk blob store). The scripted
commits get the same tree IDs as on the Git backend. After one fix in
our code (§6.3), `layer-add` and the first check-out read only objects
of the include closure. Our view trees went to the server (question 6:
yes); they now stay in a local store (§6.4). The e2e tests pass on jj-server, except one test that the test
oracle breaks (§6.5). Verdict: go for jj-server as an optional store
(§6.7). It does not replace the Git path yet, and it does not make the
first check-out cheaper: that still needs a VFS.

### 6.1 Setup

- jj-server at commit `44ce9be` (2026-12-23), on jj-lib 0.48.0.
  `jj-server-lib` is a Git dependency, pinned by `rev` (§6.8).
- `jj-layer-server` registers `add_jj_server()` in its `CliRunner` and flushes
  the staged writes at exit, as the jj-server CLI does. The `mono`
  workspace uses the `local` working copy (`jj server init
  --working-copy-type local`), and the layer workspace uses our `layer`
  working copy. So the server gets no workspace record.
- The server binaries (`jj-server`, `jj-server-daemon`, and the
  jj-server CLI for `import-git`, `init` and `export-git`) come from
  `cargo install --locked --git ... --rev 44ce9be` into a private
  directory. No container, no prebuilt binary. One note: the build
  script of `jj-server-common` runs `protoc` from the crate
  `protoc-bin-vendored` 3.3.0 when no `protoc` is on `PATH`. That is a
  prebuilt binary inside a crates.io crate; `Cargo.lock` pins its
  checksum. The same applies to the `jj-layer-server` build.
- `scripts/jj-server-spike.nu` generates the 100k repo
  (`gen-large.nu --files 100000 --layers 50 --seed 1`) and a branch
  `big5000` that changes 5,000 view files. It runs the steps of
  `jj-scale.nu` on the Git backend, then on jj-server, and compares the
  tree IDs of `one` and `hundred` (on jj-server through `export-git`).
- Counters: the client talks to `count-proxy` (a Rust example of
  `crates/jj-layer-server`), which forwards to jj-server and counts bytes.
  jj-server's `/metrics` gives the read RPCs: one `ReadTree` or
  `ReadFile` per object (a tree page holds 5,000 entries; our trees
  have fewer). The SQLite store gives the new trees and blobs. The
  proxy also keeps the request bytes: the path hints of the read and
  write requests are plain text there, so the script counts the layer
  directories outside the closure that a step names.
- The caching daemon is off (`JJ_SERVER_USE_DAEMON=0`): each command
  reads from the server. So each row is what one command needs, with a
  cold cache.
- Machine: Apple M4 Pro, macOS 27.2.1, release build. Other builds ran
  at the same time (load average 120-160), so wall times vary by up to
  2x. The counts are exact.

### 6.2 Results (100k repo)

Repo: 100,746 files, 50 layers. Layer `group3/l38`: view 42,085 files;
closure 21 layers, with 837 of the 1,972 trees of `main` (801 distinct).

| Step | Git (s) | jj-server (s) | kB down | kB up | ReadTree | ReadFile | Trees up | Blobs up | Dirs outside |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `jj server import-git` | | 596.5 | 2,324 | 11,374 | 0 | 0 | 2,032 | 105,595 | (import) |
| `sparse set --clear` (mono) | | 4.6 | 1 | 1 | 0 | 0 | 0 | 0 | 0 |
| `new main` (mono, no files) | | 4.6 | 2 | 1 | 0 | 0 | 0 | 0 | 0 |
| `layer-add ws <layer>` | 4.6 | 4.6 | 16 | 7 | 30 | 21 | 0 | 0 | 0 |
| `new main` (first check-out) | 31.4 | 45.2 | 6,436 | 7,092 | 854 | 42,361 | 207 | 0 | 0 |
| `status`, no edits | 4.6 | 4.6 | 2 | 1 | 0 | 0 | 0 | 0 | 0 |
| `status`, 1 file edited (snapshot) | 13.9 | 14.0 | 105 | 37 | 81 | 165 | 8 | 1 | 0 |
| `commit -m one` | 4.8 | 4.7 | 2 | 2 | 0 | 0 | 0 | 0 | 0 |
| `status`, 100 files edited (snapshot) | 14.0 | 14.5 | 107 | 47 | 81 | 165 | 8 | 100 | 0 |
| `commit -m hundred` | 4.7 | 4.6 | 1 | 2 | 0 | 0 | 0 | 0 | 0 |
| `new main-` (switch, other tree) | 4.8 | 5.1 | 531 | 181 | 383 | 205 | 40 | 0 | 0 |
| `edit one` (switch, 100 files differ) | 4.7 | 4.9 | 522 | 169 | 383 | 106 | 0 | 0 | 0 |
| `edit hundred` | 4.7 | 4.7 | 70 | 37 | 86 | 162 | 0 | 0 | 0 |
| `new big5000` (switch, 5,000 paths) | 8.9 | 9.9 | 1,055 | 880 | 247 | 5,162 | 23 | 0 | 0 |
| `new main` (switch back) | 9.3 | 8.9 | 1,063 | 861 | 233 | 5,062 | 0 | 0 | 0 |

Wall times: under this load, a command that does nothing (`status`
with no edits) takes 4.6 s on both backends, so read only the
differences. The two backends are within the noise, except the first
check-out.

Columns: wall time on each backend (s); kB that the client received and
sent through the proxy; read RPCs; trees and blobs that the step added
to the server; layer directories outside the closure that the requests
of the step name. "kB up" is mostly read requests: each one carries an
object ID and a path.

Local disk: the `mono` workspace has 172 kB in `.jj`, the layer
workspace 1.8 MB (jj's file state), and no Git store. On the Git
backend, every workspace needs the whole Git repo (12 MB here).

Server: `import-git` of the 100k repo took 597-653 s (three runs) and
sent 11 MB. The
server then holds a 57 MB SQLite file and a 413 MB blob directory (one
file per blob), for a 12 MB Git repo.

### 6.3 Fix: the view patch walked outside the closure

The first 100k run read 1,113 trees for the first check-out, more than
the 837 closure trees. On a 5k repo (5,264 files, 20 layers), the first
check-out read 734 trees for 452 closure trees, and its requests named
7 layer directories outside the closure. Cause: `patch_view` diffed the
old and the new commit tree with `EverythingMatcher`. At the first
check-out the old tree is empty, so the diff walked the whole repo
until it passed the 20,000-path limit, and then the full build ran. A
switch also read every changed directory of other layers, and those
paths counted toward the limit.

Fix (`wc.rs`): the diff uses a `PrefixMatcher` of the closure
directories of the new tree. A change of the closure always changes
the `include` of a layer that is in both closures, and that change
already forces a full build. `read_tree` (the full build)
reads the same directories, so the patch sees what the full build
sees. `JJ_LAYER_VERIFY_VIEW=1` in the e2e tests checks each patch
against a full build. After the fix (100k): the first check-out reads 854 trees (the 837
closure trees by path, plus the trees above them), and no step names a
path outside the closure. On the 5k repo: 453 tree reads for 452
closure trees. The tree IDs of `one` and `hundred` are the same before
and after the fix.

### 6.4 View trees on the server (question 6)

Yes, they are uploaded. jj-server-lib stages each written tree in its
write batcher and sends all staged objects at the next barrier or at
exit, whether a commit names them or not. Both view trees that the
script checked are in the server's `trees` table. The cost is small
and O(changed directories): 207 trees for a full view build at 100k
(the first check-out), 8 for a snapshot with 1 edit (commit tree and
view tree), 40 for `new main-`, 23 for the 5,000-path switch. The
client `gc` is a no-op at this commit, so these trees stay on the
server. Options, if this matters later: write view trees to a local
store only (they never leave the workspace), or ask upstream for a way
to skip trees that no commit names.

Answered, 2026-12-28: the first option is built (docs/jj.md §4). The
layer working copy writes view trees to a local view store in
`.jj/working_copy/view-store/` and forwards only files, symlinks,
copies and commits to the backend. jj 0.48 needs no change:
`Store::new` takes any `Backend`, and `TreeState` takes any `Store`.
jj-server-lib gives Git tree IDs (its empty tree is Git's), so the
view store keeps the same tree IDs on jj-server. A check-out, a
snapshot without edits and a layer switch now upload no tree. A
snapshot with edits uploads only the commit tree and the files. Not
measured on a server yet: the tests prove it on the Git backend
(`git fsck --unreachable` finds no tree, and the workspace works after
`git gc --prune=now`). Question 6 in §5 is no longer needed.

### 6.5 Tests

`JJ_LAYER_TEST_SERVER=<url>` and `JJ_LAYER_TEST_SERVER_CLI=<jj-server
CLI>` switch the e2e harness to jj-server, and `JJ_LAYER_TEST_BIN`
makes it run `jj-layer-server` instead of `jj-layer`. The harness imports the fixture,
makes `mono` with `jj server init --working-copy-type local`, and reads
the oracle commit from an `export-git` of a bookmark `e2e-oracle` (set
with `--ignore-working-copy`, so no snapshot). `nu
scripts/jj-server-spike.nu e2e --server-bin <dir>` starts a server and
runs the tests. Result, with `JJ_LAYER_VERIFY_VIEW=1`: 43 of 44 tests
pass, before and after the fix of §6.3.

The failing test is `commit_and_new_keep_the_view`: its `jj undo` meets
the oracle's bookmark operation (made in workspace `default`) and
refuses to undo it. This is an artifact of the oracle, not of the
store. The same steps by hand on jj-server pass: `undo` brings the file
back, and `status` shows no changes.

### 6.6 What each step costs

- `layer-add`: 30 trees and 21 files (16 kB): the `LAYER.toml` files
  of the closure and the trees on their paths.
- First check-out: the closure trees once, every file of the view once
  (42,085 `ReadFile`), and the view trees up. The download is O(view),
  as expected without a VFS: jj-server cuts the clone, not the
  check-out.
- `status` with no edits: no object read (jj only stats the files).
- Snapshot with edits: 81 trees and 165 files each time, for 1 or 100
  edits. These are the by-path reads of the write-back and of the view
  patch (the `LAYER.toml` and `contrib.toml` files of the closure, and
  the files at the edited paths). Without the daemon, each command reads them again.
  They are immutable objects, so the daemon cache would serve them
  (not measured).
- Switches: O(changed paths in the closure).

### 6.7 Go / no-go

| Check (§4) | Result | Verdict |
|---|---|---|
| Same output | Tree IDs of `one` and `hundred` equal the Git backend run | Go |
| Download | After the fix: no step names a path outside the closure; `layer-add` reads 30 trees and 21 files | Go |
| Tests | 43 of 44 e2e tests pass with `JJ_LAYER_VERIFY_VIEW=1`; the failure comes from the test oracle (§6.5) | Go |
| Version | jj 0.48.0 came out on 2026-12-03; jj-server moved to it on 2026-12-10 (7 days). The bump before went from 0.43 to 0.47.1 on 2026-11-28, 23 days after 0.47.1, and skipped 0.44-0.46 ([history](https://github.com/jj-vcs/jj-server/commits/main/lib/Cargo.toml)) | Go, at the edge |

Verdict: **go for jj-server as an optional store** (`jj-layer-server`),
for evaluation and for agent sandboxes that must not clone. **No-go as
the main store today**, for reasons outside the checks: no server-side
enforcement of layer rules (no pre-receive hook; policy gates are
planned), a read-only Git bridge, schemas that change without
migrations, and 39x the disk of the Git repo on the server (470 MB for 12 MB). The first
check-out stays O(view); only jj-vfs (or our own VFS) changes that.

Next steps: measure with the caching daemon on (a second workspace and
the snapshot reads should hit the cache); run the 1M repo (import time
estimate: about 2 hours at the 100k rate). Question 6 of §5 is dropped:
the local view store (§6.4) removed the upload.

### 6.8 Code layout: a crate outside the root workspace

A Git dependency in the root `Cargo.lock` can make every default build
fetch its source, even when a feature that is off guards it. So the
jj-server code is not in `crates/jj-layer`:

- `crates/jj-layer` is a library and a binary. The library gives
  `jj_layer::runner()`: the jj `CliRunner` with the `layer` working copy
  and the `layer-*` commands. The binary `jj-layer` only runs it.
- `crates/jj-layer-server` is its own workspace: the root `Cargo.toml`
  excludes it, and it has its own `Cargo.lock`. It depends on
  `jj-layer` by path and on `jj-server-lib` by Git, pinned by `rev`
  (`44ce9be3a2942893346a251dad0661abb235ab9b`). Its binary
  `jj-layer-server` adds the jj-server store factories to
  `jj_layer::runner()` and flushes the staged writes at exit. Its
  example `count-proxy` is the byte-counting proxy of §6.1. Its
  `Cargo.lock` started as a copy of the root one, so the shared
  crates have the same versions.
- Build: `cargo build --locked --manifest-path
  crates/jj-layer-server/Cargo.toml`. `mise run jj-server-spike`
  builds it (release) and runs `scripts/jj-server-spike.nu`; CI does
  not build it.
- The e2e harness runs `JJ_LAYER_TEST_BIN` when it is set, so `nu
  scripts/jj-server-spike.nu e2e` runs the normal `jj-layer` tests with
  `jj-layer-server`.

Check that the default build does not change: with an empty
`CARGO_HOME`, `cargo metadata --locked` at the root fetches 460
crates.io crates, none from jj-server, and makes no `git/` directory.
The root `Cargo.lock` does not change.

One fix was needed in `jj-layer` for this layout. Since the spike, the
layer working copy reads its layer from the operation log, and it
opened the operation store with jj's default factories only. On
jj-server that fails (`Unsupported operation backend type
'jj_server'`), first in `layer-add`. `jj_layer::runner()` now takes the
extra store factories as a `fn() -> StoreFactories` and gives them to
the CLI and to the working copy factory. `jj-layer` passes none.

Smoke test (2026-12-27, debug build, `--files 2000 --layers 10
--verify`): all steps of §6.2 run on the Git backend and on jj-server.
The tree IDs of `one` and `hundred` are equal, no step names a layer
directory outside the closure, and both view trees are on the server.
`layer-add` reads 9 trees and 4 files. In `e2e` mode, the harness runs
the tests with `jj-layer-server`; `commit_and_new_keep_the_view` fails
as in §6.5 (the `jj undo` meets the oracle's bookmark operation).
Tests that read jj's Git store directly (`tests/sequences.rs`, and
`parallel_check_out_never_writes_over_a_file` in `tests/e2e.rs`) do not
have a jj-server mode.

### 6.9 File contents on S3-compatible storage, 2026-12-28

jj-server can keep the file contents in an S3-compatible bucket
(`--blob-store s3`, with an endpoint override and path-style URLs). The
metadata (commits, trees, operations) stays in SQLite on the server
disk. `jj-layer-server` needs no change. `jj-server-spike.nu --s3` and
`e2e --s3` run on this setup. Decision, settings and full results:
[s3.md](s3.md#jj-server-on-s3).

Result on SeaweedFS 4.59 (2,117 files, 10 layers, `--verify`): the tree
IDs equal the Git backend; each server blob is an object in the bucket;
after a server restart, a second, new client checks out `hundred` with
the same view tree and the edited files. 8 of 8 selected e2e tests pass
with S3 blobs.
