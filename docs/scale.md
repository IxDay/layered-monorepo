# Scale test, 2026-12-09

Machine: Apple M4 Pro, macOS 27.2.1, git 2.56.1. Release build. Repos from the former Python generator (now `fixtures/gen-large.nu`: same shape and sizes, other random picks)
(`--files 100000 --layers 50` and `--files 1000000 --layers 200`, seed 1).
Each command was run once; times are wall clock. Input not recorded
(generated commit, layer and binary commit); the repos are not the ones
that `fixtures/gen-large.nu` makes now.

| Command | 100k files, 50 layers | 1M files, 200 layers, before | 1M files, 200 layers, after |
|---|---|---|---|
| `layer check` | 0.08 s | 121 s | 0.54 s |
| `layer view <biggest layer>` | 0.15 s | 3.65 s | 0.78 s |
| `layer checkout` on a `--no-checkout` clone | 4.6 s | 9.6 s | 7.6 s |
| `git commit` of 1 file, with the hook | 0.39 s | 3.67 s | 1.0 s |

Reference: `git ls-tree -r` of the 1M repo takes 0.25 s, and
`git sparse-checkout reapply` takes 3.2 s.

## Fixes

1. `owner()` walks up the parent directories of a path instead of
   scanning every layer.
2. Include closures are computed once at load.
3. `check` resolves only the contributions of each view (for E6), not the
   full file list.
4. Each layer's `.layer/tree/` files come from a sorted range lookup, not
   a scan of all paths.
5. `checkout` and the hook do not load contributions.

The old and new binaries give the same `check` and `view` output on both
repos.

## Bug found

`layer checkout` on a `git clone --no-checkout` clone set the sparse
patterns but wrote no files: the clone has no index yet. A commit then
deleted every file. The command now runs `git checkout -q` in that case.
Test: `checkout_fills_a_no_checkout_clone`. The hook also prints at most
20 E9 lines.

## What is left

- `checkout` is now bound by Git: non-cone sparse patterns on a 1M-file
  index. Cone mode is faster, but it cannot exclude nested layers that are
  not in the closure (spec §7.3).
- The hook loads the full file list (1 s at 1M files). It could read only
  the `LAYER.toml` files.
- No test with deep history (only 2 commits) or large blobs.

## jj-layer, 2026-12-26

`mise run jj-scale [--files N --layers N]` times the jj layer working
copy (`crates/jj-layer`) on the same generated repos. It uses the layer
with the biggest view. Same machine (24 GB RAM), jj-lib 0.48.0, release
build. Other builds ran at the same time, so wall times are high. Full
table, method and analysis: `docs/jj.md` §7.

Inputs: the script prints an `input:` line (worktree commit, generator
options, generated `main` commit, layer, view files, view tree ID) and
uses only the binaries of its own worktree (`docs/jj.md` §7.1). Give
`--layers 200` with `--files 1000000`: the default is 50 layers, which
gives another repo and a view of 420,091 files. The tables below used
100k: `main` `a425ea9`, `group3/l38`, view tree `57a5fc3`; 1M:
`--layers 200`, `main` `f497226`, `group1/l166/sub167`, view tree
`cd1651f`. Their worktree commit was not recorded.

| Command (wall, s) | 100k files, 50 layers (view: 42k files) | 1M files, 200 layers (view: 385k files) |
|---|---|---|
| `layer-add` | 0.48 | 1.26 |
| First check-out (`new main`) | 64.4 | 171.7 |
| `status`, no edits | 0.10-0.45 | 1.8-2.1 |
| `status` after an edit of 1 file | 1.61 | 6.16 |
| `status` after an edit of 100 files | 1.45 | 7.77 |
| `new main-` (another tree) | 2.02 | 9.36 |
| `edit` between two commits | 1.0-1.3 | 6.7-8.7 |
| Max RSS | 122 MB | 845 MB |

- The first check-out is bound by file writes (0.4-1.5 ms per file on
  this machine, the same rate as stock jj and plain `fs::write`).
- A no-edit `status` is the stock jj stat of each view file.
- A snapshot with edits, and each switch, walked the full repo tree and
  built the view tree from scratch. This added 4-6 s at 1M. Fixed by an
  incremental view update (next section).

### jj-layer view update, 2026-12-26 (limit 5: closed for daily work)

The layer working copy now reads only the directories of the closure,
and patches the view tree at the changed paths for a snapshot with edits
and for a switch (`docs/jj.md` §7.5). Same scripted edits before and
after: same Git tree IDs for both commits, at 100k and 1M. CPU s / max
RSS MB, same machine under load:

