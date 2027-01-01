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
  index. Cone mode can leave out a nested layer too: list the sibling
  directories of the nested layer, and its parent directory as a parent
  (direct files only). The tree clone does this ("Tree clone,
  2026-12-29" below); `layer checkout` still uses non-cone patterns
  (spec §7.3).
- The hook loads the full file list (1 s at 1M files). It could read only
  the `LAYER.toml` files. Done: "Hooks, 2026-12-27".
- No test with deep history (only 2 commits) or large blobs. Josh on a
  real history: "Josh on a real repo with history, 2026-12-31" below.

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

### Hooks, 2026-12-27

The three hooks loaded the full file list (`git ls-tree -r`, 1M entries
at 1M files). They need much less:

| Hook | Reads now |
|---|---|
| `hook pre-commit` | The `LAYER.toml` files (layers, closures, `readonly`), and the staged paths. |
| `hook pre-receive`, `hook ci`: S2 (E10) | The `LAYER.toml` files at the base and at the new tip, and the changed paths. |
| `hook pre-receive`, `hook ci`: S1 (errors that a commit adds) | The `LAYER.toml` and `.layer/` files of each commit that gets a check, and the blobs at the contribution targets. |
| `hook pre-receive`: S3 (hidden layers) | Unchanged: one tree ID per hidden layer directory per commit. |

`layer check` needs no full file list: no rule reads all paths. It reads
the `.layer/` files of each layer, and for each contribution target it
asks only "is there a file, and with which blob?" (E3, E4, E5, slot or
drop-in, W1). The hook now gives `check` these files and blobs only
(`check_paths`). Test: `check_needs_only_layer_files_and_check_paths`
(`tests/model.rs`). One `git diff-tree` with a `LAYER.toml` and `.layer/`
pathspec reads the metadata of the first commit. Each next commit costs
the diff from the commit before, not another tree walk. A
`git cat-file --batch-check` reads the target blobs.

Kept on the full load, and why:

- A remapped clone (`layer setup --remap`) in `hook pre-commit`: each path
  of its tree must map to a repo path, else the load fails. Its tree is one
  view, not the full repo.
- A push of a new ref when there is no `HEAD`, and `hook ci` on unrelated
  histories: the net change is the full tree, so S2 needs all paths.

Non-UTF-8 paths: the old hooks stopped (exit 2) on any non-UTF-8 path in
the tree. Now a changed non-UTF-8 path (staged, or in the diff of a push or
a pull request) stops the hook (exit 2) if a directory name in it is not
UTF-8, or if it is in a `.layer` directory: a lossy directory name could
match a layer, a `.layer/` or a sealed entry that the real path is not. A
non-UTF-8 file name in a UTF-8 directory has an exact owner, so the rules
apply to it (E10 in a sealed directory) and an own file passes. A non-UTF-8
`LAYER.toml` or `.layer/` path in the tree still stops the hook. Tests:
`pre_receive_refuses_unclear_non_utf8_paths`,
`ci_refuses_unclear_non_utf8_paths`. Old and new results, `@platform-team`
pushes:

| Path | Old | New |
|---|---|---|
| `core/.layer/tree/x\xff` | exit 2 | exit 2 |
| `core/.layer\xff/x` | exit 2 | exit 2 |
| `core\xff/LAYER.toml` | exit 2 | exit 2 |
| `platform/sub\xff/LAYER.toml` | exit 2 | exit 2 |
| `core/secret/x\xff`, `core/secret` sealed | exit 2 | E10 |
| `platform/d\xff/x` | exit 2 | exit 2 |
| `platform/x\xff` (own file) | exit 2 | passes |

Same output: old and new binaries ran the three hooks on the same scripted
commits (pre-receive also as a new branch), and gave the same stdout,
stderr and exit code, byte for byte. Fixture, 20 cases: allowed edits,
E9 on a read-only layer, E10 on a sealed path and on a `LAYER.toml`, E10
without `LAYER_OWNERS`, E4, E3, E8, E5, E1 on a `./` whiteout path, E5 on
a `..` whiteout path, a new layer and a new nested layer, edit and delete
of a contribution target, a bad commit and its fix in one push, a chain of
5 commits that add and delete `LAYER.toml` and `.layer/` files, and S3
(E12, redacted errors, a reader). 1M repo, 9 cases: an edit of 1 and of
100 own files, E9, E10, E4, a new nested layer, a `.layer/tree/` edit,
20 commits, 5 commits of `.layer/tree/` edits.

1M files, 200 layers (`main` `f497226`). Layer `group1/l116` (pre-commit),
pusher owns the layer. CPU s / max RSS MiB, best of 3, load average 4-8.
The server repo has no index, as a bare repo:

| Hook | 1M before | 1M after |
|---|---|---|
| `hook pre-commit`, 1 staged file | 0.62 / 269 | 0.24 / 245 |
| `hook pre-commit`, 100 staged files | 0.58 / 269 | 0.24 / 245 |
| `hook pre-receive`, 1 commit, 1 file | 1.73 / 800 | 0.42 / 57 |
| `hook pre-receive`, 1 commit, 100 files | 1.71 / 800 | 0.40 / 57 |
| `hook pre-receive`, 1 commit, a `.layer/tree/` file | 2.15 / 798 | 0.61 / 57 |
| `hook pre-receive`, 20 commits | 1.93 / 800 | 0.64 / 57 |
| `hook pre-receive`, 5 commits of `.layer/tree/` edits | 4.44 / 881 | 1.62 / 57 |
| `hook ci --base --head`, 1 commit, 1 file | 1.74 / 798 | 0.42 / 57 |

What is left:

- `hook pre-commit`: the 97 MB index of a 1M-file checkout. `git diff
  --cached` reads it (245 MiB), and `git diff-tree` reads it too, though
  it does not use it. The `LAYER.toml` tree walk is 0.14-0.17 s.
- Each commit that gets a check costs about 0.2-0.25 s (5-commit row).
- `layer check` itself still loads the full file list. It could use the
  same partial load. Done: "`layer check`, 2026-12-27".

### `layer check`, 2026-12-27

`layer check` loaded the full file list into memory (1M entries at 1M
files). Now it keeps only the `LAYER.toml` and `.layer/` files of the
tree walk, and a `git cat-file --batch-check` reads the blobs at the
contribution targets (`check_paths`), as the hooks do. A remapped clone
keeps the full load.

The walk is still the full `git ls-tree -r` of the old load, now read as
a stream. So every error of the old load stays, with the same message:
a non-UTF-8 path anywhere in the tree stops `check` (exit 2). No
pathspec is used, so `GIT_*_PATHSPECS` have no effect. A Git pathspec
filter was faster for the metadata alone, but a filter that also finds
non-UTF-8 paths (`*[! -~]*` globs) cost 0.74 s of Git CPU at 1M, more
than the old load.

`layer view` needs every own file of the closure, so it keeps the full
list. The stream gives it the same output, with 195 MiB max RSS instead
of 274 MiB at 1M and the same CPU.

Same output: old and new binaries ran `layer check --rev <commit>` on 47
scripted commits, each with no pathspec variable and with
`GIT_LITERAL_PATHSPECS=1`, `GIT_ICASE_PATHSPECS=1` and
`GIT_NOGLOB_PATHSPECS=1`. They gave the same stdout, stderr and exit
code, byte for byte: 188 of 188 runs on the fixture and 188 of 188 on
the 1M repo. The commits cause E1 (own path, `./` whiteout), E2 (sealed
file, `LAYER.toml` target), E3, E4, E5, E6, E7, E8 (bad TOML, unknown
include, `readonly`, `slots`, cycle, bad `contrib.toml`, record without
file, whiteout and content), E11 and W1. Other cases: a new nested
layer, a `LAYER.toml` at depth 4, `LAYER.toml` files under `.layer/`
(ignored), a delete of a target and of a layer, a sealed directory,
non-ASCII UTF-8 and control-character paths, symlinks, submodules, a
whiteout path with `\u0000`, and 14 non-UTF-8 paths. E9, E10 and E12
are hook rules: `check` does not report them.

The `\u0000` case found a bug in `blobs_at`: NUL ended the `-Z` record,
so the batch failed (exit 2, where the full load gave E5). A path with
NUL is now left out, as no tree entry has one. This fixes the hooks too.

Non-UTF-8 paths (tests: `check_refuses_unclear_non_utf8_paths`,
`check_ignores_layer_files_under_dot_layer`; each with no variable,
`GIT_LITERAL_PATHSPECS=1` and `GIT_ICASE_PATHSPECS=1`):

| Path | Old | New |
|---|---|---|
| `platform/d\xff/x` (directory name) | exit 2 | exit 2, same message |
| `platform/x\xff` (file name) | exit 2 | exit 2, same message |
| `core/.layer/tree/x\xff` | exit 2 | exit 2, same message |
| `platform/.layer/tree/core/conf.d/x\xff` (target) | exit 2 | exit 2, same message |
| `core/secret/x\xff`, `core/secret` sealed | exit 2 | exit 2, same message |
| `platform/sub\xff/LAYER.toml` (nested new layer) | exit 2 | exit 2, same message |
| `core\xff/LAYER.toml` | exit 2 | exit 2, same message |
| `a/b\xff/c/LAYER.toml` (depth) | exit 2 | exit 2, same message |
| `core/.layer\xff/LAYER.toml` | exit 2 | exit 2, same message |
| `core/.layer/LAYER.toml\xff` | exit 2 | exit 2, same message |
| `.layer\xff/x` | exit 2 | exit 2, same message |
| `core/.layer/LAYER.toml`, `.layer/LAYER.toml` (UTF-8, bad TOML) | ignored | ignored |

CPU s / max RSS MiB of `layer check`, best of 3, load average 7-10
(1M: `main` `f497226`; 100k: `--files 100000 --layers 50`, seed 1):

| Command | 100k before | 100k after | 1M before | 1M after |
|---|---|---|---|---|
| `layer check` | 0.06 / 32 | 0.07 / 17 | 0.56 / 271 | 0.44 / 99 |

At 1M, most of what is left is the Git tree walk: `git ls-tree -r`
alone costs 0.26 s and 99 MiB.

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

## Audience mirror push throughput, 2026-12-28

`mise run audience-mirror-bench` (`scripts/audience-mirror-bench.nu`)
times parallel pushes through the mirror per audience
(`docs/secret-layers.md` §8.4, T1 at 1M files). Repo: `fixtures/gen-large.nu
--files 1000000 --layers 200 --seed 1`. Audiences `pub` (1 layer) and
`all` (200 layers). 8 pushes of `group0/l0`, one client per upstream
branch, the clients in parallel. "Before": one lock for all push-backs,
refresh inside the lock. "After": one lock per upstream branch, refresh
after the lock. Old and new ran as interleaved pairs, one run at a time,
at a 1-minute load average of 7.4-8.8 at the start (another session
shared the machine).

| Branches | Wall time before | Wall time after | Pushes/s before | Pushes/s after | Gain |
|---|---|---|---|---|---|
| 2 | 64.5 s; 80.0 s | 48.3 s; 39.7 s | 0.12; 0.10 | 0.17; 0.20 | 1.3x; 2.0x |
| 4 | 94.9 s; 86.1 s | 43.4 s; 50.1 s (*) | 0.08; 0.09 | 0.18; 0.16 | 2.2x; 1.7x |

(*) Maximum load 12.6 against 7.9 for its pair: a lower bound.

A push-back alone costs about 6-7 s, a refresh 2-5 s (it grows with the
number of mirrored branches). One refresh runs at a time, so the gain
stays at 1.3-2.2x and does not grow with the branch count. Same output:
after each run, the mirror refs equal a fresh build from the same
upstream (8 of 8 runs).

### Refresh per branch, 2026-12-28

Same bench, same repo. "Before": one refresh round for all branches at
a time (`main` before the change). "After": one refresh round per
branch; rounds of different branches run at the same time
(`docs/secret-layers.md` §8.2, §8.4). Interleaved pairs, a run starts
when the 1-minute load is under 9 (start 7.1-8.9, maximum 8.3-12.0).

| Branches | Wall time before | Wall time after | Pushes/s before | Pushes/s after | Gain | Solo refresh before | Solo refresh after |
|---|---|---|---|---|---|---|---|
| 2 | 44.5 s; 38.6 s | 35.2 s; 37.7 s | 0.18; 0.21 | 0.23; 0.21 | 1.26x; 1.02x | 2.4 s; 2.9 s | 1.8 s; 1.8 s |
| 4 | 36.3 s; 35.6 s | 25.8 s; 35.0 s | 0.22; 0.22 | 0.31; 0.23 | 1.41x; 1.02x | 5.6 s; 4.3 s | 1.9 s; 2.2 s |

The refresh of one push no longer grows with the branch count. With 4
branches, 4 refresh rounds ran at the same time. The wall time gains
less, because the push-back (6-11 s under its branch lock) now sets the
pace. The loads were lower than in the table above, so compare pairs
only. Same output: 8 of 8 runs equal a fresh build.

### Cheaper push-back, 2026-12-28

Same bench, same repo. "Before": `main` before the change. "After": the
S3 check of `layer hook pre-receive` reads all hidden directories of a
commit with one `git cat-file` (481 git processes per pushed commit
before), and the copy of the pushed objects runs before the branch lock
(`docs/secret-layers.md` §8.2, §8.4). Interleaved pairs, a run starts
when the 1-minute load is under 9 (start 6.7-8.9, maximum 7.8-11.2).

| Branches | Wall time before | Wall time after | Pushes/s before | Pushes/s after | Gain | Branch lock hold before | Branch lock hold after |
|---|---|---|---|---|---|---|---|
| 2 | 41.4 s; 35.3 s | 21.2 s; 19.8 s | 0.19; 0.23 | 0.38; 0.40 | 1.95x; 1.78x | 7.6 s; 5.9 s | 1.9 s; 1.7 s |
| 4 | 25.6 s; 27.6 s | 15.5 s; 17.7 s | 0.31; 0.29 | 0.52; 0.45 | 1.65x; 1.56x | 8.0 s; 8.8 s | 1.9 s; 2.6 s |

The upstream hook of one push-back takes 0.7 s instead of 5.0 s; a solo
push takes 3.8-5.0 s instead of 7.4-8.6 s. With 4 branches the new
script ran at the higher maximum load (2.1-2.6 more): a lower bound.
Same output: 8 of 8 runs equal a fresh build. Same refusals: old and new
hook give the same exit code and output on 29 push steps.

## Tree clone, 2026-12-29

`mise run tree-scale` (`scripts/tree-scale.nu`) generates a tree of
layers: `org`, 3,000 repo layers `org/r<i>`, and 2 crate layers in every
third repo, so 5,001 layers and 1,000,003 files in one commit. It times
the steps over file:// once each (wall clock). "Before": the build of
`main` (PR #81: non-cone patterns, a walk of the HEAD tree and the
skeleton at each enter and leave). "After": this change. Same machine
and Git as above, 1-minute load 3.9-4.0. Both runs use no fsmonitor.

| Step | Before | After |
|---|---|---|
| `layer clone` | 2.58 s | 4.00 s |
| enter a leaf repo (`org/r1`) | 1.58 s | 1.22 s |
| enter a middle repo (`org/r3`, 2 crates stay empty) | 2.54 s | 1.10 s |
| enter a crate (`org/r3/crates/c1`, includes c0) | 2.64 s | 1.30 s |
| cd hook no-op (`enter --if-stub`, median of 5) | 0.04 s | 0.04 s |
| `git status` (second run) | 0.27 s | 0.08 s |
| leave the crate | 2.73 s | 1.34 s |

Same checkout: the 800 files of the three entered layers in both. After
adds the 3 direct files of `org` (cone mode shows the direct files of
each directory above a shown one); no file is missing. The index has
1,000,003 entries in both: 97 MB before, 72 MB after (`index.version`
4).

Where the time goes after:

- Enter and leave: `git read-tree -m -u HEAD HEAD` takes 1.0 s on the
  1M-entry index (tree walk 0.42 s, cache tree 0.17 s, index write
  0.16 s). The rest is one fetch and the state. No tree walk for the
  layer list: `.git/layer-index` keeps the layer directories of the HEAD
  tree and changes only by the diff of two trees. No skeleton: only the
  markers of the layers that come in or go out.
- `git status`: 0.44 s for the first run after an enter (it writes the
  index), then 0.08 s. `sparse.expectFilesOutsideOfPatterns` stops the
  stat of each file outside the cone (all but 803).
- Clone: `git clone` 0.78 s, `git read-tree -mu HEAD` 0.72 s, the
  layer list (`git diff-tree` with a glob, a full tree walk once) 0.28
  s, the 5,001 directories and markers about 0.9 s, the fetch of the
  `.gitignore` files of the skeleton 0.1 s.

Not used, with the reason measured on this repo:

- `git sparse-checkout reapply` to apply the patterns: 2.2 s for an
  enter, because in cone mode it looks into each directory outside the
  cone that is on disk (each empty layer directory, 0.94 s) and expands
  the index again (0.59 s), and it deletes these directories.
- The sparse index (`index.sparse=true`). Git 2.56 does not support a
  directory on disk inside a sparse directory entry, and each empty
  layer directory is one. With the markers, `git status` expands the
  whole index each time, and `git checkout` of another commit fails with
  `fatal: oops in prep_exclude`. Without the markers, `git checkout`
  stages false changes (`A` and `M` lines for files outside the cone).
  With no layer directory on disk, the sparse index works. So the sparse
  index can come back if the skeleton goes or Git supports it.

The next section does that: the skeleton goes, the sparse index comes
back, and `git sparse-checkout reapply` applies the patterns.

## Tree clone with the sparse index, 2026-12-29

Decision 2026-12-29: keep Git's sparse index, drop the on-disk skeleton.
A layer that is not checked out has no directory and no marker.
`layer ls` lists the layers from the layer index and the state file.
`layer enter <path>` takes a path that is not on disk. The cd hook and
`layer enter --if-stub` are gone: you cannot `cd` into a directory that
does not exist, and a cd into a directory that exists only because it
holds an entered layer must not enter its parent layer.

`mise run tree-scale -- --before <main build>`, same repo as above
(5,001 layers, 1,000,003 files), file://, no fsmonitor, 1-minute load
5-6. "Before": `main` (PR #82, cone mode, no sparse index, skeleton).
"After": this change.

| Step | Before | After |
|---|---|---|
| `layer clone` | 3.95 s | 1.31 s |
| enter a leaf repo (`org/r1`) | 1.24 s | 0.31 s |
| `git status`, first after that enter | 0.43 s | 0.02 s |
| enter a middle repo (`org/r3`, 2 crates stay out) | 1.14 s | 0.22 s |
| enter a crate (`org/r3/crates/c1`, includes c0) | 1.32 s | 0.32 s |
| `git status` (warm) | 0.08 s | 0.02 s |
| leave the crate | 1.34 s | 0.20 s |
| cd hook no-op (`enter --if-stub`, median of 5) | 0.04 s | gone |
| `layer ls` at the top, 5,001 lines (median of 5) | - | 0.06 s |

| Index | Before | After |
|---|---|---|
| after clone | 73,891,514 B, 1,000,003 entries | 454 B, 1 entry (`org/`) |
| after enter `org/r1` | 73,891,108 B, 1,000,003 entries | 307,786 B, 3,202 entries |
| after the 3 enters | 74,211,546 B, 1,000,003 entries | 354,073 B, 3,801 entries |

Entries: `git ls-files --sparse | wc -l` (one entry per sparse
directory). Same checkout: the 803 files of the entered layers and the
direct files of `org` in both, no file more or less. After one enter,
most entries are the sparse directory entries of the 2,999 sibling
repos of `org/r1`.

`sparse.expectFilesOutsideOfPatterns`: `git status` (warm) takes 0.02 s
with `true` and with `false` on the sparse index (0.08 s and 0.10 s on
the full index of main). It does not help any more, so `layer clone`
does not set it; Git's default (`false`) stays. With `false`, a file
that a user puts in a layer that is not entered shows in `git status`
(Git expands the index and takes it in) instead of the failures below.

Changes that the sparse index needs:

- `layer enter` and `layer leave` apply the patterns with `git
  sparse-checkout reapply`, not `git read-tree -m -u HEAD HEAD`.
  `read-tree` fails with `unknown file mode for org/ in index` when a
  sparse directory entry comes into the cone. `reapply` also deletes a
  directory outside the cone that holds only ignored files (for example
  `target/`) and warns about one with untracked files, as Git's cone
  mode does. `layer leave` refuses untracked files first.
- The post-checkout hook does nothing while a rebase runs
  (`rebase-merge` or `rebase-apply` in the Git directory). A hook that
  checks out a new layer during `git pull --rebase` made the rebase
  fail with `fatal: oops in prep_exclude`. The post-rewrite hook applies
  the closures at the end.

The index stays sparse. `tests/cli.rs`
(`sparse_index_stays_sparse_in_each_flow`) runs each command with
`GIT_TRACE2_PERF` and fails if a Git process (hooks too) logs the
region `ensure_full_index`: clone, `layer enter`, `layer ls`, `git
status`, `git add -A`, a commit with the pre-commit hook, `git stash`
and `stash pop`, `git pull --rebase` of an upstream commit that removes
a layer, adds a layer and changes an `include`, `git checkout` of an
older commit, and `layer leave`. None expands the index. Expected
expansions: `layer leave` when a leaving directory keeps ignored files
(`reapply` looks into it once, then deletes it), and Git commands while
a user's file is on disk in a layer that is not entered.

### Git 2.56: a directory inside a sparse directory entry

Minimal repro (Git 2.56.1, macOS), not reported upstream:

```sh
git init -q repro && cd repro
mkdir a b && echo a > a/f && echo b > b/f && echo '*.log' > .gitignore
git add -A && git commit -qm one
echo b2 > b/f && git commit -qam two
git sparse-checkout set --cone --sparse-index a   # b/ is one sparse entry
mkdir b && echo x > b/x.log                       # only an ignored file
git status          # "hint: The sparse index is expanding to a full index"
git ls-files --sparse   # b/f, not b/: the index is full again
git status          # expands again, at each command
```

A directory with only ignored files inside a sparse directory entry
makes each Git command expand the whole index, and the index never
becomes sparse again while the directory exists. With
`sparse.expectFilesOutsideOfPatterns=true`, PR #82 saw `git checkout`
of another commit fail with `fatal: oops in prep_exclude`, and this
change saw the same in `git pull --rebase` when a hook made a layer
directory during the rebase. Each empty layer directory with its
ignored `LAYER_NOT_ENTERED` marker was such a directory.

## jj tree clone, 2026-12-29

`jj layer-enter`, `jj layer-leave` and `jj layer-ls` in a jj layer
workspace on a partial Git clone (`docs/jj.md` §8).
`mise run tree-scale -- --jj <jj-layer>`, same generated repo as above
(5,001 layers, 1,000,003 files), file://, release builds, 1-minute load
4-5. The Git column is the run of the same script on the same repo.

| Step | Git tree clone | jj layer workspace |
|---|---|---|
| clone (Git: `layer clone`; jj: partial fetch, `jj git init --colocate`, default workspace with no files) | 1.27 s | 0.83 + 0.10 + 0.45 s |
| enter a leaf repo (`org/r1`; jj: `layer-add` and first check-out) | 0.32 s | 0.30 + 0.09 s |
| enter a middle repo (`org/r3`) | 0.22 s | 0.25 s |
| enter a crate (`org/r3/crates/c1`, includes c0) | 0.32 s | 0.34 s |
| `ls` at the top, 5,001 lines (median of 5) | 0.05 s | 0.41 s |
| status (warm) | 0.01 s | 0.03 s |
| leave the crate | 0.18 s | 0.18 s |

State after the 3 enters: Git index 354,073 B (3,801 entries); jj
`.jj/working_copy` 58,439 B (`tree_state` 32,626 B) for 800 files. Local
blobs in the jj repo: 799. `jj layer-ls` walks all trees of the commit;
`layer ls` reads a cached layer index. DHHwasRight numbers: `docs/jj.md`
§8.6.

Update, same day: `jj layer-ls` reads a cached layer index too
(`.jj/working_copy/layer_index`, the format of `.git/layer-index`), and
the jj view no longer reads the metadata of nested layers outside the
closure (`docs/jj.md` §8.6.1). Same script, same repo, one run, 1-minute
load 5. Same `jj layer-ls` output before and after.

| Step | jj before | jj after | Git tree clone |
|---|---|---|---|
| `ls` at the top, first run (jj: builds the index) | 0.39 s | 0.44 s | - |
| `ls` at the top, median of 5 | 0.41 s | 0.02 s | 0.06 s |
| local blobs after the first check-out / middle repo / crate | 201 / 401 / 799 | 200 / 399 / 798 | - |
| working-copy state after the 3 enters | 58,439 B | 386,687 B | - |

The index adds 328 KB (5,001 layers) to the working-copy state. On
DHHwasRight, the local blobs go from 53 / 331 / 342 to 52 / 263 / 275;
the Git tree clone has 54 / 265 / 277 (it also checks out the direct
files of the directories above a layer).

Update, same day: pipelined enter (`docs/jj.md` §8.6.2, spec §3.5). Both
clients fetch a missing `LAYER.toml` together with the files of the
closure layers found so far. Release builds of `origin/main` (before)
and of the change (after), median of 5 runs, alternating, on battery
power, 1-minute load 3-5. Requests per step in brackets.

| Step | jj before | jj after | Git before | Git after |
|---|---|---|---|---|
| leaf repo (jj: first check-out) | 0.41 s [2] | 0.32 s [1] | 0.32 s [2] | 0.30 s [1] |
| middle repo | 0.27 s [1] | 0.26 s [1] | 0.24 s [1] | 0.24 s [1] |
| crate | 0.35 s [1] | 0.45 s [2] | 0.34 s [2] | 0.37 s [2] |
| leave the crate | 0.18 s [0] | 0.18 s [0] | 0.21 s [0] | 0.21 s [0] |
| org layer, after the leave | 4.78 s [2] | 4.84 s [1] | 0.12 s [0] | 0.15 s [0] |
| local blobs: leaf / middle / crate / org | 200 / 400 / 798 / 2,399 | 200 / 399 / 798 / 801 | 203 / 402 / 801 / 801 | same |

- Before, the jj enter of the org layer fetched the `LAYER.toml` of
  each nested layer (1,601 blobs). Now it fetches its 3 own files, and
  jj has the blobs of Git.
- The crate enter needs 2 requests in jj now, as in Git: the
  `LAYER.toml` of c0 is local (same blob as `org/r3`), but its files
  are not, and the walk knows c0 only after it reads the `LAYER.toml`
  of c1. Before, jj had fetched that `LAYER.toml` early, with no bound.
- The jj enter of the org layer takes 4.8 s: its view walks the 1M
  paths below `org/`.

Update, same day: pruned closure walk (`docs/jj.md` §8.6.3). The jj
view build, prefetch and full write-back stop at each nested layer
outside the closure: they read its `LAYER.toml` entry, not its trees.
Release builds of `origin/main` (before) and of the change (after),
median of 5 runs, alternating, mains power, 1-minute load 4-5.

| Step | jj before | jj after | Git tree clone |
|---|---|---|---|
| leaf repo (`layer-add`, first check-out) | 0.20 + 0.09 s | 0.21 + 0.10 s | 0.30 s |
| middle repo | 0.25 s | 0.25 s | 0.24 s |
| crate | 0.43 s | 0.43 s | 0.37 s |
| leave the crate | 0.17 s | 0.17 s | 0.21 s |
| org layer, after the leave | 4.88 s | 0.27 s | 0.15 s |
| `jj status` (warm), after the crate / after the org enter | 0.02 / 0.02 s | 0.02 / 0.02 s | - |
| local blobs after the org enter | 801 | 801 | 801 |

The Git column is from the run above. DHHwasRight: no step changed
beyond the noise (org layer 0.22 s before, 0.21 s after).

Update, same day: one walk per closure directory (`docs/jj.md` §8.6.4).
An enter walked its closure 5 times (prefetch, view check, E6 check,
then prefetch and view again in `finish`). Now each closure directory
is walked once per command, and the second prefetch is skipped. Release
builds of `origin/main` (before) and of the change (after), median of 5
runs, alternating, mains power, 1-minute load 4-5, no sleep during a
run.

| Step | jj before | jj after | Git tree clone |
|---|---|---|---|
| leaf repo (`layer-add`, first check-out) | 0.21 + 0.10 s | 0.21 + 0.10 s | 0.30 s |
| middle repo | 0.25 s | 0.22 s | 0.24 s |
| crate | 0.42 s | 0.39 s | 0.37 s |
| leave the crate | 0.17 s | 0.15 s | 0.21 s |
| org layer, after the leave | 0.27 s | 0.21 s | 0.15 s |
| trees read by the org enter | 15,190 (5 walks) | 3,040 (1 per directory) | - |
| local blobs after the org enter | 801 | 801 | 801 |

The Git column is from the runs above. The view tree ID, the workspace
files and the `jj layer-ls` output are the same before and after.
DHHwasRight: each enter and leave is 0.03-0.04 s faster (org layer
0.22 s before, 0.19 s after).

Update 2026-12-30: incremental view after an `include` or `sealed`
change (`docs/jj.md` §8.6.5). A check-out of a commit that changes an
`include`, `slots`, `dropins` or `sealed` entry now patches the view at
the paths of the layers that enter or leave the closure and at the
contributions that the change can make valid or invalid. An added or
removed `LAYER.toml`, a closure change in a remapped view and the path
limit still build the full view. New `scripts/jj-tree.nu` steps: the
leaf repo includes another layer, then a `sealed` path, then a check-out
back. Release builds of `origin/main` (before) and of the change
(after), median of 10 runs each (5 pairs in each order), mains power,
1-minute load 6.3-8.7, no sleep during a run.

| Step | jj before | jj after |
|---|---|---|
| check-out: the leaf repo includes another layer | 0.31 s (full) | 0.28 s (201 paths) |
| check-out: a `sealed` path of the leaf repo | 0.12 s (full) | 0.10 s (1 path) |
| check-out back to `main@origin` | 0.14 s (full) | 0.11 s (201 paths) |
| first check-out, enters, leave, org enter | 0.10-0.41 s | same, within ±0.02 s |

DHHwasRight: 0.11 / 0.11 / 0.10 s before, 0.10 / 0.10 / 0.09 s after;
no other step changed beyond the noise. The Git tree clone needs no
change: its post-checkout refresh recomputes the closures and the cone,
and Git updates only the entries that change.

## Josh on a real repo with history, 2026-12-31

`mise run josh-real` (`scripts/josh-real.nu`) serves the DHHwasRight
monorepo through josh-proxy 26.12.4: the snapshot (2 commits) and the
history variant (`dhh-fixture.nu --history`: the real history of the 11
repos, 1,328 commits). Median of 5 runs, 1-minute load 8.2-12.0, no run
crossed a sleep. Full tables, setup and limits: `docs/josh.md` §10.

| Step, history variant | org (79 parts) | jt (1 part) | brocanth (68 parts) | crate (1 part, 106 commits) | brocanth-cli (56 parts, 977 commits) |
|---|---|---|---|---|---|
| josh-filter CLI, first filter | 1.82 s | 0.14 s | 1.72 s | 0.22 s | 1.42 s |
| josh-filter CLI, again | 0.03 s | 0.03 s | 0.04 s | 0.04 s | 0.04 s |
| Clone, empty proxy cache | 3.37 s | 2.26 s | 3.33 s | 2.35 s | 4.04 s |
| Clone, warm | 0.67 s | 0.52 s | 0.66 s | 0.58 s | 1.23 s |
| Fetch after 1 upstream commit | 0.75 s | 0.65 s | 0.74 s | 1.25 s | 0.62 s |
| Push 1 commit with the hook | 1.23 s | 0.99 s | 1.16 s | 1.03 s | 1.48 s |

- The first filter costs 0.11-1.37 s per 1,000 upstream commits. The
  cost grows with the number of filter parts, not with the commits that
  the layer keeps. The snapshot filters all take 0.09-0.11 s.
- A warm clone, a fetch and a push cost about the same on the snapshot
  and on the history: the upstream fetch (0.25-0.33 s per request) and
  the pack set the time.
- A new mapping (one more `include`) on a warm proxy: the push of the
  `LAYER.toml` change takes 0.94 s, the first clone of the new filter
  0.68 s. 51 of 79 filters change; a clone that moves to the new filter
  gets new commit IDs and must rebase its local commits (0.04 s here).
- josh-proxy cache after one layer: mirror 29 MiB, overlay up to 34 MiB,
  sled cache up to 4.5 MiB.
- The history shape (`dhh-fixture.nu --interleaved`, `docs/josh.md`
  §10.3.1): the same 1,317 repo commits on one interleaved mainline,
  where each commit carries all repos and changes one. Run next to the
  merge-chain variant, layer by layer, 2026-12-31 20:13-21:03 UTC.
  Only the org filter costs more: 2.03 s against 1.69 s (+20%; the
  min-max ranges do not overlap). Its 78 excludes now apply to a full
  `DHHwasRight` tree on each commit. The other filters take the same
  time (jt 0.13-0.14 s, brocanth 1.66-1.70 s, brocanth-cli 1.35-1.36 s),
  and they give the same filtered commit IDs, so clones, fetches,
  pushes and the new mapping move the same objects and differ only by
  noise.

## Tree clone and history depth, 2027-01-01

Question: how does a tree clone (`git clone --filter=blob:none`) grow
with the number of commits? The sections above measure 1M files in one
commit. A blob:none clone also downloads every commit and every tree of
all history (spec §7.5).

`mise run tree-history` (`scripts/tree-history.nu`) generates the tree
of `mise run tree-scale` (5,001 layers, 1,000,003 files). Then it adds N
synthetic commits on one linear branch. For each N, it measures a
`layer clone` over file://.

### Method

The design came from 4 reviewers (2 with the repo, 2 with a brief
only). This run uses the recommendations that they agreed on:

- History shape. 98% of the commits change min(U, U) files (U uniform
  in 1..10, mean 3.85) in one layer. 2% are wide changes: 50-500 files,
  each in its own layer draw. For 80% of the draws, the layer is Zipf
  (s = 1) over a fixed permutation of the layers; for 20%, uniform.
  Each file change is 75% modify, 15% add and 10% delete. 1 commit in
  1,000 adds a new layer. Each random number comes from a SHA-256 of
  the seed, the commit number and a counter. The same seed gives the
  same commit IDs (N = 0: `22bfcc4`, N = 100k: `e4b8264`).
- Not in the model: merges, renames, many branches, tags, large files.
  Blob size does not matter here: the clone has no blobs.
- Upstream. The history grows step by step in one bare repo. After each
  step: `git repack -adfb --depth=50 --window=250` and `git
  commit-graph write --reachable`, as a server with bitmaps does. A
  smaller N uses the same history: a separate bare repo gets only the
  objects of that prefix (`git push`), then the same repack. (The
  script default is now `--window=10` with `pack.threads=2`, to keep
  the load of a shared machine low; pass `--window 250` to repeat this
  run.)
- Bytes are the main result. They do not change between runs, so the
  script measures them once per N, on the clone as `layer clone` leaves
  it.
- Times: median of 5 runs (3 for N >= 30k), with min and max. Before
  each timed step, the script checks the 1-minute load (over 12: wait)
  and the free disk (under 55 GB: stop). The script discards a run when
  the machine slept during it (`kern.waketime` changes). No run in the
  tables was discarded; an earlier run that crossed a sleep was thrown
  away completely. `git fetch` and `git merge` run with
  `maintenance.auto=false` and `gc.auto=0`.
- Fit: the cost per commit comes from the differences between two N,
  not from the N = 0 intercept. Time has its own fit.
- jj steps only at the smallest and the largest N: their cost is a
  working-copy cost, not a history cost.
- The threshold for a server-side store was set before the run: a clone
  of more than 5 GB (about 7 minutes at 100 Mbit/s), or a fetch and
  merge of one commit of more than 30 s.

Runs: 2027-01-01 21:01-21:29 CET, mains power, 1-minute load 8.1-11.9,
Git 2.56.1, the release `layer` of `main` (`e9c137f`).

### Size

`.git` of the clone as cloned: one pack, its `.idx` and `.rev`, the
index and `.git/layer-index`. Commit and tree bytes: the sum of
`%(objectsize:disk)` by type (after deltas).

| N commits | `.git` | commits | trees | tree bytes | `.idx` + `.rev` | upstream |
|---|---|---|---|---|---|---|
| 0 | 33.8 MB | 114 B | 91,002 | 30.6 MB | 2.9 MB | 108 MB |
| 1,000 | 36.4 MB | 0.24 MB | 109,373 | 32.3 MB | 3.5 MB | 112 MB |
| 3,000 | 43.6 MB | 0.71 MB | 162,265 | 37.2 MB | 5.3 MB | 121 MB |
| 10,000 | 66.2 MB | 2.34 MB | 322,266 | 52.9 MB | 10.6 MB | 150 MB |
| 30,000 | 127.9 MB | 7.04 MB | 772,962 | 94.8 MB | 25.7 MB | 231 MB |
| 100,000 | 343.2 MB | 23.4 MB | 2,396,715 | 239.5 MB | 79.9 MB | 509 MB |

Cost per commit, from the differences:

| N range | new trees | tree bytes | root | `org` | layer trees | lower trees | commit | `.git` |
|---|---|---|---|---|---|---|---|---|
| 0-1k | 18.4 | 1,724 B | 39 B | 151 B | 151 B | 1,383 B | 239 B | 2,584 B |
| 1k-3k | 26.4 | 2,477 B | 39 B | 278 B | 236 B | 1,923 B | 237 B | 3,592 B |
| 3k-10k | 22.9 | 2,231 B | 39 B | 249 B | 201 B | 1,742 B | 233 B | 3,227 B |
| 10k-30k | 22.5 | 2,099 B | 39 B | 236 B | 195 B | 1,628 B | 235 B | 3,087 B |
| 30k-100k | 23.2 | 2,066 B | 39 B | 230 B | 203 B | 1,595 B | 234 B | 3,075 B |

- From 10k on, the cost per commit is constant: 3.08 KB of `.git`.
  Of this, 2.07 KB are trees (23.2 new tree objects), 234 B the commit
  and 0.77 KB the `.idx` and `.rev` entries (32 B per object).
- The wide `org` tree (3,000 entries, 70 KB) costs only 230 B per
  commit. Its delta holds the changed entry. A full copy comes back
  only at the end of a delta chain (depth 50).
- Most bytes are in the small trees below a layer (`src` and
  `src/d<k>`, 16 and about 12 entries): 1.6 KB per commit. Pack deltas
  do not help much on a tree of a few hundred bytes. So the cost grows
  with the number of directories that a commit touches, not with the
  width of the trees.
- `git repack -ad` of the clone saves less than 0.3%.
- Sensitivity: at 10k, a clone of the upstream before its repack (7,000
  of the commits in fast-import packs) has 67.0 MB of trees, not
  52.9 MB. A server that does not repack sends about 2 KB more per
  commit.

### Time

Median (min-max), seconds.

| Step | 0 | 1k | 3k | 10k | 30k | 100k |
|---|---|---|---|---|---|---|
| `layer clone` | 1.13 (1.01-1.24) | 1.20 (1.14-1.33) | 1.85 (1.76-1.95) | 2.89 (2.82-2.99) | 6.76 (6.40-6.99) | 25.57 (24.84-27.24) |
| enter a leaf repo (`org/r1`) | 0.44 (0.33-0.49) | 0.30 (0.25-0.35) | 0.30 (0.26-0.41) | 0.27 (0.26-0.28) | 0.25 (0.24-0.36) | 0.38 (0.38-0.74) |
| enter a middle repo (`org/r3`) | 0.29 (0.26-0.45) | 0.26 (0.25-0.27) | 0.31 (0.24-0.43) | 0.23 (0.23-0.25) | 0.23 (0.23-0.24) | 0.31 (0.27-0.38) |
| `git status`, first after the enter | 0.02 | 0.02 | 0.03 | 0.02 | 0.02 | 0.02 |
| `git status` (warm) | 0.04 | 0.03 | 0.03 | 0.03 | 0.03 | 0.03 |
| `git log -1` | 0.01 | 0.01 | 0.01 | 0.01 | 0.01 | 0.02 |
| `git log -3 -- org` | 0.01 | 0.01 | 0.02 | 0.01 | 0.01 | 0.02 |
| `git fetch`, 1 upstream commit (3 files) | 0.09 | 0.08 | 0.07 | 0.07 | 0.08 | 0.15 (0.12-0.21) |
| `git merge --ff-only` of it (post-merge hook) | 0.09 | 0.08 | 0.08 | 0.08 | 0.08 | 0.09 |

- Only the clone grows with history. Enter, status, `git log` and the
  fetch and merge of one commit stay at 0.01-0.4 s up to 100k commits.
  They read the HEAD tree and the diff of two trees, not old commits.
- The clone has a fixed part (1.1 s at N = 0). The rest grows with an
  exponent of 0.7 (3k-10k), 1.05 (10k-30k) and 1.2 (30k-100k): 24.5 s
  at 100k. `git clone` counts, sends and indexes 2.4M objects there.
- A fetch of one commit writes 74 KB to disk. This is the size of the
  `org` tree (70 KB): `index-pack --fix-thin` stores the base of the
  thin delta in the new pack.

jj (`jj layer-add` and enter in a jj layer workspace,
`scripts/jj-tree.nu`, one run each):

| Step | N = 0 | N = 100k |
|---|---|---|
| partial fetch (Git, no blobs) | 0.76 s | 21.23 s |
| `jj git init --colocate` | 0.26 s | 1.31 s |
| `jj layer-add org/r1` + first check-out | 0.37 + 0.12 s | 0.30 + 0.12 s |
| `jj layer-enter org/r3` | 0.34 s | 0.29 s |
| `jj layer-ls` at the top (median of 5) | 0.04 s | 0.03 s |
| `jj layer-leave org/r3` | 0.15 s | 0.13 s |

jj has the same shape. The fetch grows with history, `jj git init`
imports the commits (1.3 s at 100k), and the layer steps stay flat.

### Growth formula and extrapolation

For this tree (1M files, 5,001 layers, depth 5) and this history:

    .git(N)  = 33.8 MB + 3.08 KB × N            (within 2.5% at each measured N)
    trees(N) = 91,000 + 23.2 × N
    clone(N) = 1.1 s + 24.5 s × (N / 100k)^p    (file://, this laptop; p = 1.0-1.2)

| N commits | `.git` | tree objects | `layer clone`, file:// | transfer at 100 Mbit/s |
|---|---|---|---|---|
| 100k (measured) | 343 MB | 2.4 M | 26 s | 27 s |
| 1M | 3.1 GB | 23 M | 4-7 min | 4 min |
| 10M | 31 GB | 232 M | 41 min-1.7 h | 41 min |

This is an order-of-magnitude estimate: 10M is 100× the largest N. It
does not cover wider or deeper trees (a Google tree has 10-15 levels,
not 5), more files or directories per commit, merges, renames, many
refs, or the CPU of a shared server. Each of these adds bytes per
commit. A new tree object costs about 90 B here. A history that touches
3× the directories per commit costs about 9 KB per commit.

tree:0 is not measured at this scale. During the run, the free disk
fell under 55 GB (other work on the machine), and the script stopped
before the `--filter=tree:0` steps. A functional run on a small tree
(30 repos, 10,000 files, 300 commits) shows the two arms that the
script measures:

- Plain Git (`git fetch`, then `git merge`): the fetch gets the commit
  only. The merge needs the new HEAD tree. Git's lazy fetch asks for it
  with `--filter=blob:none` and no haves, so the server sends all trees
  of HEAD again (336 KB on the small tree, 1 request).
- `git fetch --filter=blob:none` in the tree:0 clone: the server sends
  only the changed trees against the commits that the clone has (4 KB),
  and the merge fetches nothing.
- `git log -3 -- org` in the tree:0 clone: 2 lazy fetches of all HEAD
  trees (674 KB).

Derived from the sizes above (not measured): a tree:0 clone of this
repo holds about 266 B per commit (commit and index entry; 0.27 GB at
1M commits) and one set of HEAD trees (30.6 MB). Each plain update
costs one more set of 30.6 MB, for any N. A tree:0 clone does not grow
with the trees of history, but each read of an old tree is one request
to the server. A server-side store removes this trade-off.

### Decision

The measured part is clear: the fetch and merge of one commit stay
under 0.2 s up to 100k commits, so only the clone size can cross the
threshold. On this history shape, the clone passes 5 GB at about 1.6M
commits. With 3× the directories per commit, it passes 5 GB at about
0.5M commits. Recommendation (the reviewers agreed):

- Up to about 0.5M commits at 1M files: the tree clone is fine. The
  clone is 1.6 GB or less, and the daily commands do not depend on
  history.
- From about 0.5-1.5M commits: prepare the server-side store (jj-server,
  PLAN.md §5 question 14), or a first clone that is not a full blob:none
  clone (a bundle to seed it, or tree:0 with blob:none fetches).
- Google size (tens of millions of commits, billions of files): the
  tree clone does not fit (31 GB of trees and commits at 10M commits on
  a 1M-file tree, more on a wider tree). jj-server is necessary.
