//! The `layer-*` commands of a layer workspace.
//!
//! - `layer-override`, `layer-whiteout`: rewrite `@` with the plan of
//!   `layer::explicit` (spec §4.5), as `layer override` and `layer
//!   whiteout` do in a Git working tree.
//! - `layer-rebase`: rewrite `@` with the plan of `layer::rebase` (spec
//!   §4.4); a text conflict stays a jj conflict.
//! - `layer-restore`: write the view over refused edits.
//! - `layer-log`: `jj log` limited to the closure of the layer, or to
//!   view paths.
//! - `layer-gc`: remove unneeded trees from the view store.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use futures::{AsyncReadExt as _, StreamExt as _};
use jj_cli::cli_util::{CommandHelper, WorkspaceCommandHelper};
use jj_cli::command_error::{CommandError, internal_error, user_error};
use jj_cli::ui::Ui;
use jj_lib::backend::{CopyId, FileId, TreeValue};
use jj_lib::commit::Commit;
use jj_lib::default_index::DefaultMutableIndex;
use jj_lib::matchers::{EverythingMatcher, Matcher, PrefixMatcher};
use jj_lib::merge::Merge;
use jj_lib::merged_tree::MergedTree;
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::object_id::ObjectId as _;
use jj_lib::repo::{MutableRepo, Repo as _};
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::store::Store;
use jj_lib::working_copy::WorkingCopy as _;
use layer::explicit::{self, Op};
use layer::model::{
    Blobs as _, LAYER_FILE, ROOT, entered_of, layer_candidates, layer_file_id, layers_under,
    prefix, view_name,
};
use layer::rebase;
use layer::remap::Remap;

use crate::prefetch;
use crate::wc::{
    LayerWorkingCopy, Selection, check_metadata, closure_ids, has_layer, load_repo, path_map,
    read_tree, record_selection, repo_path, view_sources,
};

pub(crate) fn user(e: impl ToString) -> CommandError {
    user_error(e.to_string())
}

/// Repo view path of a view path argument (relative to the current
/// directory), a file or a directory. `dir_to_repo` maps a file as
/// `to_repo` does, and refuses a directory that would select paths shown
/// outside it, as `layer rebase` does in a Git working tree. The root of
/// the view is no single path: an error.
fn repo_path_arg(
    ws: &WorkspaceCommandHelper,
    map: &Remap,
    path: &str,
) -> Result<String, CommandError> {
    let view = ws.parse_file_path(path)?;
    if view.is_root() {
        return Err(user(format!(
            "{path} is the root of the view, not a file: name a file"
        )));
    }
    map.dir_to_repo(view.as_internal_file_string())
        .map_err(user)
}

/// Repo view paths of view path arguments, as `repo_path_arg` maps them.
/// The root of the view means the whole view (all layers of the closure):
/// `None`, the same as no path. A remapped root is not the own directory
/// of the layer.
fn repo_path_args(
    ws: &WorkspaceCommandHelper,
    map: &Remap,
    paths: &[String],
) -> Result<Option<Vec<String>>, CommandError> {
    for p in paths {
        if ws.parse_file_path(p)?.is_root() {
            return Ok(None);
        }
    }
    paths
        .iter()
        .map(|p| repo_path_arg(ws, map, p))
        .collect::<Result<_, _>>()
        .map(Some)
}

/// The layer working copy of the workspace.
pub(crate) fn layer_wc(ws: &WorkspaceCommandHelper) -> Result<&LayerWorkingCopy, CommandError> {
    ws.working_copy()
        .downcast_ref::<LayerWorkingCopy>()
        .ok_or_else(|| user("not a layer workspace: create one with `jj layer-add`"))
}

