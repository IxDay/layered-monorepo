//! `layer-diff` and `layer-status`: `jj diff` and `jj status` on the views
//! of commits, with view paths. A commit is the full repo, so the stock
//! commands show repo paths (for example
//! `product/.layer/tree/core/config.yaml` for an override that the view
//! shows at `core/config.yaml`). These commands diff the view trees, which
//! have view paths, with jj's own diff renderer.

use std::io::Write as _;

use futures::StreamExt as _;
use jj_cli::cli_util::{
    CommandHelper, RevisionArg, WorkspaceCommandHelper, print_conflicted_paths,
    print_unmatched_explicit_paths,
};
use jj_cli::command_error::CommandError;
use jj_cli::diff_util::{DiffFormat, DiffFormatArgs};
use jj_cli::formatter::FormatterExt as _;
use jj_cli::ui::Ui;
use jj_lib::commit::Commit;
use jj_lib::copies::CopyRecords;
use jj_lib::merge::Diff;
use jj_lib::merged_tree::MergedTree;
use jj_lib::rewrite::merge_commit_trees;
use jj_lib::ui_path::RepoPathUiConverter;

use crate::cmd::{layer_wc, user};
use crate::wc::view_tree;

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
    view_tree(tree, wc.layer(), wc.remap()).await.map_err(user)
}

/// The merged tree of the parents of `commit`.
async fn parent_tree(
    ws: &WorkspaceCommandHelper,
    commit: &Commit,
) -> Result<MergedTree, CommandError> {
    let parents = commit.parents().await?;
    Ok(merge_commit_trees(ws.repo().as_ref(), &parents).await?)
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
    let (before, after) = if from.is_some() || to.is_some() {
        (resolve(from).await?.tree(), resolve(to).await?.tree())
    } else {
        let commit = resolve(revision).await?;
        (parent_tree(&ws, &commit).await?, commit.tree())
    };
    let before = view_of(&ws, &before).await?;
    let after = view_of(&ws, &after).await?;
    let fileset = ws.parse_file_patterns(ui, paths)?;
    let matcher = fileset.to_matcher();
    let renderer = ws.diff_renderer_for(format)?;
    ui.request_pager();
    renderer
        .show_diff(
            ui,
            ui.stdout_formatter().as_mut(),
            Diff::new(&before, &after),
            matcher.as_ref(),
            &CopyRecords::default(),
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
    let before = view_of(&ws, &parent_tree(&ws, &commit).await?).await?;
    let after = view_of(&ws, &commit.tree()).await?;
    let fileset = ws.parse_file_patterns(ui, paths)?;
    let matcher = fileset.to_matcher();
    print_unmatched_explicit_paths(ui, &ws, &fileset, [&after]).await?;

    let mut changes = Vec::new();
    ws.diff_renderer(vec![DiffFormat::Summary])
        .show_diff(
            ui,
            ui.new_formatter(&mut changes).as_mut(),
            Diff::new(&before, &after),
            matcher.as_ref(),
            &CopyRecords::default(),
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
