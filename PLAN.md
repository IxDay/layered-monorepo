# Layered monorepo: plan

Date: 2026-12-04. Sources: `research/jj/`, `research/google/`,
`research/ecosystem/`. Each claim below is backed by a link in those notes.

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
  (`layer override <path>`), so no fork happens by accident.
- **Each override records its base.** An override is `(lower path, base
  commit, content)`. The diff from base to content is the patch, so the
  copy model and the patch model are the same data.
- **Stale override = 3-way merge.** When the lower file changes, rebase the
  override: merge(base, new lower, override). Text merges as usual. Binary
  files give a conflict. Store conflicts as first-class objects (jj model),
  so a stale override never blocks a checkout.
- **Deletes are whiteouts** with the same base record (OCI `.wh.` idea).
  A whiteout is made only on purpose (`layer whiteout <path>`, `jj layer-whiteout <path>`); a
  delete of a read-only file in a layer view is refused (E9, 2026-12-09).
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
good enough.

### Phase 0: Model and spec (1-2 days) — DONE 2026-12-09

- Write `spec/layers.md`: layer file format, include rules, conflict rule
  (last wins or first wins), read-only vs writable includes.
- Draft format (to iterate on):

  ```toml
  # layers/platform/LAYER.toml
  name     = "platform"
  paths    = ["platform/"]
  include  = ["core"]          # other layers, recursive, no cycles
  readonly = ["core"]          # mounted, edits refused at commit
  owners   = ["@platform-team"]
  ```
- Build a small test monorepo (`fixtures/`) with 3-4 layers and some
  history, to use in every phase.

### Phase 1: Plain Git prototype (about 1 week). Cheapest path. — IN PROGRESS

Status 2026-12-09: the Rust `layer` CLI has `check`, `view`, `checkout`,
`override`, `rebase` and the pre-commit hook, with tests. Scale test on a
synthetic repo (1M files, 200 layers): `check` 0.54 s, `view` 0.78 s,
`checkout` 7.6 s (bound by Git). See `docs/scale.md`.

A small CLI (`layer checkout <name>`) that:

1. Resolves the include graph of `LAYER.toml` files.
2. Runs `git clone --filter=blob:none --sparse` and
   `git sparse-checkout set --cone <paths>`, then turns on sparse index.
   (This is the Scalar setup, with the missing `%include` added on top.)
3. Adds a pre-commit / pre-push check that refuses edits to read-only layers
   and to paths outside the checkout.

Gives: separate checkout per layer, one history, works with any Git host.
Does not give: a per-layer history (`git log` still shows the whole repo) or
path remapping (the layer stays at its real path).

### Phase 2: Per-layer repos with Josh (about 1 week) — IN PROGRESS

Status 2026-12-09: `layer josh-filter <layer> [--overlay]` generates the
filter. With the `josh` CLI 26.8.28, model A works: per-layer clone and
history, exact push-back, atomic cross-layer commits. Josh does not enforce
read-only or sealed paths. Model B: the view and edits of existing
contributions work only with targets cut out of the owner and a stored
per-commit filter; new, deleted and whited-out files do not, and one case
loses an edit silently. See `docs/josh.md`.

Status 2026-12-09 (Phase 2b): josh-proxy 26.8.28 works locally with a plain
git client. A layer clone has only the closure objects: on the 1M-file repo,
27 MiB of packs and 27 s for a 28% layer, against 94 MiB and 83 s for a full
clone. A plain `git push` lands in the monorepo. `layer setup` prepares the
clone. `layer hook pre-receive` refuses new `layer check` errors in any pushed
commit, and changes to `LAYER.toml`, `.layer/` and sealed paths by non-owners
(E10, proposed spec §8). E9
(read-only) stays a client rule: the server does not know the view. See
`docs/josh.md` §7-8.

Status 2026-12-26: a remapped Josh clone (`layer josh-filter --remap`,
spec §4.6) is a full client. `layer setup <layer> --remap` checks the
layout of the clone and records the remap. The pre-commit hook maps clone
paths to repo paths before the E9 rules, and reports clone paths. `layer
view`, `override`, `whiteout`, `rebase`, `check` and `josh-filter` use the
same map; only `layer checkout` refuses in a remapped clone. `layer rebase`
stops before any write when `contrib.toml` or an override it merges has an
uncommitted change (all checkouts). See `docs/josh.md` §8.3.

