# Merge notes: integration/all-3

This file is on the integration branch only. It records each conflict
of the full merge and its resolution, so that the same resolution can be
used when the pull requests merge one by one.

Base: `phase3/view-cache`. Each merge keeps the behavior of both sides.
After each merge, `cargo build --workspace --all-targets` passed.

`integration/all-3` starts from `integration/all-2` (§1.1 to §1.8) and
merges four more branches (§1.9 to §1.11).

## 1. Merges

### 1.1 `test/jj-sequences` (line B, tip first)

Fast-forward. It contains `phase3/metadata-incremental`,
`phase4/watchman`, `docs/phase4` and `phase4/checkout`. No conflict.

### 1.2 `phase4/parallel-checkout`

| File | Resolution |
|---|---|
| `crates/jj-layer/tests/e2e.rs` | Both sides add tests at the end. Keep both sets. `test/jj-sequences` moved the harness to `tests/common/mod.rs`, so `e2e.rs` lost its `Path` and `Command` imports. The parallel check-out tests need them: add `use std::path::Path;` and `use std::process::Command;`. The helpers (`ws.name`, `view_log`, `mono`, `conflict`) are already in `tests/common`. |

### 1.3 `phase3/view-paths-2` (with `override-visible`, `layer-rebase`, `view-paths`)

| File | Resolution |
|---|---|
| `crates/jj-layer/src/main.rs` | Keep both modules: `mod par_checkout;` and `mod view;`. |
| `crates/jj-layer/tests/e2e.rs` | Both sides add tests at the end. Keep both sets (the parallel check-out tests first, then the view path tests). Close the last test of the first set with `}`. |
| `docs/jj.md` §1 | One row: the commands of both sides (`layer-add [--remap] [--from <workspace>]`, `layer-rebase`, `layer-diff`, `layer-status`, `layer-file-show`). Tests row: e2e count 68, keep the `sequences.rs` text. |

