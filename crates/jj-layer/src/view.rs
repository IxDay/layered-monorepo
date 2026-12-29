//! `layer-diff` and `layer-status`: `jj diff` and `jj status` on the views
//! of commits, with view paths. A commit is the full repo, so the stock
//! commands show repo paths (for example
//! `product/.layer/tree/core/config.yaml` for an override that the view
//! shows at `core/config.yaml`). These commands diff the view trees, which
//! have view paths, with jj's own diff renderer.
//!
//! `layer-file-show`: `jj file show` on the view of a commit.

use std::io::Write as _;

use futures::StreamExt as _;
use jj_cli::cli_util::{
    CommandHelper, RevisionArg, WorkspaceCommandHelper, print_conflicted_paths,
    print_unmatched_explicit_paths,
};
use jj_cli::command_error::{CommandError, user_error};
use jj_cli::diff_util::{DiffFormat, DiffFormatArgs, get_copy_records};
use jj_cli::formatter::FormatterExt as _;
use jj_cli::ui::Ui;
use jj_lib::backend::{CopyRecord, MergedTreeValue, MergedTreeValueExt as _};
use jj_lib::commit::Commit;
use jj_lib::conflicts::{
    ConflictMaterializeOptions, MaterializedTreeValue, materialize_merge_result,
    materialize_tree_value,
};
use jj_lib::copies::CopyRecords;
use jj_lib::file_util::copy_async_to_sync;
use jj_lib::fileset::{FilePattern, FilesetExpression};
use jj_lib::matchers::{EverythingMatcher, Matcher};
use jj_lib::merge::Diff;
use jj_lib::merged_tree::MergedTree;
use jj_lib::repo::Repo as _;
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::rewrite::merge_commit_trees;
use jj_lib::ui_path::RepoPathUiConverter;
use layer::model::Kind;

use crate::cmd::{layer_wc, user};
use crate::prefetch;
use crate::wc::{load_repo, path_map, read_tree, view_sources, view_tree};

/// The view tree of `tree` in this workspace. The view of the last
/// check-out or snapshot needs no rebuild.
async fn view_of(
    ws: &WorkspaceCommandHelper,
    tree: &MergedTree,
) -> Result<MergedTree, CommandError> {
    let wc = layer_wc(ws)?;
    if let Some(view) = wc.view_of(tree) {
        return Ok(view.clone());
    }
    // A partial clone: the blobs that differ from the checked-out tree.
    prefetch::prefetch_view(tree, wc.layer(), Some(wc.repo_tree()))
        .await
        .map_err(user)?;
    view_tree(tree, wc.layer(), wc.remap(), wc.view_store())
        .await
        .map_err(user)
}

/// The merged tree of the parents of `commit`.
async fn parent_tree(
    ws: &WorkspaceCommandHelper,
    commit: &Commit,
) -> Result<MergedTree, CommandError> {
    let parents = commit.parents().await?;
    Ok(merge_commit_trees(ws.repo().as_ref(), &parents).await?)
}

/// The copy records of the backend from each of `roots` to `head` (as
/// `jj diff` gets them), at view paths. `before` is the repo tree that
/// the view of `roots` comes from. A record stays only if its source is
/// visible in the view of `before` and its target in the view of `head`;
/// the matcher applies to the view path of the target.
async fn view_copies(
    ws: &WorkspaceCommandHelper,
    roots: &[Commit],
    before: &MergedTree,
    head: &Commit,
    matcher: &dyn Matcher,
) -> Result<CopyRecords, CommandError> {
    let store = ws.repo().store();
    let mut raw = Vec::new();
    for root in roots {
        raw.extend(get_copy_records(store, root.id(), head.id(), &EverythingMatcher).await?);
    }
    let mut records = CopyRecords::default();
    // No copies: skip the reads of the closure.
    if raw.is_empty() {
        return Ok(records);
    }
    let wc = layer_wc(ws)?;
    let (layer, remap) = (wc.layer(), wc.remap());
    let (_, from) = view_sources(before, layer, remap).await.map_err(user)?;
    let (_, to) = view_sources(&head.tree(), layer, remap)
        .await
        .map_err(user)?;
    let shown = |map: &std::collections::BTreeMap<String, String>, p: &RepoPath| {
        map.get(p.as_internal_file_string())
            .map(|v| RepoPathBuf::from_internal_string(v.as_str()))
            .transpose()
    };
    let mut kept = Vec::new();
    for r in raw {
        let (Some(source), Some(target)) = (
            shown(&from, &r.source).map_err(user)?,
            shown(&to, &r.target).map_err(user)?,
        ) else {
            continue;
        };
        if matcher.matches(&target) {
            kept.push(CopyRecord {
                source,
                target,
                ..r
            });
        }
    }
    records.add_records(kept);
    Ok(records)
}

