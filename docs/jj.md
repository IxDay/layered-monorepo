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
| Binary | `jj-layer`: the stock jj CLI plus one working-copy type (`layer`) and the commands `layer-add [--remap] [--from <workspace>]`, `layer-switch [--remap] [--no-remap]`, `layer-enter`, `layer-leave`, `layer-ls` (§8), `layer-override`, `layer-whiteout`, `layer-rebase`, `layer-restore`, `layer-diff`, `layer-status`, `layer-file-show` and `layer-log`. Same pattern as jj's `cli/examples/custom-working-copy`. No stock `jj` binary is needed, so `mise.toml` has no jj entry. |
| Mapping | `layer::writeback::write_back` (`src/writeback.rs`), a pure function. Remap: `layer::remap::Remap` (`src/remap.rs`), also pure. |
| Working copy | `crates/jj-layer/src/wc.rs` |
| Tests | `tests/writeback.rs` (mapping, 25 tests), `tests/remap.rs` (remap, 7 tests), `crates/jj-layer/tests/e2e.rs` (jj end to end, 68 tests), `crates/jj-layer/tests/sequences.rs` (random command sequences against a layer workspace, checked after each step; `JJ_LAYER_SEQ_SEED=<n>` replays a case, `JJ_LAYER_SEQ_CASES=<n>` runs more). All run in `mise run ci`. |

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
| Edit of an override of S back to the exact lower content (no other contribution) | Delete `<S>/.layer/tree/<p>` and its record, as for a delete. A put of the content that the override already has (for example a mode change) is not such an edit: it keeps the override. |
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
  workspaces stay normal jj. `jj git push` from a layer workspace works
  (`docs/clients.md`).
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
  the remap line (from before remap) loads as no remap. The layer and
  remap lines are a cache of the operation log (§5, item 4).
- View trees stay in the workspace. No commit names a view tree, so the
  repo's backend must not keep it: on Git it is an unreferenced object,
  on jj-server an upload that the server keeps. `TreeState` needs a
  `MergedTree` whose trees it can read from its `Store`, so the working
  copy gives `TreeState` a second `Store`, the view store
  (`crates/jj-layer/src/view_store.rs`). Its backend writes each tree
  as a loose Git object in `.jj/working_copy/view-store/`, and forwards
  files, symlinks, copies and commits to the repo's backend. A tree
  read tries the local objects first, then the backend. So commit trees
  stay readable, and so do the view trees of a workspace from before
  the view store. The tree IDs are Git tree IDs, as the Git and
  jj-server backends give, so a view tree has the same ID as before. A
  backend with other tree IDs, or a tree with a copy ID, keeps the old
  path: the tree goes to the backend.
- What goes to the backend: the commit tree of a snapshot, the files of
  the edits (also of refused edits), and the trees of `jj layer-rebase`
  and the other `layer-*` commands that rewrite a commit. A check-out, a
  snapshot without edits and a view build write nothing to it; a layer
  switch writes only its rewritten commit.
  Measured on the fixture (Git backend): before, each check-out left
  unreferenced view trees in the backend (5 at the first check-out, 2
  more at a snapshot with one edit, 3 more at a layer switch); after,
  the check-out and the switch write no tree, the snapshot writes only
  its 2 commit trees, `git fsck --unreachable` finds none, and the
  workspace works after `git gc --prune=now` on the backend
  (`crates/jj-layer/tests/e2e.rs`, `view_trees_stay_out_of_the_backend`
  and `workspace_works_after_gc_of_the_backend`).
- `layer-add --from` copies the view store with the tree state (a hard
  link per object). A removal in one store does not change the other.
- The view store grows by the view trees of each check-out, snapshot
  and switch (O(changed directories), about 200 small objects for a
  full view build at 100k files). A gc keeps it bounded
  (`view_store::gc`):
  - What stays: each tree that the view tree or the disk tree of
    `tree_state` reaches (the disk tree differs from the view at
    refused edits). The pending view is on disk after `finish`, so it is
    the disk tree. The repo tree of `layer_state` is in the backend.
    The walk reads a tree that is not local (from before the view
    store) from the backend, and removes only local objects.
  - Older view trees are not needed. A check-out (also of `jj undo` and
    `jj op restore`) builds its view from the commit and the current
    view (`next_view`), and a layer switch builds it from the commit.
    No code reads a view tree of an older state.
  - Trigger: `finish` counts the loose objects (one directory read per
    fan-out directory) and runs the gc when the count passes 10,000 and
    twice the count that the last gc left (`view-store/gc-left`). 10,000
    objects is about 50 full view builds at 100k files, a few tens of
    MB. The second bound stops a gc at each command for a view with more
    trees than that. `jj layer-gc` runs it on demand.
  - Safety: the gc runs under the working-copy lock, after `finish`
    saved the state, so no other mutation of the workspace runs. Some
    commands read view trees without the lock (`jj layer-diff`,
    `jj layer-status`). So the gc of `finish` also keeps the trees of
    the state before the command, and each gc keeps objects written in
    the last 10 minutes: a lock-free reader may have built them.
    (`jj layer-gc --now` removes those too.) A rewrite of an existing
    object gives it a new time (gix renames a new file over it). A gc
    that fails prints a warning; the command still succeeds.
  - Measured on the fixture: four rounds of edit, `jj new` and two layer
    switches leave 28 objects; `jj layer-gc --now` leaves 7, the same
    count as a new workspace at the same commit. The automatic gc leaves
    9: it also keeps the trees of the state before the command. The
    workspace works after a gc: status with a refused edit, snapshot,
    check-out, undo, op restore, layer switch, `layer-add --from`, and
    the incremental view (`crates/jj-layer/tests/e2e.rs`,
    `layer_gc_keeps_the_trees_of_one_view`,
    `workspace_works_after_layer_gc`,
    `layer_add_from_clones_after_layer_gc`,
    `a_command_runs_gc_when_the_store_passes_the_threshold`).

jj API surface used:

