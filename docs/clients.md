# Cross-client check: Phase 1, Josh and jj, 2026-12-26

Question: the three clients have their own code paths for one model. Do
they show the same files for a layer, and does the same edit give the same
monorepo tree from each client?

Short answer: **yes, on the fixture, for 7 edit kinds.** 24 read cases
(4 layers, 6 client modes) and 131 edit cases match. Each client
shows the content that its model promises, with the same blob IDs. Each
edit kind gives the same monorepo tree from each client that supports it.
The unsupported combinations are N/A, with the reason (§2). The
differences between the clients are intended; they are listed in §4.

Second run, same day: the model A Josh filter now keeps the `.layer/` of
every closure layer (§3). The first run found that a Josh model A clone
had only the `.layer/` of its own layer.

Third run, 2026-12-28: the script now runs the rebase case in a remapped
Josh clone (§4 item 3). It matches. No cell is "not run" now.

## 1. The check

Script: `scripts/cross-client.nu`, task `mise run cross-client`. It uses
the small fixture (`fixtures/build.nu`) only.

```sh
mise install
mise run cross-client                    # writes to .work/cross-client; exit 1 on a DIFF or FAIL
mise run cross-client -- --only platform # one layer (comma-separated list)
```

For each case (layer, client mode, edit kind), the script makes a bare
copy of the fixture with the pre-receive hook (`docs/josh.md` §8.2).
`examples/git-http` serves the copies. A fresh josh-proxy (own cache,
`--no-background`) runs in front of it for each layer and Josh mode (§5).
The pusher owns every layer
(`LAYER_OWNERS`), so the hook refuses only new `layer check` errors, not
E10. The e10 case is the exception: its hook sets an owner that owns no
layer. Then, for each case:

1. **Read** (once per layer and client mode). Clone through the client.
   Compare the files on disk (paths and blob IDs, without `.git/` and
   `.jj/`) with the expected content.
2. **Edit.** Make the edit through the client, commit and push. Compare
   the tree of `main` in the bare copy with a reference: the same change
   made at repo paths in a full clone.

The expected content of the read comes from two sources:

- **Model A** (spec §3.1): computed by the script from Git objects. It
  reads the `include` lists of the `LAYER.toml` blobs and keeps each file
  whose owner is in the closure. It does not use the `layer` binary, so it
  is an independent oracle for `layer checkout` and `layer josh-filter`.
- **Model B** (spec §4.3): `layer view <layer> --out` on the monorepo.

| Client | Mode | Command | Expected content |
|---|---|---|---|
| phase1 | sparse | `git clone --no-checkout`, `layer checkout <L>` | Model A: all files of the closure at repo paths, with the `.layer/` of every closure layer. |
| josh | filter | clone `layer josh-filter <L>`, `layer setup <L>` | Model A, the same files as phase1. |
| josh | remap | clone `layer josh-filter --remap <L>`, `layer setup --remap <L>` | Model A, with the own files of L at the root (spec §4.6). |
| josh | overlay | clone `layer josh-filter --overlay <L>` (no `layer setup`) | Model B: `layer view <L>`. |
| jj | view | `jj-layer git clone`, `jj-layer layer-add <ws> <L>`, `jj new main` | Model B: `layer view <L>`. |
| jj | remap | same, with `layer-add --remap` | Model B, with the own files of L at the root. |

The edit kinds. Paths are repo paths; each client writes the path that it
shows (a remapped client writes the own paths of L at the root):

| Kind | What the client does | Reference (full clone) |
|---|---|---|
| edit | Write an own file, and a contribution that the view shows: phase1 and josh filter/remap write the `.layer/tree/` file, josh overlay and jj write the view path. | Write both files at repo paths. |
| new | Write a new own file `<L>/cross-client-new.txt`. | Same. |
| delete | Delete an own file. | Same. |
| override | `layer override <p>` (phase1, josh filter/remap) or `jj layer-override <p>`, then write new content to the override (`.layer/tree/<p>`, or the view path in jj). | `layer override --layer <L> <p>`, then the same content. |
| whiteout | `layer whiteout <p>` or `jj layer-whiteout <p>`. | `layer whiteout --layer <L> <p>`. |
| rebase | `layer rebase` or `jj layer-rebase` on the stale `platform` override of `core/config.yaml` (a clean 3-way merge). | `layer rebase --layer platform`. |
| e10 | Add a comment line to the `LAYER.toml` of L. The hook's pusher owns no layer. | The push must fail with E10, and `main` must not change. |

