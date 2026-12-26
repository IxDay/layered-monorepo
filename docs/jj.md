# Phase 3, spike 1: a live layer view with a jj working copy, 2026-12-09

Question: can a custom jj working copy show the model B view of a layer
(spec §4.3) as a live directory, and map each edit back to the correct
repo path? Josh failed this for new, deleted and whited-out contributions
(`docs/josh.md` §4, B5-B8), and lost one edit with no error (B6).

Short answer: **yes.** Every case works, B5-B8 and B6 included. After each
snapshot, the files on disk are equal to `layer view <L>` of the new
commit. Edits that the spec does not allow are refused, and nothing is
lost. The jj API (0.48.0) did not block any part of the spike. The limits
are in §5.

## 1. Setup

| Item | Value |
|---|---|
| jj | `jj-lib` and `jj-cli` 0.48.0, pinned with `=0.48.0` in `crates/jj-layer/Cargo.toml`. 0.48.0 is the latest release; it has all the API the spike needs. The pin is exact because the working-copy traits change between releases. |
| Binary | `jj-layer`: the stock jj CLI plus one working-copy type (`layer`) and the commands `layer-add [--remap]`, `layer-override`, `layer-whiteout`, `layer-rebase`, `layer-restore`, `layer-diff`, `layer-status`, `layer-file-show` and `layer-log`. Same pattern as jj's `cli/examples/custom-working-copy`. No stock `jj` binary is needed, so `mise.toml` has no jj entry. |
| Mapping | `layer::writeback::write_back` (`src/writeback.rs`), a pure function. Remap: `layer::remap::Remap` (`src/remap.rs`), also pure. |
| Working copy | `crates/jj-layer/src/wc.rs` |
| Tests | `tests/writeback.rs` (mapping, 25 tests), `tests/remap.rs` (remap, 7 tests), `crates/jj-layer/tests/e2e.rs` (jj end to end, 42 tests). All run in `mise run ci`. |

To repeat:

```sh
mise run ci                                  # all tests
mise x -- cargo build -p jj-layer            # builds target/debug/jj-layer
J=$PWD/target/debug/jj-layer
mise x -- nu fixtures/build.nu /tmp/x/fixture
cd /tmp/x && $J git clone --no-colocate fixture mono
cd mono && $J layer-add ../ws product        # a workspace for one layer
cd ../ws && $J new main                      # check out: disk = layer view
```

## 2. Write-back rules

`write_back(repo, L, edits)` takes the repo tree that the view came from
and the edits of the view (path -> new blob, or deleted). It returns repo
changes, or refusals. A change in `<S>/.layer/` of another writable layer
S is allowed: spec §3.3 lets a commit change the own files and the
`.layer/` directory of each writable layer. The rules, first match wins:

| Edit in the view of L | Repo change |
|---|---|
| Path under `<owner>/.layer/` | Refused, E9. The view does not show it (same rule as `Repo::view`). A `.layer` directory deeper in a layer is a normal own file. |
| Path outside the closure of L | Refused, E1. |
| Edit of an own file of layer O | O writable: write the file in O (explicit copy-on-write). O read-only: refused, E9. |
| Edit of an override of S back to the exact lower content (no other contribution) | Delete `<S>/.layer/tree/<p>` and its record, as for a delete. |
| Edit of an override, slot fill or drop-in of layer S | S writable: write `<S>/.layer/tree/<p>`. The `base` of an override does not change, so a stale override stays stale (W1). S read-only: refused, E9. |
| Delete of an own file of a writable layer | Delete the file. |
| Delete of an own file of a read-only layer | Refused, E9 (decision 2026-12-09). No implicit whiteout. |
| Delete of an override of S | Delete `<S>/.layer/tree/<p>` and its record. The next lower file shows again. |
| Delete of a slot fill or drop-in of S | Delete `<S>/.layer/tree/<p>`. A slot default shows again. |
| New file at a path that S whited out | Remove the whiteout record of S. If the content equals the lower file and no other contribution exists, stop. Else write `<S>/.layer/tree/<p>`, plus an override record (not for a slot). |
| New file at a slot, or in a drop-in directory, of a lower layer | Drop-in or slot fill of L: write `<L>/.layer/tree/<p>`. |
| New file in a writable layer | A new own file. |
| New file in a read-only layer, outside a drop-in directory | Refused, E4. |

Decision on explicit copy-on-write (spec §2): an edit never creates an
override. An edit of a writable lower file goes to that file, as the spec
says. An edit of a read-only file is refused. To fork a read-only file,
use `jj layer-override <path>` (§5, item 3). Decision (Max, 2026-12-09): a
delete of a read-only file is refused (E9), the same as an edit. A delete
never creates a whiteout. To hide a lower file on purpose, use
`jj layer-whiteout <path>` (§5, item 3). A delete of a file of a writable
lower layer deletes that file.

`sealed` limits contributions only (spec §2). The owner, or a layer for
which the owner is writable, edits or deletes a sealed file in place
(test `sealed_file_of_writable_layer_is_edited_in_place`). Each repo
change keeps the file mode of the view path it came from (test
`same_content_keeps_each_file_mode`).

A `contrib.toml` that becomes empty is deleted. A rewritten
`contrib.toml` is serialized again with `toml`, so comments in it are lost.

## 3. Results per case

All cases use the fixture (`fixtures/build.nu`) and the view of
`product`. "Mapping" is a test in `tests/writeback.rs`; "jj" is a test in
`crates/jj-layer/tests/e2e.rs`. Each jj test also checks that the files on
disk equal `layer view product` of the new commit
(`assert_disk_is_view`).

