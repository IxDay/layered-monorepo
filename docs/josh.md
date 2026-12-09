# Phase 2: per-layer repos with Josh, 2026-12-09

Question: can Josh give each layer its own clonable Git repo with its own
history, and do pushes from that repo land in the monorepo at the right
place? Model A (selection) and model B (contributions) are tested
separately.

Short answer:

- **Model A: yes.** A Josh clone of a layer has only the closure files and
  only the commits that touch them. Pushes land at the right paths, and one
  commit over three layers stays one monorepo commit. Josh does not enforce
  read-only or sealed paths; a hook must do that.
- **Model B: partly.** The hypothesis as stated fails. A changed filter
  shape gives the exact `layer view` tree, and edits to existing
  contributions go back to `<layer>/.layer/tree/` on push. New, deleted and
  whited-out files do not work, and one case loses an edit with no error.

## 1. Setup

| Item | Value |
|---|---|
| Josh | josh-cli 26.8.28, pinned in `mise.toml` (`cargo:josh-cli`, built with `--locked`). Gives `josh` and `josh-filter`. |
| josh-proxy | Not tested. The `josh` CLI uses the same filter engine, but it filters on the client (§5). |
| Machine | Apple M4 Pro, macOS 27.2.1, git 2.56.1 |
| Filter generator | `layer josh-filter <layer> [--overlay]` (this PR) |
| Experiments | `scripts/josh-e2e.nu` (fixture), `scripts/josh-scale.nu` (timings) |

To repeat:

```sh
mise install                                   # josh-cli and the other tools
mise run josh-e2e                              # writes to .work/josh-e2e
mise run gen-large .work/scale/r100k --files 100000 --layers 50
mise run josh-scale .work/scale/r100k group0/l45 1000
```

## 2. The filter

`layer josh-filter <layer>` prints one composition with one part per layer
of the closure: the layer directory minus all nested layer directories
(spec §3.1), and minus `.layer/` for every layer except the requested one
(spec §3.3: a commit from L can change L's own `.layer/`). Nested layers
that are in the closure get their own part.

```
$ layer josh-filter platform
:[::core/:exclude[::core/.layer/],::platform/:exclude[::platform/web/]]
```

The root layer `.` becomes `:/:exclude[::.layer/,::<every other layer>/]`.
Paths that need quoting in Josh syntax (`:`, `,`, `[`, space, ...) are
refused.

With `--overlay`, each path that the view contributes to (spec §4.3) is cut
out of its owner's part, and each winner that is not a whiteout is mapped
from `.layer/tree/` onto its target. The overlay filter hides every
`.layer/`, including the requested layer's. On E6, the command still prints
a filter, with no cut and no mapping for the E6 path (so the lower file
shows), and exits 1 with the E6 line.

```
$ layer josh-filter --overlay product
:[::core/:exclude[::core/.layer/,::core/branding/logo.txt,::core/conf.d/20-product.conf,::core/config.yaml,::core/legacy.txt],
  ::platform/:exclude[::platform/.layer/,::platform/web/],
  ::platform/web/:exclude[::platform/web/.layer/],
  ::product/:exclude[::product/.layer/],
  ::core/branding/logo.txt=product/.layer/tree/core/branding/logo.txt,
  ::core/conf.d/20-product.conf=product/.layer/tree/core/conf.d/20-product.conf,
  ::core/config.yaml=platform/.layer/tree/core/config.yaml]
```

(Line breaks added here; the command prints one line.)

## 3. Model A results

All cases: `josh clone file://<bare monorepo> <filter> <dir>`, edit,
`git commit`, `josh push origin main`. Output from `scripts/josh-e2e.nu`.

| Case | Result |
|---|---|
| A1 clone `platform` | Works. 10 files: `core/*`, `platform/{LAYER.toml,server.txt}` and `platform/.layer/`; no `platform/web/`, no `core/.layer/`. History: the 2 commits that touch them. |
| A2 edit `platform/server.txt`, push | Works. Monorepo commit `platform: v2` changes only `platform/server.txt`. |
| A3 one commit over `platform/web`, `platform`, `core` | Works. One monorepo commit, 3 files in 3 layers. |
| A4 push from a stale clone | Refused (`! [rejected] ... (fetch first)`, exit 1). `josh fetch` + `git rebase origin/main` + push works. |
| Edit of read-only `core` (A3) and of sealed `core/LICENSE` | **Accepted.** Josh knows nothing about spec §3.2. |
| A5 `layer hook pre-commit` inside the Josh clone | Works only after `echo <layer> >.git/layer`: `E9 platform core/LICENSE not writable from platform (owned by core)`. Without that file the hook passes every commit, because only `layer checkout` writes it. |

A3 evidence:

```
mono: web+platform+core
 core/LICENSE         | 2 +-
 platform/server.txt  | 2 +-
 platform/web/app.txt | 2 +-
```

So model A needs two more parts before use: a clone step that writes
`.git/layer` and installs the pre-commit hook, and a pre-receive hook on the
monorepo (the client hook can be skipped). Both can run the existing
`layer` code.

## 4. Model B results

### 4.1 The hypothesis as stated fails

Hypothesis: list the contributions before the own files, and Josh's "first
filter that consumes a file" rule makes the tree equal `layer view`.

- **N2, contributions first:** the tree is wrong. `core/config.yaml` and
  `core/branding/logo.txt` show the lower content. The "first filter" rule
  is about which part consumes an *input* path. When two parts write the
  same *output* path, the **later** part wins (B11 shows both orders).
- **N1, contributions last:** the tree equals `layer view product`. But a
  push copies every contribution down into the lower layer. Edit of
  `core/config.yaml` in the clone gives:

  ```
  mono: N1 edit override
   core/branding/logo.txt      | 2 +-     <- product's slot fill copied into core
   core/conf.d/20-product.conf | 1 +      <- product's drop-in copied into core
   core/config.yaml            | 4 +---   <- the edit, written to the lower file
  ```

  The reverse filter sends each output path to the first part that can
  produce it, the owner's part. This corrupts the lower layer.

### 4.2 What works: cut the targets out of the owner's part

The fix: exclude every contributed path from its owner's part (the
generator above). Each output path then has one source, so the order no
longer matters and the reverse is exact.

