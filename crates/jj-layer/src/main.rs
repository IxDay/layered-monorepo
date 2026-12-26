//! `jj` with a `layer` working copy: a workspace shows the model B view of
//! one layer (spec §4.3). Built like jj's `cli/examples/custom-working-copy`.

mod cmd;
mod wc;

use jj_cli::cli_util::CliRunner;
use jj_cli::cli_util::CommandHelper;
use jj_cli::command_error::{CommandError, user_error};
use jj_cli::ui::Ui;
use jj_lib::workspace::{WorkingCopyFactories, Workspace};
use layer::explicit::Op;

use wc::{LayerWorkingCopy, LayerWorkingCopyFactory};

// The variant names give the `layer-*` command names.
#[allow(clippy::enum_variant_names)]
#[derive(clap::Parser, Clone, Debug)]
enum LayerCommand {
    /// Add a workspace that shows the view of a layer
    LayerAdd {
        /// Where to create the workspace
        destination: String,
        /// Layer ID, for example `product`
        layer: String,
    },
    /// Copy a lower file into the current layer as an override (or slot
    /// fill), in the working-copy commit
    LayerOverride {
        /// View path of the file
        path: String,
    },
    /// Hide a lower file in the view of the current layer, in the
    /// working-copy commit
    LayerWhiteout {
        /// View path of the file
        path: String,
    },
}

async fn run(ui: &mut Ui, command: &CommandHelper, cmd: LayerCommand) -> Result<(), CommandError> {
    match cmd {
        LayerCommand::LayerAdd { destination, layer } => {
            layer_add(ui, command, destination, layer).await
        }
        LayerCommand::LayerOverride { path } => {
            cmd::explicit(ui, command, &path, Op::Override).await
        }
        LayerCommand::LayerWhiteout { path } => {
            cmd::explicit(ui, command, &path, Op::Whiteout).await
        }
    }
}

async fn layer_add(
    ui: &mut Ui,
    command: &CommandHelper,
    destination: String,
    layer: String,
) -> Result<(), CommandError> {
    let old = command.workspace_helper(ui).await?;
    let dest = command.cwd().join(&destination);
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| user_error("bad destination"))?
        .to_string();
    // Refuse an unknown layer before anything is created.
    let commit = old
        .get_wc_commit()
        .await?
        .ok_or_else(|| user_error("this workspace has no working-copy commit"))?;
    let known = wc::has_layer(&commit.tree(), &layer)
        .await
        .map_err(|e| user_error(e.to_string()))?;
    if !known {
        return Err(user_error(format!(
            "unknown layer {layer}: no {layer}/LAYER.toml in @"
        )));
    }
    std::fs::create_dir_all(&dest)?;
    let factory = LayerWorkingCopyFactory { layer: Some(layer) };
    Workspace::init_workspace_with_existing_repo(
        &dest,
        old.repo_path(),
        old.repo(),
        &factory,
        name.into(),
        Some(old.workspace_name()),
    )
    .await?;
    writeln!(ui.status(), "Created layer workspace in {}", dest.display())?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    let mut factories = WorkingCopyFactories::new();
    factories.insert(
        LayerWorkingCopy::NAME.to_owned(),
        Box::new(LayerWorkingCopyFactory { layer: None }),
    );
    CliRunner::init()
        .add_working_copy_factories(factories)
        .add_subcommand(run)
        .run()
        .into()
}