Status 2026-12-26: `layer hook ci --base <rev> --head <rev>` runs the same
rules on each pull request, for hosts without a pre-receive hook (GitHub).
It reads layers and owners from the base only, so a pull request cannot
make its author an owner. The owner names of the author come from the CI
workflow. Example workflow: `docs/examples/layer-check.yml`. See
`docs/josh.md` §8.5 and spec §8 rule 8.

Status 2026-12-26: the model A filter keeps the `.layer/` of every layer
of the closure, read-only ones too (spec §3.1). A Josh clone then has the
same files as a Phase 1 sparse checkout: a `platform/web` clone can edit
the `platform` override, `layer view` in a clone is complete, and
`layer override` copies the visible lower content. The pre-commit hook
refuses edits of a read-only `.layer/` (E9). Josh maps pushes of those
paths back exactly. The filter is shorter; the clone grows by the
contributions of the included layers only. See `docs/clients.md` §3.

Status 2026-12-26: `mise run cross-client` (`docs/clients.md`) checks
Phase 1, Josh (filter, remap, overlay) and jj (view, remap) on the
fixture: the same files per layer, and the same monorepo tree for each
edit kind (edit, new and deleted own file, explicit override and
whiteout, stale-override rebase, and a LAYER.toml change by a non-owner,
which the pre-receive hook refuses with E10). All 24 read and 130 edit
cases match; 38 unsupported combinations show as N/A with the reason.
Open: one josh-proxy 26.8.28 for all cases failed pushes of later
filters ("old filtered oid not found"); the check now starts one proxy
per layer and mode. Reproduce and report upstream
(`docs/clients.md` §5).

Status 2026-12-26 (secret layers): prototype of the gate in front of
josh-proxy and of pre-receive S3. Conditional go. See
`docs/secret-layers.md`, "Prototype results".

Status 2026-12-26 (mirror per audience): `scripts/audience-mirror.nu`
builds one bare mirror per audience (same `layer acl` allowlist) with the
`josh-filter` CLI, and maps a push back with `josh-filter --reverse` in
the mirror's pre-receive hook. A plain Git HTTP server serves the
mirrors; no josh-proxy. On the fixture (`scripts/audience-mirror-e2e.nu`):

| Case | Result |
|---|---|
| G1' whole mirror store has no hidden object | PASS (0 of 8, then 0 of 12 `vault/` objects; 0 monorepo commits) |
| G2' mirror auth per repo | PASS |
| G6' `want <hidden id>` | PASS: the object is not in the store, also with `allowAnySHA1InWant` |
| G3' push-back lands, no rewrite | PASS (2.6-4.3 s) |
| R1 other refs and audiences refresh | PASS |
| G4'a E10 with the mirror user's identity | PASS (alice refused, carol lands) |
| G4'b path outside the filter | PASS: refused, not dropped |
| G4'c S3 (E12) with the audience readers | PASS |
| G5' cross-layer message | Known leak, as G5 |
| L1 30 pushes in a row | PASS: 0 failures (josh-proxy fails after about 16) |
| C1 two concurrent pushes | PASS: serialized by one lock |
| A1 revocation of a layer | PASS: ref and objects leave the mirror |

Go on the fixture. Costs: one store per audience, a serialized push-back
(median 3.3-4.5 s per push on a loaded machine). See
`docs/secret-layers.md` §8.

Status 2026-12-26 (mirror hardening, §8.2, §8.4, §8.7 there):

| Item | Result |
|---|---|
| Lock | Symlink lock with holder PID, start time, host and age; a waiter takes over a dead or timed-out holder. Push-back idempotent, keyed by the pushed commit. e2e K1-K4 PASS: a push-back killed after the upstream push is repaired by the next push. |
| Branches | `main` and `release/*` by default (config), filtered per layer, push-back to the same upstream branch, branch deletion follows the upstream. e2e B1-B4 PASS. |
| Refresh cost | Grows with the layers a push changes, not with history. Skip of unchanged layers: leaf commit at 100k/50 layers 1 `josh-filter` run instead of 50 (filter 2.3-3.0 s to 0.3-0.4 s); at 1M/200 a leaf commit refreshes in 3-7 s, a commit in a layer that all include in 43-45 s. Same mirror refs with and without the skip. |
| Maintenance | `audience-mirror.nu gc`; e2e GC1 PASS (0 loose, 0 unreachable, 0 hidden after gc). |