/// `jj layer-diff`: the diff of the views of two commits. With `-r`: the
/// parents of the revision and the revision. With `--from`/`--to`: those
/// two revisions (each `@` by default).
pub async fn diff(
    ui: &mut Ui,
    command: &CommandHelper,
    revision: Option<String>,
    from: Option<String>,
    to: Option<String>,
    paths: &[String],
    format: &DiffFormatArgs,
) -> Result<(), CommandError> {
    let ws = command.workspace_helper(ui).await?;
    let resolve = async |r: Option<String>| {
        let r = r.map_or(RevisionArg::AT, RevisionArg::from);
        ws.resolve_single_rev(ui, &r).await
    };
    let (roots, head) = if from.is_some() || to.is_some() {
        (vec![resolve(from).await?], resolve(to).await?)
    } else {
        let commit = resolve(revision).await?;
        (commit.parents().await?, commit)
    };
    let before_repo = merge_commit_trees(ws.repo().as_ref(), &roots).await?;
    let before = view_of(&ws, &before_repo).await?;
    let after = view_of(&ws, &head.tree()).await?;
    let fileset = ws.parse_file_patterns(ui, paths)?;
    let matcher = fileset.to_matcher();
    let copies = view_copies(&ws, &roots, &before_repo, &head, matcher.as_ref()).await?;
    let renderer = ws.diff_renderer_for(format)?;
    ui.request_pager();
    renderer
        .show_diff(
            ui,
            ui.stdout_formatter().as_mut(),
            Diff::new(&before, &after),
            matcher.as_ref(),
            &copies,
            ui.term_width(),
        )
        .await?;
    print_unmatched_explicit_paths(ui, &ws, &fileset, [&before, &after]).await?;
    Ok(())
}

/// `jj layer-status`: the changes of `@` in its view, the refused edits
/// on disk, and the conflicts of the view, all at view paths.
pub async fn status(
    ui: &mut Ui,
    command: &CommandHelper,
    paths: &[String],
) -> Result<(), CommandError> {
    let ws = command.workspace_helper(ui).await?;
    let wc = layer_wc(&ws)?;
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    let parents = commit.parents().await?;
    let before_repo = parent_tree(&ws, &commit).await?;
    let before = view_of(&ws, &before_repo).await?;
    let after = view_of(&ws, &commit.tree()).await?;
    let fileset = ws.parse_file_patterns(ui, paths)?;
    let matcher = fileset.to_matcher();
    let copies = view_copies(&ws, &parents, &before_repo, &commit, matcher.as_ref()).await?;
    print_unmatched_explicit_paths(ui, &ws, &fileset, [&after]).await?;

    let mut changes = Vec::new();
    ws.diff_renderer(vec![DiffFormat::Summary])
        .show_diff(
            ui,
            ui.new_formatter(&mut changes).as_mut(),
            Diff::new(&before, &after),
            matcher.as_ref(),
            &copies,
            ui.term_width(),
        )
        .await?;

    // After the snapshot, the disk differs from the view of `@` only at
    // refused edits.
    let mut refused = Vec::new();
    if wc.view_of(&commit.tree()).is_some() {
        let mut diff = after.diff(wc.disk(), matcher.as_ref());
        while let Some(entry) = diff.next().await {
            let values = entry.values?;
            let c = match (values.before.is_absent(), values.after.is_absent()) {
                (true, _) => 'A',
                (_, true) => 'D',
                _ => 'M',
            };
            refused.push(format!("{c} {}", ws.format_file_path(&entry.path)));
        }
    }

    ui.request_pager();
    let mut formatter = ui.stdout_formatter();
    let formatter = formatter.as_mut();
    let layer = wc.layer();
    let remap = if wc.remap() { ", remapped" } else { "" };
    writeln!(formatter, "Layer view: {layer}{remap}")?;
    if changes.is_empty() && refused.is_empty() {
        writeln!(formatter, "The view has no changes.")?;
    }
    if !changes.is_empty() {
        writeln!(formatter, "Working copy changes (view paths):")?;
        formatter.raw()?.write_all(&changes)?;
    }
    if !refused.is_empty() {
        writeln!(
            formatter.labeled("warning").with_heading("Warning: "),
            "Refused edits, not in @ (`jj layer-restore` puts back the view):"
        )?;
        for line in refused {
            writeln!(formatter.labeled("diff").labeled("untracked"), "{line}")?;
        }
    }
    let template = ws.commit_summary_template();
    write!(formatter, "Working copy  (@) : ")?;
    template.format(&commit, formatter)?;
    writeln!(formatter)?;
    for parent in &parents {
        write!(formatter, "Parent commit (@-): ")?;
        template.format(parent, formatter)?;
        writeln!(formatter)?;
    }
    if after.has_conflict() {
        let conflicts: Vec<_> = after.conflicts_matching(matcher.as_ref()).collect().await;
        if !conflicts.is_empty() {
            writeln!(
                formatter.labeled("warning").with_heading("Warning: "),
                "There are unresolved conflicts at these view paths:"
            )?;
            // `WorkspaceCommandHelper::path_converter` is not public.
            let converter = RepoPathUiConverter::Fs {
                cwd: command.cwd().to_owned(),
                base: ws.workspace_root().to_owned(),
            };
            print_conflicted_paths(conflicts, formatter, &converter)?;
        }
    }
    Ok(())
}