| Case | Josh result | jj result | Evidence |
|---|---|---|---|
| B0 check-out = view | Same tree | **Works.** 12 files, same content. | jj `b0_check_out_shows_the_view` |
| B1 edit an override | Works | **Works.** `M platform/.layer/tree/core/config.yaml` | mapping `b1_...`, jj `b1_b2_b3_...` |
| B2 edit a slot fill | Works | **Works.** `M product/.layer/tree/core/branding/logo.txt` | mapping `b2_edit_slot_fill`, jj `b1_b2_b3_...` |
| B3 edit a drop-in | Works | **Works.** `M product/.layer/tree/core/conf.d/20-product.conf` | mapping `b3_edit_dropin`, jj `b1_b2_b3_...` |
| B4 edit a read-only lower file | Wrong: lands in `core` | **Refused** with E9. jj prints a warning on each command (exit 0). The edit stays on disk and out of the commit. Allowed edits of the same snapshot land. A check-out puts back the view. | mapping `b4_...`, jj `b4_...`, `refused_edit_...` (3 tests), `allowed_edit_lands_next_to_a_refused_one` |
| B5 new file in a lower drop-in dir | Wrong: lands in `core` | **Works.** `A product/.layer/tree/core/conf.d/30-new.conf`, kind `dropin` | mapping `b5_...`, jj `b5_...` |
| B6 re-create a whited-out file | **Lost silently** | **Works.** Whiteout removed, override added in `product`. Same content as the lower file: only the whiteout is removed. | mapping `b6_...` (2 tests), jj `b6_...` |
| B7 delete an override | Dangling record, E8 | **Works.** Tree file and record deleted, `layer check` clean, lower file back on disk. A second delete is refused (E9): `core` is read-only. | mapping `b7_...`, jj `b7_...` |
| B8 delete a slot fill | Path vanishes | **Works.** Default `core/branding/logo.txt` back on disk. | mapping `b8_...`, jj `b8_...` |
| B9 stale override | Not visible in the clone | **Visible.** jj shows the whole history, and `layer check` on `@` gives W1. An edit keeps the base. | mapping `b1_...`, jj `b1_b2_b3_...` (`check == [W1]`) |
| B10/B13 filter changes with contributions | Needs a stored filter per commit | **Not needed.** The view is built from the tree of each commit at check-out. | jj `commit_and_new_keep_the_view` (`new main`, `undo`) |
| B12 hook false E9 | False E9 | **Not needed.** The working copy refuses at snapshot, with the view-to-repo map. | jj `b4_...` |
| Delete of a read-only lower file | n/a | **Refused**, E9, with a warning. No implicit whiteout. A check-out (`jj abandon`) puts the file back. | mapping and jj `delete_read_only_lower_file_is_refused` |
| Sealed (read-only layer, E9), E1, E4, `.layer/` paths | n/a | **Refused.** | mapping `delete_sealed_file_of_read_only_layer_is_refused`, `new_file_outside_...`, `layer_dir_and_outside_...` |
| Contribution of a read-only layer | n/a | **Refused**, E9. | mapping `edit_contribution_of_read_only_layer_is_refused` |
| B11 unordered contributions (E6) | Later one wins silently | **Not tested.** The view shows the lower file, so an edit is handled as an edit of that file. | — |

Command output from a manual run (edits of B1, B5, B6 and B8 together,
then B4):

```
$ printf 'log: none\n' > core/config.yaml; echo n=1 > core/conf.d/30-new.conf
$ echo back > core/legacy.txt; rm core/branding/logo.txt
$ jj-layer diff --summary
M platform/.layer/tree/core/config.yaml
M product/.layer/contrib.toml
D product/.layer/tree/core/branding/logo.txt
A product/.layer/tree/core/conf.d/30-new.conf
A product/.layer/tree/core/legacy.txt
$ cat core/branding/logo.txt
default logo
$ echo x > core/conf.d/10-core.conf; jj-layer diff --summary
Warning: Layer product refused these edits. They are not in the commit:
  E9 core/conf.d/10-core.conf: core is read-only in this view
Hint: Run `jj layer-restore` to put back the view at these paths, or undo the edits by hand. Both `jj layer-restore` and a check-out keep a copy of each refused file in .jj/working_copy/refused/.
M platform/.layer/tree/core/config.yaml
...
```

## 4. How the working copy works

- The commit tree is the whole repo, as in Phase 1. Only the working copy
  is a view. So history, change IDs, conflicts, `jj git push` and other
  workspaces stay normal jj (push not tested here).
- jj's own `TreeState` (the engine of the local working copy) tracks the
  **view** tree on disk. The spike adds no file-system code.
- `check_out(commit)`: read the commit tree, load the `layer` model, build
  the view tree (each view path points to the blob of its source path),
  and call `TreeState::check_out(view)`.
- `snapshot()`: call `TreeState::snapshot()`, diff the view of the repo
  tree against the disk tree, call `write_back`, and write the repo
  changes into the commit tree with `MergedTreeBuilder`. Then build the
  view of the new commit tree. If it differs from the disk (B7, B8), keep
  it as a pending view. `finish()` runs after jj commits the operation: it
  calls `TreeState::check_out` with the pending view to show the uncovered
  lower files, then saves the state. So disk = view after each command,
  except at refused edits.
- Refused edits: the snapshot keeps them out of the commit and maps the
  other edits on their own. The disk tree keeps the refused content, the
  stored view does not, so each snapshot finds and reports the refusal
  again. A check-out writes the view over refused edits, after it copies
  each refused file to `.jj/working_copy/refused/`.
- A commit that does not have the layer (for example `jj new root()`)
  has an empty view; edits there are refused. `layer-add` refuses an
  unknown layer before it creates anything.
- `reset` and `recover` build the view tree and call the same methods of
  `TreeState`. Sparse patterns go to `TreeState` and apply to view paths.