The files per layer:

| Layer | Own file (edit) | Contribution (edit): view path, made by | Delete | Override and whiteout |
|---|---|---|---|---|
| `core` | `core/conf.d/10-core.conf` | none | `core/conf.d/10-core.conf` | none (no lower layer) |
| `platform` | `platform/server.txt` | `core/config.yaml`, `platform` | `platform/server.txt` | `core/conf.d/10-core.conf` |
| `platform/web` | `platform/web/app.txt` | `core/config.yaml`, `platform` (writable from `platform/web`) | `platform/web/app.txt` | `core/config.yaml` (lower content: the `platform` override) |
| `product` | `product/main.txt` | `core/branding/logo.txt`, `product` | `product/main.txt` | `core/config.yaml` (lower content: the `platform` override) |

The reference of override, whiteout and rebase uses the `layer` binary
in a full clone, so these kinds check that the clients agree with each
other and with `layer`, not that the record is correct. `tests/cli.rs`
and `crates/jj-layer/tests/e2e.rs` check the records.

## 2. Matrix

One run of `mise run cross-client` (read: files on disk in the client).
M = MATCH. N/A keys: **L** no lower layer (core includes nothing), **S** no
stale contribution in the fixture (only `platform` has one), **O** an
overlay clone cannot create a contribution or run `layer` (B5-B8, B12).
The `platform` josh remap rebase cell runs `layer rebase` in the remapped
clone, at clone paths (§4 item 3). The runs before 2026-12-28 did not run
this case.

| Layer | Client | Mode | Read | edit | new | delete | override | whiteout | rebase | e10 |
|---|---|---|---|---|---|---|---|---|---|---|
| `core` | phase1 | sparse | M (6) | M | M | M | N/A L | N/A L | N/A S | M |
| `core` | josh | filter | M (6) | M | M | M | N/A L | N/A L | N/A S | M |
| `core` | josh | remap | M (6) | M | M | M | N/A L | N/A L | N/A S | M |
| `core` | josh | overlay | M (6) | M | M | M | N/A L | N/A L | N/A S | M |
| `core` | jj | view | M (6) | M | M | M | N/A L | N/A L | N/A S | M |
| `core` | jj | remap | M (6) | M | M | M | N/A L | N/A L | N/A S | M |
| `platform` | phase1 | sparse | M (10) | M | M | M | M | M | M | M |
| `platform` | josh | filter | M (10) | M | M | M | M | M | M | M |
| `platform` | josh | remap | M (10) | M | M | M | M | M | M | M |
| `platform` | josh | overlay | M (8) | M | M | M | N/A O | N/A O | N/A O | M |
| `platform` | jj | view | M (8) | M | M | M | M | M | M | M |
| `platform` | jj | remap | M (8) | M | M | M | M | M | M | M |
| `platform/web` | phase1 | sparse | M (12) | M | M | M | M | M | N/A S | M |
| `platform/web` | josh | filter | M (12) | M | M | M | M | M | N/A S | M |
| `platform/web` | josh | remap | M (12) | M | M | M | M | M | N/A S | M |
| `platform/web` | josh | overlay | M (10) | M | M | M | N/A O | N/A O | N/A S | M |
| `platform/web` | jj | view | M (10) | M | M | M | M | M | N/A S | M |
| `platform/web` | jj | remap | M (10) | M | M | M | M | M | N/A S | M |
| `product` | phase1 | sparse | M (17) | M | M | M | M | M | N/A S | M |
| `product` | josh | filter | M (17) | M | M | M | M | M | N/A S | M |
| `product` | josh | remap | M (17) | M | M | M | M | M | N/A S | M |
| `product` | josh | overlay | M (12) | M | M | M | N/A O | N/A O | N/A S | M |
| `product` | jj | view | M (12) | M | M | M | M | M | N/A S | M |
| `product` | jj | remap | M (12) | M | M | M | M | M | N/A S | M |

