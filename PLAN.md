# Layered monorepo: plan

Date: 2026-12-04, status updated 2026-12-27. Sources: `research/jj/`,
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
good enough. The status blocks give the state on 2026-12-27. The Git
history keeps the dated log of each step.

Scale numbers: synthetic repo with 1M files, 200 layers and a view of
385k files, on a loaded machine (times are upper bounds).

### Phase 0: Model and spec — DONE

Status (2026-12-27): `spec/layers.md` defines `LAYER.toml`, model A
(§3), model B (§4), remap (§4.6), errors (§5) and the proposed server
rules (§8). `fixtures/` builds a small monorepo with 5 layers (one is the
secret layer `vault/`). `fixtures/gen-large.nu` builds the large repos.

### Phase 1: Plain Git prototype — DONE

Goal: `layer checkout <name>` with a partial clone, sparse patterns for
the include closure, and hooks that refuse edits to read-only layers.
Phase 1 gives no per-layer history and no remap.

Status (2026-12-27):

- The `layer` CLI has `check`, `view`, `checkout`, `override`,
  `whiteout`, `rebase`, `setup`, `acl`, `josh-filter`, the pre-commit
  hook, `hook pre-receive` and `hook ci` (the server rules on a pull
  request, example `docs/examples/layer-check.yml`).
- At 1M files: `check` 0.54 s, `view` 0.78 s, `checkout` 7.6 s (bound
  by Git), `git commit` with the hook 1.0 s (`docs/scale.md`).
- Open: `checkout` uses non-cone patterns (spec §7.3). The hook loads
  the full file list. No test has deep history or large blobs.

### Phase 2: Per-layer repos with Josh — DONE for model A

Goal: a layer is a normal small Git repo for plain Git clients.

Status (2026-12-27):

- `layer josh-filter <layer> [--remap] [--overlay]` generates the
  filter. Model A works: per-layer clone and history, exact push-back,
  atomic cross-layer commits. The filter keeps the `.layer/` of every
  closure layer, so a Josh clone has the same files as a Phase 1
  checkout (`docs/clients.md` §3).
- A remapped Josh clone is a full layer client: `layer setup --remap`,
  the pre-commit hook, `view`, `override`, `whiteout` and `rebase` map
  clone paths to repo paths (`docs/josh.md` §8.3).
- josh-proxy 26.8.28 serves only the closure objects: a 28% layer
  clones in 27 s and 27 MiB, a full clone in 83 s and 94 MiB
  (`docs/josh.md` §7.3).
- `layer hook pre-receive` refuses new `layer check` errors, and E10
  changes by non-owners. E9 stays a client rule (`docs/josh.md` §8).
- Model B through Josh fails for new, deleted and whited-out files, and
  one case loses an edit (`docs/josh.md` §4). Use jj for model B.
- `mise run cross-client` checks Phase 1, Josh and jj on the fixture.
  All 24 read cases and 130 edit cases match (`docs/clients.md`).
- josh-proxy 26.8.28 failed every push after about 16 pushes per
  process. 26.12.4 fixes it (`docs/josh.md` §9.5, §5 question 9 below).
- Secret layers (`docs/secret-layers.md`): the gate in front of
  josh-proxy is a conditional go (§7.4). The mirror per audience is a
  go on the fixture (§8). At 1M files, its refresh takes 3-7 s after a
  push to a leaf layer, and 43-45 s after a push to a layer that all
  200 layers include.
- Open: no measurement of the Josh filter cost on a real repo. A new
  mapping needs a server-side commit. One mirror lock per upstream
  limits push throughput.

### Phase 3: jj-native layers — DONE

Status (2026-12-27): `jj-layer` (jj 0.48.0 with a `layer` working copy)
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
| Per-layer history: `jj layer-log [-- <path>...]` | Done | §5 item 8 |
| `jj layer-rebase [--accept]` | Done | §5 item 9 |
| Watchman, clone of a clean workspace, parallel first check-out | Done | §7.7-7.9 |

Numbers at 1M files (`docs/jj.md` §7, `docs/scale.md`):

- A command without a tree change costs 0.1-0.4 s CPU with watchman,
  4-5 s without it. A snapshot with edits stays below 200 MB.
- The first check-out takes 101 s wall with 8 threads (jj: 591 s).
  `jj layer-add --from` clones a clean workspace in 11.8 s on macOS.
- Open: a switch to a far commit uses jj's one-thread update. The
  upstream requests are drafts (§5 question 8).

### Phase 4: Server and virtual file system — IN PROGRESS

Goal: a checkout costs O(edits), not O(view), at large scale. Do this
only when the Phase 1-3 checkouts are too slow.

Status (2026-12-27), from `docs/phase4.md` §3 and `docs/jj-vfs-eval.md`:

