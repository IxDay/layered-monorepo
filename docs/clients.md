# Cross-client check: Phase 1, Josh and jj, 2026-12-26

Question: the three clients have their own code paths for one model. Do
they show the same files for a layer, and does the same edit give the same
monorepo tree from each client?

Short answer: **yes, on the fixture.** 24 cases (4 layers, 6 client modes)
match. Each client shows the content that its model promises, with the
same blob IDs. The same edit gives the same monorepo tree from each
client. The differences between the clients are intended; they are listed
in §3.

## 1. The check

Script: `scripts/cross-client.nu`, task `mise run cross-client`. It uses
the small fixture (`fixtures/build.nu`) only.

```sh
mise install
mise run cross-client               # writes to .work/cross-client; exit 1 on a DIFF
```

For each layer and each client mode, the script makes a bare copy of the
fixture with the pre-receive hook (`docs/josh.md` §8.2). `examples/git-http`
serves the copies, and josh-proxy runs in front of it. The pusher owns
every layer (`LAYER_OWNERS`), so the hook refuses only new `layer check`
errors, not E10. Then, for each case:

1. **Read.** Clone through the client. Compare the files on disk (paths
   and blob IDs, without `.git/` and `.jj/`) with the expected content.
2. **Edit.** Write the same content to an own file of the layer, and to a
   contribution that the view shows, where the client can reach it. Commit
   and push. Compare the tree of `main` in the bare copy with a reference:
   the same files written at their repo paths in a full clone.

The expected content comes from two sources:

- **Model A** (spec §3.1): computed by the script from Git objects. It
  reads the `include` lists of the `LAYER.toml` blobs and keeps each file
  whose owner is in the closure. It does not use the `layer` binary, so it
  is an independent oracle for `layer checkout` and `layer josh-filter`.
- **Model B** (spec §4.3): `layer view <layer> --out` on the monorepo.

| Client | Mode | Command | Expected content |
|---|---|---|---|
| phase1 | sparse | `git clone --no-checkout`, `layer checkout <L>` | Model A: all files of the closure at repo paths, with the `.layer/` of every closure layer. |
| josh | filter | clone `layer josh-filter <L>`, `layer setup <L>` | Model A without the `.layer/` of the included layers (only `<L>/.layer/`). |
| josh | remap | clone `layer josh-filter --remap <L>`, `layer setup --remap <L>` | Same as josh filter, with the own files of L at the root (spec §4.6). |
| josh | overlay | clone `layer josh-filter --overlay <L>` (no `layer setup`) | Model B: `layer view <L>`. |
| jj | view | `jj-layer git clone`, `jj-layer layer-add <ws> <L>`, `jj new main` | Model B: `layer view <L>`. |
| jj | remap | same, with `layer-add --remap` | Model B, with the own files of L at the root. |

The edits:

| Layer | Own file | Contribution (view path, repo path) |
|---|---|---|
| `core` | `core/conf.d/10-core.conf` | none |
| `platform` | `platform/server.txt` | `core/config.yaml`, override of `platform`: `platform/.layer/tree/core/config.yaml` |
| `platform/web` | `platform/web/app.txt` | same override of `platform` (writable from `platform/web`) |
| `product` | `product/main.txt` | `core/branding/logo.txt`, slot fill of `product`: `product/.layer/tree/core/branding/logo.txt` |

Each client writes the contribution at its own path for it: phase1 and
josh filter at the repo path, josh remap at `.layer/tree/<p>`, josh
overlay and jj at the view path. A jj workspace commits with
`jj commit` and pushes with `jj git push --bookmark main`.

## 2. Matrix

One run of `mise run cross-client` (files = files on disk in the client):

| Layer | phase1 sparse | josh filter | josh remap | josh overlay | jj view | jj remap |
|---|---|---|---|---|---|---|
| `core` | MATCH (6) | MATCH (6) | MATCH (6) | MATCH (6) | MATCH (6) | MATCH (6) |
| `platform` | MATCH (10) | MATCH (10) | MATCH (10) | MATCH (8) | MATCH (8) | MATCH (8) |
| `platform/web` | MATCH (12) | MATCH (10) | MATCH (10) | MATCH (10) | MATCH (10) | MATCH (10) |
| `product` | MATCH (17) | MATCH (15) | MATCH (15) | MATCH (12) | MATCH (12) | MATCH (12) |

Edit: all 24 cases MATCH the reference tree. `core` edits only its own
file. The `platform/web` josh filter and josh remap cases edit only the
own file: the clone does not have the `platform` override (§3, item 2).
All other cases edit the own file and the contribution, so the edit from
phase1, josh (all modes) and jj (both modes) gives one tree per layer.

## 3. Intended differences

1. **Phase 1 shows model A, not model B.** A sparse checkout contains the
   own files of the closure at their repo paths, and the `.layer/`
   directory of every closure layer. It applies no contribution: for
   `product`, `core/config.yaml` has the content of `core` (not of the
   `platform` override), `core/legacy.txt` is present (no whiteout), and
   `core/branding/logo.txt` is the default. The contributions are files
   under `<S>/.layer/tree/`. So the correct comparison for Phase 1 is
   model A, not `layer view` (spec §7, item 1). An edit of a contribution
   is an edit of its `.layer/tree/` file.
2. **A Josh model A clone has only the `.layer/` of its own layer.** The
   filter drops the `.layer/` of the included layers (`docs/josh.md` §2),
   so a `platform/web` clone cannot edit the `platform` override, although
   spec §3.3 allows it (`platform` is writable from `platform/web`). Use a
   phase1 checkout, a jj workspace or an overlay clone for that edit. The
   `layer setup` hook refuses such paths, because Josh drops them on push
   (`docs/josh.md` §8.3).
3. **A Josh overlay clone shows model B, but is not a full client.** It
   takes edits of existing contributions and own files, as checked here.
   Creates, deletes and whiteouts fail (B5-B8 in `docs/josh.md` §4), and
   `layer setup` does not apply (false E9, B12). The check does not test
   those cases; `docs/jj.md` §3 covers them for jj.
4. **Remap moves only the own files of L.** Included layers and
   contribution targets keep their repo paths (spec §4.6), so a josh remap
   clone and a jj remap workspace show the same paths for model A and
   model B content.

## 4. Findings

- No DIFF. No bug found in the `layer` CLI, the Josh filter or the jj
  working copy for these cases.
- First test of `jj git push` from a layer workspace (`docs/jj.md` §4 said
  "push not tested"): it works, and the pre-receive hook accepts the
  pushed commit.
- The Josh filter and the jj remap give the same paths, as spec §4.6
  rule 2 says.

## 5. Limits

- Small fixture only: 4 layers, 2 commits, no root layer.
- One edit per layer. No new files, deletes, whiteouts, explicit
  overrides, rebases or conflicts across clients.
- No `--overlay --remap` combination.
- The pusher owns every layer, so E10 is not exercised.
- The read check compares paths and blob IDs, not file modes.