Totals: 24 read cases and 131 edit cases MATCH, 37 cells N/A, no DIFF
and no FAIL. The edit column includes the contribution edit in every
layer except `core` (which has none): the `platform/web` Josh filter and
remap clones now edit the `platform` override too (§3). Each e10 case
fails on push with `E10 <layer> <layer>/LAYER.toml layer file needs an
owner`, and `main` does not change. The second run took 26 minutes on a loaded
machine (most of it in jj clones). The third run took about 4 minutes.

## 3. Decision: the model A filter keeps every closure `.layer/`

Finding of the first run (then §3, item 2): a Josh model A clone kept
only the `.layer/` of its own layer. So:

- A `platform/web` clone could not edit the `platform` override of
  `core/config.yaml`, although spec §3.3 allows it (`platform` is
  writable from `platform/web`). `layer setup` refused such paths, because
  Josh drops a push under an excluded path with no error.
- `layer view` in a model A clone missed the contributions of the
  included layers.
- `layer override core/config.yaml` in a `platform/web` or `product`
  clone copied the file of `core`, with `from = "core"`, not the visible
  `platform` override (spec §4.5). The record and the content were wrong.

Decision: the model A filter keeps the `.layer/` of every layer of the
closure, read-only ones included (spec §3.1, `josh_filter` in
`src/model.rs`). A Josh clone then has the same files as a Phase 1 sparse
checkout. The pre-commit hook refuses an edit of a read-only `.layer/`
with the normal E9 rule (`setup_allows_layer_dir_of_writable_included_layer`).
The overlay filter does not change: it hides every `.layer/`.

The filter is simpler: an included part has no `.layer/` exclude.

```
before: :[::core/:exclude[::core/.layer/],::platform/:exclude[::platform/.layer/,::platform/web/],::platform/web/]
after:  :[::core/,::platform/:exclude[::platform/web/],::platform/web/]
```

Cost:

| Repo, layer | Filter (chars) | Files | `.layer/` files | Objects | josh-filter time |
|---|---|---|---|---|---|
| fixture, `platform/web` | 106 → 63 | 10 → 12 | 0 → 2 | - | - |
| fixture, `product` (remap) | 148 → 73 | 15 → 17 | 3 → 5 | - | - |
| 100k files, 50 layers, `group0/l45` | 280 → 100 | 14,033 → 14,076 | 5 → 48 | 14,228 → 14,332 | 40-90 ms → 37-50 ms |

The 100k repo is `mise run gen-large <dir> --files 100000 --layers 50`
(default seed). Times are `josh-filter -n` on the full history, two runs
each; the machine was loaded, so they show only that the new filter is
not slower. The clone grows by the contributions of the included layers
(+0.3% files, +0.7% objects here). The overlay filter already reads all
of them.

Push-back: Josh must map a push of these paths back exactly. Checked
with `josh-filter --reverse --check-roundtrip` (josh-cli 26.8.28) on the
fixture, and through josh-proxy in this check:

- `platform/web` filter: one commit that edits
  `platform/.layer/tree/core/config.yaml` and `platform/web/app.txt`, and
  adds `core/.layer/new.txt` (a directory that did not exist), maps back
  to exactly those 3 repo paths.
- `product` remap filter: one commit that edits
  `platform/.layer/tree/core/config.yaml` and `main.txt`, and adds
  `.layer/tree/core/conf.d/30.conf`, maps back to
  `platform/.layer/tree/core/config.yaml`, `product/main.txt` and
  `product/.layer/tree/core/conf.d/30.conf`.
- josh-proxy: the edit, override and whiteout cases of `platform/web` and
  `product` (§2) push through josh filter and josh remap clones, and give
  the reference tree.

With the old filter, the new `core/.layer/new.txt` was dropped on push
with no error (the P7 class, `docs/josh.md` §7.2). The new filter has no
excluded `.layer/`, so that class of silent loss is gone for `.layer/`
paths. A read-only `.layer/` is refused by the client hook (E9) and, for
a non-owner, by the server (E10).

Follow-on change: `layer override --layer <X>` and `layer whiteout
--layer <X>` now work in a remapped clone for an included layer X: its
`.layer/` is in the clone at its layer ID.

