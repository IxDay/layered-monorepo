# Jujutsu (jj): design notes for a layered monorepo

Collected 2026-12-04. Scope: Jujutsu only (Piper/CitC papers, Sapling, VFS for Git and
Josh are covered by other notes). Every claim has a source URL. "UNVERIFIED" marks
what I could not confirm from a primary source. Saved copies of most sources (`raw/`) are
kept outside the repo, for copyright. See `sources.md` for the full list and `discussions.md` for the community
threads.

Goal of the reader: a monorepo made of layers (subtrees) that a user can check out
separately.

## TL;DR: what to reuse

| jj idea | What it gives a layered monorepo | Status in jj |
|---|---|---|
| Storage traits (`Backend`, `OpStore`, `OpHeadsStore`, `Index`, `WorkingCopy`) | Keep one logical history; swap where objects live (local, cloud DB) and how the checkout is built (disk, VFS, remapped layer) | Shipped; Google runs custom impls of all of them |
| Sparse patterns per workspace | Check out only some layers | Shipped, prefix-only |
| Sparse v2: patterns versioned in the op log + path remapping | Check out layer `libs/foo` at the root of a workspace and write back to `libs/foo` | Design doc only; remapping marked "lacking" |
| Working copy as a commit + snapshot | No staging area; each workspace is a commit you can rebase | Shipped |
| Operation log (view = all heads + refs + per-workspace commit) | Lock-free concurrency, undo, "repo state at time T" | Shipped |
| Change ID vs commit ID | Stable identity of a change across rewrites, also across layers | Shipped; stored in a Git commit header |
| First-class conflicts | Rebase a layer stack onto a new base without stopping | Shipped |
| Commit cloud + local daemon + VFS (Google) | Server-side storage, lazy fetch, cheap checkout | Google internal; OSS server/daemon/VFS only on the roadmap |

## 1. Storage abstraction (pluggable backends)

- Design principle: "it should be easy to change where data is stored". Commits/trees/
  files go to the commit backend, operations and views to the operation backend, op-log
  heads to the "op heads" backend, the commit index to the index backend, the working
  copy to the working-copy backend. Interfaces use plain Rust types, not a file format.
  The backend type is recorded in `.jj/repo/store/type` (and `index/type`,
  `op_store/type`, `op_heads/type`).
  https://github.com/jj-vcs/jj/blob/main/docs/technical/architecture.md
- Core tenets: "Pluggable storage: Must be easy to integrate with different commit
  storage, virtual file systems and more" and "All operations must be able to scale to
  Google-scale repos ... Laziness is important, must avoid accessing data
  unnecessarily." https://github.com/jj-vcs/jj/blob/main/docs/core_tenets.md