| Step | Decision | Where |
|---|---|---|
| Watchman in the layer working copy | Go, built | `docs/phase4.md` §3.1 |
| Clone of a clean workspace (`jj layer-add --from`) | Go, built (macOS) | `docs/phase4.md` §3.2 |
| Parallel first check-out (8 threads) | Go, built | `docs/phase4.md` §3.4 |
| jj-vfs as the file system | Wait: Linux only, writes need a jj fork. Review each quarter, first 2027-03 | `docs/jj-vfs-eval.md` §4 |
| jj-server as the store | Go as an optional store. No-go as the main store | `docs/jj-vfs-eval.md` §6.7 |
| jj-server state in S3 | Done: blobs in S3, SQLite metadata replicated by Litestream; restore on a new disk passes | `docs/s3.md` §5-6 |
| jj-server in kind | Done (test cluster): image from pinned sources, StatefulSet with a Litestream restore and sidecar; survives pod loss and volume loss, replication goes on | `docs/s3.md` §7 |
| Our own VFS (NFS front-end) | Not started. Only if the target scale needs it and jj-vfs does not reach macOS | `docs/phase4.md` §2.c |

- On jj-server, a layer workspace downloads only closure objects, with
  the same tree IDs as on the Git backend. The code is the crate
  `crates/jj-layer-server`, outside the root workspace, with its own
  `Cargo.lock`. The default build does not fetch jj-server.
- Left: the first check-out (file writes, bound by the APFS create
  rate) and the full view build after a `sealed` or `include` change.

## 5. Open questions

1. ~~Model A or model B?~~ Answered: both, A first (§2). The override
   record is in `<layer>/.layer/contrib.toml`, the copy in
   `<layer>/.layer/tree/` (spec §4.1).
2. Remap: partly answered. Remap works as an opt-in per client in Josh
   and jj (spec §4.6). Real paths stay the default. Open: is remap the
   better default? A Phase 1 plain Git checkout cannot remap.
3. Secret layers: partly answered. The design and prototype are done
   (`docs/secret-layers.md`). The owner must still decide:
   - Must the names and the existence of a secret layer stay hidden, or
     only the content (§9 question 1 there)?
   - A public push that breaks a hidden layer: refuse it with a redacted
     message, or accept it and notify the owners (§9 question 2 there)?
   - Can the monorepo host be closed to restricted users, with all
     their access through the gate or the mirror (§9 question 4 there)?
   - Gate or mirror per audience (§8.5 there)? Is the leak of
     cross-layer commit messages acceptable (§9 question 3 there)?
4. Target scale: open. Files, view size, commits per day, developers,
   workspaces per developer and per agent. The answer decides if
   Phase 4 needs a VFS (`docs/phase4.md` §4).
5. Git compatibility: partly answered. Phases 1-2 work with plain `git`
   and any host. `layer hook ci` covers hosts without a pre-receive hook
   (GitHub). jj stays an optional client. Open: must plain Git stay the
   main path?
6. Developer machines: open. May a machine run a daemon (watchman now,
   a VFS later)? Is Windows in scope? Where may layer workspaces live
   (the watchman root)? See `docs/phase4.md` §4.
7. `jj layer-log -- .` in a remapped workspace: open. The root maps to
   the own directory of the layer only, so the log leaves out the
   included layers. It fails if an included layer is nested in the own
   directory. `jj layer-rebase .` takes the root as the whole view.
   Decide one rule for the root.
8. Upstream posts: open. Nothing is posted yet. The owner must approve
   the jj requests (`docs/jj-upstream.md`) and the jj-vfs and jj-server
   questions (`docs/jj-vfs-eval.md` §5). The josh-proxy pack-slot report
   (`docs/josh-upstream.md`) is obsolete: 26.12.4 fixes the bug.
9. josh-proxy pack-slot bug: fixed in 26.12.4 (`docs/josh.md` §9.5).
   26.8.28 failed after a few dozen pushes per process (§9.4). Run a
   long-lived josh-proxy with `--gc` and background housekeeping (no
   `--no-background`): it then repacks the overlay at 500 packs. Without
   them, a process has 4096 pack slots (about 2000 pushes). The mirror
   per audience does not use josh-proxy.

## 6. Where to read more

| Topic | File |
|---|---|
| Layer spec: file format, models A and B, remap, errors, server rules | `spec/layers.md` |
| Phase 1 scale test, jj-layer scale summary | `docs/scale.md` |
| Phase 2: Josh filters, josh-proxy, server hooks, pack-slot limit | `docs/josh.md` |
| Cross-client check: Phase 1, Josh and jj | `docs/clients.md` |
| Phase 3: jj layer working copy, limits (§5), scale (§7) | `docs/jj.md` |
| Secret layers: threat model, gate, mirror per audience | `docs/secret-layers.md` |
| Phase 4: checkout cost at scale, watchman, clone, parallel writes | `docs/phase4.md` |
| jj-vfs and jj-server evaluation, jj-server spike | `docs/jj-vfs-eval.md` |
| Drafts: jj requests, josh-proxy bug report | `docs/jj-upstream.md`, `docs/josh-upstream.md` |
| jj backends, working copy, sparse v2, op log, Google's use | `research/jj/README.md` |
| HN / lobste.rs / GitHub threads about jj | `research/jj/discussions.md` |
| Piper, CitC, OWNERS, Fig, TAP, Copybara, Perforce views | `research/google/README.md` |
| Papers (Jaspan 2018, Henderson 2017, Spanner...) | links in `research/google/sources.md` |
| Sapling, EdenFS, Scalar, Josh, splitters, Pijul, Perforce streams | `research/ecosystem/README.md` |
| Comparison table and top-3 prior art | `research/ecosystem/README.md` §6-7 |
| Saved source pages and papers | not in the repo (copyright); URLs in `research/*/sources.md` |
