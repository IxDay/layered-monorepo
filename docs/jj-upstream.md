# Requests to jj maintainers (drafts)

Date: 2026-12-26, corrected 2026-12-28. Status: drafts. Nothing is
posted yet. The owner posts them himself (PLAN.md §5, question 8). Each
item names the limit in `docs/jj.md` §5 and the workaround that
`jj-layer` uses with jj 0.48.0.

Before you post: search the jj issues and discussions for each topic, and
link to the existing thread if there is one. Sparse patterns v2 has a
design doc (`docs/design/sparse-v2.md` in jj), so request 1 goes as a
comment there, not as a new issue.

## 1. Per-workspace projection in the View (sparse patterns v2), nice-to-have

Limit 4. The layer of a workspace lives in our own `layer_state` file, so
`jj undo` does not undo a layer switch, and `jj op log` does not show it.

Draft:

> We build a custom `WorkingCopy` (`jj-layer`, built on
> `cli/examples/custom-working-copy`) that shows a computed projection of
> the commit tree: a subset of paths, some remapped (a directory shown at
> the workspace root), and some replaced by files from other paths. The
> working copy maps each edit back to the full tree.
>
> The sparse patterns v2 design stores the patterns in the View, so a
> change is an operation. Our projection has the same need, but it is not
> a list of patterns: it is a small opaque value (a layer ID and a remap
> flag) that the working copy interprets.
>
> Request: let a working copy store an opaque per-workspace value in the
> View, next to the working-copy commit, for example
> `View::set_wc_metadata(workspace, bytes)`, and give it to the working copy
> on check-out and snapshot. Sparse patterns v2 could use the same slot.
> Path remapping, which v2 lists as future work, is one user of it.

Status 2026-12-27: solved without a jj change. The layer now lives in an
operation attribute (`jj-layer:<workspace>`), the working copy reads it
in `finish`, and `jj layer-switch` is undoable (`docs/jj.md` §5 item 4).
This request is now a nice-to-have: a View slot would remove three
fragile parts (parsing operation descriptions, rewriting `@` on a switch,
and `finish` as the only hook).

## 2. A user-facing message from a snapshot

Limit 1. A working copy cannot refuse an edit with a user error. Every
`SnapshotError` prints as "Internal error" (exit 255).

Draft:

> A custom working copy refuses some edits (for example, an edit of a
> read-only file). jj 0.48 has no user-error variant in `SnapshotError`,
> and no `UntrackedReason` with a message. We now keep the path out of the
> snapshot and report it as `FileNotAutoTracked`, but jj prints no reason,
> so we write our own warning to stderr. That bypasses `--quiet` and the
> UI formatting.
>
> Request, one of:
> - `UntrackedReason::Refused { message: String }`, printed by jj-cli
>   like the other reasons; or
> - a way for a working copy to return warnings with `SnapshotStats`,
>   which jj-cli prints through `Ui`.

Workaround today: our own warning on stderr, plus `FileNotAutoTracked`.
`jj layer-restore` clears a refused edit.

## 3. A public entry point for `jj log`

Limit 8. `jj layer-log` must run `jj log` with a computed revset.
`jj_cli::commands::log` is private, so `jj-layer` runs its own binary
again as `jj log -r <revset>`.

Draft:

> A custom binary built with `CliRunner::add_subcommand` wants to call a
> built-in command with changed arguments (here: `jj log` with an extra
> revset). Request: make the built-in command functions (or a
> `run_builtin(args)` helper on `CommandHelper`) public, so a subcommand
> does not need to run the binary again.

Workaround today: run the same binary again. All arguments pass through.

## 4. Parallel file writes in `TreeState::update`

Not a limit of the layer working copy, but its largest remaining cost:
a switch to a far commit (`jj new` or `jj edit`) writes, changes and
removes files on one thread. With stock jj, a first check-out at 1M
files (a view of 385k files) took 591-780 s wall (`docs/phase4.md`
§3.4, `docs/jj.md` §7.7, §7.9). Our first check-out is already parallel
(`crates/jj-layer/src/par_checkout.rs`, 101 s with 8 threads, macOS and
Linux), but it covers only a new, empty workspace. A switch stays with
jj's update (`docs/phase4.md` §3.4, "Not built: a parallel switch").

Draft:

> On a large sparse or custom working copy, a check-out or a switch is
> bound by file creation, which jj-lib 0.48 does on one thread. A
> micro-benchmark on APFS (40k files of synthetic sizes, 60 B and 4 KB)
> wrote 2.8-7.8x faster with 4-12 threads; the gain flattens at about 8
> threads. That benchmark ran in a shell, so the numbers are an upper
> bound. Our own parallel writer for the first check-out of an empty
> workspace cut 591 s to 101 s at 1M files.
>
> Request: write, change and remove files on a bounded thread pool in
> `TreeState::update` (used by `check_out` and a switch), after the
> directories exist. The file states are already collected per path, so
> the order of writes does not change the result. We can measure a patch
> on our 1M-file test repo (`scripts/jj-scale.nu`).

Workaround today: our parallel first check-out for a new workspace, and
`jj layer-add --from <workspace>`, which clones a clean workspace with
`clonefile(2)` on macOS (7-8x faster, `docs/jj.md` §7.8). A switch with
watchman costs 5-13 s for 20,000 files at 1M (`docs/jj.md` §7.7).