/// `jj layer-restore`: write the view of `@` over refused edits at
/// `paths` (all refused edits if empty), so the next snapshot is clean.
/// `jj restore` cannot: `@` equals its parent at a refused path.
pub async fn restore(
    ui: &mut Ui,
    command: &CommandHelper,
    paths: &[String],
) -> Result<(), CommandError> {
    // After the snapshot, the disk differs from the view only at refused
    // edits.
    let mut ws = command.workspace_helper(ui).await?;
    let matcher = ws.parse_file_patterns(ui, paths)?.to_matcher();
    let wc = layer_wc(&ws)?;
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    let mut rt = read_tree(&commit.tree(), wc.layer()).await.map_err(user)?;
    let repo = load_repo(&mut rt, wc.layer()).map_err(user)?;
    check_metadata(&repo, &rt, wc.layer()).map_err(user)?;
    let mut todo = Vec::new();
    {
        let mut diff = wc.view().diff(wc.disk(), matcher.as_ref());
        while let Some(entry) = diff.next().await {
            let view = entry.values?.before;
            let value = view.as_resolved().cloned().ok_or_else(|| {
                user(format!(
                    "{} has a conflict in the view: layer-restore cannot write it",
                    entry.path.as_internal_file_string()
                ))
            })?;
            todo.push((entry.path, value));
        }
    }
    if todo.is_empty() {
        writeln!(ui.status(), "Nothing to restore.")?;
        return Ok(());
    }
    wc.save_refused(matcher.as_ref()).await.map_err(user)?;
    let root = ws.workspace_root().to_owned();
    let store = ws.repo().store().clone();
    let op = ws.repo().op_id().clone();
    let shown: Vec<String> = todo.iter().map(|(p, _)| ws.format_file_path(p)).collect();
    let (locked, _) = ws.start_working_copy_mutation().await?;
    for (path, value) in &todo {
        write_disk(&store, &root, path, value.as_ref()).await?;
    }
    locked.finish(op).await?;
    for p in shown {
        writeln!(ui.status(), "Restored {p}")?;
    }
    // Record the clean disk now, so no refusal shows again.
    ws.maybe_snapshot(ui).await?;
    Ok(())
}

/// Replace the file at `path` with `value` (`None`: remove it).
async fn write_disk(
    store: &Store,
    root: &Path,
    path: &RepoPath,
    value: Option<&TreeValue>,
) -> Result<(), CommandError> {
    let file = path.to_fs_path(root).map_err(user)?;
    match fs::symlink_metadata(&file) {
        Ok(m) if m.is_dir() => {
            return Err(user(format!("{}: is a directory", file.display())));
        }
        Ok(_) => fs::remove_file(&file)?,
        Err(_) => {}
    }
    let Some(value) = value else {
        return Ok(());
    };
    fs::create_dir_all(file.parent().unwrap())?;
    match value {
        TreeValue::File { id, executable, .. } => {
            let mut buf = Vec::new();
            store
                .read_file(path, id)
                .await?
                .read_to_end(&mut buf)
                .await?;
            fs::write(&file, buf)?;
            if *executable {
                fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
            }
        }
        TreeValue::Symlink(id) => {
            let target = store.read_symlink(path, id).await?;
            std::os::unix::fs::symlink(target, &file)?;
        }
        _ => return Err(user(format!("{}: unsupported file type", file.display()))),
    }
    Ok(())
}

/// `jj layer-gc`: remove the view trees that the working copy does not
/// need. No snapshot: it changes no tree.
pub async fn gc(ui: &mut Ui, command: &CommandHelper, now: bool) -> Result<(), CommandError> {
    let ws = command.workspace_helper_no_snapshot(ui).await?;
    let grace = if now {
        std::time::Duration::ZERO
    } else {
        crate::view_store::GC_GRACE
    };
    let stats = layer_wc(&ws)?.gc_view_store(grace).await.map_err(user)?;
    writeln!(
        ui.status(),
        "Removed {} view trees, {} left",
        stats.removed,
        stats.left
    )?;
    Ok(())
}