- State: jj's `tree_state` file (view tree and file stats) plus our
  `layer_state` file (layer ID, remap flag, operation ID, workspace name,
  repo tree ID, view tree ID) in `.jj/working_copy/`. A state file without
  the remap line (from before remap) loads as no remap.

jj API surface used:

| API | Use |
|---|---|
| `working_copy::{WorkingCopy, LockedWorkingCopy, WorkingCopyFactory}` | The working copy. All methods are implemented. |
| `local_working_copy::{TreeState, TreeStateSettings}` | Disk state of the view tree: `init`, `load`, `snapshot`, `check_out`, `reset`, `recover`, `set_sparse_patterns`, `save`. |
| `merged_tree::MergedTree` (`entries`, `diff`, `tree_ids`), `merged_tree_builder::MergedTreeBuilder` | Read the repo tree, diff view trees, write trees. |
| `store::Store` (`read_file`, `write_file`, `empty_merged_tree`) | Blobs of `LAYER.toml`, `contrib.toml` and `.layer/tree/`; new `contrib.toml`. |
| `lock::FileLock` | Working-copy lock, as in `LocalWorkingCopy`. |
| `workspace::Workspace::init_workspace_with_existing_repo` | `jj layer-add`. |
| `jj_cli::cli_util::CliRunner` (`add_working_copy_factories`, `add_subcommand`) | The binary. |
| `WorkspaceCommandHelper` (`parse_file_path`, `check_rewritable`, `start_transaction`), `MutableRepo::rewrite_commit`, `dyn WorkingCopy::downcast_ref` | `jj layer-override` and `jj layer-whiteout` (`crates/jj-layer/src/cmd.rs`). |
| `MergedTree::merge` (3-way merge of three trees, with labels), `MergedTree::path_value` | `jj layer-rebase`: the text merge, and a conflict as a first-class value. |
| `WorkspaceCommandHelper` (`parse_file_patterns`, `start_working_copy_mutation`, `maybe_snapshot`), `LockedWorkspace::finish`, `CommandHelper::string_args` | `jj layer-restore` and `jj layer-log`. |

## 5. Limits found

1. **A refusal is a warning, not an error (fixed after the spike).** Before,
   a refused edit failed the snapshot: jj-cli printed it as "Internal error"
   (exit 255) and each command failed until the user reverted the file by
   hand. jj 0.48 renders every `SnapshotError` as an internal error, and
   no variant is a user error. So the snapshot no longer fails. It keeps
   the refused edits out of the commit, lets the allowed edits land, and
   reports each refusal again on each command until it is gone. Details:
   - The warning goes to stderr in jj's format. jj-cli has no channel for
     a working-copy message, and `UntrackedReason` has no fitting variant
     (`FileTooLarge` prints a size; `FileNotAutoTracked` prints nothing).
   - The snapshot also reports a refused file as `FileNotAutoTracked`, so
     `jj status` lists it under "Untracked paths".
   - A check-out (`jj abandon`, `jj new`, `jj commit`, `jj restore` that
     rewrites `@`) puts back the view at refused edits. It first copies
     each refused file to `.jj/working_copy/refused/` and prints the paths,
     so nothing is lost.
   - `jj restore <path>` alone does not put back the lower content: `@`
     equals its parent at that path, so jj prints "Nothing changed." and
     does not check out. **Fixed (2026-12-26):** `jj layer-restore
     [<path>...]` writes the view of `@` over the refused edits at the
     given paths (all refused edits when no path is given). It first
     copies each user file to `.jj/working_copy/refused/` (the same
     helper as the check-out), then takes the working-copy lock, writes
     the view files (or removes a file that the view does not have), and
     snapshots again. A deleted read-only file comes back. Allowed edits
     stay as they are. The paths are jj filesets, relative to the current
     directory.
   Tests: `b4_edit_of_read_only_lower_file_is_refused`,
   `refused_edit_warns_on_each_command_and_exits_zero`,
   `refused_edit_is_put_back_by_a_check_out`,
   `restore_puts_back_refused_edit_with_other_changes`,
   `allowed_edit_lands_next_to_a_refused_one`,
   `layer_restore_clears_a_refused_edit`,
   `layer_restore_brings_back_a_deleted_file`.