| API | Use |
|---|---|
| `working_copy::{WorkingCopy, LockedWorkingCopy, WorkingCopyFactory}` | The working copy. All methods are implemented. |
| `local_working_copy::{TreeState, TreeStateSettings}` | Disk state of the view tree: `init`, `load`, `snapshot`, `check_out`, `reset`, `recover`, `set_sparse_patterns`, `save`. |
| `merged_tree::MergedTree` (`entries`, `diff`, `tree_ids`), `merged_tree_builder::MergedTreeBuilder` | Read the repo tree, diff view trees, write trees. |
| `store::Store` (`read_file`, `write_file`, `empty_merged_tree`) | Blobs of `LAYER.toml`, `contrib.toml` and `.layer/tree/`; new `contrib.toml`. |
| `backend::Backend`, `store::Store::new`, `signing::Signer` | The view store: a `Backend` that keeps trees local and forwards the rest. |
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
   - **A refused edit stays refused (2026-12-26).** Before, each snapshot
     checked a refused file on disk again with the rules of `@`. A
     `LAYER.toml` edit that makes the layer writable (for example
     `readonly = []` in `platform/LAYER.toml`, edited in a `product`
     view) made the next snapshot commit the refused file with no
     message. Now `layer_state` keeps each refused view path with a key
     of its disk value (file IDs and executable bits) and the code. A
     path with the same disk value stays refused, also when the rules
     allow it now. The warning then gives the old code and says "refused
     before, and the file did not change since. The rules allow the edit
     now: edit the file again to commit it, or run `jj layer-restore`".
     The user acts in one of three ways: an edit of the file (a new disk
     value: the rules of `@` decide again), `jj layer-restore`, or a
     check-out. A check-out clears the list: it puts back the view at
     each refused path and keeps a copy. So a `LAYER.toml` change that
     arrives with a check-out cannot commit a refused file: `jj edit` or
     `jj new` to a commit with another closure, and `jj workspace
     update-stale` after a change from a full workspace (it snapshots
     with the old rules first, then checks out).
     Why not commit the file with a note: a note comes after the fact,
     and the user must find and undo a commit that they did not ask for.
     The user saw a refusal for this content; only a new edit is a new
     decision. Edits that the split keeps out next to a refusal are not
     in the list: they land when the refused edit goes away, as before.
   Tests: `b4_edit_of_read_only_lower_file_is_refused`,
   `refused_edit_warns_on_each_command_and_exits_zero`,
   `refused_edit_is_put_back_by_a_check_out`,
   `restore_puts_back_refused_edit_with_other_changes`,
   `allowed_edit_lands_next_to_a_refused_one`,
   `layer_restore_clears_a_refused_edit`,
   `layer_restore_brings_back_a_deleted_file`,
   `refused_edit_stays_refused_after_a_layer_toml_edit_in_the_view`,
   `refused_edit_stays_refused_until_layer_restore`,
   `refused_edit_does_not_land_after_a_layer_toml_change_from_a_full_workspace`,
   `refused_edit_does_not_land_after_jj_edit_to_a_wider_closure`, and the
   `LAYER.toml` steps of `tests/sequences.rs`, which keep refused edits
   on disk.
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
4. **The layer in the operation log: DONE (2026-12-27), no jj change.**
   Before, the layer was only in `layer_state`, so a layer switch needed
   a new workspace and was not undoable. Now the operation log holds the
   layer, in operation attributes (jj 0.48 `OperationMetadata.attributes`,
   `Transaction::set_attribute`), and `layer_state` is a cache.
   - **Record.** Each operation that sets the layer of a workspace has
     the attribute `jj-layer:<workspace>` = `remap=<bool> layer=<id>`.
     One key per workspace, so workspaces do not share a layer.
     `jj layer-add` and `jj layer-add --from` record it in an operation
     after "add workspace" (jj-lib commits that operation itself).
     `jj op log -T attributes` shows it.
   - **`jj layer-switch <layer> [--remap|--no-remap]`.** One operation
     sets the attribute and rewrites `@` with the same tree (new commit
     ID, same change ID). The rewrite is necessary: an operation must
     change the View, else `jj undo` of it prints "Nothing changed" and
     writes no operation. The commit ID comes from the content and the
     committer time, in seconds. After `jj undo`, the same switch in the
     same second gives the ID of the hidden commit of the first switch,
     and jj-lib refuses it ("Newly-created commit ... already exists").
     So the switch moves the committer time back one second until the
     ID is new, as jj's Git backend does for an ID with other metadata.
     Test: `layer_switch_again_after_undo_in_the_same_second`.
     Then the command checks out `@` and calls
     `finish` at the new operation, as jj-cli does after a transaction.
     No flag keeps the current remap choice. Refusals, before the
     operation: refused edits (run `jj layer-restore`), an unknown layer,
     a remap collision or a metadata conflict in `@`. Local changes are
     no problem: the snapshot puts them in `@`, and the switch keeps `@`.
   - **Read.** jj gives a working copy its operation only in
     `LockedWorkingCopy::finish(operation_id)`. jj-cli calls `finish`
     after every operation in the workspace: after a transaction (also
     `jj undo`, `jj redo`, `jj op restore`, `jj op revert`, after their
     `check_out`), after a snapshot, and in `jj workspace update-stale`.
     There, if the operation is not the cached one, the working copy
     opens the op store (`.jj/repo/op_store`, through jj-lib's default
     factories) and finds the layer at that operation. If it differs from
     the cache, it builds the view of the new layer, saves refused edits
     (as a check-out does), writes the view to disk and updates
     `layer_state`.
   - **Walk rules** (`OpLayers` in `crates/jj-layer/src/wc.rs`). They
     follow how jj-cli builds each View. The layer moves only with `@`
     of the workspace, because `jj layer-switch` always rewrites `@`:
     - an operation with the attribute: its value;
     - `undo: restore to operation X`, `redo: restore to operation X`:
       the layer at X (undo and redo always restore the full View);
     - `restore to operation X`: the layer at X if the operation put
       back the `@` of X (`--what repo`), else the layer of the parent
       (`--what remote-tracking` keeps `@`);
     - `revert operation S`: if the operation put back the `@` of the
       parent of S, a 3-way merge: if the parent has the layer of S, the
       layer before S; else the layer of the parent. Else (`@` did not
       move, or moved elsewhere) the layer of the parent. Note: jj 0.48
       `jj op revert --what remote-tracking` also moves `@` back when S
       rewrote it (the merge of the operations replays the rewrite), so
       the layer moves with `@` there too;
     - `Renamed workspace ...`: the parent, under the old name (the View
       change gives the names: the old name has the same `@` commit);
     - a merge of concurrent operations: against the common ancestor, a
       set merge if each side that changed only entered or only left
       layers, else the whole selection of the side whose `@` the merge
       kept (§8.2);
     - other operations: the parent. The walk stops at the cached
       operation, at "add workspace '<name>'", at the root, or at an
       abandoned operation. With no attribute found, the cache stays (a
       workspace from before this change).
   - **Workspace names.** The attribute key holds the workspace name, so
     the walk carries the name of the workspace at each operation. It
     changes the name at each rename operation that it walks through.
     `layer_state` also keeps the former names (`former <name>` lines):
     the working copy gets them from jj's `rename_workspace` hook. A
     revert or a merge looks up a side operation with the newest name
     that the View of that operation has.
   - **Descriptions.** jj-cli 0.48 keeps the target of undo, redo,
     restore and revert only in the description. All patterns are in one
     table, `crates/jj-layer/src/op_desc.rs`, with a unit test per
     pattern. The pin of jj-cli and jj-lib (`=0.48.0`) is the reason the
     table can stay text: the e2e test `op_descriptions_match_jj` runs
     each command and fails if jj writes another text, so a jj bump must
     update the table.
   - **Result.** `jj layer-switch B` then `jj undo` shows the view of A on
     disk, `layer_state` says A, and the next snapshot maps edits with
     A's rules. `jj redo`, `jj op restore <op>`, `jj op revert <switch>`,
     an `op restore` from another workspace, and an undo or revert
     across `jj workspace rename` work too.
   - **Limits.**
     - A change of the layer by an operation in another workspace (for
       example `jj op restore` there) shows at the next command in this
       workspace, in `finish`. That command snapshots first, with the old
       layer, so edits made before it map with the old rules.
     - An undo (or `op restore`) of `jj workspace rename` itself does
       not bring back the old name. The View after it has no workspace
       with the new name, so jj-cli 0.48 does not touch the working copy
       ("The current workspace 'ws2' no longer exists", also with jj's
       own working copy). The working copy keeps the new name and its
       layer; `jj redo` brings back the workspace. Only jj could fix
       this: the working copy gets no call there.
     - If a full restore puts back an `@` that is immutable now, jj-cli
       makes a new `@` on it. The walk sees a different `@` and keeps the
       layer of the parent.
     - A former name that a new workspace takes again can confuse the
       name lookup of a revert or a merge (rare).
     - A walk after an undo can read many operations of a workspace
       that never switched: it stops only at an attribute or at "add
       workspace". Each read is one small file.
   Tests: `crates/jj-layer/tests/e2e.rs`
   (`layer_switch_and_undo_bring_back_the_old_layer`,
   `op_restore_brings_back_the_layer_of_the_operation`,
   `layer_switch_toggles_remap`, `layer_switch_refusals`,
   `layers_of_two_workspaces_are_separate`,
   `concurrent_operation_keeps_the_switched_layer`,
   `walk_follows_a_workspace_rename`,
   `undo_of_a_rename_leaves_the_working_copy`,
   `op_revert_of_a_switch_brings_back_the_old_layer`,
   `op_revert_of_an_unrelated_operation_keeps_the_layer`,
   `op_restore_what_selects_the_layer`,
   `op_revert_what_moves_the_layer_with_at`, `op_descriptions_match_jj`)
   and `crates/jj-layer/src/op_desc.rs` (one unit test per pattern).
5. **Cost: DONE (2026-12-26) for daily work.** A snapshot with edits and
   a switch between commits now cost O(edits) in the layer code: they
   patch the view tree at the changed paths (§7.5). At 1M files they
   cost the same as a `status` without edits (the stock jj stat of the
   view), and memory stays below 200 MB. A change of a `contrib.toml`
   (`jj layer-override`, `jj layer-whiteout`, a delete of an override)
   and a `LAYER.toml` change of `owners` or `readonly` also patch the
   view (§7.6). Since 2026-12-30, a change of `include`, `slots`,
   `dropins` or `sealed` also patches the view (§8.6.5). Only an added
   or removed `LAYER.toml` and a closure change in a remapped view still
   build the full view, from the directories of the closure only. The
   first check-out stays bound by file writes.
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
     maps to itself. A directory that holds own files and an included
     layer (`lib` for an included `lib/x`) has no repo path and stays an
     error.
   - **The root is the whole view (decided 2026-12-28).** The root of the view (`.` at the top, `..` from
     `core/`) means all layers of the closure, in each command that takes
     view paths (spec §4.6 rule 7). In a remapped workspace the root is
     not the own directory of the layer. `jj layer-log -- .` is
     `jj layer-log` (the closure fileset), and `jj layer-rebase .`
     rebases all contributions. One helper, `repo_path_args`
     (`crates/jj-layer/src/cmd.rs`), gives this rule to both commands. A
     root with other paths also means the whole view. Before, `layer-log
     -- .` mapped the root to the own directory: the log left out the
     included layers, and it failed when an included layer was nested in
     the own directory. `layer-file-show`, `layer-diff`, `layer-status`
     and `layer-restore` take jj filesets on the view trees, so `.` was
     already the whole view. `jj layer-override .` and `jj layer-whiteout
     .` stay user errors: the root is not a file.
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
     commands for view paths. To change the remap, run
     `jj layer-switch <layer> --remap` or `--no-remap` (item 4).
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
   `remap_view_root_means_the_whole_view_for_each_command`,
   `layer_file_show_prints_the_view`,
   `remap_layer_file_show_takes_view_paths`,
   `layer_file_show_materializes_a_conflict`,
   `layer_diff_shows_renames_at_view_paths`,
   `remap_layer_diff_shows_renames_at_view_paths`). The other e2e tests
   run without remap and do not change.