| Case (overlay clone of `product`) | Result |
|---|---|
| B0 tree vs `layer view product --out` | **Same tree** (blob IDs equal). |
| B1 edit an override (`core/config.yaml`) | **Works.** Lands in `platform/.layer/tree/core/config.yaml`, only that file. |
| B2 edit a slot fill (`core/branding/logo.txt`) | **Works.** Lands in `product/.layer/tree/core/branding/logo.txt`. |
| B3 edit a drop-in (`core/conf.d/20-product.conf`) | **Works.** Lands in `product/.layer/tree/core/conf.d/20-product.conf`. |
| B4 edit a lower file with no contribution | Lands in the lower file `core/conf.d/10-core.conf`. This is the spec's explicit copy-on-write (no override by accident), but `core` is read-only for `product` and Josh accepts it. |
| B5 add a new file in the drop-in dir | **Wrong.** Lands in `core/conf.d/30-new.conf`, an own file of `core`, not a drop-in of `product`. |
| B6 re-create a whited-out file (`core/legacy.txt`) | **Fails silently.** `josh push` prints `Everything up-to-date` and `Pushed 1 ref(s)`; the monorepo does not change; the edit is lost. The path has no source in the filter. |
| B7 delete an overridden file | Deletes `platform/.layer/tree/core/config.yaml`. The `contrib.toml` record stays: `layer check` gives `E8 ... override record for core/config.yaml has no override file`. The clone then shows no `core/config.yaml` at all (the old filter still cuts it). |
| B8 delete a slot fill | Deletes `product/.layer/tree/core/branding/logo.txt`. Same as B7: the path vanishes from the clone until the filter is regenerated; the lower default does not come back. |
| B9 stale override (W1) | The clone shows the override content, as `layer view` does. The upstream commit `core: change port` is not in the clone history (the tree did not change), so nothing in the clone shows that the override is stale. |
| B11 unordered contributions (E6) | The generator reports `E6 product core/config.yaml unordered contributions from extra, platform` and exits 1. Josh itself has no E6: with both mappings, the later one wins silently (`... -> extra config` or `... -> log: json`, by order). |
| B12 `layer hook pre-commit` in an overlay clone | **False E9:** `core/config.yaml not writable from product (owned by core)`, but the edit goes to `platform/.layer/`. The hook would need the reverse mapping. |

### 4.3 The filter changes when contributions change

The overlay filter depends on the contributions at HEAD. One static filter
is wrong for older commits:

- **B10, static filter:** after `product` adds an override of
  `core/conf.d/10-core.conf`, the old filter does not show it (`core=1`).
  The regenerated filter rewrites the whole filtered history (new commit IDs
  from the first commit), and the first commit then has no
  `core/conf.d/10-core.conf` at all (the file is cut, and the override did
  not exist yet).
- **B13, stored filter (works):** commit the filter to
  `product/.layer/view.josh` and clone with `:+product/.layer/view`. Josh
  reads the filter of each commit from that commit. After a new override
  and a regenerated `view.josh`, the old commit IDs stay the same, the
  clone shows the override, and an edit of it lands in
  `product/.layer/tree/core/conf.d/10-core.conf`.

  ```
  efaa402 product: regenerate view filter
  25cf180 product: override 10-core.conf
  2bd3e3e product: store view filter        <- same ID before and after
  e6acafa fixture: initial layers
  ```

  The cost: each change to contributions (from any layer of the closure)
  needs a second commit that regenerates the `view.josh` of every layer
  above. `layer check` does not verify this yet.