/// `jj layer-file-show`: the content of view paths in the view of a
/// revision, as `jj file show` prints it. A conflict shows with markers.
pub async fn file_show(
    ui: &mut Ui,
    command: &CommandHelper,
    revision: Option<String>,
    paths: &[String],
) -> Result<(), CommandError> {
    let ws = command.workspace_helper(ui).await?;
    let rev = revision.map_or(RevisionArg::AT, RevisionArg::from);
    let commit = ws.resolve_single_rev(ui, &rev).await?;
    let view = view_of(&ws, &commit.tree()).await?;
    let fileset = ws.parse_file_patterns(ui, paths)?;
    // One path: an error that says why the view does not have it.
    if let FilesetExpression::Pattern(FilePattern::FilePath(path) | FilePattern::PrefixPath(path)) =
        &fileset
    {
        let value = view.path_value(path).await?;
        if value.is_absent() {
            return Err(not_in_view(&ws, &commit, path).await?);
        }
        if !value.is_tree() {
            ui.request_pager();
            return write_entry(ui, &ws, &view, path, value).await;
        }
    }
    let matcher = fileset.to_matcher();
    ui.request_pager();
    let mut entries = view.entries_matching(matcher.as_ref());
    while let Some((path, value)) = entries.next().await {
        write_entry(ui, &ws, &view, &path, value?).await?;
    }
    print_unmatched_explicit_paths(ui, &ws, &fileset, [&view]).await?;
    Ok(())
}

/// The error for a view path that the view of `commit` does not have.
async fn not_in_view(
    ws: &WorkspaceCommandHelper,
    commit: &Commit,
    path: &RepoPath,
) -> Result<CommandError, CommandError> {
    let wc = layer_wc(ws)?;
    let layer = wc.layer();
    let shown = ws.format_file_path(path);
    let mut rt = read_tree(&commit.tree(), layer).await.map_err(user)?;
    let repo = load_repo(&mut rt, layer).map_err(user)?;
    let target = path_map(&repo, layer, wc.remap())
        .ok()
        .and_then(|m| m.to_repo(path.as_internal_file_string()).ok());
    let winners = repo.winners(layer, &mut Vec::new());
    let whiteout = target
        .as_deref()
        .and_then(|t| winners.get(t))
        .filter(|(_, c)| c.kind == Kind::Whiteout);
    Ok(match whiteout {
        Some((source, _)) => user_error(format!(
            "{shown} is not in the view of layer {layer}: layer {source} whites it out"
        )),
        None => user_error(format!(
            "No such path in the view of layer {layer}: {shown}"
        )),
    })
}

/// Print one file of a view, as `jj file show` does.
async fn write_entry(
    ui: &Ui,
    ws: &WorkspaceCommandHelper,
    view: &MergedTree,
    path: &RepoPath,
    value: MergedTreeValue,
) -> Result<(), CommandError> {
    let store = ws.repo().store();
    match materialize_tree_value(store, path, value, view.labels()).await? {
        MaterializedTreeValue::File(file) => {
            copy_async_to_sync(file.reader, ui.stdout_formatter().as_mut()).await?;
        }
        MaterializedTreeValue::FileConflict(file) => {
            let options = ConflictMaterializeOptions {
                marker_style: ws.env().conflict_marker_style(),
                marker_len: None,
                merge: store.merge_options().clone(),
            };
            materialize_merge_result(
                &file.contents,
                &file.labels,
                &mut ui.stdout_formatter(),
                &options,
            )?;
        }
        MaterializedTreeValue::OtherConflict { id, labels } => {
            ui.stdout_formatter()
                .write_all(id.describe(&labels).as_bytes())?;
        }
        MaterializedTreeValue::AccessDenied(err) => {
            let p = ws.format_file_path(path);
            writeln!(
                ui.warning_default(),
                "Path '{p}' exists but access is denied: {err}"
            )?;
        }
        MaterializedTreeValue::Symlink { .. } | MaterializedTreeValue::GitSubmodule(_) => {
            let p = ws.format_file_path(path);
            writeln!(ui.warning_default(), "Path '{p}' exists but is not a file.")?;
        }
        MaterializedTreeValue::Absent | MaterializedTreeValue::Tree(_) => {}
    }
    Ok(())
}