7. **Commits from other clients are not checked.** The working copy
   refuses E9 only for edits made through it. A push from a full checkout
   needs `layer check` and the pre-commit rules on the server or in CI.
   Partly done (2026-12-26): `layer hook pre-receive` (server) and
   `layer hook ci` (each pull request, any CI) refuse new E1-E8 in each
   commit and E10 changes by non-owners (`docs/josh.md` §8.2, §8.5).
   E9 stays a client rule: read-only is a property of a view, and the
   server does not know the view of the author.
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
     The root of the view (`jj layer-log -- .`) is the whole closure, the
     same as no path, also in a remapped workspace (item 6, "The root is
     the whole view").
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
   `core/config.yaml`; `remap_layer_log_takes_view_paths`;
   `remap_layer_log_root_means_the_whole_view`; the root case of
   `remap_layer_rebase_refuses_an_own_dir_that_holds_an_included_layer`), and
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
- ~~Put the layer in the operation log (limit 4)~~ done 2026-12-27 with
  operation attributes, no jj change. Sparse patterns v2 is still the
  cleaner home: a per-workspace value in the View needs no description
  parsing and no rewrite of `@` (`docs/jj-upstream.md` §1).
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

Inputs: the script uses `jj-layer` and `layer` from the target dir of
its own worktree (`$CARGO_TARGET_DIR` or `<root>/target`, `release`). It
stops if Cargo's `<bin>.d` file names a source outside the worktree (a
shared target dir can hold a build of another branch), or if a source is
newer than the binary. A tie for the biggest view goes to the last layer
ID in sort order. Before the timings, it prints one input line:

```
input: worktree 3e277755f6bf+dirty; gen --files 100000 --layers 50 --seed 1 -> main a425ea920cb9, 100746 files; layer group3/l38 (default: biggest view); view 42085 files, tree 57a5fc399c61
```

That is: the commit of the worktree (`+dirty` with uncommitted changes),
the generator options, the generated `main` commit, the layer (and if it
is the default or `--layer`), the number of view files and the Git tree
ID of the view of `main`. Compare this line before you compare times.
`fixtures/gen-large.nu` is deterministic: two runs give the same `main`
commit (100k: `a425ea9`; 1M, 200 layers: `f497226`; checked
2026-12-27). `--layers` defaults to 50, also with `--files 1000000`.

Known inputs of the tables in this section (the worktree commit was not
recorded before 2026-12-27):

| Input | Generated `main` | Layer | View files | View tree | Tables |
|---|---|---|---|---|---|
| `--files 100000 --layers 50 --seed 1` | `a425ea9` | `group3/l38` | 42,085 | `57a5fc3` | §7.2-§7.9, 100k columns |
| `--files 1000000 --layers 200 --seed 1` | `f497226` | `group1/l166/sub167` | 385,312 | `cd1651f` | §7.2-§7.9, 1M columns |
| `--files 1000000 --layers 50 --seed 1` | `49d5ede` | `group3/l38` | 420,091 | `f9e4a97` | `docs/phase4.md` §3.4 "Profile", 1M columns only |

The `main` commits and view trees in the table come from a new run of
the generator and the tree IDs that the sections record. The biggest
views of the 1M, 200-layer repo are 385,312 (`group1/l166/sub167`) and
275,230 files (no tie). Of the 1M, 50-layer repo: 420,091
(`group3/l38`) and 360,083 files.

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
   changes (narrowed in §7.6), when a tree has a conflict, when the
   layer is missing, when more paths change than the limit (10,000;
   20,000 since §7.6), when a path does not map to the view, and for a
   state file without a view tree. `jj workspace update-stale`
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

### 7.6 Metadata changes and the path limit, 2026-12-26

Before this step, any change of a `LAYER.toml` or `contrib.toml` built
the full view. `jj layer-override`, `jj layer-whiteout` and a delete of
an override all rewrite `contrib.toml`, so each took the slow path.

**What patches now** (`metadata_targets` in `wc.rs`). The diff of the
old and new commit tree gives each changed metadata file. The code reads
its old and new content and adds view targets:

- `contrib.toml` of a closure layer: the targets whose records differ
  (override or whiteout, with the base). The model reads a record only
  at its target, so the other view entries cannot change. The usual
  per-target read then gives the winner at each target, in spec order.
  An invalid TOML has no records, so all its targets differ.
- `contrib.toml` of a layer outside the closure: no target. Only
  closure layers contribute to the view.
- `LAYER.toml` of a layer that is in both trees: no target if
  `include`, `slots`, `dropins` and `sealed` are equal, or if the layer
  is outside the closure. The view does not read `owners` or
  `readonly` (`readonly` only changes the next write-back).
- A record can name a directory. The patch removes a view path only if
  the old view has a file there.

**What stays full**, and why:

- A change of `include`, `slots`, `dropins` or `sealed` in a closure
  layer. `include` changes the closure. `slots`, `dropins` and `sealed`
  change which contributions to all files of that layer are valid, and
  only a scan of the layer's contributions finds them.
- An added or removed `LAYER.toml`: it changes the owner of every path
  below it.
- A metadata path that is not a file (symlink, directory), a
  conflicted tree, a missing layer, more paths than the limit, and a
  path that does not map to the view (as in §7.5).

`JJ_LAYER_VIEW_LOG=<file>` appends one line per view update and
write-back (`view incremental`, `view full: <reason>`). The e2e tests
use it to check that the new cases take the incremental path, and
`JJ_LAYER_VERIFY_VIEW=1` still checks each one against a full build.
New tests: override, whiteout, delete of an override and `undo`; an
`owners`/`readonly` change (incremental) and a `slots` change (full);
metadata of a layer outside the closure; a whiteout record that names a
directory. A patch that removes the directory fails the last test.

**Measured** with `scripts/jj-scale.nu`, which now also runs
`layer-override` and `layer-whiteout` on two lower files, deletes the
override, changes `owners`, `sealed` and `include` in the layer's
`LAYER.toml`, and switches to branches that change 5k, 20k and 50k view
files. All scripted commits have the same Git tree IDs before and after
(100k: `one` 5a300eb, `hundred` 56264a4, `meta1` 00bb0cf, `meta2`
67832cb, `owners` 76ffc52, `sealed` b0670fc, `include` d3afa7d; 1M:
48d58bf, 47db421, 22467bb, 6269622, 057f341, 5f11e90, 1a95220). Same
machine, load average 60-100 during the runs, each step once. CPU s /
max RSS MB:

| Step | 100k before | 100k after | 1M before | 1M after | 1M wall before -> after |
|---|---|---|---|---|---|
| `layer-override A` | 0.43 / 122 | 0.37 / 75 | 6.59 / 429 | 5.74 / 296 | 16.6 -> 6.7 |
| `layer-whiteout B` | 0.39 / 122 | 0.35 / 75 | 6.91 / 382 | 5.15 / 346 | 15.1 -> 5.6 |
| `status` after a delete of A (removes the override) | 0.43 / 104 | 0.31 / 47 | 6.54 / 391 | 5.20 / 137 | 15.0 -> 4.6 |
| `status` after a `LAYER.toml` `owners` change | 0.40 / 101 | 0.32 / 49 | 6.39 / 434 | 5.17 / 137 | 12.1 -> 3.7 |
| `status` after a `sealed` change (full) | 0.42 / 104 | 0.41 / 108 | 6.16 / 510 | 6.77 / 395 | 8.0 -> 12.2 |
| `status` after an `include` change (full) | 0.39 / 106 | 0.37 / 106 | 6.50 / 375 | 6.83 / 551 | 9.8 -> 11.2 |
| For reference: `status` after an edit of 1 file | 0.33 / 47 | 0.30 / 49 | 4.60 / 136 | 4.94 / 136 | |