## 4. Intended differences

1. **Phase 1 and Josh model A show model A, not model B.** A sparse
   checkout and a Josh filter/remap clone contain the own files of the
   closure, and the `.layer/` directory of every closure layer. They apply
   no contribution: for `product`, `core/config.yaml` has the content of
   `core` (not of the `platform` override), `core/legacy.txt` is present
   (no whiteout), and `core/branding/logo.txt` is the default. The
   contributions are files under `<S>/.layer/tree/`. So the correct
   comparison for them is model A, not `layer view` (spec §7, item 1). An
   edit of a contribution is an edit of its `.layer/tree/` file.
2. **A Josh overlay clone shows model B, but is not a full client.** It
   takes edits of existing contributions, and new, edited and deleted own
   files, as checked here. It cannot create a contribution (override,
   whiteout: B5-B8 in `docs/josh.md` §4), and `layer setup` does not apply
   (false E9, B12), so `layer` commands do not run in it. The matrix shows
   N/A for those kinds.
3. **`layer rebase` in a remapped Josh clone changes only the own layer
   of the clone.** The paths are clone paths. The third run (§2) checks
   it for `platform`: the push changes `platform/.layer/contrib.toml` and
   `platform/.layer/tree/core/config.yaml`, and the tree matches the
   reference. Until 2026-12-26, `layer rebase` refused a remapped clone.
   To rebase a contribution of an included layer, use a clone
   with repo paths, a Phase 1 checkout or a jj workspace
   (`jj layer-rebase` works with remap).
4. **Remap moves only the own files of L.** Included layers and
   contribution targets keep their repo paths (spec §4.6), so a josh remap
   clone and a jj remap workspace show the same paths for model A and
   model B content.
5. **The server cannot see the client.** E10 is decided by the pre-receive
   hook on the pushed commits only, so the result is the same for every
   client (checked by the e10 column).

## 5. Findings

- No DIFF. No bug found in the `layer` CLI, the Josh filters or the jj
  working copy for these cases. The override and whiteout of
  `core/config.yaml` from `platform/web` and `product` give the same
  record (`from = "platform"`) from every client, which needs the
  filter change of §3 for Josh.
- `jj layer-rebase` and `layer rebase` give the same merged
  `platform/.layer/tree/core/config.yaml` and the same record: the jj
  merge and `git merge-file` agree on this clean case. `layer rebase` in
  a remapped Josh clone gives the same result: Josh maps the `.layer/`
  at the clone root back to `platform/.layer/`.
- E10 is client-independent, as expected: the e10 push is refused for
  all 24 client modes, also from jj (`jj git push` shows the hook
  output).
- **josh-proxy 26.8.28 failed with one proxy for all cases.** In two full
  runs with one josh-proxy for all 130 cases, every push of some later
  (layer, mode) groups failed: `! [remote rejected] HEAD -> main (hook
  declined)`, and the proxy log had `unapply_filter: range walk: old
  filtered oid not found`. The upstream hook never ran. The first group
  to fail was `platform` josh remap in both runs (after the `core` and
  `platform` josh filter cases), with and without background
  housekeeping (`--no-background`). The same groups passed in a
  `--only platform` run, and a minimal sequence of pushes through the
  same filters on fresh repos did not fail. The clone base was the
  correct filtered commit (`josh-filter` gives the same ID). Cause
  (found 2026-12-26, `docs/josh.md` §9): a josh-proxy process can see at
  most 32 pack files in its overlay repo (gix slot limit); each push adds
  one or two. It is a josh-proxy bug, not a usage error. The script starts
  a fresh josh-proxy (empty `--local`) for each layer and Josh mode, so
  each proxy serves at most 7 pushes. Draft upstream report:
  `docs/josh-upstream.md`. A shared production proxy of this version
  fails after a few dozen pushes.

## 6. Limits

- Small fixture only: 4 layers, 2 commits, no root layer.
- One edit of each kind per case. No sequences of edits, no conflicts
  across clients, no rebase with a conflict, no `rebase --accept`.
- Rebase applies to `platform` only (the only stale contribution in the
  fixture). The other layers show N/A.
- No `--overlay --remap` combination.
- The read check compares paths and blob IDs, not file modes.