Semantic fix (commit "Set from in the sequence test record after the
override-visible merge"): `override-visible` adds the field `from` to
`Record`. `crates/jj-layer/tests/sequences.rs` builds a `Record` literal,
so the merge does not compile. Add `from: None`. The test writes the
base of the owner file, so an old record keeps the same meaning. Git
shows no text conflict here; only the build fails.

### 1.4 `test/properties` (with `josh-remap-setup`, `remap-rebase`)

| File | Resolution |
|---|---|
| `src/writeback.rs` | The mode-only override fix is in both lines, with the same code (`e.oid != *oid`). Git merges the code line; only the comment conflicts. Keep one implementation and the comment of `test/properties`. Both tests stay: `mode_change_of_override_with_lower_content_keeps_it` (old record) and `same_content_on_an_override_equal_to_the_lower_file_keeps_it` (record with `from`) in `tests/writeback.rs`, and the e2e chmod test. |
| `docs/jj.md` §2 table | Keep the row text of `test/properties` (a put of the same content keeps the override). |
| `tests/remap.rs` | Keep both tests: `remap_maps_directories` (view-paths) and `remap_from_a_clone_tree_equals_the_repo_remap` plus `dir_to_repo_refuses_an_own_dir_that_holds_an_included_layer`. Same resolution as `integration/all`. |

`dir_to_repo` and `to_repo`: no code conflict. `view-paths` lets
`to_repo` map directories (`""` maps to the layer, an included layer
keeps its path). `dir_to_repo` calls `to_repo` and adds the refusal of
an own directory that holds an included layer. Both work together.

### 1.5 `test/josh-proxy-repro` (with `cross-client`, `cross-client-2`)

| File | Resolution |
|---|---|
| `mise.toml` | Keep the tasks of both sides: `e2e-watchman`, `cross-client`, `josh-proxy-repro`. |
| `src/main.rs` | `cross-client-2` removes the refusal of `--layer <other>` in `layer override` and `whiteout` in a remapped clone (the filter now keeps every closure `.layer/`). `remap-rebase` had moved that refusal to `own_remap()` for `contribute` and `rebase`. Resolution: `contribute` calls `remapped()` (no refusal, as `cross-client-2`); `rebase` keeps `own_remap()` (as `remap-rebase`). The doc comment of `own_remap` now names only `layer rebase`. |
| `docs/josh.md` §8.3 | Keep the `--layer <X>` text of `cross-client-2`, the `layer rebase` items of `remap-rebase` (without "as in `override`"), "`layer checkout` refuses", and the new text that the clone has every closure `.layer/`. Drop the old limit item. |

### 1.6 `phase2/ci-check`

| File | Resolution |
|---|---|
| `src/main.rs` imports | `use layer::model::{Blobs, Diag, LAYER_FILE, ROOT, Repo, is_reserved, layer_file_id, prefix};` (as `integration/all`). |
| `PLAN.md` | Keep both status paragraphs: remap and cross-client first, then `layer hook ci`. |
| `docs/josh.md` | Put §8.5 (`layer hook ci`) before §9 (josh-proxy limit). |
| `tests/cli.rs` | Keep both test sets. The remap rebase tests first, then the `ci_*` tests. Same resolution as `integration/all`: the conflict cuts one test of each side in two. |

### 1.7 `phase2/mirror-hardening` (with `docs/secret-layers`, `secret-gate`, `gate-gzip`, `audience-mirror`)

| File | Resolution |
|---|---|
| `src/main.rs` | The hardest one. `ci-check` moves the pre-receive rules into `server_check()`, which returns `Finding`s (a `Diag` plus an optional commit). `secret-gate` adds `Hidden` (S3, E12, redacted messages, `LAYER_READERS`) in the old `pre_receive`. Resolution: keep `server_check`, `ci`, `gh_*` and the whole `Hidden` type. `Change` now holds the loaded repos (base, then tip) instead of the revs, so `pre_receive` loads them once for `Hidden::new` and for E10 (new helper `change_repos`). `pre_receive` prints the findings through `Hidden::report`, in the old order: E10 on the net change, then S3 (`hidden.kept`), then the errors of each commit. `protected()` keeps the `ci-check` form (returns `Vec<Diag>`). `owner_names()` and `name_set()` are the same function: keep `name_set()`. The import list adds `under`. CI does not use `Hidden`: it gets no reader names. |
| `spec/layers.md` §5 | E10 row of `ci-check`, plus the E11 and E12 rows. |
| `spec/layers.md` §6 | pre-receive row of `secret-gate`, then the `layer hook ci` row (adds "no S3"), then `layer acl`. |
| `spec/layers.md` §8 | Rule 8 is the pull request check (code and docs cite "§8 rule 8"). The S3 rule becomes rule 9. Rule 8 gets the item "Rule 9 (S3) does not apply". `docs/secret-layers.md` now cites "spec §8 rule 9". |
| `PLAN.md` | Keep all status paragraphs: remap, filter, cross-client, CI, then secret layers and mirrors. |
| `tests/cli.rs` | Keep both test sets (`ci_*`, then `acl_*` and `pre_receive_hidden_*`). |

Semantic fix (commit "Fit the remap and acl tests to the vault fixture
and the new filter"), two tests fail only after this merge:

- `acl_lists_filters_of_readable_closures` expects the old model A
  filter (`::core/:exclude[::core/.layer/]`). `cross-client-2` changed
  the filter to keep every closure `.layer/`, and `layer acl` prints the
  same filter. New expected value: `:[::core/,::vault/]`.
- `rebase_accepts_a_stale_whiteout_in_a_remapped_clone`: the
  `remapped_clone` helper clones the whole fixture. The new secret layer
  `vault` (with an override of `core/legacy.txt`) stays at the clone
  root, so it shows as a nested layer `product/vault` with a stale
  override. A real `josh-filter --remap product` clone has no `vault`.
  The helper now removes `vault/`.

A rustfmt-only commit follows ("Format the acl assertion after the
filter fix").

### 1.8 `docs/jj-upstream`, `docs/phase4`, `chore/parallel-tests`

`docs/jj-upstream` and `chore/parallel-tests`: no conflict.
`docs/phase4`: already in (merged into `phase4/watchman`).

### 1.9 `fix/jj-dir-paths` (on `test/properties`)

| File | Resolution |
|---|---|
| `crates/jj-layer/src/cmd.rs` `log` | `view-paths-2` already reads the paths after `--` as view paths in every workspace (`split_log_args` returns them) and expands each one with `target_fileset` (the target plus `.layer/tree/<target>` of each closure layer). `fix/jj-dir-paths` rewrote the args after `--` to `root:"<repo path>"`, in a remapped workspace only. Keep the `view-paths-2` code and drop the rewrite of the args. Map each path with the shared helper `repo_path_arg` (`dir_to_repo`) instead of `to_repo`. So `layer-log -- lib` refuses an own directory that holds an included layer, and a file still maps as before. The doc comment now says that each argument after `--` is a view path. |
| `crates/jj-layer/src/cmd.rs` `rebase` | Keep the root check of `view-paths-2` (the root of the view means all contributions) before the helper: `dir_to_repo("")` refuses a layer with an included layer inside its own directory. Map the other paths with `repo_path_arg`. |
| `crates/jj-layer/tests/e2e.rs` | Both sides add tests at the end; the conflict cuts one test of each side in two. Keep both sets. Both sides add `remap_layer_log_takes_view_paths`: keep the `view-paths-2` test with that name and rename the test of `fix/jj-dir-paths` to `remap_layer_log_maps_view_paths_from_a_subdirectory`. |

`explicit` (`layer-override`, `layer-whiteout`) merges with no conflict:
it uses `repo_path_arg`.

### 1.10 `chore/jj-scale-inputs` (with `phase4/parallel-reads`)

No conflict.

### 1.11 `test/jj-sequences-deep` (on `test/jj-sequences`)

| File | Resolution |
|---|---|
| `crates/jj-layer/src/wc.rs` `check_out` | `jj-sequences-deep` clears `state.refused` before the check-out. `parallel-checkout` replaced the single `tree_state.check_out` call with the parallel first check-out and its fallback. Keep the `parallel-checkout` block and put `self.wc.state.refused.clear();` before it, so both check-out paths clear the list. |
| `crates/jj-layer/tests/e2e.rs` | `jj-sequences-deep` only adds tests at the end of its base. Git cuts them into the tests of the other branches. Keep the file of `integration/all-3` and append the new tests (with `CORE_CONF`, `PLATFORM_RW`, `NOW_ALLOWED` and `assert_refused_edit_stays_out`) at the end. |

`tests/sequences.rs`, `tests/common/mod.rs` and `docs/jj.md` merge with
no conflict. The `from: None` fix of §1.3 stays.

Composition with line A (temporary test, not committed): an edit that
stays refused with the "rules allow the edit now" note shows in
`jj layer-status` under "Refused edits", next to an allowed edit in the
view. `jj layer-restore <path>` puts back the view, `layer-status` then
lists no refused edit, and the same content written again lands. This
works because `layer-status` and `layer-restore` compare the view with
the disk, and each snapshot computes `state.refused` again. No merge fix
is necessary.

## 2. Results on the integration branch

| Check | Result |
|---|---|
| `nu scripts/test.nu` | PASS. cli 63, e2e 74, model 42, properties 6, remap 10, sequences 4, writeback 27. |
| `cargo fmt --all --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS |
| Line A commands in line B workspaces (temporary test, not committed) | PASS. `layer-status`, `layer-diff`, `layer-file-show`, `layer-override` and `layer-rebase` (merge of a stale override) work in a workspace from `jj layer-add --from` (clone) and after a parallel first check-out. The disk equals the view after each step. |

Not run: the scripts that need josh-proxy or a Git server
(`josh-proxy-e2e`, `cross-client`, `josh-proxy-repro`,
`audience-mirror-e2e`), and `e2e-watchman`.

## 3. Open points for the owner

1. Closed by `fix/jj-dir-paths`: `jj layer-rebase`, `layer-log`,
   `layer-override` and `layer-whiteout` map path arguments with
   `dir_to_repo` (helper `repo_path_arg`). `layer-diff`, `layer-status`
   and `layer-restore` match paths against view trees, so they need no
   mapping.
2. `own_remap()` still refuses `layer rebase --layer <other>` in a
   remapped clone. After `cross-client-2` the clone has the `.layer/` of
   the other layers, so the refusal may no longer be needed. Decide when
   `remap-rebase` and `cross-client-2` both land.
3. `layer hook ci` gets no reader names, so it does not check S3 (E12)
   and does not redact messages about secret layers. Decide if CI needs
   a `--readers` input.
4. `docs/jj.md` §1 gives 25 writeback tests, 7 remap tests and 68 e2e
   tests; the merged branch has 27, 10 and 74.
5. `jj layer-log -- .` maps the root with `dir_to_repo`. In a layer
   whose own directory holds an included layer, in a remapped
   workspace, it refuses, but
   `jj layer-rebase .` means all contributions. Decide if `layer-log`
   needs the same root rule.

## 4. Recommended merge order for the pull requests

A dry run (`git merge-tree`, one branch at a time, in this order) gives
the conflicts below. A step that inherits an unresolved file from an
earlier step can show more conflicts than a real merge with the earlier
step resolved.

| Step | Branch | Expected conflicts | Notes |
|---|---|---|---|
| 1 | `phase3/override-whiteout` ... `phase3/view-cache` | none (linear) | Merge each in stack order. |
| 2 | `chore/parallel-tests` | none | |
| 3 | `docs/jj-upstream` | none | |
| 4 | `phase3/metadata-incremental` | none | |
| 5 | `docs/phase4` | none | Already in `phase4/watchman`. |
| 6 | `phase4/watchman`, `phase4/checkout`, `phase4/parallel-checkout` | none | |
| 6a | `phase4/parallel-reads`, `chore/jj-scale-inputs` | none | New. They stack on `phase4/parallel-checkout` (§1.10). |
| 7 | `test/jj-sequences` | `crates/jj-layer/tests/e2e.rs` | §1.2: keep both test sets, add the two imports. |
| 7a | `test/jj-sequences-deep` | `crates/jj-layer/src/wc.rs`, `e2e.rs` | New. §1.11: keep the parallel check-out and clear `state.refused` before it; append the new tests. |
| 8 | `phase3/override-visible` | none in text | Build fails: `sequences.rs` needs `from: None` (§1.3). |
| 9 | `phase3/layer-rebase` | `e2e.rs`, `docs/jj.md` | Keep both test sets; one command list. |
| 10 | `phase3/view-paths` | `crates/jj-layer/src/main.rs`, `e2e.rs` | Keep `mod par_checkout;` and `mod view;`. |
| 11 | `phase3/view-paths-2` | `e2e.rs`, `docs/jj.md` | As step 9. |
| 12 | `phase2/ci-check` | none | |
| 13 | `phase2/josh-remap-setup` | `PLAN.md`, `src/main.rs`, `tests/cli.rs`, `tests/remap.rs` | Imports and `cli.rs` as §1.6; `remap.rs` as §1.4. |
| 14 | `phase2/remap-rebase` | `PLAN.md`, `tests/cli.rs` | Keep both. |
| 15 | `test/properties` | `docs/jj.md`, `src/writeback.rs` | §1.4: one fix, both tests. |
| 15a | `fix/jj-dir-paths` | `crates/jj-layer/src/cmd.rs`, `e2e.rs` | New. §1.9: keep the `view-paths-2` log code and map with `repo_path_arg`; keep the root rule in `rebase`; rename the second `remap_layer_log_takes_view_paths`. |
| 16 | `test/cross-client` | `mise.toml` | Keep all tasks. |
| 17 | `test/cross-client-2` | `docs/josh.md`, `src/main.rs`, `tests/cli.rs` | §1.5: no refusal in `contribute`, keep `own_remap` for `rebase`. |
| 18 | `test/josh-proxy-repro` | `docs/josh.md`, `mise.toml` | §9 after §8.5. |
| 19 | `docs/secret-layers` | none | |
| 20 | `phase2/secret-gate` | `PLAN.md`, `spec/layers.md`, `src/main.rs`, `tests/cli.rs` | §1.7: `server_check` plus `Hidden`; S3 is rule 9. Then fix the two tests (acl filter, `remapped_clone` without `vault/`). |
| 21 | `phase2/gate-gzip`, `phase2/audience-mirror`, `phase2/mirror-hardening` | none | |

Why this order: the base stack and line B go first because line B
touches only `crates/jj-layer` and has one conflict. Line A then
resolves each overlap once, in the pull request that brings it.
`ci-check` goes before the remap branches so that the `src/main.rs`
imports and `tests/cli.rs` resolution of `integration/all` applies as is.
`secret-gate` goes last because its `pre_receive` change needs the
`server_check` of `ci-check` and the filter of `cross-client-2`.
Each new branch goes right after its base: `jj-sequences-deep` after
`test/jj-sequences`, `fix/jj-dir-paths` after `test/properties`. A dry
run of `fix/jj-dir-paths` before step 15 also shows the
`tests/remap.rs` conflict of §1.4.