Open: one lock per upstream (throughput), one `josh-filter` process per
changed layer, `layer acl` cost at 1M (1.4-3.5 s per refresh).

- ~~Run `josh-proxy` in front of the fixture repo.~~ Done (Phase 2b).
- Generate one `workspace.josh` (or filter `:/path`) per layer from the
  `LAYER.toml` files.
- Test: clone a layer as its own repo with its own history, push a change,
  and check that it lands in the monorepo. Test a cross-layer change.
- Measure the filter cost on a repo of real size. Josh publishes no
  benchmarks, so this measurement is the main unknown.

Gives: a layer looks like a normal small Git repo, with history and remapped
paths, for plain Git clients.
Risks: adding a mapping needs a server-side commit. Mapping changes create
synthetic merges. Josh is a small project.

### Phase 3: jj-native layers (2-4 weeks, only if Phases 1-2 fall short)

Status 2026-12-09: spike 1 done. `jj-layer` (jj 0.48.0 with a custom
`layer` working copy) shows the live model B view of a layer and maps each
edit back with `layer::writeback`. All Josh failure cases work (B5-B8, and
B6 no longer loses data); edits of read-only layers are refused. Limits:
refusal shows as an internal error, no conflicted commits, layer not in
the op log. See `docs/jj.md`.

Status 2026-12-26: explicit override and whiteout everywhere (spec §4.5):
`layer whiteout <path>` for plain Git, `jj layer-override <path>` and
`jj layer-whiteout <path>` in a layer workspace. One shared plan
(`src/explicit.rs`) for all four commands. See `docs/jj.md` §5, item 3.

Status 2026-12-26: an explicit override copies what the view shows, not
the file of the owner (spec §4.5). The record names the layer that gave
the content (`from`) and its blob (`base`), so staleness and
`layer rebase` follow the visible chain (spec §4.4). Old records
without `from` keep their meaning.

Status 2026-12-26: conflicted commits work in a layer workspace. A
conflicted file or contribution shows at its view path as a jj conflict
with markers; its resolution goes back to the repo path. A conflicted
`LAYER.toml` or `contrib.toml` in the closure stops the check-out with an
error that names the file; resolve it in a full workspace. Conflicts
outside the closure do not change the view. See `docs/jj.md` §5, item 2.

Status 2026-12-26: `jj layer-restore [<path>...]` writes the view over
refused edits (also a deleted file), so `jj restore` is no longer the
only way out. `jj layer-log` is `jj log` limited to the closure of the
layer, with `files()` over `Repo::closure_fileset`. See `docs/jj.md` §5,
items 1 and 8.

Status 2026-12-26: opt-in path remapping (spec §4.6).
`jj layer-add <dest> <layer> --remap` shows the own directory of the
layer at the root, and each included layer at its layer ID.
`layer josh-filter --remap` gives a Josh clone with the same paths. One
pure map (`src/remap.rs`) serves the view, the write-back, the refusals
and `jj layer-override`/`layer-whiteout`. Collisions and paths with no
repo path are errors. See `docs/jj.md` §5, item 6.

Status 2026-12-26: `jj layer-rebase [<path>...] [--accept]` rebases
stale contributions from a layer workspace, in one transaction. One pure
plan (`src/rebase.rs`) for it and `layer rebase`. A text conflict is a
jj conflict in the commit, shown with markers in the view. A stale
whiteout changes only with `--accept`: the rebase refreshes its record
and the view stays the same (spec §4.4). See `docs/jj.md` §5, item 9.

Status 2026-12-26: `jj layer-diff` and `jj layer-status` show the
changes of commits at view paths. They diff the view trees of the
commits with the stock jj diff renderer (`--summary`, `--stat`, `--git`,
`--color-words`, tools). `jj layer-status` also lists refused edits and
the conflicts of the view. In a remapped workspace, the directory of an
included layer (for example `core`) is now a valid path argument. See
`docs/jj.md` §5, item 6.

Status 2026-12-26: `jj layer-file-show [-r REV] <path>...` prints the
content of view paths in the view of a commit (overrides, whiteouts,
conflicts with markers, remap). `jj layer-log -- <path>...` takes view
paths: each maps to the owner's file and the `.layer/tree/` file of each
closure layer for that path. `jj layer-diff` and `jj layer-status` show
renames: the Git copy records of the commits, mapped to view paths. See
`docs/jj.md` §5, items 6 and 8.