The patched metadata steps now cost the same as an edit of a file. The
two commands still read the full closure once to plan the change
(`cmd.rs`, `read_tree`), so their RSS stays at 300 MB at 1M. The full
steps did not change (the wall times vary with the load).

**Path limit.** The limit was 10,000 paths, not measured. The switch
steps ran with `JJ_LAYER_PATCH_LIMIT` set to force each way. Each switch
also writes the changed files to disk (stock `TreeState`), which is the
same both ways. CPU s / max RSS MB, two switches each (to the branch and
back):

| Changed view files | 100k, view 42k: incremental | full | 1M, view 385k: incremental | full |
|---|---|---|---|---|
| 5,000 | 1.43-1.56 / 62-64 | 1.51-1.52 / 96-105 | 6.99-7.78 / 161-179 | 7.59-8.82 / 434-500 |
| 20,000 | 4.98-5.07 / 121-122 | 4.41-4.95 / 100-111 | 12.24-12.43 / 244-249 | 11.81-12.02 / 448-479 |
| 50,000 | - | - | 24.65-25.54 / 467-488 | 18.54-19.90 / 340-526 |

At 1M, the CPU cost is equal at about 20,000 paths, and the incremental
update uses half the memory there. At 50,000 the full build is 25%
cheaper. An incremental path costs about 0.14 ms CPU more than a full
build at 1M (one lookup per closure layer); the full build costs about
2.5 s. So the break-even depends on the size of the closure as well as
on the view: at 100k it is between 5,000 and 20,000 (12-48% of the
view), at 1M about 20,000 (5%). A ratio of the view size does not fit
both, and the view size is not known without a walk. The limit is now
a fixed 20,000 paths: at 100k this costs at most 4% CPU more than the
best choice, at 1M it is the break-even. The same limit applies to the
small write-back of a snapshot.

Left: the full closure read of `jj layer-override` and `jj
layer-whiteout` to plan (300 MB at 1M), and a full build for changes of
`include`, `slots`, `dropins` and `sealed` (O(closure), about 1.5 s CPU
more than an edit at 1M). Update 2026-12-30: these changes now patch the
view (§8.6.5).

### 7.7 Watchman, 2026-12-26

The stat of the view at each snapshot (§7.3 item 2) was the cost left
for daily commands. `jj-layer` now builds `jj-cli` with the `watchman`
feature. With `fsmonitor.backend = "watchman"`, `TreeState::snapshot`
stats only the paths that watchman reports. The layer code needs no
change: it passes the user settings to `TreeState`. Setup, checks and
the go/no-go table: `docs/phase4.md` §3.1.

`scripts/jj-scale.nu --fsmonitor` runs the same steps with a private
watchman daemon. All scripted commits have the same Git tree IDs with
and without watchman, at 100k and at 1M (the IDs of §7.6). Load average
45-280 during the runs. Wall s / CPU s / max RSS MB, 1M files, view
385k:

| Step | without watchman | with watchman |
|---|---|---|
| `new main` (first check-out) | 780 / 110 / 307 | 92 / 84 / 572 |
| first `status` after it | 7.52 / 4.71 / 91 | 2.75 / 6.17 / 242 |
| `status`, no edits (again) | 6.52 / 3.94 / 109 | 0.26 / 0.09 / 113 |
| `status` after an edit of 1 file | 5.65 / 4.05 / 137 | 0.84 / 0.16 / 165 |
| `status` after an edit of 100 files | 6.55 / 4.39 / 134 | 0.57 / 0.23 / 165 |
| `commit -m one` | 4.51 / 4.21 / 111 | 0.31 / 0.10 / 137 |
| `new main-` | 8.28 / 4.65 / 155 | 1.00 / 0.32 / 179 |
| `edit one`, `edit hundred`, `edit one` | 5.9-6.6 / 4.2-4.5 / 143-168 | 0.36-1.54 / 0.22-0.38 / 168-193 |
| `layer-override A`, `layer-whiteout B` | 9.2-10.6 / 4.7-4.8 / 257-259 | 0.43-0.45 / 0.37-0.38 / 365-384 |
| `status` after `sealed`, `include` (full view) | 15.8-17.5 / 5.4-5.5 / 324-428 | 1.9-4.9 / 1.0-1.2 / 548-580 |
| switch, 5,000 view files | 19.5-24.9 / 6.0-6.6 | 2.0-2.4 / 1.6-1.9 |
| switch, 20,000 view files | 50-83 / 10.6-11.8 | 5.0-12.8 / 4.7-6.3 |

At 100k (view 42k): `status` without edits 0.28 -> 0.02 s CPU, edit
steps 0.29-0.40 -> 0.02-0.10 s CPU, first check-out 9.6 -> 11.5 s CPU.

Result: a command without a tree change now costs 0.1-0.4 s CPU at 1M,
not 4-5 s. The first `status` after a check-out still stats the new
files once. The daemon used 63 s CPU and 12 MB for the whole 1M run.
Left: the first check-out (file writes) and the full builds of §7.6
(narrowed in §8.6.5).
Watchman picks the closest directory with a `.watchmanconfig` or a
`.git` as its root, so a workspace inside another checkout makes it
watch that whole checkout (`docs/phase4.md` §4, question 6). Since
2026-12-28, `jj layer-add` with fsmonitor on writes `{}` to
`.watchmanconfig` at the root of a workspace inside a checkout, so the
watch root is the workspace. The layer working copy ignores an
untracked `.watchmanconfig` at the root, so no commit gets it
(`docs/phase4.md` §3.1, "Fix").

### 7.8 First check-out from a clone, 2026-12-26

The first check-out writes each view file (§7.3 item 1). `jj layer-add
<dest> --from <workspace>` skips the writes when a clean layer workspace
of the same layer exists: it clones the files of the source with one
`clonefile(2)` call per top-level directory (APFS, macOS), copies the
source's tree state, repo tree and view, and checks out a new `@` on
the parents of the source `@`. The file states keep mtime and size, and
the clone keeps both, so jj writes no file and the next `status` is
clean. A source with changes or refused edits, another volume, or
another platform gives the normal check-out. Both ways copy the sparse
patterns of the source, as `jj workspace add` does. Design, checks and the
spike: `docs/phase4.md` §3.2.

`scripts/jj-scale.nu --clone-from` times the step after the first
check-out. All scripted commits keep the Git tree IDs of §7.6. Wall s /
CPU s, load average 40-70:

| Step | 100k, view 42k | 1M, view 385k |
|---|---|---|
| `new main` (first check-out) | 10.9 / 8.7 | 91.2 / 79.2 |
| `layer-add ws2 --from ws` | 1.48 / 0.76 | 11.8 / 9.9 |
| first `status` in `ws2` | 4.71 / 0.29 | 2.97 / 5.11 |

Result: 7-8x less wall time and 8-11x less CPU than the first check-out,
and no new data blocks on disk. At 1M, the snapshot of the source (a
stat of 385k files) is most of what is left; watchman (§7.7) removes
it. jj 0.48 writes the files of a check-out on one thread; §7.9 writes
the first check-out in parallel, which also speeds up the fallback path.

### 7.9 Parallel first check-out, 2026-12-26

The first check-out of a new layer workspace no longer uses jj's
one-thread `TreeState::check_out`. `crates/jj-layer/src/par_checkout.rs`
writes the view files with up to 8 threads (`JJ_LAYER_CHECKOUT_THREADS`),
each with `create_new`, after it creates all parent directories. Then
it gives jj a tree state with the mtime and size of each file, as the
clone of §7.8 does. Conditions: jj's tree state is empty, the directory
has only `.jj`, Unix, default sparse patterns and EOL settings, no
conflict in the view, only files and symlinks, no `.git` or `.jj`
component. Any other case, and any write error (after a clean-up), uses
jj's check-out. `JJ_LAYER_VERIFY_VIEW=1` runs jj's snapshot after the
adoption and fails unless it gives the view. Design and tests:
`docs/phase4.md` §3.4.

