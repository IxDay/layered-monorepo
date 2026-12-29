# Phase 4: checkout cost at scale, 2026-12-26

Question: what is left before a layer checkout costs O(edits), not
O(layer) (PLAN.md §3, principle 4), and what is the cheapest way to get
there?

Short answer: two costs are left, and both are O(view). The no-edit
`status` is a stat of each view file: a file-system monitor (watchman)
removes it with a build flag and a config line. The first check-out is a
write of each view file: only a virtual file system removes it, and the
jj project started one in 2026 (jj-vfs). Do watchman now, measure cheap
check-out tricks next, and build a VFS only if the target scale needs it
(PLAN.md §5, question 4).

Status 2026-12-27: jj-vfs and jj-server are evaluated in
`docs/jj-vfs-eval.md`. Result: wait for jj-vfs (Linux only, writes need
a jj fork), spike jj-server as our store, keep stages 1-2 below.

Status 2026-12-27, later: the jj-server spike is done
(`docs/jj-vfs-eval.md` §6). `jj-layer-server` (the crate
`crates/jj-layer-server`, outside the root workspace) works on a
local jj-server with the same tree IDs as the Git backend; a layer
workspace downloads only closure objects. Go as an optional store, not
yet as the main one. The first check-out stays O(view).

Status of external facts: checked on 2026-12-26. Each external fact has a
link. "Estimate" marks a number that nobody measured.

## 1. The two costs that are left

Numbers from `docs/jj.md` §7 (1M-file repo, 200 layers, view of the
biggest layer: 385,312 files; Apple M4 Pro, macOS 27.2.1, jj-lib 0.48.0,
release build, machine under load).

| Cost | Measured | Bound by | Order |
|---|---|---|---|
| First check-out (`new main` in a new layer workspace) | 140-230 s wall, 85-93 s CPU, 1.5 GB of disk | One write per view file (0.4-1.5 ms per file; stock jj and plain `fs::write` have the same rate) | O(view) |
| `status` without edits | 2-4 s wall, 4.4-5.1 s CPU | jj's `TreeState::snapshot` stats each view file (parallel) | O(view) |
| `status` with 1 or 100 edits, `new`, `edit` | 2.6-3.3 s wall | The same stat; the layer part is now incremental (`docs/jj.md` §7.5) | O(view) + O(edits) |

The third row is the second cost again: since the incremental view update,
every snapshot costs the stat and almost nothing more. jj takes a snapshot
at the start of almost every command (`log`, `diff`, `describe`, `new`),
so the stat cost applies to each command, not only to `status`.

### 1.1 Cost per developer per day (estimate)

Assumptions, not measured: a developer runs 150 jj commands per day; a
shell prompt or an editor that runs `jj status` adds 300 more; a developer
makes 1 new layer workspace per week by hand; a developer who runs coding
agents in parallel makes 3-5 new workspaces per day.

| Cost | Per event | Events per day | Wait per day |
|---|---|---|---|
| Snapshot stat, commands only | 2-4 s | 150 | 5-10 min |
| Snapshot stat, with prompt or editor integration | 2-4 s, often in the background | 450 | about 35 min of CPU (5 s each), mostly hidden; 5-10 min felt |
| First check-out, by hand | 140-230 s | 0.2 | about 0.5-1 min |
| First check-out, agent workspaces | 140-230 s, 1.5 GB each | 3-5 | 7-19 min, 4.5-7.5 GB of disk |

The check-out rows are from before §3.2 and §3.4. Now, at 1M: a clone
with `jj layer-add --from` takes 11.8 s on macOS (§3.2), and the
parallel first check-out takes 101 s with 8 threads (§3.4). So 3-5
agent workspaces cost about 1 min per day on macOS, or 5-9 min with
the parallel check-out.

Also: 4-5 s of CPU per command on battery, and a 385k-file tree in the
editor's file watcher. The synthetic repo has small files. Real files are
larger, so a real check-out writes more bytes (the per-file cost dominates
on APFS, so the time grows less than the bytes; estimate).

Conclusion: for a developer who works by hand, the stat is the larger
daily cost. For agents and CI-like use, the first check-out is the larger
cost.

## 2. Options, in order of effort

Summary (all gains are estimates on the numbers of §1):

| | Option | Fixes | Expected result at 1M / 385k view | Effort | Platforms |
|---|---|---|---|---|---|
| a | watchman for jj (and fsmonitor for Git) | stat | no-edit snapshot 2-4 s -> 0.2-0.6 s | 1-2 days | macOS, Linux; Windows not confirmed for jj |
| b | Faster or lazier first check-out, no VFS | write | 140-230 s -> 30-90 s (parallel, clone) or seconds to the first edit (progressive) | 1-3 weeks each | all (clone: APFS, Btrfs, XFS) |
| c | User-space NFSv3 server for the layer view | both | check-out and snapshot O(edits): under 1 s | 2-4 months to a usable prototype | macOS, Linux (built-in NFS clients) |
| d | FUSE / FSKit / ProjFS front-ends | both | same as c | 1-3 months per platform on top of a shared core | Linux FUSE; macOS FSKit (new); Windows ProjFS |
| e | Remote store: download only the view | download size, disk | does not change write or stat cost alone | months; or adopt jj-server | all |

### 2.a watchman (fsmonitor)

