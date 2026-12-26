# Scale test, 2026-12-09

Machine: Apple M4 Pro, macOS 27.2.1, git 2.56.1. Release build. Repos from the former Python generator (now `fixtures/gen-large.nu`: same shape and sizes, other random picks)
(`--files 100000 --layers 50` and `--files 1000000 --layers 200`, seed 1).
Each command was run once; times are wall clock.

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
- A snapshot with edits, and each switch, walks the full repo tree and
  builds the view tree from scratch. This adds 4-6 s at 1M. Fix: a view
  tree cache per repo tree and an incremental view update
  (`docs/jj.md` §7.4).