`scripts/jj-scale.nu --first-checkout 1,4,8` (1 = jj's path). All
counts give the same disk tree (100k: `57a5fc3`, 1M: `cd1651f`) and a
clean `status`. Wall s / CPU s, load average 50-58:

| First check-out | 100k, view 42k | 1M, view 385k |
|---|---|---|
| jj (1 thread) | 43.7-48.7 / 10.6-10.8 | 591 / 107 |
| 4 threads | 7.9-11.0 / 5.8-6.0 | 114 / 57 |
| 8 threads | 5.9-6.9 / 6.2-6.5 | 101 / 61 |

Result: 5.8-8x less wall time and 1.7-1.8x less CPU. A switch to a far
commit still uses jj's update (`docs/phase4.md` §3.4).

Profile (2026-12-27, `JJ_LAYER_CHECKOUT_PROFILE=1`): jj's Git backend
reads each blob under one mutex, and the writer threads wait on it for
35-49% of their time. A thread-local gix reader for each thread removes
that wait, but the file writes then take the same time longer. Gain at
8 threads: 1.0-1.2x, so the reader is not kept. The limit is the file
create rate of APFS, not the reads. Numbers: `docs/phase4.md` §3.4,
"Profile". Its 1M runs used another input (1M files, 50 layers, view
420,091 files, see §7.1), so do not compare them with the 1M columns of
this section.

## 8. Entered layers: the tree clone in jj, 2026-12-29

Question: can a jj layer workspace enter layers on demand, as the Git
tree clone does (spec §3.5), with a partial clone behind it?

Short answer: **yes.** `jj layer-enter <path>`, `jj layer-leave <path>`
and `jj layer-ls [<path>]` work in a layer workspace. The entered set is
in the operation log. In a partial Git clone, an enter fetches the blobs
of the new view in one request. Tests: `crates/jj-layer/tests/tree.rs`
(10), unit tests in `crates/jj-layer/src/wc.rs` (4) and
`tests/model.rs` (3).

### 8.1 The view of more than one layer

The view model held one layer (`Selection { layer, remap }`). Rule
(proposed, then refined): the view of an entered set is the view (spec
§4.3) of a **virtual layer** that includes each entered layer and owns
no file (`Repo::add_entered`). So:

- Own files: those of each entered closure (model A union).
- Contributions: the rules of §4.3 on the union of the closures. A
  higher layer wins at a path, also across entered layers: if `top`
  includes `core` and overrides `core/x`, the view shows the override,
  also for another entered layer that includes `core`. An entered layer
  that the closure of another one has adds no file.
- Two entered layers that do not include each other and contribute to
  the same path give E6. `jj layer-enter` refuses such a set and names
  the path and both layers. An E6 that a view of one entered layer has
  already is not new: it is not refused (the view shows the lower file,
  as for one layer).

Why this rule and not "overrides apply only when they do not conflict":
the proposal refuses two overrides of one target from layers where one
is above the other, but spec §4.3 already orders them, and the view of
the higher layer alone shows the same result. The virtual layer gives
that order for free, and it is the same code path as one layer:
`Repo::view`, `winners`, `writable`, `closure` and `write_back` take its
ID. The ID is a newline and the entered IDs, each after a newline
(`model::entered_id`). A layer ID cannot have a newline (E8), so no
layer has it. The ID of one entered layer is its layer ID, so a
workspace of one layer is unchanged.

After the enter, a commit can still add a conflicting contribution (a
pull, a rebase). The view then shows the lower file at that path, as a
view of one layer does with E6; `jj layer-leave` prints a warning when
its new set has such a path.

Commands that write the contributions of the current layer
(`layer-override`, `layer-whiteout`, `layer-rebase`) refuse a set of more
than one layer: the virtual layer owns no `.layer/`. `jj layer-switch
<layer>` shows one layer, and `jj undo` brings back the set. A remapped
view shows one layer, so `jj layer-enter` refuses in a remapped view.

### 8.2 The entered set in the operation log (Q1)

The attribute `jj-layer:<workspace>` (§5 item 4) holds the set:

- One layer: `remap=<bool> layer=<id>`, the old form. Older binaries
  read it, and each workspace from before keeps working (test
  `old_attribute_form_stays_readable`: an `op restore` to an old-form
  operation).
- Another count: `remap=false entered=<id>` with a newline between the
  IDs (none for an empty set). An older binary fails on it with "bad
  jj-layer operation attribute".

`layer_state` caches it: one `layer` line, or an `entered_set true` line
and one `entered <id>` line per layer. `jj layer-enter` and `jj
layer-leave` write one operation each that sets the attribute and
rewrites `@` with the same tree, as `jj layer-switch` does, so `jj
undo`, `jj redo` and `jj op restore` bring back the old set (test
`undo_redo_and_op_restore_bring_back_the_entered_layers`).

A merge of concurrent operations that change the selection of one
workspace (decision 2026-12-29; `OpLayers::merge`, `Selection::merge`):

1. Each side that changed is a delta or a replace, against the common
   ancestor (the base). A delta only adds layers or only removes layers,
   and keeps the remap of the base (`jj layer-enter`, `jj layer-leave`).
   Any other change is a replace (`jj layer-switch`, a remap change).
2. If each side that changed is a delta: a 3-way set merge. The result
   is the base, plus the layers that a side added, minus the layers that
   a side removed. Parent order does not change it. If the result adds
   a layer, it gets the E6 check of `jj layer-enter` at the kept `@`. A
   new E6 (or a failed check) makes the merge use rule 3.
3. If one side changed: that side. Else: the whole selection of the
   side whose `@` equals the `@` of the merge operation. The selection
   follows the commit that jj shows. jj-lib 0.48 (`merge_wc_commit`)
   keeps the `@` of its first parent at a conflict, and shows the other
   `@` as a divergent rewrite. The first parent is the older operation.
   If no side has that `@`, the first parent. A merge never gives the
   union of two replaces.
4. A merge that dropped a side prints one warning on stderr. The warning
   names the dropped selections, and gives the reason of a fall back
   (E6). The hint names `jj layer-switch` and `jj layer-enter`. A set
   merge that leaves no layer also warns (two concurrent leaves), unless
   a side asked for no layer. `finish` prints the warnings of the walk,
   and the next walk starts at that operation, so each warning shows
   once.
5. A side with no answer (an abandoned history), or no base: the one
   known side that changed. Else the side of the kept `@` if it changed,
   else the first side that changed.

Before this decision, two concurrent `layer-switch` operations gave the
union. The view then had both layers writable, and the selection did
not match the `@` that jj kept. Tests: `concurrent_operations_merge_the_entered_layers`
(set merges), `concurrent_switches_follow_the_kept_working_copy` (two
switches: the kept side, one warning, the other layer stays read-only
with E9), `concurrent_enters_with_a_conflict_follow_the_kept_working_copy`
(E6 fall back), `concurrent_leaves_of_the_last_layers_warn`, and the
unit tests in `wc.rs`. The tests write the second operation with
`--at-op`. With `--at-op` or `--ignore-working-copy`, `layer-enter`,
`layer-leave` and `layer-switch` write only the operation. `jj op
revert` keeps its rule (§5 item 4): it compares whole sets.

### 8.3 Partial clone (Q2)

jj's Git backend has no lazy fetch: a missing blob is
`BackendError::ObjectNotFound`, and gix has no promisor fetch. So
`crates/jj-layer/src/prefetch.rs` fetches before jj reads:

- When: before each view build and check-out of the working copy
  (`check_out`, a selection change in `finish`, `reset`, `recover`),
  before the checks of `layer-enter`, `layer-leave`, `layer-switch` and
  `layer-add`, and before `layer-diff`, `layer-status` and
  `layer-file-show` build the view of another commit. Only if the Git
  repo has a promisor remote (`remote.*.promisor` or
  `extensions.partialClone`).
- What: the `LAYER.toml` of each closure layer, the metadata of the
  closure layers that the model reads (`contrib.toml`, `.layer/tree/`)
  and the own files of the closure layers. A request for a missing
  `LAYER.toml` also takes the blobs of the closure layers found so far;
  a last request takes the rest (§8.6.2). No metadata of a nested layer
  outside the closure (§8.6). A check-out of another commit asks only for the paths that
  differ from the checked-out tree, unless the closure changed. `git
  cat-file --batch-check` (no lazy fetch) finds the missing ones;
  `Git::prefetch` fetches them (`git fetch --filter=blob:none --stdin`).
- gix finds the new pack without a reopen: on a miss, its object store
  looks for new packs. The test
  `partial_clone_fetches_the_blobs_of_an_entered_layer` shows it: the
  same process fetches, builds the view and checks out the new files.
  It also checks that the blobs of layers that are not entered stay
  out, and logs one request for the `LAYER.toml` of `vault` and one
  for its files.
- Set-up: a colocated jj repo on a partial clone, with no sparse
  pattern in the default workspace (`docs/usage.md` §3.5).

**Limit.** Any other jj read of a blob outside the entered layers fails
hard: `jj diff`, `jj file show` or `jj file annotate` of another layer,
`jj diff` of an old commit whose blobs were never checked out, a merge
or `jj rebase` that must merge the content of a file that upstream also
changed, and `jj layer-rebase` of an override whose base blob is not
local. Work-around: check out the new commit in the layer workspace
first (`jj new <commit>`), which fetches the blobs of the view. Tree
data of all history is still downloaded (spec §7.5); jj-server stays
the planned store at Google size (PLAN.md §5, question 14).

### 8.4 Writable layers (Q3)

The writable set of a workspace is `Repo::writable` of its view ID: for
a set, each entered layer, and the layers of their closures that no
include path from an entered layer marks read-only (`writable_from`),
as `layer hook pre-commit` does in a Git tree clone (`tree::writable`).
The write-back refusal (E9) uses this set. It reads only the closure
directories, as before: the `LAYER.toml` files of the closures and
their contributions. Test `entered_layers_set_the_writable_layers`:
with `platform` (includes `core` read-only) and `vault` (includes
`core`) entered, an edit of `core/LICENSE` is refused, and edits of the
own files and contributions of both layers land in the right layer.

A new file at a slot or drop-in of a closure layer is a contribution of
the entered layer that includes the owner. If more than one entered
layer includes it, the edit is refused (E4, "leave all but one"). With
one layer, nothing changed.

### 8.5 No directory for a layer outside the view, Git rebase

- The view has only the files of the entered closures, so a layer
  outside them has no directory: no skeleton, as in a Git tree clone.
  A leave (also an undo of an enter, or an `op restore`) removes the
  files of the layers that leave. After the check-out, it removes the
  directory of each such layer if only ignored files are in it (build
  output), and then each empty directory above it. A directory with
  another file stays, with a warning. The ignore rules are the
  `.gitignore` files on disk, read before the check-out removes them
  (test `leave_removes_a_directory_with_only_ignored_files`).
- `jj layer-enter` and `jj layer-leave` refuse while a Git rebase runs
  in the Git repo behind the workspace (`rebase-merge` or
  `rebase-apply` in it): jj imports the moving `HEAD` of Git at each
  command, and the fetch would write to the repo of the rebase (test
  `enter_and_leave_refuse_while_a_git_rebase_runs`). A layer workspace
  is never the work tree of Git (the colocated work tree is the default
  workspace), so no jj-layer check-out touches the work tree of the
  rebase.
- `jj layer-ls [<path>]` gives the same lines as `layer ls`
  (`model::layers_under`). It reads the layer index of the workspace and
  the `LAYER.toml` files of the closures. The index
  (`.jj/working_copy/layer_index`, `layer::layer_index`, the same format
  as `.git/layer-index`) holds the layer directories of one tree, keyed
  by the tree ID. When `@` has another tree, the diff of the two trees
  updates it; a full walk runs only the first time, or when the old tree
  is not readable. With `--ignore-working-copy`, it is not written.

### 8.6 Scale

`mise run tree-scale -- --jj <jj-layer>` and `nu scripts/dhh-e2e.nu
--jj <jj-layer>` (release builds, `scripts/jj-tree.nu`): a colocated jj
repo on a partial clone over file://, a layer workspace of a leaf repo,
then an enter of a middle repo (its crates stay out) and of a crate
that includes another crate, `jj layer-ls` at the top, `jj status`,
and a leave of the crate. Wall time, one run, 1-minute load 4-5.

| Step | 1M files, 5,001 layers | DHHwasRight, 2,646 files, 79 layers |
|---|---|---|
| partial fetch (Git, no blob) | 0.83 s | 0.09 s |
| `jj git init --colocate` | 0.10 s | 0.09 s |
| default workspace on `main`, no files | 0.45 s | 0.08 s |
| `jj layer-add` of the leaf repo | 0.30 s | 0.28 s |
| `jj new main@origin` (first check-out) | 0.09 s | 0.10 s |
| `jj layer-enter` of the middle repo | 0.25 s | 0.38 s |
| `jj layer-enter` of the crate | 0.34 s | 0.23 s |
| `jj layer-ls` at the top (median of 5) | 0.41 s | 0.02 s |
| `jj status` (warm) | 0.03 s | 0.02 s |
| `jj layer-leave` of the crate | 0.18 s | 0.14 s |
| files in the workspace after the enters | 800 | 279 |
| working-copy state (`.jj/working_copy`) | 58,439 B (`tree_state` 32,626 B) | 29,965 B (`tree_state` 17,378 B) |
| local blobs | 799 | 342 |

- An enter costs about as much as `layer enter` in a Git tree clone
  (0.22-0.32 s, `docs/scale.md`). The working-copy state grows with the
  files of the view, not with the repo.
- `jj layer-ls` at the top walked all trees of the commit (1M files in
  0.41 s); `layer ls` reads its cached layer index (0.05 s). §8.6.1 adds
  the same index to jj.
- Local blobs: the Git tree clone fetched 277 on DHHwasRight, the jj
  workspace 342. The view build read the `LAYER.toml` of each nested
  layer under a closure directory (here the other crates of `brocanth`).
  §8.6.1 removes these reads.

#### 8.6.1 Layer index and closure metadata only

Two changes, measured with the same scripts on the same repos (release
builds, one run each, 1-minute load 4-6). The output of `jj layer-ls`
is the same before and after (SHA-256 of the 5,001 and 79 lines).

- `jj layer-ls` reads a layer index (`layer::layer_index`, shared with
  the Git tree clone): `.jj/working_copy/layer_index`, keyed by the tree
  ID, updated from the diff of two trees (§8.5). The first run walks all
  trees and writes it.
- The view reads only the metadata of the closure layers
  (`Repo::load_with`, `wc::view_reads`). A nested layer outside the
  closure has the default config and no contributions in the model: its
  `LAYER.toml` path in the tree tells that it owns its files, and the
  view needs no more. Its config and contributions do not change the
  view, the writable set or the write-back: these read the closure only.
  So `prefetch` no longer fetches the `LAYER.toml`, `contrib.toml` and
  `.layer/tree/` files of such a layer. It also no longer fetches the
  `LAYER.toml` of each directory above a closure layer: the incremental
  view read its content, now only its path. An incremental view update
  falls back to a full build when the closure of the old tree differs,
  because the metadata of a layer that comes into the closure is not
  local for the old tree. §8.6.5 patches this case now.

| Step | 1M files, before | after | DHHwasRight, before | after |
|---|---|---|---|---|
| `jj layer-ls` at the top, first run | 0.39 s | 0.44 s | 0.02 s | 0.03 s |
| `jj layer-ls` at the top, median of 5 | 0.41 s | 0.02 s | 0.02 s | 0.02 s |
| local blobs after the first check-out | 201 | 200 | 53 | 52 |
| local blobs after the enter of the middle repo | 401 | 399 | 331 | 263 |
| local blobs after the enter of the crate | 799 | 798 | 342 | 275 |
| working-copy state | 58,439 B | 386,687 B | 29,965 B | 37,366 B |

- The Git tree clone has 54, 265 and 277 local blobs on DHHwasRight
  after the same enters. jj now has 2 fewer at each step: Git's cone
  mode also checks out the direct files of each directory above an
  entered layer (here the files of `DHHwasRight/`), and the jj view does
  not show them. Before, jj had 66 more after the enter of `brocanth`:
  the metadata of its other crates.
- On the 1M-file repo, few `LAYER.toml` blobs are unique, so the saving
  is small: the empty `LAYER.toml` of `org` (above the leaf repo), and
  the `LAYER.toml` of `org/r3/crates/c1` until the crate is entered
  (`c0` has the same blob as `org/r3`).
- The layer index costs 328 KB for 5,001 layers (7.4 KB for 79), in
  the working-copy state. The enter times did not change beyond the
  noise of one run (0.25 s and 0.34-0.41 s for the two enters).

#### 8.6.2 Pipelined enter

The change above made the enter of `org/r3/crates/c1` slower (2
requests instead of 1), because the `LAYER.toml` of the crate was no
longer local. A first fix fetched the `LAYER.toml` of each nested layer
in the closure directories with the view files. That has no bound: an
enter of the org layer fetched each `LAYER.toml` of the repo (1,601
blobs here, millions in a very large repo, in one request). It also
made jj fetch other blobs than the Git tree clone. It is reverted.

Now both clients follow one rule (spec §3.5). The trees are local in a
`blob:none` clone, so the blobs of a closure layer are known from the
trees before its `LAYER.toml` is read. The closure walk fetches a
missing `LAYER.toml` together with the blobs of the closure layers that
it found so far: in jj, the view blobs of these layers
(`prefetch::layer_blobs`); in Git, the cone blobs (own files, and the
direct files of each directory above), so that `git sparse-checkout
reapply` has nothing left to fetch. An enter makes one request for each
include level whose `LAYER.toml` is not local, plus one if blobs are
still missing after the walk. No blob of a layer outside the closures.

Requests per step, both clients (the tests count `git fetch` processes
in Git's trace2 event log):

| Step | 1M files, before | after | DHHwasRight, before | after |
|---|---|---|---|---|
| first check-out of the leaf repo (jj), enter (Git) | 2 | 1 | 2 | 1 |
| enter of the middle repo | 1 | 1 | 2 | 1 |
| enter of the crate (jj) | 1 | 2 | 1 | 1 |
| enter of the crate (Git) | 2 | 2 | 2 | 1 |
| leave of the crate | 0 | 0 | 0 | 0 |
| enter of the org layer after the leave (jj) | 2 | 1 | 2 | 1 |

Release builds of `origin/main` (before) and of this change (after),
median of 5 runs, alternating before and after, on battery power,
1-minute load 3-5. Each run is a new partial clone, and each `git
fetch` writes a trace2 event log.

| Step | 1M files, before | after | DHHwasRight, before | after |
|---|---|---|---|---|
| jj: first check-out of the leaf repo (`layer-add`, `new`) | 0.41 s | 0.32 s | 0.39 s | 0.31 s |
| jj: enter of the middle repo | 0.27 s | 0.26 s | 0.39 s | 0.30 s |
| jj: enter of the crate | 0.35 s | 0.45 s | 0.23 s | 0.24 s |
| jj: leave of the crate | 0.18 s | 0.18 s | 0.15 s | 0.15 s |
| jj: enter of the org layer | 4.78 s | 4.84 s | 0.32 s | 0.24 s |
| Git: enter of the leaf repo | 0.32 s | 0.30 s | 0.29 s | 0.25 s |
| Git: enter of the middle repo | 0.24 s | 0.24 s | 0.31 s | 0.28 s |
| Git: enter of the crate | 0.34 s | 0.37 s | 0.30 s | 0.25 s |
| jj local blobs: leaf / middle / crate / org | 200 / 400 / 798 / 2,399 | 200 / 399 / 798 / 801 | 52 / 330 / 341 / 352 | 52 / 263 / 275 / 277 |
| Git local blobs: leaf / middle / crate / org | 203 / 402 / 801 / 801 | same | 54 / 265 / 277 / 277 | same |

- jj now has the blobs of Git, less the direct files of the
  directories above an entered layer (3 on the 1M-file repo, 2 on
  DHHwasRight), which the jj view does not show. After the enter of the
  org layer, which shows them, the counts are equal.
- The enter of the org layer fetches 3 blobs in jj (its own files),
  not 1,601. It takes 4.8 s before and after: the view walks the 1M
  paths below `org/`.
- The enter of `org/r3/crates/c1` on the 1M-file repo makes 2 requests:
  the first takes the `LAYER.toml` and the files of c1. The `LAYER.toml`
  of c0 (its include) has the same blob as the one of `org/r3`, so it is
  local, but the files of c0 are not. They are known only after the
  `LAYER.toml` of c1 is read. With no speculative fetch, 2 requests is
  the minimum here, and the Git tree clone also makes 2 (before and
  after). On DHHwasRight the crate includes nothing: 1 request.

#### 8.6.3 Pruned closure walk

The enter of the org layer took 4.8 s on the 1M-file repo, and 0.15 s
in the Git tree clone. The view of `org` has 3 own files: each
directory below `org/` is a nested layer. But the view build, the
prefetch and the full write-back walked each closure directory with a
prefix matcher, so they read the 1M paths below `org/` and dropped
them in the model.

`wc::closure_entries` walks each closure directory and stops at a
subdirectory whose tree has a `LAYER.toml` (a file or a symlink, not
under `.layer/`) and that is not in the closure. Of such a nested
layer, only the `LAYER.toml` entry comes: the model needs its path to
know the owner of the paths below it, and never its content (§8.6.1)
or the files below it. A closure layer below a nested layer is a root
of its own walk. So a walk reads the trees of the own files of the
closure plus one tree per nested layer, whatever the size of the nested
layers. `JJ_LAYER_VIEW_LOG` gets one line per walk (since §8.6.4, one
line per walked directory: `closure walk: <dir>: <n> trees, <m> nested
layers`).

- jj-lib 0.48 has `DifferenceMatcher`, but a matcher cannot do this:
  `Matcher::visit` gets a path, not the tree, and only the tree of a
  subdirectory tells that it is a layer. A matcher would need the list
  of nested layers first, from a walk or from the layer index of that
  tree (§8.6.1), which exists only for the tree of `@`. So the walk is
  explicit: it reads up to `Store::concurrency` trees at once, as
  `entries_matching` does, through the store's tree cache.
- Users: `read_tree` (the view build, the full write-back and its E9
  refusals, `layer-log`, `layer-override`, `layer-rebase`, enter and
  leave) and `prefetch::layer_blobs`.
- A conflicted tree keeps the full walk of each closure directory.
- `patch_view` (the incremental update) diffs two trees: it reads only
  the subtrees that differ. It now skips a changed path below a nested
  layer outside the closure, so that a change in many nested layers
  does not reach `PATCH_LIMIT`. A changed `LAYER.toml` is kept, and an
  added or removed one still makes a full build.
- `Repo::closure_fileset` (`jj layer-log`) names only the top nested
  layers of each closure layer. A nested layer cuts the layers below
  it, so the fileset is the same, also with the pruned file list.
- `jj layer-ls` lists all layers, so it reads the layer index. The
  first run on a tree with no index still walks all trees (0.42 s
  here).
- With `JJ_LAYER_VERIFY_VIEW=1` (all tests), the view build and the
  prefetch also walk all of each closure directory and fail if the view,
  its diagnostics, the closure fileset or the blob set differ.
  `JJ_LAYER_NO_PRUNE=1` turns the pruned walk off, to measure both ways.

`scripts/jj-tree.nu` now also enters the top layer after the leave
(`--top`), then runs `jj status`. Release builds of `origin/main`
(before) and of this change (after), median of 5 runs, alternating,
on mains power, 1-minute load 4-5, no sleep during a run. Each run is a
new partial clone.

| Step | 1M files, before | after | DHHwasRight, before | after |
|---|---|---|---|---|
| first check-out of the leaf repo (`layer-add`, `new`) | 0.20 + 0.09 s | 0.21 + 0.10 s | 0.19 + 0.09 s | 0.19 + 0.09 s |
| enter of the middle repo | 0.25 s | 0.25 s | 0.27 s | 0.26 s |
| enter of the crate | 0.43 s | 0.43 s | 0.22 s | 0.21 s |
| `jj layer-ls` at the top, median of 5 | 0.02 s | 0.02 s | 0.02 s | 0.02 s |
| `jj status` (warm) | 0.02 s | 0.02 s | 0.02 s | 0.02 s |
| leave of the crate | 0.17 s | 0.17 s | 0.14 s | 0.13 s |
| enter of the org layer after the leave | 4.88 s | 0.27 s | 0.22 s | 0.21 s |
| `jj status` (warm, org layer entered) | 0.02 s | 0.02 s | 0.02 s | 0.02 s |
| local blobs after the org enter | 801 | 801 | 277 | 277 |

- The enter of the org layer is 18 times faster on the 1M-file repo.
  It is still slower than in Git (0.15 s): the enter walks the closure
  more than once (prefetch, the E6 check, the check-out), and fetches 3
  blobs.
- No other step changed beyond the noise. The local blobs and the
  `jj layer-ls` output (SHA-256) are the same before and after.
- On DHHwasRight, the org layer is the root of the tree, and its own
  files are a large part of it, so the walk saves little.

#### 8.6.4 One walk per closure directory

After §8.6.3, `jj layer-enter org` took 0.27 s on the 1M-file repo,
and the Git tree clone 0.15 s. One enter walked the closure 5 times: the
prefetch (one walk per include level), the view check before the
operation, a second `read_tree` for the E6 check, then the prefetch and
the view build again in the switch of `finish`. All of these read the
same tree.

- The pruned walk of a directory now stops at each nested layer, also
  at a nested layer in the closure. So the walk does not depend on the
  closure: `closure_entries` drops the `LAYER.toml` entry of a nested
  layer that is in the closure, because that layer is a directory of
  its own. The result is the same as in §8.6.3.
- `wc::dir_walks` keeps the walk of each directory, keyed by the root
  tree ID, for the duration of the process. The prefetch levels, the
  view check, the E6 check and the view build of `finish` share it.
  Only the last root tree is kept, so the memory stays bounded.
- The E6 check takes the model of the view check (`wc::view_model`).
- A `prefetch_view` that ended for a (Git directory, tree, view) is not
  done again in the same process. The second call in `finish` started
  the same `git config` and `git cat-file` processes for nothing.
- `JJ_LAYER_VIEW_LOG` gets one `closure walk:` line per walked
  directory. `view_walk_skips_nested_layers` checks that an enter and
  a leave walk each closure directory once, also in a partial clone,
  where the prefetch walks one include level at a time.
- A leave does not walk the old view. The switch in `finish` gets the
  old closure from `closure_ids` (the `LAYER.toml` files only), and the
  check-out diffs the stored view tree with the new one.
- `JJ_LAYER_VERIFY_VIEW=1` still compares the view and the blob set with
  a walk of all of each closure directory (no cache).

Closure walks and trees read per step (`JJ_LAYER_VIEW_LOG`, release
builds, before: `origin/main`). Before, a line is one walk of the whole
closure; after, one walk of one directory.

| Step | 1M files, before | after | DHHwasRight, before | after |
|---|---|---|---|---|
| first check-out of the leaf repo | 2 walks, 36 trees | 1 dir, 18 trees | 2 walks, 48 trees | 1 dir, 24 trees |
| enter of the middle repo | 5 walks, 195 trees | 2 dirs, 39 trees | 5 walks, 570 trees | 2 dirs, 114 trees |
| enter of the crate | 7 walks, 367 trees | 4 dirs, 75 trees | 5 walks, 580 trees | 3 dirs, 117 trees |
| leave of the crate | 5 walks, 195 trees | 2 dirs, 39 trees | 5 walks, 570 trees | 2 dirs, 114 trees |
| enter of the org layer | 5 walks, 15,190 trees | 3 dirs, 3,040 trees | 5 walks, 620 trees | 3 dirs, 126 trees |
| prefetch runs per enter or leave | 2 | 1 | 2 | 1 |

`scripts/jj-tree.nu` steps on one generated repo, release builds of
`origin/main` (before) and of this change (after), median of 5 runs,
alternating, mains power, 1-minute load 4-5, no sleep during a run. Each
run is a new partial clone.

| Step | 1M files, before | after | DHHwasRight, before | after |
|---|---|---|---|---|
| first check-out of the leaf repo (`layer-add`, `new`) | 0.21 + 0.10 s | 0.21 + 0.10 s | 0.19 + 0.10 s | 0.19 + 0.09 s |
| enter of the middle repo | 0.25 s | 0.22 s | 0.28 s | 0.24 s |
| enter of the crate | 0.42 s | 0.39 s | 0.21 s | 0.18 s |
| `jj layer-ls` at the top, median of 5 | 0.02 s | 0.02 s | 0.02 s | 0.02 s |
| `jj status` (warm) | 0.02 s | 0.02 s | 0.02 s | 0.02 s |
| leave of the crate | 0.17 s | 0.15 s | 0.13 s | 0.10 s |
| enter of the org layer after the leave | 0.27 s | 0.21 s | 0.22 s | 0.19 s |
| `jj status` (warm, org layer entered) | 0.02 s | 0.02 s | 0.02 s | 0.02 s |

- Each enter and leave is 0.02-0.06 s faster. The enter of the org
  layer on the 1M-file repo is 0.21 s; the Git tree clone takes 0.15 s.
- The view tree ID, the files in the workspace (800 and 279), the local
  blobs (801 and 277 after the org enter) and the `jj layer-ls` output
  (SHA-256) are the same before and after.

#### 8.6.5 Incremental view after an `include` or `sealed` change

A commit that changed the `include` of a closure layer, or its
`slots`, `dropins` or `sealed` entries, built the full view (§7.6). The
full build walks each closure directory. Now `patch_view` patches the
view in these cases too (`wc.rs`: `ClosureMoves`, `closure_targets`,
`prefix_targets`).

The model resolves a path from its owner, the valid contributions to
it and their order (spec §4.2, §4.3). The patch compares the include
graph of the old and the new closure (the `LAYER.toml` files of the
closure only) and re-resolves the paths where one of these can change:

- A layer that enters the closure: its own files and its contributions,
  from the pruned walk of this layer only (`closure_entries`) and its
  `contrib.toml` records. A layer that leaves: the same, in the old
  tree. Its metadata is local there; the metadata of an entered layer
  in the old tree is not read.
- A layer X in both closures whose own closure changed by the layers D:
  its contributions at a path that a layer of D owns (E1 changes) or
  contributes to (the order of X and that layer changes). Its other
  contributions keep their owner, their validity and their winner.
- A changed `slots`, `dropins` or `sealed` entry of a closure layer: the
  contributions of the closure layers at or below the entry (their
  `.layer/tree/` subtrees and their `contrib.toml` records). An entry
  that is no valid path matches nothing.
- An `include` change that does not change any closure (for example an
  include of a layer that is in the closure already) re-resolves no
  path.

Still a full build, because the change has no bound that the patch
can find cheaply:

- An added or removed `LAYER.toml`: it changes the owner of each path
  below it. The diff now also covers the directories of the layers that
  leave, so it sees such a file there too.
- A closure change in a remapped view: the map puts each included layer
  at its layer ID, so a closure change moves paths (`Remap::new`).
- A tree without the layer (old or new), a conflict, a metadata file
  that is not a file, more than `PATCH_LIMIT` paths (an entered layer
  with more own files than the limit), and a path that does not map.

The prefetch of a check-out (`prefetch::prefetch_view`) also walked the
whole new closure when the closure changed. It now diffs the layers of
both closures and walks only the layers that enter.

Bug fixed on the way: in a partial clone, an edit of an `include` in
the workspace failed (`Object ... not found`): the snapshot read the
`LAYER.toml` of the new layer, and the view needs its files, but only a
check-out fetched them. A snapshot whose new commit changes a
`LAYER.toml` now runs the same prefetch first.

`JJ_LAYER_VIEW_LOG` gets a `view patch: <n> paths` line per incremental
update. The tests assert it: an include added and removed (6 paths on
the fixture), all includes removed and undone, an include of a layer
whose override changes the view (vault over `core/legacy.txt`), an
include that a lower layer adds, a sealed path added and removed (3
paths), an include change with file edits, an include change of an
entered layer, a check-out in a partial clone that walks only the
entered layer (`closure walk: vault`, before: all closure
directories), and the fallbacks (remapped view, new `LAYER.toml`).
`JJ_LAYER_VERIFY_VIEW=1` compares each patch with the full build in all
tests, also in the random sequences, which change `include`, `slots`,
`dropins` and `sealed`.

`scripts/jj-tree.nu --include <layer> <other>` (used by `tree-scale.nu
--jj` and `dhh-e2e.nu --jj`) now ends with two commits made in the
default workspace: the entered leaf repo includes another layer, then a
`sealed` path of it on top. The layer workspace checks out each, then
`main@origin`, which undoes both. Release builds of `origin/main`
(before) and of this change (after), 10 runs each: 5 pairs before then
after, 5 pairs after then before. Median, mains power, 1-minute load
6.3-8.7 (a pair that rose above 10 is left out and run again), no sleep
during a run. Each run is a new partial clone.

| Step | 1M files, before | after | DHHwasRight, before | after |
|---|---|---|---|---|
| check-out: the leaf repo includes another layer | 0.31 s, full | 0.28 s, 201 paths | 0.11 s, full | 0.10 s, 13 paths |
| check-out: a `sealed` path of the leaf repo | 0.12 s, full | 0.10 s, 1 path | 0.11 s, full | 0.10 s, 1 path |
| check-out of `main@origin` (both undone) | 0.14 s, full | 0.11 s, 201 paths | 0.10 s, full | 0.09 s, 13 paths |
| other steps (enters, leave, `layer-ls`, `status`) | same | within ±0.02 s | same | within ±0.02 s |

- The full build of these views is already small after §8.6.3-8.6.4
  (the org layer is entered, so the build walks 3,040 trees of `org/`),
  so the patch saves 0.02-0.03 s here. The patch reads only the entered
  layer and the paths that the change touches, so the saving grows with
  the closure: the 385k-file view of §7.6 built the full view (about
  1.5 s CPU at 1M) for each such change.
- With `JJ_LAYER_VERIFY_VIEW=1`, one run on each repo: each patch
  equals the full build. The files in the workspace (800 and 279), the
  local blobs (798 and 275) and the `jj layer-ls` output (SHA-256) are
  the same before and after.
- The Git tree clone has no such full rebuild. Its post-checkout hook
  recomputes the closures from the `LAYER.toml` files of the closures,
  computes the cone from the trees between each closure layer and its
  nested layers, and rewrites the sparse-checkout file only if it
  differs; `git sparse-checkout reapply` with the sparse index then
  touches only the entries that change. It has no view resolution, so
  `sealed` changes nothing there. No change.