How it works. A daemon watches the workspace directory and keeps a clock.
At each snapshot, jj asks "which files changed since clock X?" and stats
only those files. Watchman's latest release is v2026.12.14.00, with
builds for macOS, Linux and Windows
([releases](https://github.com/facebook/watchman/releases),
[install](https://meta.github.io/watchman/docs/install)).

For jj. The config keys are now `fsmonitor.backend = "watchman"` and
`fsmonitor.watchman.register-snapshot-trigger = true`; the old
`core.fsmonitor` names were removed in 0.39.0
([config.md](https://github.com/jj-vcs/jj/blob/main/docs/config.md),
[CHANGELOG](https://github.com/jj-vcs/jj/blob/main/CHANGELOG.md)). The
stock `jj-cli` enables the `watchman` feature by default
([cli/Cargo.toml](https://github.com/jj-vcs/jj/blob/main/cli/Cargo.toml)).

For our layer working copy, it is a build flag plus config, not new code:

- The layer working copy wraps jj's `TreeState` (`crates/jj-layer/src/wc.rs`).
  `TreeStateSettings::try_from_user_settings` reads `fsmonitor.backend`,
  and `TreeState::snapshot` then queries watchman and limits the stat to
  the changed paths (jj-local-working-copy 0.48.0,
  `local_working_copy.rs`, `make_fsmonitor_matcher`). A custom working
  copy that does not use `TreeState` gets nothing: the generic
  `SnapshotOptions` has no fsmonitor field
  ([working_copy.rs](https://github.com/jj-vcs/jj/blob/main/working-copy/src/working_copy.rs)).
- `crates/jj-layer/Cargo.toml` builds `jj-cli` with
  `default-features = false, features = ["git"]`, so `watchman` is off.
  With `fsmonitor.backend = "watchman"`, today's binary stops with
  "jj was not compiled with the `watchman` feature". Fix: add `watchman`
  to the features.
- Refused edits stay correct: the layer code compares the disk tree that
  `TreeState` keeps with the view tree, not file stats, so a refused edit
  shows again at each snapshot with or without watchman.

Expected gain (estimate): the stat drops from 385k files to the changed
files. What stays is the load and save of the tree state (one entry per
view file) and the watchman query: 0.2-0.6 s. For scale, Git with
fsmonitor and the untracked cache went from 41.1 s to 0.59 s on 1M files
([GitHub blog, 2022](https://github.blog/engineering/infrastructure/improve-git-monorepo-performance-with-a-file-system-monitor/)),
and Scalar reports `git status` 12.2 s -> 1.5 s
([introducing Scalar](https://devblogs.microsoft.com/devops/introducing-scalar/)).

For Git (Phase 1 and Josh clones). `core.fsmonitor=true` starts Git's own
daemon (macOS and Windows since Git 2.37; Linux since Git 2.55,
[RelNotes 2.55.0](https://github.com/git/git/blob/master/Documentation/RelNotes/2.55.0.adoc)),
plus `core.untrackedCache=true`. The sparse index
([sparse index](https://github.blog/open-source/git/make-your-monorepo-feel-small-with-gits-sparse-index/))
is not part of the Phase 1 setup: it needs cone mode, and `layer
checkout` uses non-cone patterns (spec §7.3). The tree clone uses cone
mode, but Git 2.56 does not support its empty layer directories in a
sparse index (`docs/scale.md`, "Tree clone"), so it has no sparse index
either. `layer clone` sets `core.fsmonitor` and `core.untrackedCache`
(`docs/usage.md` §3.5); `layer setup` and `layer checkout` can set them
too, as `scalar` does ([scalar](https://git-scm.com/docs/scalar)).

Effort: 1-2 days (feature flag, `jj-scale.nu --fsmonitor`, tests with
watchman on, Git keys in `layer setup`).

Risks:

- One more daemon per machine. Its first crawl of a 385k-file view is
  O(view), once per watch.
- Watchman is not in the mise registry (checked with `mise registry`).
  AGENT.md allows tools from mise only, so it needs a GitHub-release
  backend entry with a pinned checksum. The macOS zip is not notarized
  ([install](https://meta.github.io/watchman/docs/install)).
- It does not help the first check-out. It may slow it a little, because
  watchman sees each new file.
- Linux inotify limits need a raise for large views (jj config docs).

### 2.b Faster or lazier first check-out, without a VFS

Three variants, from cheap to hard. All keep a normal directory on disk.

1. **Parallel writes.** jj 0.48 `TreeState::update` walks the tree diff
   and writes one file after the other (jj-local-working-copy 0.48.0,
   `update`). Git has `checkout.workers` for the same reason. A parallel
   writer is an upstream change to jj, or a first-check-out path in our
   working copy that writes the files and then records their file states.
   Gain (estimate): 2-4x on wall time on a 12-core machine; the CPU cost
   stays. APFS file creation does not scale linearly with threads.
2. **Clone from a template.** Keep one materialized view per (layer,
   commit) in a cache directory. A new workspace is an APFS `clonefile`
   of that directory (`cp -c -R`), plus a copy of its tree state. Clones
   share data blocks, so disk use drops too. On Linux, Btrfs and XFS have
   reflinks, but per file (no directory clone). Measured on this machine,
   100k small files: see §2.b.1. jj's `FileState` keeps file type,
   mtime and size, not the inode (jj-local-working-copy 0.48.0), so a
   copied tree state is valid if the clone keeps mtimes. Risks: the
   template goes stale as `main` moves
   (then an incremental check-out from the template's commit, which is
   O(diff)).
3. **Progressive fill.** The layer working copy first writes the own
   files of the layer, then the read-only included layers in the
   background or on a command (`jj layer-fill`). Until a path is filled,
   the working copy treats it like a path outside the sparse patterns:
   the snapshot ignores it, so a missing file is not a delete. Gain: time
   to the first edit is O(own files). Risks: no file is fetched on read,
   so a build that needs an unfilled include fails. This is a "sparse
   that grows", not lazy loading. Only a VFS gives true on-demand reads.

Effort: variant 1, about 1 week (best done upstream); variant 2, 1-2
weeks; variant 3, 2-3 weeks (new state in `layer_state`, interaction with
refusals and `layer-restore`).

#### 2.b.1 Measurement: write vs. copy vs. clone (100k files)

A quick check for this doc, not a script in the repo: 100,000 files of
27 bytes in 1,000 directories, in a scratch directory on the same
machine (APFS, load average 40-85, so treat the times as rough). One run
each.

| Step | Wall | CPU (user + sys) | Per file |
|---|---|---|---|
| Write each file from a zsh loop | 260 s | 17.3 s | 2.6 ms (shell overhead included) |
| `cp -R` (copy) | 76.7 s | 42.5 s | 0.77 ms |
| `cp -c -R` (APFS clone) | 18.2 s | 15.7 s | 0.18 ms |

- The clone keeps the mtime and size of each file; `cp -R` sets a new
  mtime. So a clone plus a copied tree state can give a clean workspace.
- The clone is about 4x faster than a copy, and 2-8x faster than the jj
  write rate of §1 (0.4-1.5 ms per file). It is still O(view): at 385k
  files, about 70 s under the same load (estimate). It is a gain, not
  O(edits).

### 2.c User-space NFSv3 server for the layer view

How it works. A local daemon serves the layer view over NFSv3 on
localhost, and the OS mounts it at the workspace path. This is how EdenFS
works on macOS today: FUSE on Linux, NFSv3 on macOS, ProjFS on Windows
([EdenFS overview](https://github.com/facebook/sapling/blob/main/eden/fs/docs/Overview.md)).
The daemon has:

- a **base**: the view tree ID in the jj store (we already write it at
  each check-out, `wc.rs` `view_tree`/`patch_view`);
- an **overlay**: the files that the user changed ("materialized"),
  stored on local disk, with the rule that a materialized inode has
  materialized parents, so the overlay is quick to list
  ([EdenFS inode storage](https://github.com/facebook/sapling/blob/main/eden/fs/docs/InodeStorage.md),
  [glossary](https://github.com/facebook/sapling/blob/main/eden/fs/docs/Glossary.md));
- an inode table that keeps inode numbers and mtimes stable for
  unchanged files, because `#pragma once` and `make` depend on them
  (same InodeStorage doc).

The layer working copy then becomes small: `check_out` sends the new
view tree ID to the daemon; `snapshot` asks for the overlay and builds
the disk tree from base + overlay. Both are O(edits). This is the design
that Google uses with CitC (research/jj/README.md §3). The write-back,
refusals and remap code stay as they are: they work on trees.

Building blocks. `nfsserve` 0.11.0 (BSD-3-Clause, "incomplete but very
functional", used by hf-mount;
[repo](https://github.com/huggingface/nfsserve),
[crate](https://crates.io/crates/nfsserve)) and `nfs3_server` 0.12.1
(BSD-3-Clause, [repo](https://github.com/Vaiz/nfs3)) give the protocol
layer in Rust. jj-lib gives trees and file reads.

Expected gain (estimate): first check-out under 1 s (mount + base
pointer); snapshot O(edits), under 0.3 s; disk use O(edits). Reads of
cold files cost one store read each; a build that reads the whole view
pays that once.

Effort: 2-4 months to a prototype that a build can use. EdenFS took Meta
years.

Risks:

- NFS is a poor fit. EdenFS developers call it "lackluster": NFSv3 has no
  `forget`, so the server keeps each file handle forever; no process
  attribution; users see "Server connections interrupted" dialogs under
  load. They moved to NFS only because macOS limited kernel extensions
  ([Apple forum thread](https://developer.apple.com/forums/thread/766793)).
- Git's fsmonitor daemon refuses network mounts by default
  ([git-fsmonitor--daemon](https://git-scm.com/docs/git-fsmonitor--daemon));
  editors' file watchers may not see changes on NFS. EdenFS answers
  "what changed" from its own journal and feeds watchman
  ([glossary](https://github.com/facebook/sapling/blob/main/eden/fs/docs/Glossary.md)).
- Build outputs (`target/`, `node_modules/`) must not go to the overlay.
  They need a redirect to a local directory.
- Mount permissions on macOS (a non-root user mounting a localhost NFS
  export) are not checked yet.
- Crash safety: the overlay must survive a daemon crash (EdenFS rule:
  write overlay data before the parent marks it materialized).

### 2.d FUSE, FSKit and ProjFS

Same core as 2.c (base + overlay + inode table), with a native front-end
per platform.

| Platform | API | State on 2026-12-26 |
|---|---|---|
| Linux | FUSE, `fuser` 0.23.0 (MIT) | Mature ([fuser](https://github.com/cberner/fuser)). CitC is Linux FUSE. |
| macOS | macFUSE 5.5.0, kext backend | Needs "Reduced Security" on Apple Silicon ([getting started](https://github.com/macfuse/macfuse/wiki/Getting-Started)). Not acceptable for a fleet. |
| macOS | macFUSE FSKit backend, or Apple FSKit directly | FSKit shipped in macOS 15.4 ([FSKit](https://developer.apple.com/documentation/fskit)). macFUSE's FSKit backend is experimental: no notifications, slower I/O, no per-file fsync, a workaround for an FSKit data bug on macOS 26/27 ([backends](https://github.com/macfuse/macfuse/wiki/FUSE-Backends), [5.5.0](https://github.com/macfuse/macfuse/releases/tag/macfuse-5.5.0)). |
| macOS | FUSE-T 1.2.9 | FUSE API over a local NFSv4/SMB server, or FSKit on macOS 26+ ([fuse-t](https://github.com/macos-fuse-t/fuse-t)). |
| Windows | ProjFS | User-mode provider projects a fast backing store as files ([ProjFS](https://learn.microsoft.com/en-us/windows/win32/projfs/projected-file-system)); used by VFS for Git and EdenFS. Rust: `windows` crate feature `Win32_Storage_ProjectedFileSystem` ([windows-projfs](https://crates.io/crates/windows-projfs)). |

Prior art in jj itself: **jj-vfs** (jj-vcs, Apache-2.0, created
2026-07) mounts a jj repo and fills directories and files on demand.
Today it is a read-only Linux FUSE prototype backed by `jj_lib`; a
writable overlay, jj-server storage and other platforms are in progress
([jj-vfs](https://github.com/jj-vcs/jj-vfs)). Its file-system core is
separate from the VCS backend.

Effort: 1-3 months per platform once the core exists. Risk: three code
paths to test; the macOS story still moves each year.

### 2.e Server side: download only the view

How it works. A jj custom `Backend` reads commits, trees and files from a
remote store with a local cache, so a new workspace downloads only what
it reads ([architecture](https://github.com/jj-vcs/jj/blob/main/docs/technical/architecture.md)).
**jj-server** (jj-vcs, Apache-2.0, created 2026-06) is this: upstream jj
with remote backends (metadata in SQLite, PostgreSQL or Spanner; contents
on disk, S3 or GCS), a per-user caching daemon, and workspaces that open
without a clone ([jj-server](https://github.com/jj-vcs/jj-server)). jj's
Git backend has no partial clone
([git-compatibility](https://github.com/jj-vcs/jj/blob/main/docs/git-compatibility.md),
[jj#8920](https://github.com/jj-vcs/jj/issues/8920)).

For Git clients, Phase 2b already does this: a josh-proxy layer clone has
only the closure objects (27 MiB vs 94 MiB, 27 s vs 83 s on the 1M repo,
`docs/josh.md` §7).

Gain: clone time and local store size. It does not change the write or
stat cost on its own; with a VFS (c or d) it makes a check-out O(read
files) end to end. Read access per audience does not need it: the gate
and the mirror per audience already enforce it for Git clients
(`docs/secret-layers.md` §7-8). A jj-server store needs read ACLs
before restricted users can use it (PLAN.md §5, question 3).

Spike result (2026-12-27, `docs/jj-vfs-eval.md` §6): the `jj-layer`
code runs on jj-server as `jj-layer-server`, a separate crate with its
own `Cargo.lock`, so the default build does not change. At 100k files, `layer-add` reads 30
trees and 21 files, and the first check-out reads the closure trees and
the 42,085 view files once; the local store is under 2 MB per
workspace. Our view trees go to the server too.

Effort: adopt jj-server, weeks to evaluate; our own backend, months.
Risks: both jj projects are young and change their schemas without
migrations (jj-server README).

## 3. Recommendation

1. **Stage 1, now: watchman.** Turn on the `watchman` feature in
   `jj-layer`, measure, and set Git's fsmonitor and untracked cache in
   `layer setup`. This removes most of the daily cost (§1.1) for days of
   work.
2. **Stage 2, next: measure cheap check-out paths (2.b).** Clone from a
   template first (agent workspaces of one layer are the main case), then
   parallel writes upstream. Progressive fill only if a build can live
   with it. Status: the clone is built (`jj layer-add --from`, §3.2); the
   first check-out writes in parallel (§3.4, 5.8-8x less wall time); a
   parallel switch is worth an upstream proposal (§3.3).
3. **Stage 3, only if PLAN.md §5 question 4 gives a scale above about
   1M files or many workspaces per developer: a VFS.** Do not start our
   own NFS server first. Evaluate jj-vfs and jj-server, and offer the
   layer view as their base tree (a view tree is a normal jj tree).
   Build our own NFS front-end (2.c) only if jj-vfs does not reach
   macOS.
4. **Not planned: FUSE kext on macOS, ProjFS** until a Windows user
   exists.

### 3.1 First spike: watchman in the layer working copy

Build (in the next branch, not in this doc's branch):

- `crates/jj-layer/Cargo.toml`: `jj-cli` features `["git", "watchman"]`
  (and `jj-lib` `watchman` if cargo needs it).
- `scripts/jj-scale.nu --fsmonitor`: write
  `fsmonitor.backend = "watchman"` to the `jj.toml` that the script
  makes, run `watchman watch-del` on the work directory at the end, and
  print a column that says if fsmonitor is on.
- Watchman from mise (GitHub release backend, pinned version and
  checksum in `mise.lock`).
- Run the e2e tests with `fsmonitor.backend = "watchman"` and
  `JJ_LAYER_VERIFY_VIEW=1`.

Measure: `mise run jj-scale --files 1000000 --layers 200` twice, without
and with `--fsmonitor`, on an idle machine (the §7 runs had load average
27-75). Compare per step: wall, CPU, RSS. Also time the first `status`
after `layer-add` with watchman (the crawl).

Go if all hold:

| Check | Target at 1M / 385k view |
|---|---|
| `status`, no edits | wall ≤ 0.6 s and CPU ≤ 0.6 s (today 2-4 s, 4.8-5.1 s) |
| `status` after 1 and 100 edits | wall ≤ 1.0 s |
| `new main-`, `edit` | wall ≤ 1.5 s |
| Same output | same Git tree IDs for `one` and `hundred` as without fsmonitor |
| Tests | all e2e tests pass with watchman on |
| First check-out | not slower than 1.1x of the run without watchman |

No-go: the stat is not the main cost after all (for example, the tree
state load or the watchman query is above 1 s). Then profile
`TreeState::load`/`save` before stage 2.

#### Result, 2026-12-26: go

Built on branch `phase4/watchman`:

- `jj-cli` features `["git", "watchman"]` (jj-lib gets `watchman`
  through it). `wc.rs` needs no change: `LayerWorkingCopy::settings`
  calls `TreeStateSettings::try_from_user_settings`, which reads
  `fsmonitor.backend`. `TreeState::load` and `init` get these settings.
  `snapshot` returns `is_dirty` when the watchman clock changes, and
  `finish` then saves the tree state with the new clock.
- Watchman 2026.12.14.00 from mise (`github:meta/watchman`). The release
  has no checksum file. mise.lock has the SHA-256 digest that GitHub
  publishes for each asset. It is equal to the digest from the GitHub
  API, and a changed digit makes `mise install` fail.
- `scripts/watchman.nu` runs a private daemon for one script (socket,
  state and log in a new temp directory). The default state directory
  of the macOS build (`/usr/local/var/run/watchman`) needs root. jj
  finds the daemon through `WATCHMAN_SOCK`. At the end the script
  removes all watches and stops the daemon.
- `scripts/jj-scale.nu --fsmonitor` and `mise run e2e-watchman`
  (`JJ_LAYER_TEST_WATCHMAN=1`).

Found during the spike: watchman watches the closest directory above
the workspace that has a `.watchmanconfig` or a `.git`. A work
directory inside a Git checkout made watchman watch the whole checkout.
The first `jj git init` then waited 1,118 s and failed (EINTR).
`jj-scale.nu` now writes `{}` to `.watchmanconfig` in its work
directory. A layer workspace inside another checkout has the same
problem (open question 6).

Fix, 2026-12-28 (default for question 6): `jj layer-add` and `jj
layer-add --from` write `{}` to `.watchmanconfig` at the root of the new
workspace when both of these are true:

- The settings of the command have `fsmonitor.backend = "watchman"`.
- A directory above the workspace has one of watchman's root files:
  `.watchmanconfig`, `.git`, `.hg` or `.svn`.

The command then prints one line:
`Wrote <ws>/.watchmanconfig: watchman watches this workspace, not
<dir>`. It never writes over an existing file. With `--from`, a
`.watchmanconfig` that the clone copied from the source stays. Without
fsmonitor, the command writes nothing.

The file stays out of commits. The layer working copy adds the pattern
`/.watchmanconfig` to the ignores of each snapshot, so jj never starts
to track an untracked file at the workspace root. A tracked
`.watchmanconfig` in the view stays tracked. Without this ignore, the
first snapshot refused the new file (the root belongs to no layer), and
the check-out moved it to `.jj/working_copy/refused/`. In a remapped
view, the root is the layer's own directory: a `.watchmanconfig` written
after the first check-out went into the commit as
`product/.watchmanconfig`. The parallel first check-out (§3.4) accepts a directory that
has only `.jj` and `.watchmanconfig`.

Checked with a private daemon: after the fix, the watch root of a new
layer workspace inside a Git checkout is the workspace. Watchman reuses
an existing watch of a directory above the workspace (for example, a
jj workspace in the outer checkout with fsmonitor on). The file then
does not change the root, but that outer watch has done its crawl
already.

Tests: all 41 e2e tests pass with watchman on and
`JJ_LAYER_VERIFY_VIEW=1`. Each test also checks with `--debug` that jj
queried watchman, because jj falls back to a full scan when the query
fails. With a wrong `WATCHMAN_SOCK` the check fails.

Measured with `mise run jj-scale --files 1000000 --layers 200`, without
and with `--fsmonitor`. The machine was not idle: load average 170-280
during the run without watchman, 45-280 with it. So wall times without
watchman are high. CPU is the better comparison. Wall s / CPU s:

| Check (1M files, view 385k) | Target | without | with | Pass |
|---|---|---|---|---|
| `status`, no edits (2nd) | wall ≤ 0.6, CPU ≤ 0.6 | 6.52 / 3.94 | 0.26 / 0.09 | yes |
| `status` after 1 edit | wall ≤ 1.0 | 5.65 / 4.05 | 0.84 / 0.16 | yes |
| `status` after 100 edits | wall ≤ 1.0 | 6.55 / 4.39 | 0.57 / 0.23 | yes |
| `new main-` | wall ≤ 1.5 | 8.28 / 4.65 | 1.00 / 0.32 | yes |
| `edit one`, `edit hundred`, `edit one` | wall ≤ 1.5 | 5.9-6.6 / 4.2-4.5 | 1.54, 0.77, 0.36 / 0.22-0.38 | yes (1.54 once, CPU 0.38) |
| Same output | same tree IDs | all 7 equal (`one` 48d58bf, `hundred` 47db421, ...) | | yes |
| Tests | e2e pass | 41/41 | | yes |
| First check-out | ≤ 1.1x | 780 / 110 | 92 / 84 | yes (CPU 0.77x) |

The first `status` after the check-out with watchman takes 2.75 s wall
and 6.17 s CPU: watchman reports all 385k new files, so jj stats them
once. The daemon used 63 s CPU and 12 MB RSS for the whole run. Max RSS
of jj is about the same (`status` 113 MB with, 109 MB without).

At 100k (view 42k) the `status` without edits goes from 0.28 s to
0.02 s CPU, and the edit steps from 0.29-0.40 to 0.02-0.10 s CPU. Its
first check-out took 11.5 s CPU with watchman and 9.6 s without (1.2x).
The wall times (57 s and 12 s) were taken at load 58-156 and 42-51, so
the 100k run does not settle that check.

Other gains: a switch of 20,000 view files costs 6 s CPU with watchman
and 11.7 s without, because the snapshot before the switch no longer
stats the view. The steps that build the full view (`sealed`,
`include`) cost 1.0-1.2 s CPU with watchman (5.4-5.5 s without).

Verdict: go. Each target holds at 1M. Repeat the first check-out
comparison on an idle machine before a rollout, because load
confounded both sizes.

### 3.2 Second spike, after the first: template clone

A nushell measurement script (no Rust) first: write a 385k-file view
once with `layer view --out`, then time `cp -c -R` against a fresh write,
and check that the clone keeps the mtime and size that jj's file states
record. Go if the clone is at least 3x faster than the jj first
check-out of the same view on an idle machine, and jj sees no changes
after the clone plus a copied tree state.

#### Result, 2026-12-26: go

Method (`clone-spike.nu`, a throwaway script that edits the state files,
not in the repo): workspace `ws1` gets the jj first check-out (`new
main`). A second workspace gets `layer-add`, `new main
--ignore-working-copy`, a clone of the files of `ws1` (all entries but
`.jj`), a copy of `ws1`'s `tree_state`, and a `layer_state` with the
trees of `ws1` and its own new operation. Two clone methods:

- `cp -c -R`: one `clonefile` per file.
- `clonefile(2)` on each top-level directory (a 30-line Rust tool): the
  kernel clones the whole directory tree in one call.

Checks, all passed at both sizes: `jj status` in the clone says "The
working copy has no changes"; `@` of both workspaces and `main` have the
same Git tree ID (100k: `b6f671c`, 1M: `4f0dd2e`); an edit in the clone
shows as one change.

The jj check-out and the clones ran under load (load average 37-103), so
compare within a row. Wall s / CPU s:

| Step | 100k, view 42,085 | 1M, view 385,312 |
|---|---|---|
| jj first check-out (`new main`) | 14.8 / 9.0 | 703 / 112 |
| first `status` after it | 0.11 / 0.33 | 8.0 / 5.0 |
| `cp -c -R` | 11.5 / 7.4 | 510 / 76 |
| directory `clonefile` | 1.01 / 0.65 | 14.7 / 4.8 |
| first `status` after the directory clone (stats each file) | 0.60 / 0.38 | 9.1 / 7.1 |
| `layer-add` + `new --ignore-working-copy` | 0.10 | 0.7 |
| Gain, directory clone vs jj check-out | 14.7x | 48x |
| Gain, clone + setup + first `status` vs check-out + first `status` | 8.7x | 29x |

- `cp -c -R` is only 1.3-1.4x faster than jj: it pays one system call
  and one path walk per file, as jj does. The directory `clonefile` is
  the gain. Apple's man page discourages `clonefile` for directory
  trees in favour of `copyfile(3)`, but it is supported, and the clone
  keeps mtime and size, which is all that jj's file states compare.
- Disk: the clone shares all data blocks with the source (`ws1` uses
  1.5 GB at 1M).
- The first `status` in the clone stats each file once, as the first
  `status` after a jj check-out does. With watchman, the copied clock
  belongs to another watch, so jj gets a fresh instance and stats each
  file once too.

Verdict: go. The directory clone is 15-48x faster than the jj first
check-out, and jj sees a clean workspace with the same tree.

#### Built: `jj layer-add <dest> --from <workspace>`

`crates/jj-layer/src/clone.rs`:

1. Load the source workspace and snapshot it, as any command there would.
   It must be a layer workspace; the layer comes from it (a given layer
   must match).
2. Create the workspace and a new `@` on the parents of the source `@`,
   as `jj workspace add` does.
3. Clone if all hold: the source `@` has the tree of the new `@` (no
   changes), the disk of the source equals its view (no refused edits),
   both are on the same volume, and the platform is macOS. Under the
   source's working-copy lock, the code re-reads the source state, checks
   that it did not change, clones each top-level entry but `.jj` with
   `clonefile(2)`, and copies the tree state, repo tree and view of the
   source into the new workspace. A failed clone removes the entries it
   made.
4. Check out the new `@`. After a clone, the state equals the commit and
   the view equals the disk, so the check-out writes nothing; the command
   fails if it touches a file. Otherwise this is the normal check-out
   (the fallback), and the output gives the reason.

With `JJ_LAYER_VERIFY_VIEW=1`, the clone path also builds the view of the
new `@` in full and fails if it differs from the source's view. Tests:
the clone is clean, on `main`, equal to `layer view`, and tracks edits; a
source with changes and a source with refused edits fall back. A clone
without the tree state copy fails the first test.

Limits: an edit in the source during the clone (by an editor, not by jj)
can reach the clone as a change of the new workspace. Linux has no
directory clone, so it always falls back there (Btrfs and XFS reflinks
are per file, as `cp -c -R`).

Measured with `mise run jj-scale --clone-from --switch 5000` (the
release build of the command, without watchman; load average 40-70).
The step runs right after the first check-out and two `status` runs in
`ws`. Wall s / CPU s:

| Step | 100k, view 42,085 | 1M, view 385,312 |
|---|---|---|
| `new main` in `ws` (jj first check-out) | 10.9 / 8.7 | 91.2 / 79.2 |
| `layer-add ws2 --from ws` | 1.48 / 0.76 | 11.8 / 9.9 |
| first `status` in `ws2` (clean) | 4.71 / 0.29 | 2.97 / 5.11 |
| Gain, `layer-add --from` vs check-out | 7.4x wall, 11x CPU | 7.7x wall, 8.0x CPU |

All scripted commits keep the Git tree IDs of `docs/jj.md` §7.6 at both
sizes. At 1M, most of the 11.8 s is the snapshot of the source (a stat
of its 385k files, about 5 s CPU, as a `status`) and the stat in the
first `status` of the clone. The clone itself took 14.7 s wall in the
spike under heavier load. With watchman on, the snapshot of the source
costs about 0.1 s CPU (§3.1), so the command gets closer to the time of
the clone.

Also for agents: create one template workspace per layer, keep it clean
on `main`, and run `jj layer-add <agent ws> --from <template>`. A
template that is behind `main` gives a clone on its own parent; the
agent then runs `jj new main`, an incremental check-out of the diff.

### 3.3 Parallel writes (§2.b, variant 1), 2026-12-26

Question: does jj 0.48 already write the files of a check-out in
parallel?

Answer: no. In jj-local-working-copy 0.48.0, `TreeState::update` reads
and materializes the blobs of the tree diff concurrently
(`buffered(store.concurrency())`). Then `process_diff_entry` creates
the parent directories and writes each file one after the other, on one
thread (`write_file`: `create_new` open, then copy). `snapshot` uses a
rayon pool; `update` (check-out, `reset` excluded) does not.

Micro-benchmark (`par-write.nu`, not in the repo): nushell writes 40,000
files with `save`, serially and with `par-each --threads N`. Load average
45-53. Wall s:

| Files | 1 thread | 2 | 4 | 8 | 12 | Best gain |
|---|---|---|---|---|---|---|
| 60 B, 400 directories | 23.1 | 13.0 | 6.4 | 3.1 | 3.0 | 7.8x |
| 60 B, 40 directories (1,000 per directory) | 14.1 | 4.1 | 3.5 | 2.9 | 2.6 | 5.4x |
| 4 KB, 4,000 directories | 5.6 | 5.3 | 3.7 | 2.0 | 2.5 | 2.8x |

- The serial time includes the per-call cost of nushell, and that cost
  runs in parallel too. So these gains are an upper bound for the file
  writes alone. The serial times vary 4x between runs with the load.
- APFS file creation scales to about 8 threads, also with many files in
  one directory.

Verdict: an upstream change is worth a proposal. A parallel `update`
(for example, a rayon pool over chunks of the sorted diff, with the same
`create_new` and symlink-safe parent creation) can cut the wall time of
every first check-out by an estimated 2-5x, for stock jj too. CPU time
stays. It does not compete with the clone (§3.2): the clone is faster
for our main case, and the parallel write helps the fallback path and
every switch with many changed files. We do not patch jj. §3.4 builds
the parallel write for the first check-out in `jj-layer`.

### 3.4 Parallel first check-out, 2026-12-26

Goal: a faster first check-out on every platform, without a patch of
jj. `layer-add --from` (§3.2) shows that jj adopts files that are
already on disk if its tree state records their mtime and size. The
layer working copy now writes the files of a first check-out itself,
with a pool of threads, and then gives jj such a tree state.

#### Built: `crates/jj-layer/src/par_checkout.rs`

`LockedLayerWorkingCopy::check_out` uses the parallel path only for a
first check-out, and only if all of these conditions hold. Else jj's own
`TreeState::check_out` runs, and `JJ_LAYER_VIEW_LOG` gets the reason
(`checkout jj: <reason>`):

- jj's tree state has the empty tree and no file states (a new
  workspace).
- The workspace directory has no entry but `.jj`. So no user file can
  be in the way, also no ignored file.
- The platform is Unix (macOS, Linux). Windows uses jj's path.
- The sparse patterns are the default (all), and the EOL conversion is
  off (the default).
- The view tree has no conflict. A conflict needs jj's marker
  materialization.
- Each view entry is a file or a symlink (no submodule), and no path
  component is `.git` or `.jj` in any case.
- At least 2 threads (`JJ_LAYER_CHECKOUT_THREADS`; default: the CPU
  count, at most 8).

Steps, under the working-copy lock of the check-out:

1. Plan. A temporary `TreeState` in `.jj/working_copy/parallel_checkout/`
   runs jj's `reset` to the view and saves. Its file states give the
   type of each file with jj's own exec policy (`Normal`, `Executable`,
   `Symlink`); the mtimes are 0.
2. Write. The parent directories first, one depth level at a time, with
   `create_dir`. Then the files with `std::thread::scope` workers that
   take the next entry from an atomic index. A file is opened with
   `create_new` (`O_EXCL`), written, set to mode 644 or 755 with
   `fchmod` (as jj: no umask effect), and read back with `fstat`. A
   symlink gets `symlink(2)` and `lstat`. All directories exist before
   the first file, and each create fails on a name that exists. So no
   write goes through a symlink, and no write replaces a file, also on a
   file system that ignores case (two names that differ only in case
   fail with "File exists"). No new crate: std threads, and the
   tree state proto from `jj-local-working-copy` and `prost`, which jj
   uses already (same versions in `Cargo.lock`).
3. Adopt. The code sets the mtime and size of each entry in the saved
   proto, writes it back, and loads it as a `TreeState`. It checks that
   each file has a recorded state and that the tree is the view; else
   the command fails. `finish` saves this tree state and moves it to
   `.jj/working_copy/tree_state` after jj commits the operation, as jj
   saves its own.
4. Fall back. An error in step 2 removes the top-level entries that this
   call made (the directory was empty) and runs jj's check-out.

Verification: with `JJ_LAYER_VERIFY_VIEW=1` (all e2e tests), jj's own
`snapshot` of the disk runs right after the adoption and must give the
view tree. Each existing e2e test does its first check-out through the
parallel path. New tests: the first check-out is clean, equal to `layer
view`, and tracks edits; an executable file and a symlink keep their
mode and target; a conflicted view uses jj's path; an ignored file in
the directory is never overwritten (jj's path, the file stays); two
names that differ only in case fail the parallel write, which cleans up
and falls back; `JJ_LAYER_CHECKOUT_THREADS=1` uses jj's path.

#### Measured

`mise run jj-scale --first-checkout 1,4,8 --checkout-only`: after the
usual first check-out in `ws`, a new layer workspace per thread count
runs `new main` (1 thread is jj's own path), then `status`. The script
fails if a `status` shows changes or if the disk of the workspaces gives
different Git trees (`git add -A` of the disk into a temporary index:
content, modes and symlinks). Release build, without watchman, load
average 50-58. At 100k each count ran twice. Wall s / CPU s:

| Step | 100k, view 42,085 | 1M, view 385,312 |
|---|---|---|
| jj's first check-out (1 thread) | 43.7-48.7 / 10.6-10.8 | 591 / 107 |
| parallel, 4 threads | 7.9-11.0 / 5.8-6.0 | 114 / 57 |
| parallel, 8 threads | 5.9-6.9 / 6.2-6.5 | 101 / 61 |
| Gain, 8 threads vs jj | 6.3-8.3x wall, 1.7x CPU | 5.8x wall, 1.8x CPU |
| first `status` after it (clean) | 0.1-0.2 / 0.3 | 2.3-5.8 / 4.7-6.0 |
| Disk tree (all counts) | `57a5fc3` | `cd1651f` |

- The gain is above the 2x bar at both sizes, so the change stays.
- CPU also drops: jj spends more system calls per file (a test file in
  `can_create_new_file`, checks of `.git` and `.jj` per parent, `chmod`
  by path). Our path needs `open`, `write`, `fchmod`, `fstat` per file
  and one `mkdir` per directory.
- 8 threads are only 10% faster than 4 at 1M. The cause is the file
  system, not the blob reads (see "Profile" below).
- The first `status` after the parallel check-out costs the same as
  after jj's check-out (same CPU), so the recorded states are clean by
  stat.
- The clone (§3.2) stays faster when a clean template workspace exists
  (1M: 11.8 s). The parallel check-out is the path for the first
  workspace of a layer, for Linux, and for the fallback of
  `layer-add --from`.

#### Profile: blob reads vs. file writes, 2026-12-27

Hypothesis: the writer threads wait on blob reads. jj-lib 0.48
(`jj-git-backend`, `git_backend.rs`) keeps one `Mutex<gix::Repository>`.
`read_file` and `read_symlink` hold that lock for the full object
lookup and decompression, so the reads run one at a time.

`JJ_LAYER_CHECKOUT_PROFILE=1` prints, per writer thread, the wall time
and the thread CPU time of the blob reads and of the file writes. Read
wall time minus read CPU time is the wait (lock or I/O).
`scripts/jj-scale.nu` prints these lines. jj's reader, load average
40-80:

| | 100k, 8 threads (8 runs) | 1M, 8 threads (2 runs) |
|---|---|---|
| Read wait, sum of threads | 9-27 s | 212-302 s |
| Read CPU, sum of threads | 0.10-0.14 s (3 µs per blob) | 1.7 s (4 µs per blob) |
| Write wall, sum of threads | 15-30 s | 312-381 s |
| Read wait, share of thread time | 36-47% | 35-49% |

So the mutex is real: each thread waits on it for 35-49% of its time,
but holds it for only a few microseconds per blob.

Test: each writer thread read its blobs with its own thread-local gix
handle (`GitBackend::git_repo()`, the same lookup as `read_file`),
without the mutex. Same disk tree for each thread count (100k:
`57a5fc3`, 1M with a view of 420,091 files: `f9e4a97`), and a clean
`status`. Note: the 1M runs of this profile used `--files 1000000`
without `--layers 200`, so the repo has 50 layers (1,000,751 files) and
the biggest view is `group3/l38`. The 1M tables of `docs/jj.md` §7 use
200 layers (view 385,312 files, tree `cd1651f`); see the inputs table
in §7.1. Sum of read time: 0.2-0.9 s at 100k, 7-13 s at 1M. But the
write wall time grew by about the same amount (1M, 8 threads: 312-381 s
to 440-554 s), with the same write CPU (55-65 s). Wall s of the first
check-out, median of the runs (100k: 5 to 8 runs, 1M: 1 to 2 runs):

| Threads | 100k jj reader | 100k thread-local | 1M jj reader | 1M thread-local |
|---|---|---|---|---|
| 4 | 5.98 | 7.08 | 63.6 | 114.3 |
| 8 | 4.74 | 3.95 | 84.1-87.2 | 74.2-81.5 |
| 12 | 4.19 | 3.57 | 55.3 | 95.2 |

Result: the hypothesis is rejected. The reads do run one at a time, but
they are not the bottleneck. A thread that does not wait on the lock
waits in the file system instead: APFS creates files at a fixed rate
for all threads together. The gain at 8 threads is 1.0-1.2x, below the
1.3x bar, so the thread-local reader is not kept. Only the profile
stays. The run-to-run spread under this load (100k, 8 threads: 3.4-8.7 s
with jj's reader) is larger than the difference.

#### Not built: a parallel switch

A switch (`jj new`/`edit` to a far commit) changes, adds and removes
files in a directory that has user files. The same writer would have to
redo most of `TreeState::update`: remove old files and empty parents,
keep an untracked file in the way (a skipped file with a placeholder
state), take the exec bit from the old file state, and merge the changed
states into the existing map (`FileStatesMap::merge_in` is private). The
adoption would patch only the changed entries of the proto. That is a
copy of jj's update logic with its safety checks, not a small change.
With watchman, a 20,000-file switch at 1M costs 5-13 s wall (`docs/jj.md`
§7.7). So the switch stays with jj; the upstream proposal of §3.3
(a parallel `update`) is the right fix for it.

Limits: the file system limits the write rate (see "Profile" above).
A command that fails after the parallel write and before
`finish` leaves the files without a saved tree state, as jj's own
check-out does; the next snapshot sees them as new files.

## 4. Open questions for the owner

1. Target scale (PLAN.md §5, question 4): files, view size, workspaces
   per developer and per agent. Stage 3 depends on it. Decided
   2026-12-28: about 1M files, views of about 400k files, a few agents.
   This does not trigger stage 3.
2. May a developer machine run a daemon (watchman now, a VFS later)?
3. Platforms: is Windows in scope? Is Linux-only VFS acceptable at first
   (as CitC is)?
4. Do we contribute to jj-vfs and jj-server, or keep our own layer code
   as a client of them? Talk to the jj maintainers before stage 3.
5. Are secret layers needed? If yes, the mirror per audience serves
   them to Git clients (`docs/secret-layers.md` §8). A server store
   (2.e) needs read ACLs only before restricted users use it.
6. Watch root (§3.1 result): should `layer-add` write a
   `.watchmanconfig` next to the workspace, or document where layer
   workspaces may live? Default since 2026-12-28: with fsmonitor on,
   `layer-add` writes `.watchmanconfig` at the workspace root when a
   directory above has a watchman root file, and the layer working copy
   ignores the file (§3.1, "Fix"). Layer workspaces may live anywhere.
   Open: should a non-layer jj workspace (for example the main clone)
   get the same default?