- `Backend` trait (current `main`, crate `core`): `read/write_file` (async streams),
  `read/write_symlink`, `read/write_tree(path, id)`, `read/write_commit`,
  `read/write_copy`, `get_related_copies`, `get_copy_records(paths, root, head)`
  (streaming), `gc(heads, keep_newer)`, plus `commit_id_length`, `change_id_length`,
  `root_commit_id`, `empty_tree_id`, and `concurrency()` ("A local backend like the Git
  backend ... may want to set this to 1. A cloud-backed backend may want to set it to
  100 or so"). Note: trees are read **by path + id**, so a backend can know which
  subtree (layer) is being read. `write_commit` may return a different commit than
  passed (for example an authenticated committer).
  https://github.com/jj-vcs/jj/blob/main/core/src/backend.rs
- `OpStore` (read/write view and operation, prefix resolve, gc) and `OpHeadsStore`
  (`update_op_heads`, `get_op_heads`, `lock`).
  https://github.com/jj-vcs/jj/blob/main/core/src/op_store.rs ,
  https://github.com/jj-vcs/jj/blob/main/core/src/op_heads_store.rs
- `Index` trait owns revset evaluation (`evaluate_revset`), so a custom index can run
  queries server-side. https://github.com/jj-vcs/jj/blob/main/core/src/index.rs ,
  https://github.com/jj-vcs/jj/blob/main/docs/technical/architecture.md
- In-tree backends: `GitBackend` (via gitoxide; keeps `refs/jj/keep/*` to stop Git GC;
  extra jj data such as change ID and predecessors in a `StackedTable` under
  `.jj/repo/store/extra/`) and `SimpleBackend` (proof of concept).
  https://github.com/jj-vcs/jj/blob/main/docs/technical/architecture.md
- The repo is now split into crates `core`, `git-backend`, `local-working-copy`,
  `working-copy`, `simple-stores`, `default-index` (seen in the tree listing of `main`
  on 2026-12-04). https://github.com/jj-vcs/jj
- Extension examples exist for a custom backend, custom working copy, custom commands
  and templaters: https://github.com/jj-vcs/jj/tree/main/cli/examples
- Limits of the abstraction: jj abstracts storage, **not** sync protocols. `jj git push`
  is Git-specific; a non-Git backend needs its own command (Google: `jj piper ...`).
  (thoughtpolice, maintainer) https://github.com/jj-vcs/jj/discussions/8863
- Tools linked against `jj-lib` only know the backends they were compiled with ("a
  regular gg build will not work on Google repos"); an RPC API is planned.
  https://github.com/jj-vcs/jj/blob/main/docs/roadmap.md ,
  https://github.com/jj-vcs/jj/blob/main/docs/FAQ.md

**Reuse:** define the layer boundary in the storage and working-copy traits, not in the
CLI. Pass the path to tree reads so a backend can serve, cache, or authorize per layer.

## 2. Working copy model and sparse / partial checkout

- Working copy as a commit: most commands snapshot the working copy into the
  working-copy commit; new files are tracked automatically (`snapshot.auto-track`).
  Steps: snapshot (an operation) -> new commits in memory (an operation) -> update the
  working copy. If step 3 does not happen the working copy is "stale"
  (`jj workspace update-stale`). https://github.com/jj-vcs/jj/blob/main/docs/working-copy.md
- Multiple workspaces share one repo; the repo view stores the working-copy commit of
  each workspace, and does not know where the files are on disk.
  https://github.com/jj-vcs/jj/blob/main/docs/working-copy.md ,
  https://github.com/jj-vcs/jj/blob/main/docs/technical/architecture.md
- "All working copies are sparse; they simply track the full repo in most cases."
  `TreeState` keeps mtime/size per file, `snapshot()` and `checkout()`.
  https://github.com/jj-vcs/jj/blob/main/docs/technical/architecture.md
- `WorkingCopy` / `LockedWorkingCopy` traits: `tree()`, `sparse_patterns()` (list of
  `RepoPathBuf` prefixes; empty = nothing, root = all), `snapshot`, `check_out`,
  `reset`, `recover`, `set_sparse_patterns`, `finish`. A `WorkingCopyFactory` picks the
  implementation by name. (The architecture doc still says "The working copy doesn't
  have its own trait defined yet" - that text is outdated.)
  https://github.com/jj-vcs/jj/blob/main/working-copy/src/working_copy.rs
- Git sparse checkout is not used; jj has its own `jj sparse`. Git partial clones: "No"
  in the docs; `--filter=blob:none` colocated repos fail on missing blobs (open FR).
  https://github.com/jj-vcs/jj/blob/main/docs/git-compatibility.md ,
  https://github.com/jj-vcs/jj/issues/8920 , https://github.com/jj-vcs/jj/issues/6690
- Sparse Patterns v2 design (Daniel Ploch, Google): store patterns in the **op store**,
  referenced from the View per workspace (`WorkingCopyInfo { commit_id,
  wc_patterns_id }`), so pattern changes are versioned and undoable; ordered
  include/exclude rules of type dir/files/exact with canonical form; and **working copy
  mappings** (`src_path -> dst_path`, like Perforce client views), "intentionally
  lacking, more research is needed". Josh is cited as related work.
  https://github.com/jj-vcs/jj/blob/main/docs/design/sparse-v2.md
- Status: the current `WorkingCopy` trait still exposes only a prefix list
  (`&[RepoPathBuf]`), so v2 does not appear implemented on `main` (inference from the
  trait, UNVERIFIED beyond that). Open FRs: bidirectional mappings for "subprojects",
  inspired by Josh workspaces (https://github.com/jj-vcs/jj/issues/2288), filesets for
  sparse (https://github.com/jj-vcs/jj/issues/7815), sparse in `jj workspace add`
  (https://github.com/jj-vcs/jj/issues/10122), sparse `jj git clone`
  (https://github.com/jj-vcs/jj/issues/9350).
- Google needs path remapping too: "Support development branches (path-remapping in
  working copy)" is on the Piper GA plan.
  https://drive.google.com/file/d/1dVzug1lHoOxdbFu8gcCJCu-G_uVMUATI (JJ Con 2025 slides)

**Reuse:** sparse v2 is almost exactly "check out a layer": a versioned, per-workspace
projection (include/exclude + remap) stored in the op log. Its open question (which
commands use working-copy paths vs repo paths) is the core design problem for a
layered checkout.

## 3. Virtual file system and Google-scale integration

- Google internals (JJ Con 2025, "Jujutsu at Google: Architecture and future plans",
  Martin von Zweigbergk): custom backends "for everything (commits, operations, working
  copy, etc.)", "using existing extension points - currently no patches", built with
  Blaze; ~900 users in open beta; Linux GA planned early 2026; then move Fig (Mercurial)
  users. https://www.youtube.com/watch?v=v9Ob5yPpC0A , slides:
  https://drive.google.com/file/d/1dVzug1lHoOxdbFu8gcCJCu-G_uVMUATI
- Commit cloud: all users' commits in a central DB, uploaded in the background; "A repo
  is basically a repo ID and a set of current op heads"; all ancestors (hundreds of
  millions of commits) are implicitly visible. (same slides)
- CitC VFS integration: workspace = baseline (a submitted Piper CL) + overlay (modified
  files). Custom `WorkingCopy`: `snapshot()` asks the VFS for baseline CL and overlay
  files; `check_out()` tells the VFS to move the baseline. (same slides)
- Local daemon: CLI proxies all requests; writes are hashed and answered immediately,
  cached, batched, logged to disk; reads are cached and related objects prefetched.
  (same slides; also https://github.com/jj-vcs/jj/blob/main/docs/roadmap.md)
- Index/revset engine tuned for "very long and linear mainline" + small mutable
  subgraphs; mainline keyed by dense generation numbers; `files()`/`mine()` evaluated
  server-side with DB indexes. Custom revsets like `green(<project>)` (last commit that
  passed a project's CI). (same slides)
- Cog: Google's Git hosting moved to `jj-lib` on the server from Oct 2024, "almost the
  same database schema as Piper backend". (same slides)
- Roadmap (OSS): an open cloud server + daemon like Google's; a VFS so checkout is "tell
  the VFS to use the other commit as base" and snapshot is cheap; content-defined
  chunking for large files. https://github.com/jj-vcs/jj/blob/main/docs/roadmap.md
- `jj run` design: Google's internal `hg run` uses CitC to apply a command lazily; no
  OSS jj backend has a VFS, so OSS `jj run` uses local working copies.
  https://github.com/jj-vcs/jj/blob/main/docs/design/run.md
- Copy tracking design: detection like Git does not scale ("10 million new commits on
  the main branch"); backends (like Google's) should answer copy-graph queries from
  database indexes. https://github.com/jj-vcs/jj/blob/main/docs/design/copy-tracking.md
- Open-source scale reports: `jj status` 1.7 s vs `git status` 0.07 s on nixpkgs (2022,
  https://github.com/jj-vcs/jj/discussions/83); slow ops on huge repos come mostly from
  Git ref import/export in colocated repos and full scans; Watchman
  (`core.fsmonitor`) helps (https://github.com/jj-vcs/jj/issues/1841).

**Reuse:** Google's split is the reference design: (1) server DB holds commits + op heads
per repo, (2) a local daemon hides latency and hashes writes optimistically, (3) the
working copy is a VFS "baseline + overlay", (4) the index answers path/CI queries. None
of the server/daemon/VFS code is open source (UNVERIFIED whether any part will be; the
slides say "we may consider an OSS version later" for CitC).

## 4. Operation log

- Each operation stores a "view": visible heads, bookmarks, tags, Git refs, and the
  working-copy commit of each workspace; operations point to parent operations. Enables
  `jj undo`, `jj op revert`, `jj op restore`, `--at-op`.
  https://github.com/jj-vcs/jj/blob/main/docs/operation-log.md
- Lock-free concurrency: operations and views are content-addressed; current heads are
  empty files named by op ID in a directory; add new, then remove old. Multiple heads
  are merged by 3-way merge of views; bookmark conflicts are recorded ("moved from A to
  B or C"). Works over rsync/NFS/Dropbox, with known Git-backend bugs.
  https://github.com/jj-vcs/jj/blob/main/docs/technical/concurrency.md

**Reuse:** a repo-level op log is the natural place to store "which layers this
workspace has checked out" (the sparse v2 plan does exactly that) and gives atomic,
undoable multi-layer updates.

## 5. Change IDs vs commit IDs

- Change ID: stable across rewrites; commit ID changes. Shown in "reverse hex" (`z-k`)
  so it cannot be confused with a commit hash. With the Git backend: 16 random bytes,
  or derived from the Git commit ID for imported commits. Divergent changes use offsets
  `xyz/0`, `xyz/1`. https://github.com/jj-vcs/jj/blob/main/docs/glossary.md
- In Git, the change ID is a non-standard `change-id` commit header (default since
  0.30.0), kept by `git commit --amend` but not by rebase; conflicts are a `jj:trees`
  header plus `.jjconflict-*` dirs.
  https://github.com/jj-vcs/jj/blob/main/docs/git-compatibility.md
- Gerrit, GitButler and jj coordinated on a shared change-id header on the Git list
  (2025-04). Thread title only: https://lobste.rs/s/aupah1 ; the lore.kernel.org thread
  blocked my fetch - content UNVERIFIED.
- An RFC proposes that one logical change has a "facet" per source context (repo) with
  the same change ID, for composed histories / jj submodules; it was closed and moved to
  Discord/design-doc. https://github.com/jj-vcs/jj/issues/10179

**Reuse:** a cross-layer change ID lets one logical change span several layers while
each layer keeps its own commits - see #10179 for the divergence rule it would need.

## 6. First-class conflicts

- A conflicted commit stores an odd list of trees `A+(C-B)+(E-D)`; resolution is lazy
  and per subtree ("if only one side modified `lib/`, then we don't need to look for
  conflicts in that sub-tree"); conflict expressions simplify on further rebases.
  https://github.com/jj-vcs/jj/blob/main/docs/technical/conflicts.md
- Effect: rebasing descendants always succeeds; resolve later.
  https://github.com/jj-vcs/jj/blob/main/docs/sapling-comparison.md

**Reuse:** per-subtree lazy merge fits layers: a conflict in one layer never blocks
checkout of another.

## 7. Submodules / composition (closest to "layers")

- Submodules: not shown in the working copy, not lost; support is on the roadmap with
  "big open questions around UX". https://github.com/jj-vcs/jj/blob/main/docs/git-compatibility.md ,
  https://github.com/jj-vcs/jj/issues/494 ; design docs:
  https://github.com/jj-vcs/jj/blob/main/docs/design/git-submodules.md ,
  https://github.com/jj-vcs/jj/blob/main/docs/design/git-submodule-storage.md
- Submodule storage proposal: each submodule is a **full jj repo with its own op log**;
  all interaction goes through the superproject; `jj op restore` in the superproject
  creates new submodule operations instead of a recursive restore. Roadmap phases:
  read-only -> snapshot -> merge/rebase; most design sections are still "TODO".
  (same two docs)

**Reuse / warning:** this is the "multi-repo" answer (separate histories, separate op
logs, no atomic cross-repo restore). The sparse-v2 path (one history, many projections)
is the "monorepo" answer. Pick one explicitly.
- FR: one logical repo with policy-enforced, cryptographic projections per principal
  ("not merely a working-copy filter"), 2026-11-29, no maintainer answer yet.
  https://github.com/jj-vcs/jj/issues/10814

## 8. People and governance context

- Martin von Zweigbergk started jj in late 2019; worked on Fig (Mercurial on Piper) at
  Google; joined ERSC (East River Source Control) as CTO, announced 2026-09-01: "the
  remote server is still Git, which has a ceiling ... the storage layer has to change".
  https://ersc.io/blog/martin-joins-ersc
- He moved back to Google on 2026-11-30 ("Today is my first day back at Google").
  https://github.com/jj-vcs/jj/pull/10818
- Google lists many paid contributors. https://github.com/jj-vcs/jj/blob/main/docs/paid_contributors.md
- Git Merge 2022 talk (design + "our plans for the project at Google"):
  https://www.youtube.com/watch?v=bx_LGilOuE4 (description only; transcript not read -
  talk content UNVERIFIED).

## Gaps

- No transcripts of the JJ Con 2025 or Git Merge 2022 talks; JJ Con notes come from the
  slides PDF only.
- Reddit (blocked) and lobste.rs comment threads (bot check / 429) were not readable;
  only lobste.rs titles, scores and comment counts.
- Sparse v2 implementation status inferred from the trait, not confirmed by a
  maintainer.
- Google's internal backend code is closed; all detail comes from the slides and docs.