2. **Conflicted commits: DONE (2026-12-26).** Before, the working copy
   read only resolved tree values, so a check-out of a conflicted commit
   (for example after `jj rebase`) failed. Now a conflict is a
   first-class value in the view, as in jj (PLAN.md §2: a conflict never
   blocks a checkout). The rules:
   - **Content conflict.** A conflicted own file, or a conflicted
     contribution (`<S>/.layer/tree/<p>`), shows at its view path as the
     same jj conflict. `TreeState` writes it with conflict markers, as the
     local working copy does. An edit that keeps markers keeps a conflict
     at the repo path, with the new terms. A resolution writes the
     resolved file to the repo path, by the normal write-back rules (§2).
     So a conflict in a read-only layer shows in the view, but its
     resolution is refused (E9), the same as any edit of that layer.
   - **Metadata conflict.** A conflicted `LAYER.toml` or `contrib.toml`
     of a layer in the closure makes the view fail. The error names the
     file. The check-out stops before it changes the disk, so the
     workspace keeps the old view. The same applies to a conflicted
     `LAYER.toml` where one side deletes the file and the parent layer is
     in the closure: the sides do not agree on the owner of its files.
     Fix: resolve the file in a workspace without a layer working copy
     (`jj resolve`, or edit it there), then move the layer workspace to
     the resolved commit with `jj-layer --ignore-working-copy new <rev>`
     and `jj workspace update-stale`.
   - **Outside the closure.** A conflict of any kind in a layer outside
     the closure does not change the view.

   Why refuse metadata conflicts instead of using one side: the metadata
   decides the closure, the owners, the contributions and the override
   records. With one side, the view can show files from a layer that the
   other side removed, or hide a contribution that it added. A
   write-back that rewrites `contrib.toml` (B6, B7) would also drop the
   records of the other sides with no warning. A refusal loses nothing,
   and the fix is a normal jj resolve.

   How: `read_tree` keeps conflicted paths as `MergedTreeValue`s. The
   model sees each one as a file with a stand-in blob ID, so
   `layer::writeback` does not change: a conflict maps like a file. The
   model reports E7 for a conflicted override. The view tree has the
   terms and labels of the repo tree, so each conflict keeps its sides.
   `layer_state` stores conflicted trees as one `tree` line per term,
   plus the labels. Limit: when the view tree has fewer terms than the
   repo tree (two or more unrelated conflicts in the repo, and the view
   shows only part of them), an edit that keeps markers fails. A
   resolution works. `jj layer-override`, `jj layer-whiteout` and
   `jj layer-restore` read the tree the same way. Each one refuses a
   metadata conflict in the closure (`check_metadata`) before it writes,
   so a rewrite of a conflicted `contrib.toml` cannot start from an empty
   file. `jj layer-override` of a conflicted file is a user error:
   resolve the conflict first. `jj layer-restore` does not restore a
   conflicted view path.
   Tests: `conflict_in_a_contribution_shows_with_markers_and_resolves`,
   `conflicted_contrib_toml_refuses_the_view`,
   `conflict_outside_the_closure_does_not_change_the_view`,
   `layer_override_of_a_conflicted_file_is_refused`,
   `layer_commands_refuse_a_conflicted_contrib_toml`.
3. **Explicit override and whiteout from the view: DONE (2026-12-26).**
   The view hides `.layer/`, so a user cannot fork or hide a read-only
   file with an edit. `jj layer-override <path>` and
   `jj layer-whiteout <path>` do it on purpose (spec §4.5). The path is a
   view path, relative to the current directory. Each command snapshots,
   rewrites `@` in one transaction (undoable with `jj undo`), and the
   working copy then shows the new view. `layer override` and
   `layer whiteout` do the same in a plain Git working tree. All four use
   one pure plan, `layer::explicit::plan` (`src/explicit.rs`). Refusals
   (E1, E2, E4, E5, a second contribution of the same kind) are jj user
   errors (exit 1) and change nothing. Tests: `tests/model.rs`
   (`explicit_*`), `tests/cli.rs` (`whiteout_*`), and `crates/jj-layer/tests/e2e.rs`
   (`layer_override_*`, `layer_whiteout_*`). Changed 2026-12-26: the
   override copies what the view shows, not the file of the owner. When a
   middle layer overrides the path (for example `core/config.yaml`,
   overridden by `platform`), the new override of `product` starts from
   the `platform` content, and its record has `from = "platform"` and the
   blob of that content as `base`. Staleness follows `platform`, not
   `core` (spec §4.4). The B6 write-back (a new file at a whited-out
   path) writes the same kind of record. Records without `from` are old
   records and keep their meaning. Tests:
   `layer_override_copies_the_content_of_a_middle_override` (jj),
   `override_of_a_middle_override_follows_the_middle_layer` (Git).
4. **The layer is not in the operation log.** It is in `layer_state`, so a
   layer switch is not undoable. Sparse patterns v2 (patterns in the View)
   is not in jj 0.48.0. The `WorkingCopy` trait has no hook to store data
   in the View. This is the only item that needs a change in jj.
5. **Cost: DONE (2026-12-26) for daily work.** A snapshot with edits and
   a switch between commits now cost O(edits) in the layer code: they
   patch the view tree at the changed paths (§7.5). At 1M files they
   cost the same as a `status` without edits (the stock jj stat of the
   view), and memory stays below 200 MB. A change of a `LAYER.toml` or
   `contrib.toml` still builds the full view, from the directories of
   the closure only. The first check-out stays bound by file writes.
