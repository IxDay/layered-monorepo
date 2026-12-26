//! `jj layer-override` and `jj layer-whiteout`: rewrite `@` with the plan
//! of `layer::explicit` (spec §4.5), as `layer override` and `layer
//! whiteout` do in a Git working tree.

use jj_cli::cli_util::CommandHelper;
use jj_cli::command_error::{CommandError, user_error};
use jj_cli::ui::Ui;
use jj_lib::backend::{CopyId, TreeValue};
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::object_id::ObjectId as _;
use layer::explicit::{self, Op};
use layer::model::Blobs as _;

use crate::wc::{LayerWorkingCopy, load_repo, read_tree, repo_path};

fn user(e: impl ToString) -> CommandError {
    user_error(e.to_string())
}

/// `path` is a view path (relative to the current directory) of the
/// current layer workspace. The view keeps repo paths, so it is the target.
pub async fn explicit(
    ui: &mut Ui,
    command: &CommandHelper,
    path: &str,
    op: Op,
) -> Result<(), CommandError> {
    let mut ws = command.workspace_helper(ui).await?;
    let layer = ws
        .working_copy()
        .downcast_ref::<LayerWorkingCopy>()
        .ok_or_else(|| user("not a layer workspace: create one with `jj layer-add`"))?
        .layer()
        .to_string();
    let target = ws.parse_file_path(path)?;
    let target = target.as_internal_file_string().to_string();
    let commit = ws
        .get_wc_commit()
        .await?
        .ok_or_else(|| user("this workspace has no working-copy commit"))?;
    ws.check_rewritable([commit.id()]).await?;

    let tree = commit.tree();
    let mut rt = read_tree(&tree).await.map_err(user)?;
    let repo = load_repo(&mut rt).map_err(user)?;
    if !repo.layers.contains_key(&layer) {
        return Err(user(format!("@ has no layer {layer}")));
    }
    let plan = explicit::plan(&repo, &layer, &target, op).map_err(user)?;

    let mut builder = MergedTreeBuilder::new(tree.clone());
    // Same tree value as the lower file: blob and executable bit.
    let content = plan.content.as_ref().map(|_| rt.values[&target].clone());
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
