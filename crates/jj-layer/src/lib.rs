//! `jj` with a `layer` working copy: a workspace shows the model B view of
//! one layer (spec §4.3). Built like jj's `cli/examples/custom-working-copy`.
//! A library, so that `crates/jj-layer-server` can reuse the CLI.

mod clone;
mod cmd;
mod layer_index;
mod op_desc;
mod par_checkout;
mod prefetch;
mod view;
mod view_store;
mod wc;

use std::io::Write as _;
use std::path::Path;

use jj_cli::cli_util::CliRunner;
use jj_cli::cli_util::CommandHelper;
use jj_cli::command_error::{CommandError, user_error};
use jj_cli::diff_util::DiffFormatArgs;
use jj_cli::ui::Ui;
use jj_lib::fsmonitor::FsmonitorSettings;
use jj_lib::settings::UserSettings;
use jj_lib::workspace::{WorkingCopyFactories, Workspace};
use layer::explicit::Op;

pub use wc::ExtraStores;
use wc::{LayerWorkingCopy, LayerWorkingCopyFactory, Selection};

// The variant names give the `layer-*` command names.
#[allow(clippy::enum_variant_names)]
#[derive(clap::Parser, Clone, Debug)]
enum LayerCommand {
    /// Add a workspace that shows the view of a layer
    LayerAdd {
        /// Where to create the workspace
        destination: String,
        /// Layer ID, for example `product`. Default with `--from`: the
        /// layer of the source
        #[arg(required_unless_present = "from")]
        layer: Option<String>,
        /// Show the layer's own directory at the workspace root, and each
        /// included layer at its layer ID (spec §4.6)
        #[arg(long)]
        remap: bool,
        /// Clone the files of this layer workspace (APFS `clonefile`) and
        /// check out a new commit on the parents of its `@`. Falls back to
        /// a normal check-out if the source has changes or refused edits,
        /// or is on another volume
        #[arg(long, value_name = "WORKSPACE")]
        from: Option<String>,
    },
    /// Show another layer in this workspace, or toggle the remapped view
    ///
    /// One operation records the layer in the operation log and rewrites
    /// `@` with the same content, so `jj undo` and `jj op restore` bring
    /// back the previous layer. Refused if the workspace has refused edits.
    LayerSwitch {
        /// Layer ID, for example `platform`
        layer: String,
        /// Show the remapped view (spec §4.6). Default: keep the current
        /// choice
        #[arg(long, overrides_with = "no_remap")]
        remap: bool,
        /// Show the view at real paths
        #[arg(long)]
        no_remap: bool,
    },
    /// Add the layer of a path to the layers that this workspace shows
    ///
    /// The layer of a path is the deepest layer directory at or above it.
    /// The path need not exist on disk. The view then shows the own files
    /// of each entered layer and of the layers they include, with their
    /// contributions (spec §3.5). A layer that is not in the view has no
    /// directory. Prints the layers that came in. One operation records
    /// the entered layers, so `jj undo` brings back the old set. Refused
    /// if two entered layers that do not include each other contribute to
    /// the same path (E6), and in a remapped view. In a partial Git clone,
    /// the blobs of the new view are fetched in one request first.
    LayerEnter {
        /// A path in the layer, for example `org/repo/src`
        path: String,
    },
    /// Remove a layer that `layer-enter` added from this workspace
    ///
    /// Its files leave the disk, and its directory too if only ignored
    /// files are left in it. Prints the layers that went out.
    LayerLeave {
        /// A path in the layer, or its layer ID
        path: String,
    },
    /// List the layers at or below a path and their state
    ///
    /// One `<state>\t<layer>` line per layer, as `layer ls` prints it in
    /// a Git tree clone. State: `entered`, `closure` (in the view because
    /// an entered layer includes it) or `out` (not in the view, no
    /// directory on disk).
    LayerLs {
        /// Default: the current directory
        path: Option<String>,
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
    /// 3-way merge each stale override of the current layer, in the
    /// working-copy commit (spec §4.4)
    ///
    /// A text merge that does not resolve becomes a jj conflict in the
    /// commit; the view shows it with conflict markers. A stale whiteout
    /// changes only with --accept.
    LayerRebase {
        /// View paths of the contributions to rebase. Default: all
        paths: Vec<String>,
        /// Also refresh the record of each stale whiteout. Review the
        /// change of the lower content first
        #[arg(long)]
        accept: bool,
    },
    /// Write the view of the working-copy commit over refused edits
    ///
    /// `jj restore` does nothing at a refused edit: the commit has no
    /// change there. A copy of each replaced file goes to
    /// `.jj/working_copy/refused/`.
    LayerRestore {
        /// View paths to restore. Default: all refused edits
        paths: Vec<String>,
    },
    /// Show the diff between the views of two commits, at view paths
    ///
    /// `jj diff` shows repo paths: a commit is the full repo. This command
    /// diffs the layer views of the commits instead. Default: the view of
    /// `@-` against the view of `@`.
    LayerDiff {
        /// Show the changes of this revision against its parents
        #[arg(long, short, conflicts_with_all = ["from", "to"])]
        revision: Option<String>,
        /// Show the changes from this revision (default: `@`)
        #[arg(long)]
        from: Option<String>,
        /// Show the changes to this revision (default: `@`)
        #[arg(long)]
        to: Option<String>,
        /// View paths to diff
        paths: Vec<String>,
        #[command(flatten)]
        format: DiffFormatArgs,
    },
    /// Show the changes of the working-copy commit in the view, at view
    /// paths
    ///
    /// Also shows refused edits (on disk, not in `@`) and the conflicts of
    /// the view.
    LayerStatus {
        /// View paths to show
        paths: Vec<String>,
    },
    /// Print the content of view paths in the view of a revision
    ///
    /// `jj file show` takes repo paths: a commit is the full repo. This
    /// command shows the view of the layer: an override shows its content,
    /// a whited-out file is not in the view, and a conflict shows with
    /// markers.
    LayerFileShow {
        /// The revision to show the view of (default: `@`)
        #[arg(long, short)]
        revision: Option<String>,
        /// View paths to print
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Show `jj log` for the commits that touch the closure of the layer
    ///
    /// The revset is `files(<closure>)`, intersected with `-r` if given.
    /// View paths after `--` limit the log to the commits that change
    /// them: the owner's file and each contribution file of the closure
    /// for that path. Other arguments go to `jj log`.
    LayerLog {
        /// Print the revset and exit, for example for a `revset-aliases`
        /// entry
        #[arg(long)]
        print_revset: bool,
        /// Revisions to show, before the layer filter
        #[arg(long, short)]
        revisions: Vec<String>,
        /// Other `jj log` arguments
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Remove the view trees that this workspace no longer needs
    ///
    /// The view trees live in `.jj/working_copy/view-store/`. The working
    /// copy needs only the trees of its current view: a check-out, `jj
    /// undo` and `jj op restore` build the view again. A command runs this
    /// itself when the store passes 10,000 objects. Trees written in the
    /// last 10 minutes stay.
    LayerGc {
        /// Also remove the trees written in the last 10 minutes. A command
        /// that runs in this workspace at the same time can then fail
        #[arg(long)]
        now: bool,
    },
}

async fn run(
    ui: &mut Ui,
    command: &CommandHelper,
    cmd: LayerCommand,
    stores: ExtraStores,
) -> Result<(), CommandError> {
    match cmd {
        LayerCommand::LayerAdd {
            destination,
            layer,
            remap,
            from,
        } => layer_add(ui, command, destination, layer, remap, from, stores).await,
        LayerCommand::LayerSwitch {
            layer,
            remap,
            no_remap,
        } => {
            let remap = match (remap, no_remap) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            cmd::switch(ui, command, layer, remap).await
        }
        LayerCommand::LayerEnter { path } => cmd::enter(ui, command, &path).await,
        LayerCommand::LayerLeave { path } => cmd::leave(ui, command, &path).await,
        LayerCommand::LayerLs { path } => cmd::ls(ui, command, path.as_deref()).await,
        LayerCommand::LayerOverride { path } => {
            cmd::explicit(ui, command, &path, Op::Override).await
        }
        LayerCommand::LayerWhiteout { path } => {
            cmd::explicit(ui, command, &path, Op::Whiteout).await
        }
        LayerCommand::LayerRebase { paths, accept } => {
            cmd::rebase(ui, command, &paths, accept).await
        }
        LayerCommand::LayerRestore { paths } => cmd::restore(ui, command, &paths).await,
        LayerCommand::LayerDiff {
            revision,
            from,
            to,
            paths,
            format,
        } => view::diff(ui, command, revision, from, to, &paths, &format).await,
        LayerCommand::LayerStatus { paths } => view::status(ui, command, &paths).await,
        LayerCommand::LayerFileShow { revision, paths } => {
            view::file_show(ui, command, revision, &paths).await
        }
        // `cmd::log` reads the raw arguments, so `jj log` gets them as typed.
        LayerCommand::LayerLog { .. } => cmd::log(ui, command).await,
        LayerCommand::LayerGc { now } => cmd::gc(ui, command, now).await,
    }
}

async fn layer_add(
    ui: &mut Ui,
    command: &CommandHelper,
    destination: String,
    layer: Option<String>,
    remap: bool,
    from: Option<String>,
    stores: ExtraStores,
) -> Result<(), CommandError> {
    let dest = command.cwd().join(&destination);
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| user_error("bad destination"))?
        .to_string();
    if let Some(from) = from {
        return clone::layer_add_from(ui, command, &dest, &name, layer, remap, &from, stores).await;
    }
    let layer = layer.expect("clap requires a layer without --from");
    let old = command.workspace_helper(ui).await?;
    // Refuse an unknown layer before anything is created.
    let commit = old
        .get_wc_commit()
        .await?
        .ok_or_else(|| user_error("this workspace has no working-copy commit"))?;
    prefetch::prefetch_view(&commit.tree(), &layer, None)
        .await
        .map_err(|e| user_error(e.to_string()))?;
    let known = wc::has_layer(&commit.tree(), &layer)
        .await
        .map_err(|e| user_error(e.to_string()))?;
    if !known {
        return Err(user_error(format!(
            "unknown layer {layer}: no {layer}/LAYER.toml in @"
        )));
    }
    if remap {
        // Refuse a remap that collides in @ before anything is created.
        wc::view_sources(&commit.tree(), &layer, true)
            .await
            .map_err(|e| user_error(e.to_string()))?;
    }
    std::fs::create_dir_all(&dest)?;
    let factory = LayerWorkingCopyFactory {
        layer: Some(layer.clone()),
        remap,
        stores,
    };
    let (mut ws, repo) = Workspace::init_workspace_with_existing_repo(
        &dest,
        old.repo_path(),
        old.repo(),
        &factory,
        name.clone().into(),
        Some(old.workspace_name()),
    )
    .await?;
    // jj-lib commits the "add workspace" operation itself, so the layer
    // goes in an operation of its own.
    let mut tx = repo.start_transaction();
    tx.set_workspace_name(old.workspace_name());
    wc::record_selection(&mut tx, ws.workspace_name(), &Selection { layer, remap });
    let repo = tx
        .commit(format!("layer-add: workspace {name}"))
        .await
        .map_err(|e| user_error(e.to_string()))?;
    let locked = ws.start_working_copy_mutation().await?;
    locked.finish(repo.op_id().clone()).await?;
    writeln!(ui.status(), "Created layer workspace in {}", dest.display())?;
    write_watchmanconfig(ui, command.settings(), ws.workspace_root())
}

/// Files that make watchman pick a directory as its watch root (its
/// default `root_files`).
const WATCH_ROOT_FILES: [&str; 4] = [wc::WATCHMAN_CONFIG, ".git", ".hg", ".svn"];

/// With `fsmonitor.backend = "watchman"`, watchman watches the closest
/// directory above the workspace that has one of `WATCH_ROOT_FILES`: for
/// a workspace inside a Git checkout, the whole checkout. A
/// `.watchmanconfig` at the workspace root makes the workspace the watch
/// root. The working copy ignores it (`wc::ignores`). An existing file
/// stays as it is.
fn write_watchmanconfig(
    ui: &mut Ui,
    settings: &UserSettings,
    root: &Path,
) -> Result<(), CommandError> {
    let fsmonitor =
        FsmonitorSettings::from_settings(settings).map_err(|e| user_error(e.to_string()))?;
    if !matches!(fsmonitor, FsmonitorSettings::Watchman(_)) {
        return Ok(());
    }
    let Some(outer) = root.ancestors().skip(1).find(|dir| {
        WATCH_ROOT_FILES
            .iter()
            .any(|f| dir.join(f).symlink_metadata().is_ok())
    }) else {
        return Ok(());
    };
    let file = root.join(wc::WATCHMAN_CONFIG);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
    {
        Ok(mut f) => f.write_all(b"{}\n")?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    writeln!(
        ui.status(),
        "Wrote {}: watchman watches this workspace, not {}",
        file.display(),
        outer.display()
    )?;
    Ok(())
}

/// The `jj` CLI with the `layer` working copy and the `layer-*` commands.
/// `stores` adds store factories to jj's defaults, for the CLI and for the
/// working copy, which reads the operation log (`StoreFactories::empty`:
/// none; `crates/jj-layer-server`: jj-server's).
pub fn runner(stores: ExtraStores) -> CliRunner<'static> {
    let mut factories = WorkingCopyFactories::new();
    factories.insert(
        LayerWorkingCopy::NAME.to_owned(),
        Box::new(LayerWorkingCopyFactory {
            layer: None,
            remap: false,
            stores,
        }),
    );
    CliRunner::init()
        .add_store_factories(stores())
        .add_working_copy_factories(factories)
        .add_subcommand(async move |ui: &mut Ui, command: &CommandHelper, cmd| {
            run(ui, command, cmd, stores).await
        })
}