6. **Path remapping: DONE (2026-12-26), opt-in.** By default the view
   keeps real paths, as in Phase 1. `jj layer-add <dest> <layer> --remap`
   makes a workspace with the remapped view of spec §4.6: the own
   directory of the layer at the root, and each included layer at its
   layer ID. For `product` in the fixture: `LAYER.toml` and `main.txt` at
   the root, `core/`, `platform/` and `platform/web/` as before. The
   choice is a `remap` line in `layer_state`. The scheme is the scheme of
   a model A Josh filter (`::core/` keeps `core/`), so
   `layer josh-filter --remap <layer>` gives a Josh clone with the same
   paths (`docs/josh.md` §2).
   - **How.** `layer::remap::Remap` (`src/remap.rs`) is a pure map
     between view paths and repo view paths (the keys of `Repo::view`).
     `to_repo` checks that its result maps back, so the map is a
     bijection. The working copy maps at the edges: the view tree has
     remapped paths, so `TreeState`, the disk, `jj layer-restore`, the
     copies in `.jj/working_copy/refused/` and sparse patterns all use
     view paths. The snapshot maps each changed view path to its repo
     view path before `write_back`, and each refusal back to its view
     path. `jj layer-override` and `jj layer-whiteout` map their view
     path argument the same way.
   - **Errors, not loss.** An own path of the layer that collides with
     an included layer (`product/core/x` when `core` is in the closure)
     fails the view with an error that names both paths: `layer-add
     --remap` refuses it before it creates anything, and a check-out of
     such a commit fails and keeps the old disk. A view path with no repo
     path (for example `platform/web/x.txt` in a remapped `platform/web`
     workspace: the real directory of the layer is under the included
     `platform`) is refused as E1, with the same warning as other
     refusals; the file stays on disk and `jj layer-restore` removes it.
     A closure with the root layer `.` refuses the remap.
   - **View paths for changes: DONE (2026-12-26).** `jj layer-diff
     [-r REV | --from A --to B] [<path>...]` diffs the view trees of two
     commits (default: the parents of `@` against `@`). It takes the
     format options of `jj diff` and renders with jj's own
     `DiffRenderer`, so `--summary`, `--stat`, `--git`, `--color-words`
     and diff tools work. An override edit shows at `core/config.yaml`,
     not at `product/.layer/tree/core/config.yaml`; in a remapped
     workspace an own file shows at `main.txt`. `jj layer-status` shows
     the same summary for `@`, then the refused edits (disk differs from
     the view of `@`) and the conflicts of the view, each under its own
     heading. Path arguments are view paths. The view of `@` comes from
     the working copy; other commits build their view from the closure
     of the layer only (`read_tree`).
   - **Directory paths.** A view path argument can be a directory. In a
     remapped workspace, the directory of an included layer (`core`)
     maps to itself, and the root maps to the own directory of the
     layer. `jj layer-rebase .` rebases all contributions. A directory
     that holds own files and an included layer (`lib` for an included
     `lib/x`) has no repo path and stays an error.
   - **File content at view paths: DONE (2026-12-26).** `jj
     layer-file-show [-r REV] <path>...` prints the content of view paths
     in the view of REV (default `@`), as `jj file show` does. An
     override or slot fill shows its content. A whited-out file is an
     error that names the layer of the whiteout. A conflict shows with
     the conflict markers of `jj file show`. A directory prints each file
     of the view in it. The command builds the view of REV with the same
     code as `layer-diff`, so a remapped workspace takes remapped paths.
   - **Renames in `layer-diff`: DONE (2026-12-26).** The jj-cli 0.48
     `DiffRenderer` takes copy records for a diff of any two trees. The
     records come only from the backend: `Store::get_copy_records` diffs
     two commits (Git rename detection) and gives repo paths. So
     `layer-diff` and `layer-status` get the records of the commits, as
     `jj diff` does, and map each source and target to its view path:
     the view of each commit maps the repo path of each visible file
     (the owner's file or a `.layer/tree/` file) to its view path. A
     record whose source or target is not visible in its view is
     dropped. A moved drop-in shows as
     `R core/conf.d/{20-product.conf => 30-product.conf}`. There is no
     rename detection of our own: a move in the view that Git does not
     detect as a rename in the repo (for example a contribution that
     replaces an own file with a similar content) shows as a delete and
     an add.
   - **Limits.** The stock commands that show commits (`jj diff`, `jj
     status`, `jj file show`, `jj log <path>`) still use repo paths: the
     commit is the full repo. A path argument of such a command is a
     repo path (use `root-file:product/main.txt`). Use the `layer-*`
     commands for view paths. The remap cannot change after `layer-add`;
     make a new workspace instead.
   Tests: `tests/remap.rs` (8 tests), `tests/model.rs`
   (`josh_filter_remap_*`), `crates/jj-layer/tests/e2e.rs`
   (`remap_add_shows_own_files_at_the_root`,
   `remap_edits_land_at_repo_paths`,
   `remap_refuses_a_read_only_edit_at_its_view_path`,
   `remap_refuses_a_path_with_no_repo_path`,
   `remap_layer_override_and_whiteout_take_view_paths`,
   `remap_add_refuses_a_colliding_own_path`,
   `state_file_without_remap_loads_as_no_remap`,
   `layer_diff_and_status_show_view_paths`,
   `remap_layer_diff_shows_own_files_at_the_root`,
   `layer_status_labels_a_conflicted_file`,
   `remap_layer_commands_take_directory_paths`,
   `layer_file_show_prints_the_view`,
   `remap_layer_file_show_takes_view_paths`,
   `layer_file_show_materializes_a_conflict`,
   `layer_diff_shows_renames_at_view_paths`,
   `remap_layer_diff_shows_renames_at_view_paths`). The other e2e tests
   run without remap and do not change.
7. **Commits from other clients are not checked.** The working copy
   refuses E9 only for edits made through it. A push from a full checkout
   needs `layer check` and the pre-commit rules on the server or in CI.
8. **Per-layer history: DONE (2026-12-26).** `jj log` shows the whole
   repo. `jj layer-log [jj log args...]` shows only the commits that touch
   the closure of the workspace's layer. The revset is
   `files(<closure fileset>)`; a `-r` argument is intersected with it.
   `Repo::closure_fileset` (`src/model.rs`) builds the fileset from the
   tree of `@`: each closure layer directory (with its `LAYER.toml` and
   `.layer/`) minus its nested layers, for example
   `root:"core" | (root:"platform" ~ (root:"platform/web"))`. jj-cli 0.48
   has no public API to run its log command (`commands::log` is
   private, and `CommandHelper` cannot take new arguments). So
   `layer-log` runs the same binary again as `jj log -r <revset>` with
   the other arguments unchanged: templates, graph and pager work as in
   `jj log`.
   - **View paths (2026-12-26).** `jj layer-log [jj log args...] --
     <path>...` limits the log to the commits that change the content
     of those view paths. The paths go after `--`, relative to the
     current directory; `layer-log` does not pass them to `jj log`.
     Each view path maps to its repo view path `T` with the map of the
     workspace (identity, or the remap of §5 item 6). The content of
     `T` in the view can come from the owner's file `T`, or from a
     contribution file `<L>/.layer/tree/T` of any layer `L` in the
     closure (an override, a slot fill or a drop-in). `Repo::
     target_fileset` (`src/model.rs`) gives the union of these repo
     paths; the revset is `files((<closure fileset>) & (<target
     fileset>))`. For `core/config.yaml` in `product`:
     `root:"core/config.yaml" | root:"core/.layer/tree/core/config.yaml"
     | root:"platform/.layer/tree/core/config.yaml" | ...`. A directory
     path matches the files under it. The map uses the tree of `@`: a
     layer that a past commit had in the closure but `@` does not is
     not in the set. A whiteout lives in `contrib.toml` only, so the
     set does not have it. To see whiteout changes, give the
     `contrib.toml` path: `jj layer-log -- product/.layer/contrib.toml`
     (in a remapped `product` view: `.layer/contrib.toml`). The view
     does not show that file, but the map still gives its repo path.
   Alternative without the wrapper:
   `jj layer-log --print-revset` prints the revset; put it in a
   `revset-aliases` entry (for example `'layer()'`) and run
   `jj log -r 'layer()'`. The alias does not follow later changes of an
   `include` list. Tests: `tests/model.rs`
   (`closure_fileset_cuts_nested_layers`), `crates/jj-layer/tests/e2e.rs`
   (`layer_log_shows_only_commits_of_the_closure`: a commit in `core` and
   one in `platform/.layer/` show; a commit in `product` and one in the
   nested `platform/web` do not; `layer_log_takes_view_paths`: the
   commits that change an override of `platform` or `product` show for
   `core/config.yaml`; `remap_layer_log_takes_view_paths`), and
   `tests/model.rs`
   (`target_fileset_adds_the_contribution_path_of_each_closure_layer`).
9. **Rebase of a stale contribution from the view: DONE (2026-12-26).**
   Before, a stale override (W1) could be rebased only with `layer
   rebase` in a Git working tree. `jj layer-rebase [<path>...]
   [--accept]` does it in a layer workspace (spec §4.4). The paths are
   view paths, relative to the current directory; in a remapped
   workspace they map to repo paths as for `layer-override`. No path
   means all stale contributions of the layer. The command snapshots,
   then rewrites `@` in one transaction (`jj undo` reverts it), and the
   working copy shows the new view.
   - **One plan.** `layer::rebase::plan` (`src/rebase.rs`) is pure and
     shared with `layer rebase`. For each stale contribution it gives one
     action and the new record: `Source` (same blob from another layer:
     only `from` changes), `Merge` (base, lower and override blobs) or
     `Accept` (a whiteout with `--accept`: only the record changes). A
     stale whiteout without `--accept`, and an override when a layer
     below whites out the path, give W1 and no change. Each client does
     the merge itself.
   - **Merge.** `layer rebase` keeps `git merge-file` and writes the
     markers into the file. `jj layer-rebase` merges three trees with
     `MergedTree::merge`: `@` with the new records (label `override`),
     `@` with the base blob at the override path (`base`), and `@` with
     the lower content there (`lower content`). Only the override paths
     differ, so jj merges only them. A text merge that resolves gives a
     normal file. A merge that does not resolve stays a jj conflict in
     the commit, not a file with markers. The view shows it with markers
     (item 2), `jj resolve --list` lists it, and an edit of the view file
     resolves it at the repo path. The record already follows the new
     lower content, so the resolved override is not stale.
   - **Refusals.** User errors (exit 1), with no change: a path that is
     not an override or whiteout of the layer, a conflicted override or
     lower file, a conflicted `contrib.toml` in the closure
     (`check_metadata`), and a commit that cannot be rewritten. W1 for a
     skipped contribution is a jj warning (exit 0), as jj does for a
     rebase with conflicts.
   Tests: `tests/model.rs` (`rebase_*`), `tests/cli.rs`
   (`rebase_refreshes_a_stale_whiteout_only_with_accept`), and
   `crates/jj-layer/tests/e2e.rs`
   (`layer_rebase_merges_a_middle_layer_change`,
   `layer_rebase_conflict_is_a_jj_conflict_and_resolves_in_the_view`,
   `remap_layer_rebase_takes_view_paths`,
   `layer_rebase_refreshes_a_stale_whiteout_only_with_accept`).

## 6. Recommendation for the rest of Phase 3

- Keep this design: full-repo commits, a view-only working copy, and the
  pure `write_back` shared by all clients (a future VFS, or a `layer`
  command for plain Git).
- Next, in this order: ~~`jj layer-override` and `jj layer-whiteout`
  (limit 3)~~, ~~`jj layer-restore` (limit 1)~~, ~~conflicted trees
  (limit 2)~~ and ~~a timing on the large synthetic repo (limit 5)~~
  done 2026-12-26, and ~~the incremental view (limit 5, §7.5)~~ done
  2026-12-26, and ~~`jj layer-rebase` (limit 9)~~ done 2026-12-26.
- Ask jj maintainers for a "refused path" reason in `UntrackedReason`
  with a message, so jj-cli prints the warning itself (limit 1). This is
  a nice-to-have: the current warning works with jj 0.48.
- Talk to jj maintainers about sparse patterns v2 (limit 4). A layer
  working copy is a concrete user of a per-workspace projection stored in
  the View, with path remapping.
- Josh (Phase 2) stays the answer for plain Git clients and model A. For
  model B, jj is the better base: the view is computed per commit, so no
  stored filter and no data loss.

## 7. Scale, 2026-12-26

Question: what does the layer working copy cost on a large repo (limit 5)?

Short answer: the layer code adds 1-6 s per command at 1M files. The
first check-out is bound by file writes, as in stock jj. Each snapshot
with an edit, and each switch to another commit, walks the full repo tree
and builds the view tree from scratch. After the first check-out, that is
the main cost.

### 7.1 Setup

`mise run jj-scale` (`scripts/jj-scale.nu`) generates a repo with
`fixtures/gen-large.nu` (seed 1). It imports the repo with
`jj-layer git init --git-repo` and adds a layer workspace for the layer
with the biggest view. It times each step with `/usr/bin/time -l` (wall,
CPU = user + sys, max RSS). It checks that the edits land (1 and 100 repo
paths) and that the disk shows the view of the commit after `edit`. Then
it deletes its work directory.

Machine: Apple M4 Pro (12 cores), 24 GB RAM, macOS 27.2.1, jj-lib 0.48.0,
release build. Other builds ran on the machine at the same time (load
average 30-75). So wall times are high and vary by up to 2x between runs.
The CPU column is more stable. Each step ran once.

| Repo | Layer | View files |
|---|---|---|
| 100,746 files, 50 layers | `group3/l38` | 42,085 (41,903 own, 182 contributions) |
| 1,003,219 files, 200 layers | `group1/l166/sub167` | 385,312 |

### 7.2 Results

Wall time (s), CPU time (s), max RSS (MB).

| Step | 100k: wall | CPU | RSS | 1M: wall | CPU | RSS |
|---|---|---|---|---|---|---|
| `jj git init --git-repo` (import) | 0.39 | 0.04 | 26 | 0.19 | 0.05 | 30 |
| Baseline: `status` in the default workspace (no files) | 0.15 | 0.01 | 24 | 0.03 | 0.02 | 28 |
| `layer-add ws <layer>` | 0.48 | 0.09 | 80 | 1.26 | 0.62 | 483 |
| `new main` in `ws` (first check-out) | 64.4 | 16.1 | 109 | 171.7 | 86.8 | 673 |
| `status`, no edits | 0.45 | 0.34 | 38 | 1.76 | 4.37 | 110 |
| `status`, no edits, again | 0.10 | 0.31 | 40 | 2.14 | 4.35 | 113 |
| `status` after an edit of 1 file (snapshot) | 1.61 | 0.56 | 115 | 6.16 | 6.05 | 815 |
| `commit -m one` | 0.29 | 0.29 | 42 | 0.96 | 4.62 | 138 |
| `status` after an edit of 100 files (snapshot) | 1.45 | 0.58 | 120 | 7.77 | 8.15 | 838 |
| `commit -m hundred` | 0.51 | 0.28 | 39 | 2.01 | 4.27 | 113 |
| `new` (same tree) | 0.50 | 0.27 | 41 | 2.46 | 5.27 | 112 |
| `new main-` (check-out of another tree) | 2.02 | 0.52 | 117 | 9.36 | 6.98 | 639 |
| `edit one` (switch, 100 files differ) | 1.03 | 0.48 | 116 | 8.72 | 7.21 | 695 |
| `edit hundred` | 1.04 | 0.53 | 122 | 7.84 | 7.00 | 712 |
| `edit one`, again | 1.30 | 0.48 | 122 | 6.73 | 7.58 | 845 |

Reference points on the same machine and load:

- Plain file writes: `layer view --out` writes the 42,085 view files of
  the 100k repo in 28.8 s (0.7 ms per file). Stock jj (`sparse set --add
  group3` in the default workspace, local working copy) writes 18,132
  files in 12.2 s (0.7 ms per file).
- A second layer workspace of the same layer, with all view trees already
  in the store, also takes 62.7 s for its first check-out (0.6 s user,
  14.3 s sys). So the time goes to file writes, not to the view build.
- A full walk of the 1M-file tree with jj (`file list -r main`) takes
  1.7 s user. `layer view` of the 1M layer takes 0.9 s user (Git
  `ls-tree` plus the model).

### 7.3 What dominates

Read with `crates/jj-layer/src/wc.rs`:

1. **First check-out: file writes.** `TreeState::check_out` writes each
   view file (jj code, the same as for a stock workspace). At 1M, 385k
   files take about 3 minutes and 1.5 GB of disk. The layer part
   (`view_tree`) is about 1 s of it. A layer view is large: the biggest
   view at 1M is 38% of the repo, because a deep include closure pulls in
   all files of each included layer.
2. **No-edit `status`: stat of the view.** `TreeState::snapshot` stats
   each view file: 4.4 s CPU (parallel, 2 s wall) at 385k files. This is
   stock jj, O(view). The layer code does nothing here (`changed` is
   false). A file-system monitor (jj's watchman support) is the usual fix.
3. **Snapshot with edits, and switch: full tree walk and full view
   build.** On top of item 2:
   - `snapshot` calls `read_tree` twice (once in `write_back`, once in
     `view_tree`). Each call walks all 1M repo entries with
     `MergedTree::entries()` and copies each path and value into a
     `BTreeMap<String, TreeValue>`. Then `load_repo` builds the model from
     all paths. `view_tree` sets each of the 385k view paths in a new
     `MergedTreeBuilder` and writes the whole view tree. The edit count
     has almost no effect: 1 file and 100 files cost about the same.
   - `check_out` (`new main-`, `edit`) calls `view_tree` once. Then
     `TreeState::check_out` updates only the files that differ.
   - This adds 4-6 s wall and 700 MB of RSS at 1M (1 s at 100k). It is
     O(repo) for the walk and O(view) for the build, for each command
     that changes the tree.

### 7.4 Proposed fix (items 2 and 3 built, see §7.5)

1. **Cache the view tree per (repo tree ID, layer).** Store the view tree
   ID in a small map file next to `layer_state`. A check-out of a known
   tree (`edit one` again, `undo`, `new` on a known commit) then skips
   `read_tree` and `view_tree`. Expected at 1M: `edit` from 7-9 s to
   about 2-3 s (the jj snapshot and the stock `TreeState` check-out of
   100 files remain). Not measured.
2. **Update the view incrementally.** `write_back` knows the changed repo
   paths. If no `LAYER.toml` or `contrib.toml` changes, map those paths
   to view paths and patch the old view tree with a `MergedTreeBuilder`
   based on it, not a new builder from the empty tree. For a switch, diff
   the old and new repo trees (`MergedTree::diff` skips equal subtrees,
   so it is O(changes)) and patch the view the same way. Use the full
   build when a layer file changes.
3. **Do not copy the full tree for the model.** `write_back` and the model
   need the owner of each path, not all 1M values in a map. Walk only the
   include closure of the layer (a prefix matcher), and read the
   `LAYER.toml` files by path. This also cuts the 850 MB peak.

With items 1 and 2, a snapshot with edits costs O(edits) plus the stock
jj stat of item 2. That closes limit 5 for daily work. The first
check-out stays bound by the view size.

### 7.5 Fix built, 2026-12-26

Built in the order of the task: read less (item 3), then update the view
incrementally (item 2). The cache (item 1) is not built: after item 2, a
switch costs the same as a `status` without edits, so a cache has
nothing left to save.

1. **Read the closure only** (`read_tree`). The closure comes from the
   `LAYER.toml` files of the closure, read by path. Then a prefix
   matcher walks only the directories of the closure layers. All files
   that the view needs are in them: own files, nested layers, and the
   targets and `.layer/tree/` files of contributions. `layer-add` and a
   full build no longer read the other 60% of the 1M repo.
2. **Incremental view** (`patch_view`, `read_for_edits`). `MergedTree::diff`
   gives the repo paths that differ between the old and the new commit
   tree (equal subtrees are skipped). Each path gives the view paths it
   can change: the path itself, and its target if it is under
   `.layer/tree/`. For these targets only, the code reads by path the
   files that the model needs: the target, the `.layer/tree/` file of
   each closure layer for it, each `LAYER.toml` above it, and the
   `LAYER.toml` and `contrib.toml` of each closure layer. The unchanged
   `layer::model` gives the view entries at the targets from these
   files, and a `MergedTreeBuilder` on the old view tree sets them. The
   write-back of a snapshot uses the same small read, at the edited
   paths. `layer::writeback` and `layer::remap` do not change.

   A full build stays in use when a `LAYER.toml` or `contrib.toml`
   changes, when a tree has a conflict, when the layer is missing, when
   more than 10,000 paths change, when a path does not map to the view,
   and for a state file without a view tree. `jj workspace update-stale`
   (`reset`, `recover`) also builds the full view.

   Correctness: with `JJ_LAYER_VERIFY_VIEW=1`, each incremental view and
   each small write-back also runs the full build and fails if the tree
   or the refusals differ. The e2e tests set it, so every test checks the
   incremental path (before the 2 new tests: 21 incremental views and 40 small
   write-backs; the 2 new tests switch between commits). A broken
   patch (a wrong source path) fails the tests.

Same output: the scripted commits `one` and `hundred` have the same Git
tree IDs before and after (100k: `5a300eb`, `56264a4`; 1M: `48d58bf`,
`47db421`), and the script checks that the disk is the view of `one`.

Same machine, load average 27-45 during the runs. Each step ran once.
CPU (s) and max RSS (MB); wall times vary by up to 2x with the load.

| Step (1M files, view 385k) | before: CPU | RSS | read closure: CPU | RSS | + incremental: CPU | RSS | wall before -> after |
|---|---|---|---|---|---|---|---|
| `layer-add` | 0.68 | 472 | 0.01 | 36 | 0.01 | 35 | 2.46 -> 0.05 |
| `new main` (first check-out) | 87.4 | 696 | 84.6 | 471 | 93.4 | 571 | 142 -> 230 (load) |
| `status`, no edits | 3.9-4.9 | 116 | 3.6-4.9 | 110 | 4.8-5.1 | 110 | 1.4-2.1 -> 2.5-4.1 |
| `status` after an edit of 1 file | 5.85 | 838 | 5.17 | 577 | 4.91 | 136 | 7.68 -> 2.70 |
| `status` after an edit of 100 files | 7.71 | 800 | 4.97 | 675 | 4.76 | 137 | 10.15 -> 2.59 |
| `new main-` (another tree) | 7.30 | 823 | 4.71 | 692 | 4.87 | 187 | 5.55 -> 3.86 |
| `edit one` | 7.03 | 706 | 6.23 | 690 | 5.16 | 190 | 5.98 -> 3.01 |
| `edit hundred` | 8.57 | 906 | 6.37 | 530 | 5.07 | 166 | 2.87 -> 2.74 |
| `edit one`, again | 8.84 | 709 | 5.24 | 656 | 4.97 | 159 | 5.26 -> 3.25 |

| Step (100k files, view 42k) | before: CPU | RSS | read closure: CPU | RSS | + incremental: CPU | RSS |
|---|---|---|---|---|---|---|
| `layer-add` | 0.08 | 80 | 0.02 | 27 | 0.01 | 27 |
| `status`, no edits | 0.26-0.30 | 38 | 0.31-0.33 | 40 | 0.27-0.29 | 40 |
| `status` after an edit of 1 file | 0.56 | 120 | 0.39 | 108 | 0.34 | 47 |
| `status` after an edit of 100 files | 0.59 | 121 | 0.40 | 108 | 0.37 | 51 |
| `new main-` (another tree) | 0.46 | 127 | 0.43 | 110 | 0.39 | 54 |
| `edit` between commits | 0.49-0.52 | 123-129 | 0.33-0.46 | 101-111 | 0.32-0.36 | 46-50 |

Result: after the fix, a snapshot with edits and a switch cost the same
CPU as a `status` without edits (about 5 s CPU at 1M, the stock jj stat
of 385k view files). Peak memory of daily commands drops from 700-900 MB
to 110-190 MB. Limit 5 is closed for daily work. Left: the first
check-out (file writes, O(view)), the stat of a no-edit `status`
(watchman), and a full build after a `LAYER.toml` or `contrib.toml`
change (O(closure), not timed).