### 4.4 Model B summary by kind

| Kind | Tree = view | Edit maps back | Create in clone | Delete in clone |
|---|---|---|---|---|
| Slot fill | yes | yes | no (goes to lower, B4) | removes the fill; path vanishes until regenerate (B8) |
| Drop-in | yes | yes | no (goes to lower layer, B5) | removes it |
| Override | yes | yes, copy-on-write to `.layer/tree/` | no; use `layer override` in a full checkout | dangling record, E8 (B7) |
| Whiteout | yes | n/a | n/a | re-create is lost silently (B6) |
| Stale (W1) | yes, as view | yes | | not visible in the clone (B9) |
| Unordered (E6) | generator exits 1; its filter shows the lower file | | | |

Josh gives a correct *read* view of model B and correct edits of existing
contributions. Any change to the *set* of contributions needs the `layer`
tool, a filter regeneration commit, and code review, because the clone
cannot express it and one case loses data without an error.

## 5. Timings

`scripts/josh-scale.nu <repo> <layer> [N]`: `josh-filter` on a bare copy,
biggest layer of the repo (made by the former Python generator; `gen-large.nu` makes the same shape), with N extra commits (each changes one file of
the layer). "first" has an empty Josh cache; "again" is the same filter with
a warm cache; "+1 commit" is after one more commit. Each value is one run.
The 1002-commit columns were re-run after the review fixes; "again" rows
there are from the first run.

Layer: `group0/l45` (48k files in view) in the 100k-file, 50-layer repo;
`group3/l173` (285k files in view) in the 1M-file, 200-layer repo.

| Step | 100k, 2 commits | 100k, 1002 commits | 1M, 2 commits | 1M, 1002 commits |
|---|---|---|---|---|
| A: first filter | 0.09 s | 0.40 s | 0.13 s | 0.75 s |
| A: again (warm cache) | 0.03 s | 0.04 s | 0.04 s | 0.03 s |
| A: +1 commit | 0.09 s | 0.09 s | 0.11 s | 0.10 s |
| B (overlay): first filter | 0.22 s | 2.88 s | 0.45 s | 6.88 s |
| B: again | 0.08 s | 0.08 s | 0.14 s | 0.14 s |
| B: +1 commit | 0.17 s | 0.17 s | 0.30 s | 0.30 s |
| Filter length A / B | 1.1 KB / 32 KB | | 2.8 KB / 80 KB | |
| `josh clone` (model A, file://) | 6.1 s | 4.8 s | 28.0 s | 27.6 s |
| Clone `.git` vs monorepo `.git` | 15 MB vs 9.6 MB | 18 MB vs 12 MB | 125 MB vs 94 MB | 131 MB vs 99 MB |

The filtered trees have the expected size: model A 285,247 files (with the layer's own `.layer/`), model B
285,248 files (= `layer view` line count) on the 1M repo.
Limit: the 1000 extra commits each change one file of the measured layer;
no test with a deep history of commits outside the layer.

Notes:

- Josh filters trees, not files, and reuses subtrees it has seen. The cost
  is per commit, not per file: model A on 1000 commits of the 100k repo
  takes 0.40 s, and 0.75 s at 1M files. After one new commit, both
  models re-filter in 0.1-0.3 s.
- The overlay filter is 30 times longer (one exclude and one mapping per
  contributed path). It costs 7-9 times more for the first filter of the
  full history (6.9 s for 1000 commits at 1M files) and 2-3 times more per
  new commit.
- The `josh` CLI fetches the **whole monorepo** into the clone and filters
  on the client (`refs/josh/remotes/origin/main` is the unfiltered head).
  The clone's `.git` is bigger than the monorepo's. A small per-layer
  download needs `josh-proxy` on a server, which this phase did not test.

## 6. Recommendation

- **Model A: go**, with Josh as the way to give a layer its own repo and
  history. It works on the fixture, it is fast at 1M files, and pushes are
  exact. Remaining Phase 2 work is small: run `josh-proxy` (pinned by
  digest) so that clones are really small, and add a pre-receive hook on
  the monorepo for read-only and sealed paths.
- **Model B: no-go as the main engine.** Josh can show the view and take
  edits of existing contributions, with the cut-out filter and a stored
  `view.josh`. Adding, removing and whiting out contributions stay in the
  `layer` tool, B6 loses data silently, and the pre-commit hook gives false
  E9. A live model B working copy with write-back is the Phase 3 (jj)
  question.

So: finish Phase 2 for model A (proxy + server hook, a few days), and
start Phase 3 for model B.
