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

Status of external facts: checked on 2026-12-27 with `gh api` and the
web. Each external fact has a link. "Estimate" marks a number that
nobody measured. No code was cloned or run.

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
6. jj-server: does jj-server-lib upload tree objects that no published
   commit names (we write a view tree at each check-out)? Can a client
   skip that upload?
7. jj-server: will path ACLs and server policy gates allow a check per
   changed path at publish time (our layer write rules, today a Git
   pre-receive hook)?
8. Do you plan to publish `jj-server-lib` and `jjfsd-proto` to
   crates.io, and to follow each jj release?