/// `jj layer-log`: `jj log` of the commits that touch the closure of the
/// workspace's layer. It runs this binary again as `jj log -r <revset>`,
/// so all of `jj log` (templates, graph, pager) works as usual. jj-cli
/// 0.48 has no public API to call its log command. Each argument after
/// `--` is a view path, not a fileset.
pub async fn log(ui: &mut Ui, command: &CommandHelper) -> Result<(), CommandError> {
    // No snapshot here: the `jj log` child takes it.
    let ws = command.workspace_helper_no_snapshot(ui).await?;
    let wc = layer_wc(&ws)?;
    let (layer, remap) = (wc.layer().to_string(), wc.remap());
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    let mut rt = read_tree(&commit.tree(), &layer).await.map_err(user)?;
    let repo = load_repo(&mut rt, &layer).map_err(user)?;
    if !repo.layers.contains_key(&layer) {
        return Err(user(format!("@ has no layer {layer}")));
    }
    let (mut args, at, revs, paths, print) = split_log_args(command.string_args())?;
    let closure = repo.closure_fileset(&layer);
    // View paths: their repo view paths in the tree of `@`.
    let map = path_map(&repo, &layer, remap).map_err(user)?;
    let files = match repo_path_args(&ws, &map, &paths)? {
        Some(targets) if !targets.is_empty() => {
            let fileset = repo.target_fileset(&layer, &targets);
            format!("files(({closure}) & ({fileset}))")
        }
        _ => format!("files({closure})"),
    };

    let revset = if revs.is_empty() {
        files
    } else {
        format!("({}) & {files}", revs.join(") | ("))
    };
    if print {
        writeln!(ui.stdout(), "{revset}")?;
        return Ok(());
    }
    args.splice(at + 1..at + 1, ["-r".to_string(), revset]);
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(args)
        .status()?;
    if !status.success() {
        // The child printed the error.
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// `jj log` arguments, index of `log` in them, `-r` revsets, view paths
/// (after `--`), `--print-revset`.
type LogArgs = (Vec<String>, usize, Vec<String>, Vec<String>, bool);

/// Split the full command line (after alias expansion). Global arguments
/// stay where they are; `layer-log` becomes `log`.
fn split_log_args(argv: &[String]) -> Result<LogArgs, CommandError> {
    let mut args = Vec::new();
    let mut revs = Vec::new();
    let mut paths = Vec::new();
    let mut print = false;
    let mut at = None;
    let mut it = argv.iter().skip(1);
    while let Some(a) = it.next() {
        if at.is_none() {
            if a == "layer-log" {
                at = Some(args.len());
                args.push("log".to_string());
            } else {
                args.push(a.clone());
            }
        } else if a == "--" {
            paths.extend(it.by_ref().cloned());
        } else if a == "--print-revset" {
            print = true;
        } else if a == "-r" || a == "--revisions" {
            let v = it
                .next()
                .ok_or_else(|| user(format!("{a} needs a value")))?;
            revs.push(v.clone());
        } else if let Some(v) = a.strip_prefix("--revisions=") {
            revs.push(v.to_string());
        } else if let Some(v) = a.strip_prefix("-r").filter(|v| !v.is_empty()) {
            revs.push(v.strip_prefix('=').unwrap_or(v).to_string());
        } else {
            args.push(a.clone());
        }
    }
    let at = at.ok_or_else(|| user("no layer-log in the command line"))?;
    Ok((args, at, revs, paths, print))
}

/// `jj layer-switch`: show another layer (or toggle remap) in this
/// workspace. One operation records the new selection as an attribute and
/// rewrites `@` with the same content. The rewrite makes the operation
/// change the view, so `jj undo` has something to restore: without it, jj
/// skips the undo as "Nothing changed". The working copy reads the
/// selection of each operation in `finish`, so the switch, its undo and
/// `jj op restore` all reach the disk the same way.
pub async fn switch(
    ui: &mut Ui,
    command: &CommandHelper,
    layer: String,
    remap: Option<bool>,
) -> Result<(), CommandError> {
    let mut ws = command.workspace_helper(ui).await?;
    let wc = layer_wc(&ws)?;
    let new = Selection {
        layer,
        remap: remap.unwrap_or(wc.remap()),
    };
    if !wc.disk_is_view() {
        return Err(user(
            "the workspace has refused edits: run `jj layer-restore` (or undo the edits) first",
        ));
    }
    if new.layer == wc.layer() && new.remap == wc.remap() {
        writeln!(ui.status(), "Nothing changed.")?;
        return Ok(());
    }
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    ws.check_rewritable([commit.id()]).await?;
    // Refuse what would fail in `finish`, before the operation exists.
    let tree = commit.tree();
    prefetch::prefetch_view(&tree, &new.layer, None)
        .await
        .map_err(user)?;
    if !has_layer(&tree, &new.layer).await.map_err(user)? {
        return Err(user(format!(
            "unknown layer {0}: no {0}/LAYER.toml in @",
            new.layer
        )));
    }
    view_sources(&tree, &new.layer, new.remap)
        .await
        .map_err(user)?;

    let name = ws.workspace_name().to_owned();
    let mut tx = ws.start_transaction().into_inner();
    let new_commit = rewrite_unchanged(tx.repo_mut(), &commit).await?;
    tx.repo_mut().rebase_descendants().await?;
    if !tx.repo().has_changes() {
        return Err(user("the rewrite of @ gave the same commit: run it again"));
    }
    record_selection(&mut tx, &name, &new);
    let shown = if new.remap {
        format!("{} (remapped)", new.layer)
    } else {
        new.layer.clone()
    };
    let repo = tx
        .commit(format!(
            "layer-switch: workspace {} shows {shown}",
            name.as_symbol()
        ))
        .await
        .map_err(user)?;
    // As jj-cli does after a transaction: check out the new `@`, then
    // `finish` at the new operation, which switches the view.
    let (mut locked, _) = ws.start_working_copy_mutation().await?;
    locked
        .locked_wc()
        .check_out(&new_commit)
        .await
        .map_err(user)?;
    locked.finish(repo.op_id().clone()).await?;
    writeln!(
        ui.status(),
        "Workspace {} now shows layer {shown}",
        name.as_symbol()
    )?;
    Ok(())
}

/// Refuse an entered set of more than one layer, or of none, for a command
/// that writes the contributions of the current layer: the set owns no
/// `.layer/`.
fn one_layer(layer: &str) -> Result<(), CommandError> {
    match entered_of(layer) {
        None => Ok(()),
        Some(_) => Err(user(format!(
            "the workspace shows {}: this command writes to one layer. Run it in a workspace \
             that shows one layer (`jj layer-switch <layer>`, then `jj undo` brings back the \
             entered layers)",
            view_name(layer)
        ))),
    }
}

/// The selection of the workspace at the operation that `ws` loaded (an
/// older one with `--at-op`).
async fn loaded_selection(ws: &WorkspaceCommandHelper) -> Result<Selection, CommandError> {
    let wc = layer_wc(ws)?;
    Ok(wc
        .selection_at(ws.repo().op_id())
        .await
        .map_err(user)?
        .unwrap_or_else(|| wc.selection()))
}

/// Refuse while a Git rebase runs in the Git repo behind the workspace (a
/// colocated repo): Git keeps its own state of the rebase, and jj imports
/// the moving `HEAD` of Git at each command.
fn refuse_in_rebase(ws: &WorkspaceCommandHelper) -> Result<(), CommandError> {
    match prefetch::git_dir(ws.repo().store()) {
        Some(dir) if prefetch::rebase_running(&dir) => Err(user(format!(
            "a Git rebase runs in {}: finish it (`git rebase --continue`) or abort it first",
            dir.display()
        ))),
        _ => Ok(()),
    }
}

/// The layer of a path argument in `tree` (spec §3.5): the deepest layer
/// directory at or above it. The path need not exist on disk.
async fn layer_of(
    ws: &WorkspaceCommandHelper,
    tree: &MergedTree,
    path: &str,
) -> Result<String, CommandError> {
    let p = ws.parse_file_path(path)?;
    for d in layer_candidates(p.as_internal_file_string()) {
        let file = format!("{}{LAYER_FILE}", prefix(&d));
        if layer_file_id(&file).as_deref() != Some(d.as_str()) {
            continue;
        }
        if tree
            .path_value(&repo_path(&file).map_err(user)?)
            .await?
            .is_present()
        {
            if d.contains(['\n', '\r']) {
                return Err(user(format!(
                    "E8 {d:?}: newline in a layer directory name: not supported"
                )));
            }
            return Ok(d);
        }
    }
    Err(user(format!("{path} is in no layer")))
}

/// Refuse an entered set whose view has a contribution conflict (E6) that
/// no view of one entered layer has: two entered layers that do not
/// include each other contribute to the same path (docs/jj.md §8).
fn new_conflicts(repo: &layer::model::Repo, set: &Selection) -> Vec<String> {
    let mut diags = Vec::new();
    repo.winners(&set.layer, &mut diags);
    let mut own = std::collections::BTreeSet::new();
    for l in set.layers() {
        let mut d = Vec::new();
        repo.winners(&l, &mut d);
        own.extend(d.into_iter().map(|d| d.path));
    }
    diags
        .into_iter()
        .filter(|d| d.code == "E6" && !own.contains(&d.path))
        .map(|d| format!("{}: {}", d.path, d.msg))
        .collect()
}

/// `jj layer-enter <path>`: add the layer of the path to the entered
/// layers of the workspace (spec §3.5). Prints the layers that came in.
pub async fn enter(ui: &mut Ui, command: &CommandHelper, path: &str) -> Result<(), CommandError> {
    let ws = command.workspace_helper(ui).await?;
    let old = loaded_selection(&ws).await?;
    if old.remap {
        return Err(user(
            "the view is remapped and shows one layer: run `jj layer-switch <layer> --no-remap` \
             first",
        ));
    }
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    let layer = layer_of(&ws, &commit.tree(), path).await?;
    let mut set = old.layers();
    if !set.insert(layer.clone()) {
        return Ok(());
    }
    let new = Selection::entered(&set, false);
    change(
        ui,
        command,
        ws,
        &commit,
        &old,
        &new,
        &format!("enters {layer}"),
    )
    .await
}

/// `jj layer-leave <path>`: undo `jj layer-enter` of the layer of the
/// path (spec §3.5). Prints the layers that went out.
pub async fn leave(ui: &mut Ui, command: &CommandHelper, path: &str) -> Result<(), CommandError> {
    let ws = command.workspace_helper(ui).await?;
    let old = loaded_selection(&ws).await?;
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    let mut set = old.layers();
    // A layer that `@` no longer has can leave by its ID.
    let named = ws.parse_file_path(path)?;
    let layer = match set.get(named.as_internal_file_string()) {
        Some(l) => l.clone(),
        None if named.is_root() && set.contains(ROOT) => ROOT.to_string(),
        None => layer_of(&ws, &commit.tree(), path).await?,
    };
    if !set.remove(&layer) {
        return Err(user(format!(
            "layer {layer} is not entered: `jj layer-enter` did not name it"
        )));
    }
    let new = Selection::entered(&set, old.remap);
    change(
        ui,
        command,
        ws,
        &commit,
        &old,
        &new,
        &format!("leaves {layer}"),
    )
    .await
}

/// One operation that sets the entered layers to `new` and rewrites `@`
/// with the same content, as `jj layer-switch` does (see `switch`), so
/// `jj undo` and `jj op restore` bring back the old set. Before the
/// operation: the refusals of `switch`, a Git rebase, and new contribution
/// conflicts of an enter. The blobs of the new view are fetched first in a
/// partial clone (`prefetch`). With `--at-op` or `--ignore-working-copy`,
/// only the operation is written: the next command in the workspace
/// shows it.
async fn change(
    ui: &mut Ui,
    command: &CommandHelper,
    mut ws: WorkspaceCommandHelper,
    commit: &Commit,
    old: &Selection,
    new: &Selection,
    what: &str,
) -> Result<(), CommandError> {
    let wc = layer_wc(&ws)?;
    if !wc.disk_is_view() {
        return Err(user(
            "the workspace has refused edits: run `jj layer-restore` (or undo the edits) first",
        ));
    }
    refuse_in_rebase(&ws)?;
    let may_update =
        !command.global_args().ignore_working_copy && wc.operation_id() == ws.repo().op_id();
    ws.check_rewritable([commit.id()]).await?;
    let tree = commit.tree();
    prefetch::prefetch_view(&tree, &new.layer, None)
        .await
        .map_err(user)?;
    view_sources(&tree, &new.layer, new.remap)
        .await
        .map_err(user)?;
    let mut rt = read_tree(&tree, &new.layer).await.map_err(user)?;
    let repo = load_repo(&mut rt, &new.layer).map_err(user)?;
    let conflicts = new_conflicts(&repo, new);
    if !conflicts.is_empty() {
        let list = conflicts.join("\n  ");
        if new.layers().len() > old.layers().len() {
            return Err(user(format!(
                "E6: the entered layers contribute to the same path, and neither includes the \
                 other:\n  {list}\nLeave one of these layers first, or add an include between \
                 them"
            )));
        }
        writeln!(
            ui.warning_default(),
            "The view shows the lower file at these paths (E6):\n  {list}"
        )?;
    }
    let before = closure_ids(&tree, &old.layer).await.map_err(user)?;
    let after = closure_ids(&tree, &new.layer).await.map_err(user)?;

    let name = ws.workspace_name().to_owned();
    let mut tx = ws.start_transaction().into_inner();
    let new_commit = rewrite_unchanged(tx.repo_mut(), commit).await?;
    tx.repo_mut().rebase_descendants().await?;
    if !tx.repo().has_changes() {
        return Err(user("the rewrite of @ gave the same commit: run it again"));
    }
    record_selection(&mut tx, &name, new);
    let repo = tx
        .commit(format!("layer-{what}: workspace {}", name.as_symbol()))
        .await
        .map_err(user)?;
    if may_update {
        let (mut locked, _) = ws.start_working_copy_mutation().await?;
        locked
            .locked_wc()
            .check_out(&new_commit)
            .await
            .map_err(user)?;
        locked.finish(repo.op_id().clone()).await?;
    }
    let real = |s: &std::collections::BTreeSet<String>, o: &std::collections::BTreeSet<String>| {
        s.difference(o)
            .filter(|l| entered_of(l).is_none())
            .cloned()
            .collect::<Vec<_>>()
    };
    for l in real(&after, &before)
        .into_iter()
        .chain(real(&before, &after))
    {
        writeln!(ui.stdout(), "{l}")?;
    }
    Ok(())
}

/// `jj layer-ls [<path>]`: one `<state>\t<layer>` line for each layer at
/// or below the path (default: the current directory), as `layer ls`
/// prints it (spec §3.5). State: `entered`, `closure` or `out`. Reads tree
/// objects and the `LAYER.toml` files of the closure only.
pub async fn ls(
    ui: &mut Ui,
    command: &CommandHelper,
    path: Option<&str>,
) -> Result<(), CommandError> {
    let ws = command.workspace_helper_no_snapshot(ui).await?;
    let wc = layer_wc(&ws)?;
    let sel = wc.selection();
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    let tree = commit.tree();
    let dir = match (path, sel.remap) {
        (None, true) => RepoPathBuf::root(),
        (Some(_), true) => {
            return Err(user(
                "the view is remapped: run `jj layer-ls` without a path to list all layers",
            ));
        }
        (p, false) => ws.parse_file_path(p.unwrap_or("."))?,
    };
    let mut ids = std::collections::BTreeSet::new();
    let matcher: Box<dyn Matcher> = match dir.is_root() {
        true => Box::new(EverythingMatcher),
        false => Box::new(PrefixMatcher::new([&dir])),
    };
    let mut entries = tree.entries_matching(matcher.as_ref());
    while let Some((p, _)) = entries.next().await {
        if let Some(id) = layer_file_id(p.as_internal_file_string()) {
            ids.insert(id);
        }
    }
    let entered: Vec<String> = sel.layers().into_iter().collect();
    let closure = closure_ids(&tree, &sel.layer).await.map_err(user)?;
    let mut out = String::new();
    for (state, id) in layers_under(&ids, &entered, &closure, dir.as_internal_file_string()) {
        out.push_str(&format!("{state}\t{id}\n"));
    }
    ui.stdout().write_all(out.as_bytes())?;
    Ok(())
}

/// Rewrite `commit` with no change (same change ID). A second rewrite of
/// the same commit in the same second gives the ID of the first, hidden
/// one, and jj-lib refuses it: move the committer time back one second
/// until the ID is new, as jj's Git backend does.
async fn rewrite_unchanged(
    repo: &mut MutableRepo,
    commit: &Commit,
) -> Result<Commit, CommandError> {
    let mut builder = repo.rewrite_commit(commit).await.detach();
    // jj-lib checks only with its default index: another index can say
    // that it has each ID.
    if repo
        .mutable_index()
        .downcast_ref::<DefaultMutableIndex>()
        .is_some()
    {
        loop {
            let id = builder.write_hidden().await?.id().clone();
            if !repo.index().has_id(&id).await.map_err(internal_error)? {
                break;
            }
            let mut committer = builder.committer().clone();
            committer.timestamp.timestamp.0 -= 1000;
            builder.set_committer(committer);
        }
    }
    Ok(builder.attach(repo).write().await?)
}

/// `path` is a view path (relative to the current directory) of the
/// current layer workspace. In a remapped view, the target is its repo
/// view path (spec §4.6); else the view path is the target.
pub async fn explicit(
    ui: &mut Ui,
    command: &CommandHelper,
    path: &str,
    op: Op,
) -> Result<(), CommandError> {
    let mut ws = command.workspace_helper(ui).await?;
    let wc = layer_wc(&ws)?;
    let (layer, remap) = (wc.layer().to_string(), wc.remap());
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    ws.check_rewritable([commit.id()]).await?;

    let tree = commit.tree();
    let mut rt = read_tree(&tree, &layer).await.map_err(user)?;
    let repo = load_repo(&mut rt, &layer).map_err(user)?;
    if !repo.layers.contains_key(&layer) {
        return Err(user(format!("@ has no layer {layer}")));
    }
    one_layer(&layer)?;
    // A rewrite of a conflicted `contrib.toml` would drop the other sides.
    check_metadata(&repo, &rt, &layer).map_err(user)?;
    let map = path_map(&repo, &layer, remap).map_err(user)?;
    let target = repo_path_arg(&ws, &map, path)?;
    let plan = explicit::plan(&repo, &layer, &target, op).map_err(user)?;

    let mut builder = MergedTreeBuilder::new(tree.clone());
    // Same tree value as the lower content: blob and executable bit.
    let content = match &plan.content {
        Some(_) => Some(rt.values.get(&plan.lower.path).cloned().ok_or_else(|| {
            user(format!(
                "{target} has a conflict: resolve the conflict first, then override it"
            ))
        })?),
        None => None,
    };
    builder.set_or_remove(repo_path(&plan.tree).map_err(user)?, content);
    let file = plan.contrib_file();
    let old = match rt.values.get(&file) {
        Some(TreeValue::File { id, .. }) => Some(rt.read(&id.hex()).map_err(user)?),
        _ => None,
    };
    let rp = repo_path(&file).map_err(user)?;
    let value = match plan.rewrite_contrib(old.as_deref()).map_err(user)? {
        Some(bytes) => {
            let id = tree.store().write_file(&rp, &mut bytes.as_slice()).await?;
            Some(TreeValue::File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            })
        }
        None => None,
    };
    builder.set_or_remove(rp, value);
    let new_tree = builder.write_tree().await?;

    let mut tx = ws.start_transaction();
    tx.repo_mut()
        .rewrite_commit(&commit)
        .await
        .set_tree(new_tree)
        .write()
        .await?;
    tx.repo_mut().rebase_descendants().await?;
    let name = match op {
        Op::Override => "layer-override",
        Op::Whiteout => "layer-whiteout",
    };
    tx.finish(ui, format!("{name} {target}")).await?;
    let shown = if plan.content.is_some() {
        &plan.tree
    } else {
        &file
    };
    writeln!(ui.status(), "{}\t{target}\t{shown}", plan.kind)?;
    Ok(())
}

/// Conflict labels of the trees that `layer-rebase` merges.
const REBASE_LABELS: [&str; 3] = ["override", "base", "lower content"];

/// `jj layer-rebase [<path>...]`: rebase the stale overrides (and, with
/// `accept`, whiteouts) of the layer in `@`, in one transaction, with the
/// plan of `layer::rebase` (spec §4.4). Paths are view paths. A text
/// merge that does not resolve stays a jj conflict in the commit.
pub async fn rebase(
    ui: &mut Ui,
    command: &CommandHelper,
    paths: &[String],
    accept: bool,
) -> Result<(), CommandError> {
    let mut ws = command.workspace_helper(ui).await?;
    let wc = layer_wc(&ws)?;
    let (layer, remap) = (wc.layer().to_string(), wc.remap());
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    ws.check_rewritable([commit.id()]).await?;

    let tree = commit.tree();
    let mut rt = read_tree(&tree, &layer).await.map_err(user)?;
    let repo = load_repo(&mut rt, &layer).map_err(user)?;
    if !repo.layers.contains_key(&layer) {
        return Err(user(format!("@ has no layer {layer}")));
    }
    one_layer(&layer)?;
    check_metadata(&repo, &rt, &layer).map_err(user)?;
    let map = path_map(&repo, &layer, remap).map_err(user)?;
    let targets = repo_path_args(&ws, &map, paths)?.unwrap_or_default();
    let plan = rebase::plan(&repo, &layer, &targets, accept).map_err(user)?;
    for d in &plan.skipped {
        writeln!(ui.warning_default(), "{d}")?;
    }
    if plan.steps.is_empty() {
        writeln!(ui.status(), "Nothing to rebase.")?;
        return Ok(());
    }

    // `ours`: `@` with the new records. For each merge, `base` and
    // `lower` put the base and the lower content at the override path.
    let store = tree.store().clone();
    let file = plan.contrib_file();
    let old = match rt.values.get(&file) {
        Some(TreeValue::File { id, .. }) => rt.read(&id.hex()).map_err(user)?,
        _ => return Err(user(format!("{file} is missing"))),
    };
    let rp = repo_path(&file).map_err(user)?;
    let bytes = plan.rewrite_contrib(&old).map_err(user)?;
    let id = store.write_file(&rp, &mut bytes.as_slice()).await?;
    let mut ours = MergedTreeBuilder::new(tree.clone());
    ours.set_or_remove(
        rp,
        Some(TreeValue::File {
            id,
            executable: false,
            copy_id: CopyId::placeholder(),
        }),
    );
    let ours = ours.write_tree().await?;
    let mut base = MergedTreeBuilder::new(tree.clone());
    let mut lower = MergedTreeBuilder::new(tree.clone());
    let mut merges = 0;
    for step in &plan.steps {
        let rebase::Action::Merge {
            base: base_id,
            lower_path,
            ..
        } = &step.action
        else {
            continue;
        };
        let conflicted =
            |p: &str| user(format!("{p} has a conflict: resolve it first, then rebase"));
        let Some(TreeValue::File { executable, .. }) = rt.values.get(&step.tree) else {
            return Err(conflicted(&step.target));
        };
        let lower_value = rt
            .values
            .get(lower_path)
            .cloned()
            .ok_or_else(|| conflicted(lower_path))?;
        let base_value = TreeValue::File {
            id: FileId::try_from_hex(base_id)
                .ok_or_else(|| user(format!("{file}: bad base {base_id}")))?,
            executable: *executable,
            copy_id: CopyId::placeholder(),
        };
        let p = repo_path(&step.tree).map_err(user)?;
        base.set_or_remove(p.clone(), Some(base_value));
        lower.set_or_remove(p, Some(lower_value));
        merges += 1;
    }
    let new_tree = if merges == 0 {
        ours
    } else {
        let [o, b, l] = REBASE_LABELS.map(String::from);
        MergedTree::merge(Merge::from_vec(vec![
            (ours, o),
            (base.write_tree().await?, b),
            (lower.write_tree().await?, l),
        ]))
        .await?
    };

    let mut tx = ws.start_transaction();
    tx.repo_mut()
        .rewrite_commit(&commit)
        .await
        .set_tree(new_tree.clone())
        .write()
        .await?;
    tx.repo_mut().rebase_descendants().await?;
    let what = if targets.is_empty() {
        layer.clone()
    } else {
        targets.join(" ")
    };
    tx.finish(ui, format!("layer-rebase {what}")).await?;
    for step in &plan.steps {
        let conflict = match step.action {
            rebase::Action::Merge { .. } => {
                let p = repo_path(&step.tree).map_err(user)?;
                !new_tree.path_value(&p).await?.is_resolved()
            }
            _ => false,
        };
        let line = step.report(&layer, conflict);
        if conflict {
            let view = map.to_view(&step.target).map_err(user)?;
            writeln!(ui.status(), "{line}: resolve the conflict at {view}")?;
        } else {
            writeln!(ui.status(), "{line}")?;
        }
    }
    Ok(())
}
