# Requests to jj maintainers (drafts)

Date: 2026-12-26. Status: drafts. Nothing is posted yet. Each item names
the limit in `docs/jj.md` §5 and the workaround that `jj-layer` uses with
jj 0.48.0.

Before you post: search the jj issues and discussions for each topic, and
link to the existing thread if there is one. Sparse patterns v2 has a
design doc (`docs/design/sparse-v2.md` in jj), so request 1 goes as a
comment there, not as a new issue.

## 1. Per-workspace projection in the View (sparse patterns v2)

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

Workaround today: `layer_state` in `.jj/working_copy/`. A layer switch
needs a new workspace.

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