- Write a custom jj `WorkingCopy` (see `cli/examples` in jj) that reads
  `LAYER.toml` and builds the checkout set, with path remapping.
- Store the active layer set in the operation log, as the jj "Sparse
  Patterns v2" design proposes. Switching layers then becomes undoable.
- Talk to jj maintainers early. Sparse v2 path remapping is unfinished
  upstream, and Google needs it too. Upstream work could serve both.

Gives: change IDs across layers, first-class conflicts, undo of layer
switches.

### Phase 4: Server and virtual file system (months, only at large scale)

Status 2026-12-26: design done, nothing built. Two O(view) costs are
left at 1M files (385k-file view): the first check-out (140-230 s, file
writes) and the stat at each snapshot (2-4 s). Plan: watchman first
(build flag and config), then cheap check-out paths (template clone,
parallel writes), and a VFS only if the target scale needs it. The jj
project now has jj-vfs and jj-server; evaluate them before we build our
own. See `docs/phase4.md`.

Status 2026-12-27: jj-vfs and jj-server evaluated. jj-vfs is Linux only
and its writable mode needs jj-daemon (a jj fork); wait for it. jj-server
can be our store now (same jj-lib 0.48); a 1-week spike is next. See
`docs/jj-vfs-eval.md`.
Spike done: go as an optional store (`docs/jj-vfs-eval.md` §6).

- A VFS (FUSE / NFS) that shows a base snapshot plus local edits, like CitC
  and EdenFS. Checkout becomes "move the base pointer".
- A server that keeps commits and op heads, with per-path read ACLs.
- Do this only when Phase 1-3 checkouts become too slow. Neither Meta nor
  Google supports its VFS outside the company.

## 5. Open questions

1. ~~Model A or model B?~~ Both, A first (section 2). Open: where is the
   override record stored (a file next to the copy, or VCS metadata)?
2. Must a layer checkout show the layer at the root (remapping), or is its
   real path fine? Remapping needs Josh (Phase 2) or jj (Phase 3).
   Partly answered (2026-12-26): both work, as an opt-in per client
   (spec §4.6). The layer goes to the root; included layers keep their
   layer ID, the same as a model A Josh filter. Real paths stay the
   default. Open: is remap the better default, and does the Phase 1
   plain Git checkout need it (it cannot remap)?
3. Must some layers be secret? A secret layer needs server-side read ACLs,
   and a Phase-1 sparse checkout does not hide anything.
   Design (2026-12-26): `docs/secret-layers.md`. One history cannot hide
   names from a user who has the real commits. Proposal: a gate with an
   exact-filter allowlist in front of josh-proxy, a pre-receive rule that
   a restricted push keeps hidden content, and no public layer may
   include a secret layer. Known leak: messages of cross-layer commits.
   Prototype (2026-12-26, "Prototype results" there): `readers`, E11,
   `layer acl`, pre-receive S3 (E12) and `examples/josh-gate.rs`. G1-G5
   pass. G6 fails with a path-only gate: josh-proxy serves any object of
   its store to a `want <id>`, also with its `uploadpack.allow*SHA1InWant`
   settings off (blobs and trees). The gate fixes it with
   `--check-wants` (a want must be an advertised tip). Result:
   conditional go. Open: gzip request bodies (refused now), `have` lines
   of hidden commits, and questions in §9 there. Mirror per audience
   (§8 there): no hidden object behind restricted reads, identity set
   on the server; all fixture cases pass.
4. Target scale: number of files, commits per day, developers. This decides
   whether Phase 4 is ever needed.
5. Git compatibility: must GitHub and plain `git` keep working? If yes,
   Phases 1-2 are the main path and jj is an optional client.

## 6. Where to read more

| Topic | File |
|---|---|
| jj backends, working copy, sparse v2, op log, Google's use | `research/jj/README.md` |
| HN / lobste.rs / GitHub threads about jj | `research/jj/discussions.md` |
| Piper, CitC, OWNERS, Fig, TAP, Copybara, Perforce views | `research/google/README.md` |
| Papers (Jaspan 2018, Henderson 2017, Spanner...) | links in `research/google/sources.md` |
| Sapling, EdenFS, Scalar, Josh, splitters, Pijul, Perforce streams | `research/ecosystem/README.md` |
| Comparison table and top-3 prior art | `research/ecosystem/README.md` §6-7 |
| Saved source pages and papers | not in the repo (copyright); URLs in `research/*/sources.md` |