| Command | 100k before | 100k after | 1M before | 1M after |
|---|---|---|---|---|
| `layer-add` | 0.08 / 80 | 0.01 / 27 | 0.68 / 472 | 0.01 / 35 |
| `status`, no edits (stock jj stat) | 0.3 / 38 | 0.3 / 40 | 3.9-4.9 / 116 | 4.8-5.1 / 110 |
| `status` after an edit of 1 file | 0.56 / 120 | 0.34 / 47 | 5.85 / 838 | 4.91 / 136 |
| `status` after an edit of 100 files | 0.59 / 121 | 0.37 / 51 | 7.71 / 800 | 4.76 / 137 |
| `new main-` (another tree) | 0.46 / 127 | 0.39 / 54 | 7.30 / 823 | 4.87 / 187 |
| `edit` between two commits | 0.49-0.52 / 129 | 0.32-0.36 / 50 | 7.0-8.8 / 906 | 5.0-5.2 / 190 |

At 1M, wall time of a snapshot with edits went from 7.7-10.2 s to 2.6-2.7 s,
and of `edit` from 2.9-6.0 s to 2.7-3.3 s. What is left is the stock jj stat
of the 385k view files, the same as a `status` without edits. The first
check-out stays bound by file writes.

### jj-layer metadata changes, 2026-12-26

A change of a `contrib.toml` (`jj layer-override`, `jj layer-whiteout`,
a delete of an override) and a `LAYER.toml` change of `owners` or
`readonly` now patch the view at the changed records only. Other
`LAYER.toml` changes still build the full view (`docs/jj.md` §7.6). The
path limit of an incremental update is now 20,000 (was 10,000), the
measured break-even at 1M. Same Git tree IDs before and after for all
scripted commits. CPU s / max RSS MB, load average 60-100:

| Command | 100k before | 100k after | 1M before | 1M after |
|---|---|---|---|---|
| `layer-override` | 0.43 / 122 | 0.37 / 75 | 6.59 / 429 | 5.74 / 296 |
| `layer-whiteout` | 0.39 / 122 | 0.35 / 75 | 6.91 / 382 | 5.15 / 346 |
| `status` after a delete of an override | 0.43 / 104 | 0.31 / 47 | 6.54 / 391 | 5.20 / 137 |
| `status` after a `LAYER.toml` `owners` change | 0.40 / 101 | 0.32 / 49 | 6.39 / 434 | 5.17 / 137 |
| `status` after a `sealed` or `include` change (full) | 0.39-0.42 / 104-106 | 0.37-0.41 / 106-108 | 6.16-6.50 / 375-510 | 6.77-6.83 / 395-551 |
| Switch, 20,000 changed view files | 4.81-5.44 / 102-112 | 4.98-5.07 / 121-122 | 11.49-11.98 / 344-433 | 12.24-12.43 / 244-249 |

At 1M, wall time of the patched metadata steps went from 12-17 s to
4-7 s. In the switch row, "before" is the full build (above the old
limit), and "after" is the incremental update that the new limit
selects (measured with `JJ_LAYER_PATCH_LIMIT`). Same CPU, 40% less
memory at 1M. A switch of fewer than 10,000 paths was incremental
before too.

### `layer acl`, 2026-12-27

`layer acl` loaded the full file list, but it needs only the
`LAYER.toml` files. It now reads them with one `git diff-tree` from the
empty tree with a `LAYER.toml` pathspec, so Git filters the tree walk.
Same output for 9 principals and every flag form on both repos and on
the fixture (`docs/secret-layers.md` §8.7). CPU s / max RSS MiB, best of
3 runs, load average about 26:

| Command | 100k before | 100k after | 1M before | 1M after |
|---|---|---|---|---|
| `layer acl <names> --ids` | 0.08-0.10 / 32 | 0.03-0.05 / 13 | 0.57-0.67 / 269 | 0.16-0.17 / 57 |

At 1M, the Git tree walk is most of what is left (0.17 s and 56 MiB for
`git diff-tree` alone). The hooks still load the full file list.

## Audience mirror refresh, 2026-12-27

`mise run audience-mirror-scale` times the refresh of the mirror per
audience (`docs/secret-layers.md` §8.7, §8.8). The refresh now filters
all changed layers in one `josh-filter -g` (GraphQL) process, not in one
process per layer. Each process costs about 36-60 ms to start. The
filter of one new commit costs a few ms per layer. Same machine, load
average 12-16. `serial` is the refresh before the change, `all` is the
refresh after it. Both run in the same script run.

| Repo | Commit in | Filter step before | Filter step after | Refresh before | Refresh after |
|---|---|---|---|---|---|
| 100k files, 50 layers | a layer that every layer includes | 4.8-5.4 s | 0.24-0.46 s | 5.3-6.5 s | 0.7-1.5 s |
| 100k files, 50 layers | a leaf layer | 0.17-0.19 s | 0.18-0.22 s | 0.6-1.3 s | 0.6-1.0 s |
| 1M files, 200 layers | a layer that every layer includes | 20.7-21.2 s | 0.50-0.68 s | 22.8-23.5 s | 2.35-2.57 s |
| 1M files, 200 layers | a leaf layer | 0.26-0.29 s | 0.23-0.28 s | 1.8-2.1 s | 1.7-1.8 s |

First build of a mirror of all layers: 6.1 s to 1.7 s at 100k, 34.0 s
to 11.6 s at 1M. After each commit, the mirror refs of `full` (no skip,
one process per layer), `serial` and `all` are equal.
