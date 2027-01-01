use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use layer::explicit::{self, Op};
use layer::git::{Git, is_layer_toml};
use layer::model::{
    Blobs, Diag, Kind, LAYER_FILE, Oid, ROOT, Record, Repo, check_paths, is_reserved,
    layer_candidates, layer_file_id, layers_under, name_set, prefix, under,
};
use layer::notify;
use layer::rebase;
use layer::remap::Remap;
use layer::tree::{self, Tree};

/// Layered monorepo tool. Spec: spec/layers.md.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Repository directory.
    #[arg(long, global = true, default_value = ".")]
    repo: PathBuf,
    /// Revision to read layers from.
    #[arg(long, global = true, default_value = "HEAD")]
    rev: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate layers and contributions (spec §5). Exit 1 on any error.
    Check,
    /// Print the resolved view of a layer (spec §4.3).
    View {
        layer: String,
        /// Also write the view files to this directory.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Set sparse-checkout to the closure of a layer and record it.
    Checkout { layer: String },
    /// Show the layer of this checkout and its changed files at view paths:
    /// own files, contributions, edits the pre-commit hook refuses, and
    /// stale contributions (W1). Reports only.
    Status,
    /// Show the diff of the layer view between two revisions, at view
    /// paths. No revision: HEAD against the working tree. One revision:
    /// it against the working tree. The working tree includes untracked
    /// files.
    Diff {
        #[arg(num_args = 0..=2, value_name = "REV")]
        revs: Vec<String>,
        /// Show a diffstat (`git diff --stat`).
        #[arg(long)]
        stat: bool,
        /// Show the names and the status of the changed files.
        #[arg(long, conflicts_with = "name_only")]
        name_status: bool,
        /// Show only the names of the changed files.
        #[arg(long)]
        name_only: bool,
        /// View paths to diff (after `--`).
        #[arg(last = true)]
        paths: Vec<String>,
    },
    /// Show another layer in a Phase 1 sparse checkout: set sparse-checkout
    /// to its closure and record it for the hooks. Refused with local
    /// changes outside the new closure, and in a Josh clone.
    Switch { layer: String },
    /// Make a tree clone (spec §3.5): a partial clone in cone mode with the
    /// sparse index, only the files at the top checked out. No directory of
    /// a layer: `layer ls` lists them. Installs the pre-commit hook (E9)
    /// and the hooks that follow HEAD moves.
    Clone {
        url: String,
        dir: PathBuf,
        /// Do not set `core.fsmonitor` (Git's file system monitor daemon).
        #[arg(long)]
        no_fsmonitor: bool,
    },
    /// In a tree clone: check out the own files of the layer that holds
    /// <path> and of the layers it includes. <path> need not exist on disk.
    /// Nested layers stay out. Prints the layers that came in.
    Enter {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// In a tree clone: list the layers at or below <path>, one
    /// `<state>\t<layer>` line each. State: `entered`, `closure` (checked
    /// out through an entered layer) or `out` (not checked out, no
    /// directory on disk). <path> need not exist on disk.
    Ls {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// In a tree clone: undo `layer enter` of the layer that holds <path>.
    /// Refused if a layer that leaves has a local change.
    Leave {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Record the layer of a per-layer (Josh) clone and install the
    /// pre-commit hook. No sparse-checkout.
    Setup {
        layer: String,
        /// The clone was made with `layer josh-filter --remap` (spec §4.6).
        #[arg(long)]
        remap: bool,
    },
    /// Copy a lower file into the current layer as an override.
    Override {
        path: String,
        #[arg(long)]
        layer: Option<String>,
    },
    /// Hide a lower file in the view of the current layer (spec §4.5).
    Whiteout {
        path: String,
        #[arg(long)]
        layer: Option<String>,
    },
    /// 3-way merge each stale override of the current layer (spec §4.4).
    /// Exit 1 if a stale contribution is left: a conflict, or a whiteout
    /// without --accept.
    Rebase {
        /// Targets (or directories above them) to rebase. Default: all.
        paths: Vec<String>,
        /// Also refresh the record of each stale whiteout. Review the
        /// change of the lower content first.
        #[arg(long)]
        accept: bool,
        #[arg(long)]
        layer: Option<String>,
    },
    /// Print the Josh filter for the closure of a layer.
    JoshFilter {
        layer: String,
        /// Map the view's contributions onto their targets (model B).
        #[arg(long)]
        overlay: bool,
        /// Put the own directory of the layer at the root (spec §4.6).
        #[arg(long)]
        remap: bool,
    },
    /// Print the Josh filters a principal may fetch: one per layer whose
    /// closure it may read (`readers`, docs/secret-layers.md §2.1).
    Acl {
        /// Reader names of the principal (user and groups), separated by
        /// commas or spaces. Empty: public layers only.
        names: String,
        /// Print `<url><filter>.git` (for example `--url /mono.git`), the
        /// exact path a gate compares.
        #[arg(long)]
        url: Option<String>,
        /// Prefix each line with the layer ID and a tab (for audience
        /// mirrors, docs/secret-layers.md §8).
        #[arg(long)]
        ids: bool,
    },
    /// Git hook entry points.
    Hook {
        #[command(subcommand)]
        hook: HookCmd,
    },
    /// Server side: the errors that pushes added in hidden layers (spec §8
    /// rule 10). Shows only the layers that the reader names in
    /// LAYER_READERS may read (not set: no secret layer).
    Notify {
        #[command(subcommand)]
        cmd: NotifyCmd,
    },
}

#[derive(Subcommand)]
enum NotifyCmd {
    /// Print one line per record that is not acknowledged:
    /// `id<TAB>time<TAB>ref<TAB>commit<TAB>code<TAB>layer<TAB>path<TAB>owners<TAB>message`.
    /// A refused push adds `<TAB>refused` to its records.
    List {
        /// Only the records of this layer.
        #[arg(long)]
        layer: Option<String>,
        /// Also the acknowledged records.
        #[arg(long)]
        all: bool,
        /// Only the records of this kind: `broken` (an accepted push broke
        /// a hidden layer) or `refused` (a refused push, redacted for the
        /// pusher).
        #[arg(long)]
        kind: Option<NotifyKind>,
    },
    /// Report problems of the notify step, one line each:
    /// `err<TAB>count<TAB>last time<TAB>last text` (layer-notify.err),
    /// `hook<TAB>count<TAB>last time<TAB>last text` (layer.notifyHook
    /// failures), `pending<TAB>count<TAB>oldest time` (records whose push
    /// is not confirmed after 10 minutes), and
    /// `cap<TAB>layer<TAB>pushers<TAB>written<TAB>dropped` (open cap
    /// windows). The first three show only to a principal who may read
    /// every layer; a cap line only to a reader of its layer. Exit 1 if an
    /// err or hook line shows.
    Health {
        /// Only the lines of layer-notify.err of the last N seconds (0:
        /// all).
        #[arg(long, default_value_t = 86_400)]
        since: u64,
    },
    /// Internal: run `layer.notifyHook` with the records on stdin, wait
    /// for it and log a failure.
    #[command(hide = true)]
    RunHook {
        #[arg(long)]
        records: usize,
        #[arg(long)]
        timeout: u64,
        cmd: String,
    },
    /// Acknowledge the records, so that `list` does not show them again.
    /// Prints `layer<TAB>count` for each layer.
    Ack {
        /// Only the records of this layer.
        #[arg(long)]
        layer: Option<String>,
        /// Only the records up to this ID (from `list`). Default: all.
        #[arg(long)]
        upto: Option<usize>,
    },
}

#[derive(Subcommand)]
enum HookCmd {
    /// Refuse commits that change files that are not writable (E9).
    PreCommit,
    /// Tree clone, after HEAD moved (post-checkout, post-merge and
    /// post-rewrite hooks): update the layer index, the closures and the
    /// sparse checkout. The post-checkout hook does nothing while a rebase
    /// runs.
    PostCheckout {
        /// The arguments of the post-checkout hook. The third one is 0
        /// for a checkout of files: nothing to do.
        args: Vec<String>,
    },
    /// Server side: refuse pushes that add `layer check` errors, or change
    /// a protected path without its owner (E10). Spec §8.
    PreReceive,
    /// Server side, after the ref updates: move the notify records of the
    /// refs that landed into the notify log and run `layer.notifyHook`
    /// (spec §8 rule 10). Prints nothing, never fails.
    PostReceive,
    /// CI: refuse a pull request with the pre-receive rules (spec §8) on
    /// its commits. Layers and owners come from --base, never from --head.
    /// Output: one line per error. Exit 1 on any error.
    Ci(CiArgs),
}

#[derive(clap::Args)]
struct CiArgs {
    /// The target branch tip.
    #[arg(long)]
    base: String,
    /// The pull request tip.
    #[arg(long)]
    head: String,
    /// Owner names (`owners` entries) of the author, separated by commas or
    /// spaces. Without this or --owners-from-env, the author owns nothing.
    #[arg(long, conflicts_with = "owners_from_env")]
    author_owners: Option<String>,
    /// Read the owner names of the author from this env var.
    #[arg(long, value_name = "VAR")]
    owners_from_env: Option<String>,
    /// Reader names (`readers` entries) of the author. Without this or
    /// --readers-from-env, the author reads no secret layer. A new error
    /// in a layer that the author may not read is not shown and does not
    /// fail the check (spec §8 rule 10).
    #[arg(long, conflicts_with = "readers_from_env")]
    author_readers: Option<String>,
    /// Read the reader names of the author from this env var.
    #[arg(long, value_name = "VAR")]
    readers_from_env: Option<String>,
    /// Append the errors in hidden layers (rule 10) and the full text of
    /// the redacted errors (rule 12, kind `refused`) to this file, one
    /// notify log line each, for the owners of those layers. No cap.
    #[arg(long, value_name = "FILE")]
    notify_out: Option<PathBuf>,
    /// plain: `code<TAB>layer<TAB>path<TAB>commit<TAB>message`; github:
    /// workflow `::error` annotations.
    #[arg(long, value_enum, default_value_t = CiFormat::Plain)]
    format: CiFormat,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum NotifyKind {
    Broken,
    Refused,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum CiFormat {
    Plain,
    Github,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("layer: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// Load layers; with `contribs`, also their contributions (spec §4).
fn load(git: &Git, rev: &str, contribs: bool) -> Result<(Repo, impl Blobs + use<>)> {
    let (repo, blobs, _) = load_mapped(git, rev, contribs, None)?;
    Ok((repo, blobs))
}

/// Load layers from the `LAYER.toml` files only, not the full file list.
/// Enough for `owner`, `writable`, owners, readers and sealed entries.
fn load_layers(git: &Git, rev: &str) -> Result<Repo> {
    Repo::load(git.layer_files(rev)?, &mut git.cat_file()?)
}

/// The `LAYER.toml` and `.layer/` files of the commits that the server
/// hooks read, not the full file list. The first commit costs a tree walk;
/// each next one only the diff from the commit before.
struct Meta<'a> {
    git: &'a Git,
    last: Option<(String, BTreeMap<String, Oid>)>,
}

impl<'a> Meta<'a> {
    fn new(git: &'a Git) -> Self {
        Self { git, last: None }
    }

    fn files(&mut self, rev: &str) -> Result<&BTreeMap<String, Oid>> {
        if self.last.as_ref().is_none_or(|(r, _)| r != rev) {
            let (from, mut files) = match self.last.take() {
                Some((r, f)) => (Some(r), f),
                None => (None, BTreeMap::new()),
            };
            self.git.meta_files(&mut files, from.as_deref(), rev)?;
            self.last = Some((rev.to_string(), files));
        }
        Ok(&self.last.as_ref().expect("just set").1)
    }

    /// Layers only, as `load_layers`.
    fn layers(&mut self, rev: &str) -> Result<Repo> {
        let files = self
            .files(rev)?
            .iter()
            .filter(|(p, _)| is_layer_toml(p))
            .map(|(p, o)| (p.clone(), o.clone()))
            .collect();
        Repo::load(files, &mut self.git.cat_file()?)
    }

    /// What `Repo::check` reads: the metadata files plus the targets of the
    /// contributions. `check` gives the same result as after
    /// `load(git, rev, true)`.
    fn for_check(&mut self, rev: &str) -> Result<Repo> {
        let files = self.files(rev)?.clone();
        load_for_check(self.git, files, rev)
    }
}

/// `files` (at least the `LAYER.toml` and `.layer/` files at `rev`) plus
/// the blobs at the contribution targets, with contributions loaded.
fn load_for_check(git: &Git, mut files: BTreeMap<String, Oid>, rev: &str) -> Result<Repo> {
    let mut blobs = git.cat_file()?;
    let paths = check_paths(&files, &mut blobs)?;
    files.extend(git.blobs_at(rev, paths)?);
    let mut repo = Repo::load(files, &mut blobs)?;
    repo.load_contribs(&mut blobs)?;
    Ok(repo)
}

/// The repo for `layer check`: the same tree walk as the full load, so the
/// same errors (a non-UTF-8 path anywhere), but it keeps only the
/// `LAYER.toml` and `.layer/` files. A remapped clone needs the full load.
fn check_repo(git: &Git, rev: &str) -> Result<Repo> {
    if let Some(l) = remapped(git)? {
        return Ok(load_mapped(git, rev, true, Some(&l))?.0);
    }
    let files = git.ls_tree_where(rev, |p| layer_file_id(p).is_some() || is_reserved(p))?;
    load_for_check(git, files, rev)
}

/// `load` in a clone that shows the remapped view of `remap` (spec §4.6):
/// the tree at `rev` has clone paths, so map them to repo paths first.
/// Also returns the map (identity without `remap`).
fn load_mapped(
    git: &Git,
    rev: &str,
    contribs: bool,
    remap: Option<&str>,
) -> Result<(Repo, impl Blobs + use<>, Remap)> {
    load_tree(git, git.ls_tree(rev)?, contribs, remap)
}

/// `load_mapped` on a file list (clone paths), for example the working tree.
fn load_tree(
    git: &Git,
    mut files: BTreeMap<String, Oid>,
    contribs: bool,
    remap: Option<&str>,
) -> Result<(Repo, impl Blobs + use<>, Remap)> {
    let mut blobs = git.cat_file()?;
    let map = match remap {
        Some(layer) => Remap::from_clone(layer, &files, &mut blobs)?,
        None => Remap::identity(),
    };
    if !map.is_identity() {
        files = files
            .into_iter()
            .map(|(p, oid)| Ok((map.to_repo(&p)?, oid)))
            .collect::<Result<_>>()?;
    }
    let mut repo = Repo::load(files, &mut blobs)?;
    if contribs {
        repo.load_contribs(&mut blobs)?;
    }
    Ok((repo, blobs, map))
}

/// Records the layer of a clone that `layer setup --remap` prepared.
const REMAP_FILE: &str = "layer-remap";

/// The layer of a remapped clone, or `None` for repo paths.
fn remapped(git: &Git) -> Result<Option<String>> {
    match fs::read_to_string(git.git_path(REMAP_FILE)?) {
        Ok(text) => Ok(Some(text.trim().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Refuse a command that only knows repo paths in a remapped clone.
fn refuse_remapped(git: &Git, cmd: &str, why: &str) -> Result<()> {
    if let Some(l) = remapped(git)? {
        bail!("layer {cmd} does not work in a remapped clone of {l}: {why}");
    }
    Ok(())
}

fn run(cli: Cli) -> Result<ExitCode> {
    let git = Git::new(&cli.repo);
    match cli.cmd {
        Cmd::Check => {
            let diags = check_repo(&git, &cli.rev)?.check();
            for d in &diags {
                println!("{d}");
            }
            Ok(exit(diags.iter().any(|d| d.is_error())))
        }
        Cmd::View { layer, out } => {
            let (repo, mut blobs, map) =
                load_mapped(&git, &cli.rev, true, remapped(&git)?.as_deref())?;
            known(&repo, &layer)?;
            let mut diags = repo.diags.clone();
            // Paths as the clone shows them (spec §4.6 rule 6).
            let view = repo
                .view(&layer, &mut diags)
                .into_iter()
                .map(|(p, e)| Ok((map.to_view(&p)?, e)))
                .collect::<Result<BTreeMap<_, _>>>()?;
            for (path, e) in &view {
                let stale = if e.stale { "\tstale" } else { "" };
                println!("{path}\t{}\t{}{stale}", e.source, e.kind);
            }
            if let Some(out) = out {
                if out.exists() && fs::read_dir(&out)?.next().is_some() {
                    bail!("{} is not empty", out.display());
                }
                for (path, e) in &view {
                    let dest = out.join(path);
                    fs::create_dir_all(dest.parent().unwrap())?;
                    fs::write(&dest, blobs.read(&e.oid)?)?;
                }
            }
            for d in diags.iter().filter(|d| d.is_error()) {
                eprintln!("{d}");
            }
            Ok(exit(diags.iter().any(|d| d.is_error())))
        }
        Cmd::Checkout { layer } => {
            refuse_remapped(
                &git,
                "checkout",
                "it sets sparse-checkout in a monorepo checkout",
            )?;
            let (repo, _) = load(&git, &cli.rev, false)?;
            known(&repo, &layer)?;
            sparse_checkout(&git, &repo, &layer)
        }
        Cmd::Status => status(&git, &cli.rev),
        Cmd::Diff {
            revs,
            stat,
            name_status,
            name_only,
            paths,
        } => {
            let mut flags = Vec::new();
            for (on, flag) in [
                (stat, "--stat"),
                (name_status, "--name-status"),
                (name_only, "--name-only"),
            ] {
                if on {
                    flags.push(flag.to_string());
                }
            }
            diff(&git, &revs, flags, &paths)
        }
        Cmd::Switch { layer } => switch(&git, &cli.rev, &layer),
        Cmd::Clone {
            url,
            dir,
            no_fsmonitor,
        } => {
            let created = !dir.exists();
            let made = Git::new(".")
                .run(&[
                    "clone",
                    "-q",
                    "--filter=blob:none",
                    "--no-checkout",
                    "--",
                    &url,
                    dir.to_str().context("non-UTF-8 directory")?,
                ])
                .and_then(|_| {
                    let git = Git::new(&dir);
                    let fsmonitor = !no_fsmonitor && tree::fsmonitor_supported(&git);
                    tree::init(&git, fsmonitor)
                });
            match made {
                Ok(n) => {
                    eprintln!("layer: tree clone in {}, {n} layers", dir.display());
                    Ok(ExitCode::SUCCESS)
                }
                Err(e) => {
                    // Remove a half-made clone, only if this command made
                    // its directory.
                    if created && dir.exists() {
                        fs::remove_dir_all(&dir)
                            .with_context(|| format!("remove {}", dir.display()))?;
                    }
                    Err(e)
                }
            }
        }
        Cmd::Enter { path } => {
            let (_lock, t) = tree_at(&git)?;
            let rp = tree_path(&git, &path)?;
            let change = t.enter(&rp)?;
            for l in &change.layers {
                println!("{l}");
            }
            if change.layers.is_empty() {
                eprintln!("layer: {} is already entered", change.layer);
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Ls { path } => {
            if !tree::is_tree(&git) {
                bail!("not a tree clone: make one with `layer clone <url> <dir>`");
            }
            let rp = tree_path(&git, &path)?;
            let t = Tree::read(&git)?;
            let state = tree::State::read(&git)?.unwrap_or_default();
            let mut out = std::io::stdout().lock();
            for (st, id) in layers_under(&t.ids, &state.entered, &state.closure, &rp) {
                match writeln!(out, "{st}\t{id}") {
                    // The reader stopped (`layer ls | head -1`): done.
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => break,
                    r => r?,
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Leave { path } => {
            let (_lock, t) = tree_at(&git)?;
            let rp = tree_path(&git, &path)?;
            for l in t.leave(&rp)?.layers {
                println!("{l}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Setup { layer, remap } => {
            // The remap of the root layer changes nothing (spec §4.6 rule 5).
            let remap = remap && layer != ROOT;
            clone_layout(&git, &cli.rev, &layer, remap)?;
            let (repo, _, _) = load_mapped(&git, &cli.rev, false, remap.then_some(&*layer))?;
            known(&repo, &layer)?;
            setup(&git, &layer, remap)?;
            println!("{layer}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Override { path, layer } => contribute(&git, &cli.rev, layer, &path, Op::Override),
        Cmd::Whiteout { path, layer } => contribute(&git, &cli.rev, layer, &path, Op::Whiteout),
        Cmd::Rebase {
            paths,
            accept,
            layer,
        } => {
            let layer = current(&git, layer)?;
            let remap = own_remap(&git, &layer)?;
            let (repo, mut blobs, map) = load_mapped(&git, &cli.rev, true, remap.as_deref())?;
            known(&repo, &layer)?;
            let paths = paths
                .iter()
                .map(|p| map.dir_to_repo(p))
                .collect::<Result<Vec<_>>>()?;
            let plan = rebase::plan(&repo, &layer, &paths, accept)?;
            rebase(&git, &cli.rev, &plan, &mut blobs, &map)
        }
        Cmd::JoshFilter {
            layer,
            overlay,
            remap,
        } => {
            let (repo, _, _) = load_mapped(&git, &cli.rev, overlay, remapped(&git)?.as_deref())?;
            known(&repo, &layer)?;
            let mut diags = repo.diags.clone();
            println!("{}", repo.josh_filter(&layer, overlay, remap, &mut diags)?);
            for d in diags.iter().filter(|d| d.is_error()) {
                eprintln!("{d}");
            }
            Ok(exit(diags.iter().any(|d| d.is_error())))
        }
        Cmd::Acl { names, url, ids } => {
            // The model A filter needs only the layer configs: load the
            // `LAYER.toml` files, not the full file list.
            let repo = load_layers(&git, &cli.rev)?;
            let names = name_set(&names);
            for id in repo.readable_layers(&names) {
                let filter = repo.josh_filter(id, false, false, &mut Vec::new())?;
                let id = if ids {
                    format!("{id}\t")
                } else {
                    String::new()
                };
                match &url {
                    Some(u) => println!("{id}{u}{filter}.git"),
                    None => println!("{id}{filter}"),
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Hook {
            hook: HookCmd::PreCommit,
        } => pre_commit(&git, &cli.rev),
        Cmd::Hook {
            hook: HookCmd::PostCheckout { args },
        } => {
            if args.get(2).is_none_or(|flag| flag != "0") {
                tree::post_checkout(&git, args.len() == 3)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Hook {
            hook: HookCmd::PreReceive,
        } => pre_receive(&git),
        Cmd::Hook {
            hook: HookCmd::PostReceive,
        } => post_receive(&git),
        Cmd::Notify {
            cmd:
                NotifyCmd::RunHook {
                    records,
                    timeout,
                    cmd,
                },
        } => {
            notify::close_inherited_fds();
            notify::run_hook(&cmd, &git.git_path(notify::ERR)?, records, timeout);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Hook {
            hook: HookCmd::Ci(args),
        } => ci(&git, args),
        Cmd::Notify { cmd } => notify_cmd(&git, &cli.rev, cmd),
    }
}

/// The layers of a tree clone at HEAD. Refused in another checkout.
/// With the lock of the worktree held.
fn tree_at(git: &Git) -> Result<(tree::Lock, Tree)> {
    if !tree::is_tree(git) {
        bail!("not a tree clone: make one with `layer clone <url> <dir>`");
    }
    let lock = tree::Lock::take(git)?;
    Ok((lock, Tree::load(git)?))
}

/// The repo path of a path argument (relative to the current directory).
fn tree_path(git: &Git, path: &std::path::Path) -> Result<String> {
    tree::repo_path(&git.toplevel()?, path)?
        .with_context(|| format!("{} is outside the work tree", path.display()))
}

fn exit(failed: bool) -> ExitCode {
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn known(repo: &Repo, layer: &str) -> Result<()> {
    if !repo.layers.contains_key(layer) {
        bail!("unknown layer {layer}");
    }
    Ok(())
}

/// The layer given on the command line, else the one `layer checkout` recorded.
fn current(git: &Git, layer: Option<String>) -> Result<String> {
    if let Some(l) = layer {
        return Ok(l);
    }
    let text = fs::read_to_string(git.git_path("layer")?)
        .context("no current layer: run `layer checkout` or pass --layer")?;
    Ok(text.trim().to_string())
}

/// Record the current layer and install the pre-commit hook. In a Josh
/// clone, also record the directories the filter of `origin` excludes:
/// josh-proxy drops a pushed file under them without an error.
/// With `remap`, also record that the clone shows the remapped view of
/// `layer` (spec §4.6), so commands map clone paths to repo paths.
fn setup(git: &Git, layer: &str, remap: bool) -> Result<()> {
    fs::write(git.git_path("layer")?, format!("{layer}\n"))?;
    let file = git.git_path(REMAP_FILE)?;
    if remap {
        fs::write(&file, format!("{layer}\n"))?;
    } else if file.exists() {
        fs::remove_file(&file)?;
    }
    let url = git
        .run(&["config", "--get", "remote.origin.url"])
        .map(|o| String::from_utf8_lossy(&o).trim().to_string())
        .unwrap_or_default();
    let excluded: String = josh_excludes(&url)
        .iter()
        .map(|d| format!("{d}\n"))
        .collect();
    fs::write(git.git_path("layer-excluded")?, excluded)?;
    install_hook(git)
}

/// Check that the tree at `rev` has the layout that `--remap` claims. A
/// remapped clone of L has L's `LAYER.toml` at the root and no
/// `<L>/LAYER.toml`; a clone with repo paths has `<L>/LAYER.toml`.
fn clone_layout(git: &Git, rev: &str, layer: &str, remap: bool) -> Result<()> {
    if layer == ROOT {
        return Ok(());
    }
    let files = git.ls_tree(rev)?;
    let own = format!("{}{LAYER_FILE}", prefix(layer));
    let at_root = files.contains_key(LAYER_FILE) && !files.contains_key(&own);
    if remap && !at_root {
        bail!(
            "this clone has repo paths, not the remapped view of {layer}: \
             run `layer setup {layer}` without --remap"
        );
    }
    if !remap && at_root {
        bail!(
            "this clone has {LAYER_FILE} at the root and no {own}: if it was made with \
             `layer josh-filter --remap {layer}`, run `layer setup {layer} --remap`"
        );
    }
    Ok(())
}

/// Directories that the Josh filter in a URL includes (`+dir`) or excludes
/// (`-dir`), as clone paths. The longest matching entry decides for a path.
/// `:/` (the root layer) and `:/<dir>` (the remapped layer) put files at the
/// root of the clone; the excludes after `:/<dir>` are relative to it.
fn josh_excludes(url: &str) -> Vec<String> {
    let mut out = Vec::new();
    // The filter starts after the first `.git` of the URL.
    let Some(start) = url.find(".git:") else {
        return out;
    };
    let mut stack = Vec::new();
    let mut rest = &url[start + 4..];
    while let Some(c) = rest.chars().next() {
        if let Some(r) = rest.strip_prefix(":exclude[") {
            stack.push(true);
            rest = r;
        } else if let Some(r) = rest.strip_prefix(":/") {
            out.push("+".to_string());
            rest = &r[r.find([',', '[', ']', ':']).unwrap_or(r.len())..];
        } else if let Some(r) = rest.strip_prefix("::") {
            let end = r.find([',', '[', ']', ':']).unwrap_or(r.len());
            let dir = &r[..end];
            let excluded = stack.last() == Some(&true);
            if dir.ends_with('/') {
                out.push(format!("{}{dir}", if excluded { '-' } else { '+' }));
            }
            rest = &r[end..];
        } else {
            match c {
                '[' => stack.push(false),
                ']' => {
                    stack.pop();
                }
                _ => {}
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// The excluded directory that `path` is under, if the longest matching
/// entry of `entries` (from `josh_excludes`) excludes it.
fn excluded_dir<'a>(entries: &'a [String], path: &str) -> Option<&'a str> {
    entries
        .iter()
        .filter(|e| path.starts_with(&e[1..]))
        .max_by_key(|e| e.len())
        .filter(|e| e.starts_with('-'))
        .map(|e| &e[1..])
}

const HOOK: &str = "#!/bin/sh\nexec layer hook pre-commit\n";

fn install_hook(git: &Git) -> Result<()> {
    let hook = git.git_path("hooks/pre-commit")?;
    if fs::read_to_string(&hook).is_ok_and(|h| h == HOOK) {
        return Ok(());
    }
    if hook.exists() {
        eprintln!(
            "layer: {} exists, not replaced; add `layer hook pre-commit` to it",
            hook.display()
        );
        return Ok(());
    }
    fs::create_dir_all(hook.parent().unwrap())?;
    fs::write(&hook, HOOK)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// The directories that the Josh filter of this clone excludes (from
/// `layer setup`). Empty in a Phase 1 checkout.
fn excluded_dirs(git: &Git) -> Result<Vec<String>> {
    Ok(fs::read_to_string(git.git_path("layer-excluded")?)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect())
}

/// The pre-commit rules of a checkout of `layer` (spec §3.3). Changed and
/// excluded paths are clone paths; the rules use repo paths.
struct Rules<'a> {
    layer: &'a str,
    repo: &'a Repo,
    map: &'a Remap,
    writable: BTreeSet<String>,
    excluded: Vec<String>,
}

impl<'a> Rules<'a> {
    fn new(git: &Git, layer: &'a str, repo: &'a Repo, map: &'a Remap) -> Result<Self> {
        Ok(Self {
            layer,
            repo,
            map,
            writable: repo.writable(layer),
            excluded: excluded_dirs(git)?,
        })
    }

    /// The repo path of a changed clone path, or why the hook refuses it.
    fn check(&self, path: &str) -> Result<String, String> {
        if let Some(d) = excluded_dir(&self.excluded, path) {
            return Err(format!("in {d}, which the filter of this clone drops"));
        }
        let rp = self.map.to_repo(path).map_err(|e| format!("{e:#}"))?;
        let owner = self.repo.owner(&rp);
        if owner.is_some_and(|o| self.writable.contains(o)) {
            return Ok(rp);
        }
        let at = if rp == path {
            String::new()
        } else {
            format!("; repo path {rp}")
        };
        Err(format!(
            "not writable from {} (owned by {}{at})",
            self.layer,
            owner.unwrap_or("no layer")
        ))
    }
}

/// The pre-commit hook in a tree clone (spec §3.5): the writable layers
/// are the entered ones and their closures minus the read-only layers.
/// Reads only the `LAYER.toml` files of the closure and tree objects.
fn tree_pre_commit(git: &Git, rev: &str, state: &tree::State) -> Result<ExitCode> {
    if git.run(&["rev-parse", "--verify", "-q", rev]).is_err() {
        return Ok(ExitCode::SUCCESS);
    }
    let writable = tree::writable(git, rev, &state.entered)?;
    let staged = git.staged_paths()?;
    let owners = tree::owners(git, rev, &staged)?;
    const SHOWN: usize = 20;
    let mut refused = 0;
    for (path, owner) in staged.iter().zip(&owners) {
        if owner.as_ref().is_some_and(|o| writable.contains(o)) {
            continue;
        }
        if refused < SHOWN {
            let owner = owner.as_deref().unwrap_or("no layer");
            let why = if state.closure.contains(owner) {
                "read-only: an include marks it so (spec §3 rule 2)"
            } else {
                "not entered: run `layer enter` on its directory first"
            };
            eprintln!("E9\t{owner}\t{path}\tnot writable in this tree clone ({why})");
        }
        refused += 1;
    }
    if refused > SHOWN {
        eprintln!("E9\t\t\t{} more paths not shown", refused - SHOWN);
    }
    if refused == 0 && warn_cross_secret(git) {
        // The writable layers and the layers that contain them are in the
        // cone, so their `LAYER.toml` files are local.
        let ids: BTreeSet<&str> = owners.iter().flatten().map(String::as_str).collect();
        let files = git.tree_blobs(
            rev,
            ids.iter()
                .flat_map(|id| layer_candidates(id))
                .map(|d| format!("{}{LAYER_FILE}", prefix(&d))),
        )?;
        let repo = Repo::load(files, &mut git.cat_file()?)?;
        let owners: Vec<Option<&str>> = owners.iter().map(Option::as_deref).collect();
        cross_secret_warning(&repo, &owners);
    }
    Ok(exit(refused > 0))
}

/// `layer.warnCrossSecret` is not `false` (W2, spec §5).
fn warn_cross_secret(git: &Git) -> bool {
    git.run(&["config", "--bool", "--get", "layer.warnCrossSecret"])
        .map_or(true, |o| String::from_utf8_lossy(&o).trim() != "false")
}

/// The secret and the public layers that a commit changes (`owners`: the
/// layer of each changed path; `None`, a path in no layer, is public), or
/// `None` unless it changes both.
fn cross_secret<'a>(
    repo: &Repo,
    owners: &[Option<&'a str>],
) -> Option<(BTreeSet<&'a str>, BTreeSet<&'a str>)> {
    let (mut secret, mut public) = (BTreeSet::new(), BTreeSet::new());
    for o in owners {
        match o {
            Some(id) if repo.is_secret(id) => secret.insert(*id),
            Some(id) => public.insert(*id),
            None => public.insert("no layer"),
        };
    }
    (!secret.is_empty() && !public.is_empty()).then_some((secret, public))
}

/// Print W2 if the commit changes a secret layer and a public layer.
fn cross_secret_warning(repo: &Repo, owners: &[Option<&str>]) {
    let Some((secret, public)) = cross_secret(repo, owners) else {
        return;
    };
    let list = |s: BTreeSet<&str>| s.into_iter().collect::<Vec<_>>().join(",");
    eprintln!(
        "W2\t{}\t\tThis commit changes a secret layer and a public layer ({}). \
         All readers of the public layer can read the message, the author and the date \
         of this commit. To stop this warning, set layer.warnCrossSecret to false.",
        list(secret),
        list(public)
    );
}

fn pre_commit(git: &Git, rev: &str) -> Result<ExitCode> {
    let Ok(text) = fs::read_to_string(git.git_path("layer")?) else {
        // No current layer: a tree clone, or no layer checkout.
        if tree::is_tree(git)
            && let Some(state) = tree::State::read(git)?
        {
            return tree_pre_commit(git, rev, &state);
        }
        return Ok(ExitCode::SUCCESS);
    };
    let layer = text.trim();
    if git.run(&["rev-parse", "--verify", "-q", rev]).is_err() {
        return Ok(ExitCode::SUCCESS);
    }
    let (repo, map) = match remapped(git)? {
        // Every path of a remapped clone must map to a repo path (else the
        // load fails), so it keeps the full load. Its tree is one view.
        Some(r) => {
            let (repo, _, map) = load_mapped(git, rev, false, Some(&r))?;
            (repo, map)
        }
        None => (load_layers(git, rev)?, Remap::identity()),
    };
    known(&repo, layer)?;
    let rules = Rules::new(git, layer, &repo, &map)?;
    const SHOWN: usize = 20;
    let mut refused = 0;
    let mut owners = Vec::new();
    for path in git.staged_paths()? {
        let why = match rules.check(&path) {
            Ok(rp) => {
                owners.push(repo.owner(&rp));
                continue;
            }
            Err(why) => why,
        };
        if refused < SHOWN {
            eprintln!("E9\t{layer}\t{path}\t{why}");
        }
        refused += 1;
    }
    if refused > SHOWN {
        eprintln!("E9\t{layer}\t\t{} more paths not shown", refused - SHOWN);
    }
    if refused == 0 && cross_secret(&repo, &owners).is_some() && warn_cross_secret(git) {
        cross_secret_warning(&repo, &owners);
    }
    Ok(exit(refused > 0))
}

/// Env var with the owner names (`owners` entries of `LAYER.toml`) of the
/// pusher, separated by commas or whitespace (`name_set`). Only the Git host may set it.
const OWNERS_ENV: &str = "LAYER_OWNERS";
/// Env var with the reader names (`readers` entries) of the pusher. Only
/// the Git host or the gate may set it.
const READERS_ENV: &str = "LAYER_READERS";
/// Env var: most full tree checks in one push (default below).
const MAX_CHECKS_ENV: &str = "LAYER_MAX_CHECKS";
const MAX_CHECKS: usize = 200;

fn is_zero(oid: &str) -> bool {
    oid.bytes().all(|b| b == b'0')
}

/// "pusher owns a,b", or `unset` if no owner names were given.
fn describe(owners: Option<&BTreeSet<String>>, role: &str, unset: &str) -> String {
    match owners {
        Some(o) => format!(
            "{role} owns {}",
            o.iter().cloned().collect::<Vec<_>>().join(",")
        ),
        None => unset.to_string(),
    }
}

fn max_checks() -> Result<usize> {
    match std::env::var(MAX_CHECKS_ENV) {
        Ok(v) => v.parse().with_context(|| format!("{MAX_CHECKS_ENV}={v}")),
        Err(_) => Ok(MAX_CHECKS),
    }
}

/// An error, compared by code, layer and path (not by message).
type ErrKey = (String, String, String);

/// `layer check` errors and contribution targets at one commit.
#[derive(Default)]
struct State {
    errors: BTreeMap<ErrKey, Diag>,
    /// Paths whose change can change the errors. Every `.layer/tree/` file
    /// gives a contribution or a diagnostic with its target as path.
    targets: BTreeSet<String>,
    /// The layers whose `LAYER.toml` does not parse.
    bad: BTreeSet<String>,
}

impl State {
    fn load(meta: &mut Meta, rev: &str) -> Result<Self> {
        let repo = meta.for_check(rev)?;
        let diags = repo.check();
        let mut targets: BTreeSet<String> = diags.iter().map(|d| d.path.clone()).collect();
        for l in repo.layers.values() {
            targets.extend(l.contribs.iter().map(|c| c.target.clone()));
        }
        let errors = diags
            .into_iter()
            .filter(|d| d.is_error())
            .map(|d| ((d.code.to_string(), d.layer.clone(), d.path.clone()), d))
            .collect();
        let bad = repo
            .layers
            .values()
            .filter(|l| l.bad)
            .map(|l| l.id.clone())
            .collect();
        Ok(Self {
            errors,
            targets,
            bad,
        })
    }

    /// `d` is the E8 of a `LAYER.toml` that does not parse.
    fn bad_config(&self, d: &Diag) -> bool {
        d.code == "E8"
            && self.bad.contains(&d.layer)
            && d.path == format!("{}{LAYER_FILE}", prefix(&d.layer))
    }

    /// `path` can change the result of `layer check`.
    fn relevant(&self, path: &str) -> bool {
        layer_file_id(path).is_some() || is_reserved(path) || self.targets.contains(path)
    }
}

/// Per-commit states, with a limit on full tree checks.
struct States<'a> {
    git: &'a Git,
    meta: Meta<'a>,
    map: BTreeMap<String, Rc<State>>,
    loads: usize,
    max: usize,
}

impl<'a> States<'a> {
    fn new(git: &'a Git, max: usize) -> Self {
        Self {
            git,
            meta: Meta::new(git),
            map: BTreeMap::new(),
            loads: 0,
            max,
        }
    }

    fn get(&mut self, rev: &str) -> Result<Rc<State>> {
        if let Some(s) = self.map.get(rev) {
            return Ok(s.clone());
        }
        self.loads += 1;
        if self.loads > self.max {
            bail!(
                "push needs more than {} full tree checks: push it in parts, or raise {MAX_CHECKS_ENV}",
                self.max
            );
        }
        let s = Rc::new(State::load(&mut self.meta, rev)?);
        self.map.insert(rev.to_string(), s.clone());
        Ok(s)
    }
}

/// A server rule finding (spec §8): an E1-E8 that a commit adds (S1, with
/// `commit`), or an E10 on the net change (S2, no commit).
struct Finding {
    diag: Diag,
    commit: Option<String>,
    /// The E8 of a `LAYER.toml` that does not parse: rule 10 never
    /// accepts it, also in a hidden layer (spec §2 rule 9).
    bad_config: bool,
}

impl Finding {
    /// Rule 10: an error that a commit adds in a layer that `hidden`
    /// hides does not refuse the push, unless it is a bad config.
    fn accepted(&self, hidden: &Hidden) -> bool {
        self.commit.is_some() && !self.bad_config && hidden.hides(&self.diag.layer)
    }
}

/// One change to check with the server rules: a ref update or a PR.
struct Change<'a> {
    /// The repos at the base (if any), then at the new tip. Layers at the
    /// base decide what is protected and who owns it. No base: the empty
    /// tree (no layers).
    repos: &'a [Repo],
    /// Paths of the net change (S2).
    paths: Vec<String>,
    /// New commits, parents first (S1).
    commits: Vec<String>,
}

/// The repos of a change: at `base` (if any), then at `new`. A layer that
/// `new` breaks keeps its readers and owners of `base`
/// (`Repo::keep_base_readers`).
fn change_repos(meta: &mut Meta, base: Option<&str>, new: &str) -> Result<Vec<Repo>> {
    let mut repos = Vec::new();
    if let Some(b) = base {
        repos.push(meta.layers(b)?);
    }
    let mut tip = meta.layers(new)?;
    if let Some(b) = repos.first() {
        tip.keep_base_readers(b);
    }
    repos.push(tip);
    Ok(repos)
}

/// The server rules (spec §8) on one change: E10 on the net change, then
/// the errors that each new commit adds. `owners` are the owner names of
/// the pusher or author (`None`: not given, so it owns nothing); `who`
/// says how they were given.
fn server_check(
    states: &mut States,
    change: &Change,
    owners: Option<&BTreeSet<String>>,
    who: &str,
) -> Result<Vec<Finding>> {
    let git = states.git;
    let mut out = Vec::new();
    if !change.paths.is_empty() {
        let (new, base) = change.repos.split_last().expect("the new tip");
        let diags = protected(&change.paths, base.first(), new, owners, who);
        out.extend(diags.into_iter().map(|diag| Finding {
            diag,
            commit: None,
            bad_config: false,
        }));
    }
    for c in &change.commits {
        if states.map.contains_key(c) {
            continue;
        }
        let parents = git.parents(c)?;
        let mut before = Vec::new();
        for p in &parents {
            before.push(states.get(p)?);
        }
        let simple = parents.len() == 1;
        let after = if simple
            && !git
                .diff_paths(&parents[0], c)?
                .iter()
                .any(|p| before[0].relevant(p))
        {
            before[0].clone()
        } else {
            states.get(c)?
        };
        for (key, d) in &after.errors {
            // A config that stops parsing is new, also where the parent
            // has another E8 on that file.
            let bad_config = after.bad_config(d);
            let old = if bad_config {
                before.iter().any(|b| b.bad.contains(&d.layer))
            } else {
                before.iter().any(|b| b.errors.contains_key(key))
            };
            if !old {
                out.push(Finding {
                    diag: d.clone(),
                    commit: Some(c.clone()),
                    bad_config,
                });
            }
        }
        states.map.insert(c.clone(), after);
    }
    Ok(out)
}

fn pre_receive(git: &Git) -> Result<ExitCode> {
    let pusher = std::env::var(OWNERS_ENV).ok().map(|v| name_set(&v));
    let who = describe(pusher.as_ref(), "pusher", &format!("{OWNERS_ENV} not set"));
    // Missing: the pusher reads no secret layer (fail closed).
    let readers = name_set(&std::env::var(READERS_ENV).unwrap_or_default());
    let default = git.head_ref();
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let mut states = States::new(git, max_checks()?);
    let mut refused = 0;
    let warn = warn_cross_secret(git);
    // Errors in hidden layers, for their owners (rule 10).
    let mut found = Vec::new();
    // Each ref update with its new commits, for the records of rule 10.
    let mut updates = Vec::new();
    // The full text of redacted refusals, for their readers (rule 12).
    let mut redacted = Vec::new();
    for line in input.lines() {
        let [old, new, name] = line.split(' ').collect::<Vec<_>>()[..] else {
            bail!("bad pre-receive line: {line}");
        };
        if is_zero(new) {
            if default.as_deref() == Some(name) {
                eprintln!("E10\t\t{name}\tthe default branch cannot be deleted");
                refused += 1;
            }
            continue;
        }
        let base = if is_zero(old) {
            git.resolve("HEAD")
        } else {
            Some(old.to_string())
        };
        let paths = match &base {
            Some(b) => git.diff_paths(b, new)?,
            None => git.ls_tree(new)?.into_keys().collect(),
        };
        let repos = change_repos(&mut states.meta, base.as_deref(), new)?;
        let hidden = Hidden::new(&repos, &readers);
        let change = Change {
            repos: &repos,
            paths,
            commits: git.new_commits(new)?,
        };
        let findings = server_check(&mut states, &change, pusher.as_ref(), &who)?;
        // E10 on the net change, then S3, then the errors of each commit.
        let (net, added): (Vec<&Finding>, Vec<&Finding>) =
            findings.iter().partition(|f| f.commit.is_none());
        for f in net {
            if hidden.report(f.diag.code, &f.diag.to_string(), &format!("; in {name}")) {
                redacted.push(refusal(name, new, &f.diag, &repos));
            }
            refused += 1;
        }
        // S3: hidden layers keep their content.
        let mut changed = Vec::new();
        refused += hidden.kept(git, base.as_deref(), new, name, &mut changed)?;
        for k in changed {
            let r = notify::Record {
                time: notify::now(),
                refname: name.to_string(),
                commit: k.commit,
                code: "E12".to_string(),
                owners: layer_owners(&repos, &k.dir),
                layer: k.dir.clone(),
                path: k.dir,
                msg: format!("{}; {who}", k.why),
            };
            redacted.push((r, Vec::new()));
        }
        let tip = repos.last().expect("the new tip");
        for f in added {
            let c = f.commit.as_deref().unwrap_or_default();
            // Rule 10: an error in a layer that the pusher may not read
            // does not refuse the push. The pusher sees nothing of it.
            if f.accepted(&hidden) {
                found.push(notify_record(name, c, &f.diag, tip));
                continue;
            }
            let suffix = format!("\t({} in {name})", &c[..12]);
            if hidden.report(f.diag.code, &f.diag.to_string(), &suffix) {
                redacted.push(refusal(name, c, &f.diag, &repos));
            }
            refused += 1;
        }
        if warn {
            cross_secret_push(git, &repos, &readers, &change.commits, name)?;
        }
        let key = notify::Landed {
            refname: name.to_string(),
            old: old.to_string(),
            new: new.to_string(),
        };
        updates.push((key, change.commits));
    }
    if refused > 0 {
        eprintln!("layer: push refused: {refused} errors (spec §8)");
        let names = |s: &BTreeSet<String>| s.iter().cloned().collect::<Vec<_>>().join(",");
        let owners = pusher.as_ref().map_or("-".to_string(), names);
        notify_refused(git, &redacted, &format!("{owners} {}", names(&readers)));
    } else {
        notify_owners(git, &pending_records(&found, &updates));
    }
    Ok(exit(refused > 0))
}

/// Rule 10: each record once per ref update of the push whose new
/// commits hold its commit, with that ref. A commit that one push sends
/// to two refs is checked once, but either ref can land alone; the
/// confirm step keeps one record per error (`notify::confirm`).
fn pending_records(
    found: &[notify::Record],
    updates: &[(notify::Landed, Vec<String>)],
) -> Vec<(notify::Landed, notify::Record)> {
    if found.is_empty() {
        return Vec::new();
    }
    let sets: Vec<(&notify::Landed, BTreeSet<&str>)> = updates
        .iter()
        .map(|(k, c)| (k, c.iter().map(String::as_str).collect()))
        .collect();
    let mut out = Vec::new();
    for r in found {
        for (k, commits) in &sets {
            if commits.contains(r.commit.as_str()) {
                let r = notify::Record {
                    refname: k.refname.clone(),
                    ..r.clone()
                };
                out.push(((*k).clone(), r));
            }
        }
    }
    out
}

/// The resolved owners of `layer` in the newest of `repos` that has it,
/// comma separated.
fn layer_owners(repos: &[Repo], layer: &str) -> String {
    repos
        .iter()
        .rev()
        .find(|r| r.layers.contains_key(layer))
        .map(|r| {
            let owners: Vec<String> = r.resolved_owners(layer).into_iter().collect();
            owners.join(",")
        })
        .unwrap_or_default()
}

/// The record of a redacted refusal (spec §8 rule 12), with the layers
/// other than its own (and the root) whose ID is in its text. A principal
/// must read each of them, at the current tip, to see the full text.
fn refusal(refname: &str, commit: &str, d: &Diag, repos: &[Repo]) -> (notify::Record, Vec<String>) {
    let text = d.to_string();
    let also: BTreeSet<String> = repos
        .iter()
        .flat_map(|r| r.layers.keys())
        .filter(|id| *id != ROOT && **id != d.layer && text.contains(id.as_str()))
        .cloned()
        .collect();
    let r = notify::Record {
        time: notify::now(),
        refname: refname.to_string(),
        commit: commit.to_string(),
        code: d.code.to_string(),
        layer: d.layer.clone(),
        path: d.path.clone(),
        owners: layer_owners(repos, &d.layer),
        msg: d.msg.clone(),
    };
    (r, also.into_iter().collect())
}

/// Rule 12: append the full text of the redacted refusals to the notify
/// log, with the cap (`notify::append_refused`). It runs after the hook
/// printed its last line, never fails the push, prints nothing and waits
/// at most `REFUSED_LOCK_WAIT` for the lock. It does not run
/// `layer.notifyHook`. Its errors go to the same file as those of rule 10.
fn notify_refused(git: &Git, records: &[(notify::Record, Vec<String>)], pusher: &str) {
    if records.is_empty() {
        return;
    }
    let lines: Vec<String> = records
        .iter()
        .map(|(r, also)| r.refused_line(also))
        .collect();
    let note = |e: &anyhow::Error| {
        if let Ok(err) = git.git_path(notify::ERR) {
            notify::note(&err, &format!("{e:#}"));
        }
    };
    let cap = refused_cap(git, pusher, &note);
    if let Err(e) = git.git_path(notify::LOG).and_then(|log| {
        let state = git.git_path(notify::CAP)?;
        let now = notify::now_secs();
        notify::append_refused(&log, &state, &lines, &cap, now, REFUSED_LOCK_WAIT)
    }) {
        note(&e);
    }
}

/// The longest wait of a refused push for the lock of the notify log.
const REFUSED_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// Default window of the cap on refused records, in seconds.
const CAP_WINDOW: u64 = 600;
/// The longest window: a bigger value is cut to it.
const CAP_WINDOW_MAX: u64 = 86_400;
/// Default most refused records per pusher and layer in a window.
const CAP_MAX: usize = 100;

/// The cap on refused records from `layer.notifyCapSecs` and
/// `layer.notifyCapMax` (spec §8 rule 12). A bad value: the default,
/// and a note.
fn refused_cap(git: &Git, pusher: &str, note: &dyn Fn(&anyhow::Error)) -> notify::Cap {
    let get = |key: &str, default: u64| -> u64 {
        let Ok(out) = git.run(&["config", "--get", key]) else {
            return default;
        };
        let v = String::from_utf8_lossy(&out).trim().to_string();
        v.parse().unwrap_or_else(|_| {
            note(&anyhow::anyhow!("{key}={v}: not a number of 0 or more"));
            default
        })
    };
    notify::Cap {
        window: get("layer.notifyCapSecs", CAP_WINDOW).min(CAP_WINDOW_MAX),
        max: get("layer.notifyCapMax", CAP_MAX as u64) as usize,
        pusher: pusher.to_string(),
    }
}

/// The notify record of an error in a hidden layer (spec §8 rule 10).
fn notify_record(refname: &str, commit: &str, d: &Diag, tip: &Repo) -> notify::Record {
    notify::Record {
        time: notify::now(),
        refname: refname.to_string(),
        commit: commit.to_string(),
        code: d.code.to_string(),
        layer: d.layer.clone(),
        path: d.path.clone(),
        owners: tip
            .resolved_owners(&d.layer)
            .into_iter()
            .collect::<Vec<_>>()
            .join(","),
        msg: d.msg.clone(),
    }
}

/// Note an error of the notify step in `layer-notify.err`, best effort.
fn notify_note(git: &Git, e: &anyhow::Error) {
    if let Ok(err) = git.git_path(notify::ERR) {
        notify::note(&err, &format!("{e:#}"));
    }
}

/// Rule 10, pre-receive: keep the records of an accepted push as pending,
/// each with the ref update that must land. The post-receive hook moves
/// them into the log (`post_receive`). It waits for the log lock with no
/// limit, as before: a dropped record is a lost notice. It never fails the push and prints
/// nothing: its text can name a hidden layer. Its errors go to a file in
/// the Git directory.
fn notify_owners(git: &Git, records: &[(notify::Landed, notify::Record)]) {
    if records.is_empty() {
        return;
    }
    let lines: Vec<(notify::Landed, String)> =
        records.iter().map(|(k, r)| (k.clone(), r.line())).collect();
    let r = git.git_path(notify::LOG).and_then(|log| {
        let pending = git.git_path(notify::PENDING)?;
        let now = notify::now_nanos();
        notify::add_pending(&log, &pending, now, &lines)
    });
    if let Err(e) = r {
        notify_note(git, &e);
    }
}

/// `layer hook post-receive` (spec §8 rule 10): move the pending records
/// of the ref updates that landed into the notify log, sweep the old
/// pending records, and run `layer.notifyHook` for the new lines. Never
/// fails and prints nothing: Git shows the output of this hook to the
/// pusher. Errors go to `layer-notify.err`.
fn post_receive(git: &Git) -> Result<ExitCode> {
    let mut input = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut input) {
        notify_note(git, &e.into());
        return Ok(ExitCode::SUCCESS);
    }
    let landed: Vec<notify::Landed> = input
        .lines()
        .filter_map(|l| match l.split(' ').collect::<Vec<_>>()[..] {
            [old, new, name] if !is_zero(new) => Some(notify::Landed {
                refname: name.to_string(),
                old: old.to_string(),
                new: new.to_string(),
            }),
            _ => None,
        })
        .collect();
    notify_confirm(git, &landed, Some(REFUSED_LOCK_WAIT));
    Ok(ExitCode::SUCCESS)
}

/// Move the pending records of `landed` (and of the sweep) into the log
/// and run `layer.notifyHook` for them. Best effort: errors go to
/// `layer-notify.err`. A record that the sweep found on its ref also
/// gives a note there: no post-receive hook confirmed it.
fn notify_confirm(git: &Git, landed: &[notify::Landed], wait: Option<std::time::Duration>) {
    let on_ref = |new: &str, refname: &str| {
        git.run_code(&["merge-base", "--is-ancestor", new, refname])
            .is_ok_and(|(code, _)| code == 0)
    };
    let r = git.git_path(notify::LOG).and_then(|log| {
        let pending = git.git_path(notify::PENDING)?;
        notify::confirm(&log, &pending, landed, notify::now_secs(), &on_ref, wait)
    });
    let c = match r {
        Ok(c) => c,
        Err(e) => return notify_note(git, &e),
    };
    if c.late > 0 {
        notify_note(
            git,
            &anyhow::anyhow!(
                "{} records confirmed late: no post-receive hook confirmed their push \
                 (is `layer hook post-receive` installed? a lock timeout or a crash?)",
                c.late
            ),
        );
    }
    if let Err(e) = notify_run_hook(git, &c.lines) {
        notify_note(git, &e);
    }
}

/// Default timeout of `layer.notifyHook`, in seconds.
const HOOK_TIMEOUT: u64 = 600;

/// Start `layer.notifyHook` with `lines` on stdin, if set. The push does
/// not wait for it; a helper records its failure (`notify::run_hook`).
fn notify_run_hook(git: &Git, lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let get = |key: &str| {
        git.run(&["config", "--get", key])
            .map(|o| String::from_utf8_lossy(&o).trim().to_string())
            .unwrap_or_default()
    };
    let cmd = get("layer.notifyHook");
    if cmd.is_empty() {
        return Ok(());
    }
    let timeout = match get("layer.notifyHookTimeout") {
        t if t.is_empty() => HOOK_TIMEOUT,
        t => t.parse().unwrap_or_else(|_| {
            notify_note(
                git,
                &anyhow::anyhow!("layer.notifyHookTimeout={t}: not a number of 0 or more"),
            );
            HOOK_TIMEOUT
        }),
    };
    let tmp = git.git_path(&format!("layer-notify.{}.tmp", std::process::id()))?;
    let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
    notify::spawn(&cmd, &input, &tmp, git.dir(), lines.len(), timeout)
}

/// W2 on a push (spec §5): a new commit that changes a secret layer that
/// the pusher may read and a public layer. A secret layer that the pusher
/// may not read does not count: the warning must not show that it exists.
/// The line names no layer. A merge changes the paths that differ from
/// each parent; a root commit, all its paths.
fn cross_secret_push(
    git: &Git,
    repos: &[Repo],
    readers: &BTreeSet<String>,
    commits: &[String],
    name: &str,
) -> Result<()> {
    let readable = |r: &Repo, id: &str| r.is_secret(id) && r.can_read(id, readers);
    if !repos
        .iter()
        .any(|r| r.layers.keys().any(|id| readable(r, id)))
    {
        return Ok(());
    }
    for c in commits {
        let parents = git.parents(c)?;
        let paths: BTreeSet<String> = match parents.split_first() {
            None => git.ls_tree(c)?.into_keys().collect(),
            Some((p, rest)) => {
                let mut set: BTreeSet<String> = git.diff_paths(p, c)?.into_iter().collect();
                for q in rest {
                    let other: BTreeSet<String> = git.diff_paths(q, c)?.into_iter().collect();
                    set.retain(|x| other.contains(x));
                }
                set
            }
        };
        let (mut secret, mut public) = (false, false);
        for p in &paths {
            match repos.iter().rev().find_map(|r| Some((r, r.owner(p)?))) {
                Some((r, id)) if r.is_secret(id) => secret |= r.can_read(id, readers),
                _ => public = true,
            }
        }
        if secret && public {
            eprintln!(
                "W2\t\t\tCommit {} in {name} changes a secret layer and a public layer. \
                 All readers of the public layer can read the message, the author and the \
                 date of this commit.",
                &c[..12]
            );
        }
    }
    Ok(())
}

/// `layer hook ci`: the server rules on the commits of a pull request.
/// Layers and owners come from `base` only, never from `head`.
fn ci(git: &Git, args: CiArgs) -> Result<ExitCode> {
    let rev = |r: &str| {
        git.resolve(r)
            .with_context(|| format!("unknown revision {r}"))
    };
    let (base, head) = (rev(&args.base)?, rev(&args.head)?);
    let (list, unset) = match (args.author_owners, args.owners_from_env) {
        (Some(l), _) => (Some(l), String::new()),
        (None, Some(var)) => (std::env::var(&var).ok(), format!("{var} not set")),
        (None, None) => (None, "no author owners given".to_string()),
    };
    let owners = list.map(|l| name_set(&l));
    let who = describe(owners.as_ref(), "author", &unset);
    // The net change is what the PR adds since it left the base: the diff
    // from each merge base (all paths if the histories are unrelated).
    let mut paths = BTreeSet::new();
    let bases = git.merge_bases(&base, &head)?;
    if bases.is_empty() {
        paths.extend(git.ls_tree(&head)?.into_keys());
    }
    for mb in &bases {
        paths.extend(git.diff_paths(mb, &head)?);
    }
    let mut states = States::new(git, max_checks()?);
    let repos = change_repos(&mut states.meta, Some(&base), &head)?;
    let change = Change {
        repos: &repos,
        paths: paths.into_iter().collect(),
        commits: git.commits_between(&base, &head)?,
    };
    let findings = server_check(&mut states, &change, owners.as_ref(), &who)?;
    // Missing: the author reads no secret layer (fail closed).
    let readers = match (args.author_readers, args.readers_from_env) {
        (Some(l), _) => l,
        (None, Some(var)) => std::env::var(&var).unwrap_or_default(),
        (None, None) => String::new(),
    };
    let hidden = Hidden::new(&repos, &name_set(&readers));
    let tip = repos.last().expect("the head");
    let (mut errors, mut found, mut redacted) = (0, Vec::new(), Vec::new());
    for f in &findings {
        let d = &f.diag;
        let commit = f.commit.as_deref().unwrap_or("");
        // Rule 10: an error that a commit adds in a hidden layer does not
        // fail the check, and the output shows nothing of it.
        if f.accepted(&hidden) {
            found.push(notify_record(&args.head, commit, d, tip));
            continue;
        }
        errors += 1;
        let redact = hidden.redacts(&d.to_string());
        // Rule 12: the full text, for the readers of the layer. E10 on
        // the net change: the commit is the head.
        if redact {
            let c = f.commit.as_deref().unwrap_or(&head);
            redacted.push(refusal(&args.head, c, d, &repos));
        }
        match args.format {
            CiFormat::Plain if redact => {
                println!("{}\t\t\t{commit}\terror in a hidden layer", d.code)
            }
            CiFormat::Plain => {
                println!("{}\t{}\t{}\t{commit}\t{}", d.code, d.layer, d.path, d.msg)
            }
            CiFormat::Github => {
                let at = if commit.is_empty() {
                    String::new()
                } else {
                    format!(" (commit {})", &commit[..12])
                };
                if redact {
                    println!(
                        "::error title={}::{}",
                        gh_prop(d.code),
                        gh_msg(&format!("error in a hidden layer{at}"))
                    );
                    continue;
                }
                println!(
                    "::error file={},title={}::{}",
                    gh_prop(&d.path),
                    gh_prop(&format!("{} {}", d.code, d.layer)),
                    gh_msg(&format!("{}{at}", d.msg))
                );
            }
        }
    }
    if errors > 0 {
        eprintln!("layer: {errors} errors (spec §8)");
    }
    if let Some(out) = &args.notify_out {
        let lines: Vec<String> = found
            .iter()
            .map(notify::Record::line)
            .chain(redacted.iter().map(|(r, also)| r.refused_line(also)))
            .collect();
        notify::append(out, &lines)?;
    }
    Ok(exit(errors > 0))
}

/// `layer notify list` and `layer notify ack` (spec §8 rules 10, 12). Only
/// the records of layers at `rev` that the names in LAYER_READERS may read
/// show: for other layers the output is the same as for no record. A
/// refusal whose text names another layer that they may not read shows
/// redacted, as the pusher saw it. So each reader of a layer sees each of
/// its records, and an ack covers only records that its caller saw.
fn notify_cmd(git: &Git, rev: &str, cmd: NotifyCmd) -> Result<ExitCode> {
    let readers = name_set(&std::env::var(READERS_ENV).unwrap_or_default());
    let repo = load_layers(git, rev)?;
    let log = git.git_path(notify::LOG)?;
    // The counts of the cap windows that ended, so that they show now.
    let note = |e: &anyhow::Error| {
        if let Ok(err) = git.git_path(notify::ERR) {
            notify::note(&err, &format!("{e:#}"));
        }
    };
    let cap = refused_cap(git, "", &note);
    if let Err(e) = git
        .git_path(notify::CAP)
        .and_then(|state| notify::flush_cap(&log, &state, &cap, notify::now_secs()))
    {
        note(&e);
    }
    let stale = git
        .git_path(notify::PENDING)
        .map(|p| notify::stale_pending(&p, notify::now_secs()))
        .unwrap_or_default();
    // The records whose push landed without a post-receive hook run.
    notify_confirm(git, &[], None);
    if let NotifyCmd::Health { since } = cmd {
        return notify_health(git, &repo, &readers, since, stale);
    }
    let text = notify::read(&log)?;
    let entries = notify::parse(&text);
    let readable = |layer: &str| repo.layers.contains_key(layer) && repo.can_read(layer, &readers);
    let shown = |l: &notify::Listed, only: &Option<String>| {
        let layer = l.record.layer.as_str();
        only.as_ref().is_none_or(|o| o == layer) && readable(layer)
    };
    match cmd {
        NotifyCmd::List { layer, all, kind } => {
            for l in notify::listed(&entries, all) {
                let want = kind.is_none_or(|k| (k == NotifyKind::Refused) == l.refused.is_some());
                if !shown(&l, &layer) || !want {
                    continue;
                }
                if let Some(line) = notify::list_line(&l, readable) {
                    println!("{line}");
                }
            }
        }
        NotifyCmd::Ack { layer, upto } => {
            let mut last: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
            for l in notify::listed(&entries, false) {
                if shown(&l, &layer) && upto.is_none_or(|u| l.id <= u) {
                    let e = last.entry(l.record.layer.as_str()).or_default();
                    *e = (l.id, e.1 + 1);
                }
            }
            let now = notify::now();
            let lines: Vec<String> = last
                .iter()
                .map(|(l, (id, _))| notify::ack_line(&now, l, *id))
                .collect();
            notify::append(&log, &lines)?;
            for (l, (_, n)) in &last {
                println!("{l}\t{n}");
            }
        }
        NotifyCmd::Health { .. } | NotifyCmd::RunHook { .. } => unreachable!("handled above"),
    }
    Ok(ExitCode::SUCCESS)
}

/// `layer notify health`. The error file and the pending records are
/// about all layers, and their text can name a hidden layer: only a
/// principal who may read every layer at `--rev` sees them. A cap line
/// shows to a reader of its layer. For others the output is the same as
/// for a healthy server. `stale`: the pending records older than the
/// grace time, before the sweep.
fn notify_health(
    git: &Git,
    repo: &Repo,
    readers: &BTreeSet<String>,
    since: u64,
    stale: (usize, u64),
) -> Result<ExitCode> {
    let all = repo.layers.keys().all(|l| repo.can_read(l, readers));
    let mut failed = false;
    if all {
        let text = match fs::read_to_string(git.git_path(notify::ERR)?) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).context("read layer-notify.err"),
        };
        let from = match since {
            0 => String::new(),
            s => notify::rfc3339(notify::now_secs().saturating_sub(s)),
        };
        // (time, text); RFC 3339 UTC times sort as strings.
        let lines: Vec<(&str, &str)> = text
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter(|(t, _)| *t >= from.as_str())
            .collect();
        let (hook, err): (Vec<_>, Vec<_>) = lines
            .into_iter()
            .partition(|(_, m)| m.starts_with(notify::HOOK_FAILED));
        for (kind, l) in [("err", &err), ("hook", &hook)] {
            if let Some((t, m)) = l.last() {
                println!("{kind}\t{}\t{t}\t{m}", l.len());
                failed = true;
            }
        }
        if stale.0 > 0 {
            println!("pending\t{}\t{}", stale.0, notify::rfc3339(stale.1));
        }
    }
    let state = git.git_path(notify::CAP)?;
    for (layer, pushers, written, dropped) in notify::cap_layers(&state) {
        if repo.layers.contains_key(&layer) && repo.can_read(&layer, readers) {
            println!("cap\t{layer}\t{pushers}\t{written}\t{dropped}");
        }
    }
    Ok(exit(failed))
}

/// Escape the message of a GitHub workflow command.
fn gh_msg(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// Escape a property of a GitHub workflow command.
fn gh_prop(s: &str) -> String {
    gh_msg(s).replace(':', "%3A").replace(',', "%2C")
}

/// The directories of the layers that the pusher may not read, at the base
/// and at the new tip (spec §8, S3).
struct Hidden {
    dirs: Vec<String>,
}

const E12: &str = "E12\t\t\tpush changes a layer the pusher may not read";

/// A hidden directory that a commit (or the net change of a push that is
/// not a fast-forward, at its new tip) does not keep (E12), and why.
struct Changed {
    commit: String,
    dir: String,
    why: &'static str,
}

impl Hidden {
    fn new(repos: &[Repo], readers: &BTreeSet<String>) -> Self {
        let dirs: BTreeSet<String> = repos
            .iter()
            .flat_map(|r| {
                r.layers
                    .keys()
                    .filter(|id| !r.can_read(id, readers))
                    .cloned()
            })
            .collect();
        Self {
            dirs: dirs.into_iter().collect(),
        }
    }

    /// The pusher may not read `layer` (rule 10).
    fn hides(&self, layer: &str) -> bool {
        self.dirs
            .binary_search_by(|d| d.as_str().cmp(layer))
            .is_ok()
    }

    /// The text names a hidden layer, or the root layer is hidden.
    fn redacts(&self, body: &str) -> bool {
        self.dirs
            .iter()
            .any(|d| d == ROOT || body.contains(d.as_str()))
    }

    /// Print a diagnostic. It names no hidden layer or path: if its text
    /// has a hidden layer ID, only the code shows. Returns true then.
    fn report(&self, code: &str, body: &str, suffix: &str) -> bool {
        let redact = self.redacts(body);
        if redact {
            eprintln!("{code}\t\t\terror in a hidden layer{suffix}");
        } else {
            eprintln!("{body}{suffix}");
        }
        redact
    }

    /// The tree (or blob) ID of each hidden directory at `rev`.
    fn trees(&self, git: &Git, rev: &str) -> Result<Vec<Option<String>>> {
        git.trees_at(rev, &self.dirs)
    }

    /// S3: each pushed commit takes each hidden directory from a parent (a
    /// root commit: from the base); a merge whose parents differ there
    /// takes the server's 3-way merge, with no conflict. A push that is not
    /// a fast-forward keeps each hidden directory of the base. Returns the
    /// number of errors, and adds the directories of each to `changed`.
    fn kept(
        &self,
        git: &Git,
        base: Option<&str>,
        new: &str,
        name: &str,
        changed: &mut Vec<Changed>,
    ) -> Result<usize> {
        if self.dirs.is_empty() {
            return Ok(0);
        }
        let none = vec![None; self.dirs.len()];
        let at_base = match base {
            Some(b) => self.trees(git, b)?,
            None => none,
        };
        let mut add = |commit: &str, i: usize, why: &'static str| {
            changed.push(Changed {
                commit: commit.to_string(),
                dir: self.dirs.get(i).cloned().unwrap_or_default(),
                why,
            })
        };
        let differ = |a: &[Option<String>], b: &[Option<String>]| {
            (0..a.len().max(b.len()))
                .filter(|&i| a.get(i) != b.get(i))
                .collect::<Vec<_>>()
        };
        let mut refused = 0;
        for c in git.new_commits(new)? {
            let mine = self.trees(git, &c)?;
            let parents = git.parents(&c)?;
            let bad: Vec<(usize, &'static str)> = match parents.as_slice() {
                [] => differ(&mine, &at_base)
                    .into_iter()
                    .map(|i| (i, "root commit differs from the base in the layer"))
                    .collect(),
                [p] => differ(&mine, &self.trees(git, p)?)
                    .into_iter()
                    .map(|i| (i, "commit changes the layer"))
                    .collect(),
                ps => self.merge_kept(git, ps, &mine)?.into_iter().collect(),
            };
            if !bad.is_empty() {
                eprintln!("{E12}\t({} in {name})", &c[..12]);
                refused += 1;
            }
            for (i, why) in bad {
                add(&c, i, why);
            }
        }
        if let Some(b) = base
            && !git.is_ancestor(b, new)?
        {
            let bad = differ(&self.trees(git, new)?, &at_base);
            if !bad.is_empty() {
                eprintln!("{E12}\t(net change of {name}, not a fast-forward)");
                refused += 1;
            }
            for i in bad {
                add(new, i, "push is not a fast-forward and changes the layer");
            }
        }
        Ok(refused)
    }

    /// The first hidden directory that a merge does not keep, and why.
    fn merge_kept(
        &self,
        git: &Git,
        parents: &[String],
        mine: &[Option<String>],
    ) -> Result<Option<(usize, &'static str)>> {
        let at = parents
            .iter()
            .map(|p| self.trees(git, p))
            .collect::<Result<Vec<_>>>()?;
        let mut merged = None;
        for (i, dir) in self.dirs.iter().enumerate() {
            if at.iter().all(|t| t[i] == at[0][i]) {
                if mine[i] != at[0][i] {
                    return Ok(Some((i, "merge changes the layer where its parents agree")));
                }
                continue;
            }
            // The parents differ here: only the server's merge keeps the
            // hidden changes of both. The pusher cannot resolve a conflict.
            let [a, b] = parents else {
                return Ok(Some((
                    i,
                    "merge of more than two parents that differ in the layer",
                )));
            };
            if merged.is_none() {
                merged = Some(git.merge_tree(a, b)?);
            }
            let Some(Some((tree, conflicts))) = &merged else {
                return Ok(Some((i, "the server cannot merge the parents")));
            };
            if conflicts.iter().any(|p| dir == ROOT || under(p, dir)) {
                return Ok(Some((
                    i,
                    "the server merge of the parents has a conflict in the layer",
                )));
            }
            if mine[i] != git.tree_at(tree, dir) {
                return Ok(Some((
                    i,
                    "merge differs from the server merge in the layer",
                )));
            }
        }
        Ok(None)
    }
}

/// The layer that protects `path` in `repo`, and why (spec §8).
fn protection(repo: &Repo, path: &str) -> Option<(String, &'static str)> {
    match layer_file_id(path) {
        Some(id) if repo.layers.contains_key(&id) => Some((id, "layer file")),
        Some(_) => repo
            .owner(path)
            .map(|o| (o.to_string(), "new layer inside")),
        None => match repo.owner(path) {
            Some(o) if is_reserved(path) => Some((o.to_string(), ".layer/ path")),
            Some(o) if repo.sealed_entry(o, path) => Some((o.to_string(), "sealed path")),
            _ => None,
        },
    }
}

/// E10 for each path in `paths` that is protected at `base` (`None`: the
/// empty tree), or at `new` by a layer that `base` does not have, and that
/// `owners` does not own. Owners of a layer at `base` come from `base`.
fn protected(
    paths: &[String],
    base: Option<&Repo>,
    new: &Repo,
    owners: Option<&BTreeSet<String>>,
    who: &str,
) -> Vec<Diag> {
    let repos: Vec<&Repo> = base.into_iter().chain([new]).collect();
    let tip = repos.len() - 1;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for path in paths {
        for (i, repo) in repos.iter().enumerate() {
            let Some((layer, what)) = protection(repo, path) else {
                continue;
            };
            if i == tip && tip > 0 && repos[0].layers.contains_key(&layer) {
                continue;
            }
            let need = repo.resolved_owners(&layer);
            if owners.is_some_and(|p| need.iter().any(|o| p.contains(o)))
                || !seen.insert((layer.clone(), path.clone()))
            {
                continue;
            }
            let need = if need.is_empty() {
                "no owners: refused".to_string()
            } else {
                need.into_iter().collect::<Vec<_>>().join(",")
            };
            out.push(Diag::new(
                "E10",
                &layer,
                path,
                format!("{what} needs an owner ({need}); {who}"),
            ));
        }
    }
    out
}

/// The remapped layer of the clone, if any. `layer rebase` in a remapped
/// clone changes only the contributions of its own layer.
fn own_remap(git: &Git, layer: &str) -> Result<Option<String>> {
    let remap = remapped(git)?;
    if let Some(r) = &remap
        && r != layer
    {
        bail!(
            "this clone shows the remapped view of {r}: it cannot change the contributions of {layer}"
        );
    }
    Ok(remap)
}

/// `layer override` and `layer whiteout`: apply the shared plan to the
/// working tree. The base comes from `rev`; `contrib.toml` from the disk.
/// In a remapped clone, `path` and the written files are clone paths.
fn contribute(git: &Git, rev: &str, layer: Option<String>, path: &str, op: Op) -> Result<ExitCode> {
    let layer = current(git, layer)?;
    let remap = remapped(git)?;
    let (repo, mut blobs, map) = load_mapped(git, rev, true, remap.as_deref())?;
    known(&repo, &layer)?;
    let plan = explicit::plan(&repo, &layer, &map.to_repo(path)?, op)?;
    let dest = git.dir().join(map.to_view(&plan.tree)?);
    match &plan.content {
        Some(oid) => {
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(&dest, blobs.read(oid)?)?;
        }
        None if dest.exists() => fs::remove_file(&dest)?,
        None => {}
    }
    let file = git.dir().join(map.to_view(&plan.contrib_file())?);
    let old = match fs::read(&file) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    match plan.rewrite_contrib(old.as_deref())? {
        Some(bytes) => {
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(&file, bytes)?;
        }
        None if old.is_some() => fs::remove_file(&file)?,
        None => {}
    }
    let shown = if plan.content.is_some() { &dest } else { &file };
    println!("{}\t{path}\t{}", plan.kind, shown.display());
    Ok(ExitCode::SUCCESS)
}

/// `layer rebase`: apply the shared plan (spec §4.4) to the working tree.
/// The merge uses `git merge-file`; a conflict keeps markers in the file.
/// The plan comes from `rev`, so the files it changes must match `rev`:
/// else stop before any write. `map` gives the clone path of each file.
fn rebase(
    git: &Git,
    rev: &str,
    plan: &rebase::Plan,
    blobs: &mut impl Blobs,
    map: &Remap,
) -> Result<ExitCode> {
    for d in &plan.skipped {
        println!("{d}");
    }
    if plan.steps.is_empty() {
        return Ok(exit(!plan.skipped.is_empty()));
    }
    let differs = |file: &std::path::Path| {
        format!(
            "{} does not match {rev}: commit or restore it, then run `layer rebase` again",
            file.display()
        )
    };
    let file = git.dir().join(map.to_view(&plan.contrib_file())?);
    let old = fs::read(&file).with_context(|| format!("read {}", file.display()))?;
    let new = plan.rewrite_contrib(&old).with_context(|| differs(&file))?;
    for step in &plan.steps {
        if let rebase::Action::Merge { ours, .. } = &step.action {
            let path = git.dir().join(map.to_view(&step.tree)?);
            if fs::read(&path).ok() != Some(blobs.read(ours)?) {
                bail!("{}", differs(&path));
            }
        }
    }
    let tmp = tempdir()?;
    let mut conflicts = false;
    for step in &plan.steps {
        let conflict = match &step.action {
            rebase::Action::Merge { base, lower, .. } => {
                let ours = git.dir().join(map.to_view(&step.tree)?);
                let (b, l) = (tmp.join("base"), tmp.join("lower"));
                fs::write(&b, blobs.read(base)?)?;
                fs::write(&l, blobs.read(lower)?)?;
                let out = Command::new("git")
                    .args(["merge-file", "-p"])
                    .args(["-L", "override", "-L", "base", "-L", "lower"])
                    .args([&ours, &b, &l])
                    .output()?;
                let code = out.status.code().context("git merge-file killed")?;
                if !(0..=127).contains(&code) {
                    bail!(
                        "git merge-file {}: {}",
                        step.target,
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
                fs::write(&ours, &out.stdout)?;
                code != 0
            }
            rebase::Action::Source | rebase::Action::Accept => false,
        };
        let line = step.report(&plan.layer, conflict);
        if conflict {
            let file = git.dir().join(map.to_view(&step.tree)?);
            println!("{line}: resolve the markers in {}", file.display());
        } else {
            println!("{line}");
        }
        conflicts |= conflict;
    }
    fs::write(&file, new)?;
    fs::remove_dir_all(&tmp)?;
    Ok(exit(conflicts || !plan.skipped.is_empty()))
}

fn tempdir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("layer-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Set sparse-checkout to the closure of `layer` (spec §3.1), record the
/// layer and install the hook. Prints the patterns.
fn sparse_checkout(git: &Git, repo: &Repo, layer: &str) -> Result<ExitCode> {
    if tree::is_tree(git) {
        bail!("this is a tree clone: use `layer enter` and `layer leave`");
    }
    let patterns = repo.sparse_patterns(layer).join("\n") + "\n";
    // A `clone --no-checkout` has no index: sparse-checkout alone writes no files.
    let unborn = !git.git_path("index")?.exists();
    git.run_stdin(
        &["sparse-checkout", "set", "--no-cone", "--stdin"],
        patterns.as_bytes(),
    )?;
    if unborn {
        git.run(&["checkout", "-q"])?;
    }
    setup(git, layer, false)?;
    print!("{patterns}");
    Ok(ExitCode::SUCCESS)
}

/// `layer switch`: `layer checkout` of another layer in a Phase 1 sparse
/// checkout. Sparse-checkout keeps a changed file that leaves the
/// patterns, so a change in a layer outside the new closure stops it.
fn switch(git: &Git, rev: &str, layer: &str) -> Result<ExitCode> {
    if remapped(git)?.is_some() || !excluded_dirs(git)?.is_empty() {
        bail!(
            "layer switch does not work in a Josh clone: a Josh clone shows one layer. \
             Clone again with the filter of `layer josh-filter {layer}`"
        );
    }
    let Ok(old) = fs::read_to_string(git.git_path("layer")?) else {
        bail!("no current layer: run `layer checkout {layer}` first");
    };
    let (repo, _) = load(git, rev, false)?;
    known(&repo, layer)?;
    let closure = repo.closure(layer);
    let outside: Vec<(String, &str)> = Git::new(git.toplevel()?)
        .status_paths()?
        .into_iter()
        .filter_map(|p| {
            let o = repo.owner(&p).filter(|o| !closure.contains(*o))?;
            Some((p, o))
        })
        .collect();
    if !outside.is_empty() {
        for (p, o) in outside.iter().take(20) {
            eprintln!("{p}\towned by {o}, outside the closure of {layer}");
        }
        bail!(
            "{} local changes outside the closure of {layer}: commit, stash or remove them first",
            outside.len()
        );
    }
    let code = sparse_checkout(git, &repo, layer)?;
    eprintln!("layer: switched from {} to {layer}", old.trim());
    Ok(code)
}

/// The working tree of a checkout, at clone paths: the tree at HEAD with
/// the files that `git status` lists put in (untracked ones too). Only
/// the changed files are read from the disk.
struct Worktree {
    files: BTreeMap<String, Oid>,
    /// Each changed path, with `A`, `M` or `D` against HEAD.
    changed: Vec<(char, String)>,
}

/// With `write_all`, store the blob of each changed file (to write a
/// tree); else only of the `LAYER.toml` and `.layer/` files, which the
/// model reads.
fn worktree(git: &Git, write_all: bool) -> Result<Worktree> {
    let top = Git::new(git.toplevel()?);
    let mut files = top.ls_tree("HEAD")?;
    let mut changed = Vec::new();
    let (mut meta, mut other) = (Vec::new(), Vec::new());
    for path in top.status_paths()? {
        match fs::symlink_metadata(top.dir().join(&path)) {
            // A nested repository: not a file of this one.
            Ok(m) if m.is_dir() => {}
            Ok(_) if write_all || layer_file_id(&path).is_some() || is_reserved(&path) => {
                meta.push(path)
            }
            Ok(_) => other.push(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if files.remove(&path).is_some() {
                    changed.push(('D', path));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    for (paths, write) in [(meta, true), (other, false)] {
        for (path, oid) in paths.iter().zip(top.hash_files(&paths, write)?) {
            let c = match files.insert(path.clone(), oid.clone()) {
                None => 'A',
                Some(old) if old == oid => continue,
                Some(_) => 'M',
            };
            changed.push((c, path.clone()));
        }
    }
    changed.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(Worktree { files, changed })
}

/// What decides a change of a contribution: kind, content and record.
type Sig = (Kind, Option<Oid>, Option<Record>);

fn contribs_of<'r>(repo: &'r Repo, layer: &str) -> BTreeMap<&'r str, Sig> {
    repo.layers
        .get(layer)
        .map(|l| {
            l.contribs
                .iter()
                .map(|c| (c.target.as_str(), (c.kind, c.oid.clone(), c.record.clone())))
                .collect()
        })
        .unwrap_or_default()
}

/// `layer status`: the changes of the working tree against HEAD, grouped
/// by what the hook and the view make of them. Rules come from `rev`, as
/// in the pre-commit hook; kinds and staleness from the working tree.
fn status(git: &Git, rev: &str) -> Result<ExitCode> {
    let layer = current(git, None)?;
    let remap = remapped(git)?;
    let (head, _, map) = load_mapped(git, rev, true, remap.as_deref())?;
    known(&head, &layer)?;
    let rules = Rules::new(git, &layer, &head, &map)?;
    let wt = worktree(git, false)?;
    let (work, _, wmap) = load_tree(git, wt.files, true, remap.as_deref())?;
    let shown = |p: &str| wmap.to_view(p).unwrap_or_else(|_| p.to_string());
    let closure = head.closure(&layer);

    let (mut own, mut refused) = (Vec::new(), Vec::new());
    // (contributing layer, target) of each changed contribution.
    let mut touched: BTreeSet<(String, String)> = BTreeSet::new();
    let mut records = BTreeSet::new();
    for (c, path) in &wt.changed {
        let rp = match rules.check(path) {
            Ok(rp) => rp,
            Err(mut why) => {
                let owner = map.to_repo(path).ok().and_then(|rp| head.owner(&rp));
                if !owner.is_some_and(|o| closure.contains(o)) {
                    why += &format!("; outside the closure of {layer}");
                }
                refused.push(format!("{c} {path}\t{why}"));
                continue;
            }
        };
        let owner = head.owner(&rp).expect("a writable path has an owner");
        match rp.strip_prefix(&format!("{}.layer/", prefix(owner))) {
            Some("contrib.toml") => {
                records.insert(owner.to_string());
            }
            Some(rest) if rest.starts_with("tree/") => {
                touched.insert((owner.to_string(), rest["tree/".len()..].to_string()));
            }
            _ => own.push(format!("{c} {path}\t{owner}")),
        }
    }
    // A record change without a file change: a whiteout, a new base.
    for u in &records {
        let (before, after) = (contribs_of(&head, u), contribs_of(&work, u));
        for t in before.keys().chain(after.keys()) {
            if before.get(t) != after.get(t) {
                touched.insert((u.clone(), t.to_string()));
            }
        }
    }
    let winners = work.winners(&layer, &mut Vec::new());
    let mut contribs = Vec::new();
    for (u, t) in &touched {
        let before = contribs_of(&head, u).remove(t.as_str());
        let after = contribs_of(&work, u).remove(t.as_str());
        let err = work
            .diags
            .iter()
            .find(|d| d.is_error() && d.layer == *u && d.path == *t);
        let added = if before.is_some() { 'M' } else { 'A' };
        let (c, what) = match (&after, err, &before) {
            (Some(a), _, _) => (added, a.0.to_string()),
            (None, Some(d), _) => (added, format!("{} {}", d.code, d.msg)),
            (None, None, Some(b)) => ('D', b.0.to_string()),
            (None, None, None) => continue,
        };
        let mut line = format!("{c} {}\t{what}\t{u}", shown(t));
        if after.is_some()
            && let Some((w, _)) = winners.get(t.as_str())
            && *w != u.as_str()
        {
            line += &format!("\thidden by {w}");
        }
        contribs.push(line);
    }
    let mut stale = Vec::new();
    for l in work.closure(&layer) {
        for c in work.layers.get(l).iter().flat_map(|l| &l.contribs) {
            if c.stale {
                stale.push(format!("{}\t{}\t{l}", shown(&c.target), c.kind));
            }
        }
    }

    let kind = match (&remap, rules.excluded.is_empty()) {
        (Some(_), _) => "remapped Josh clone",
        (None, false) => "Josh clone",
        (None, true) => "checkout",
    };
    println!("Layer: {layer} ({kind})");
    if own.is_empty() && contribs.is_empty() && refused.is_empty() {
        println!("No changes.");
    }
    for (title, lines) in [
        ("Own files:", own),
        ("Contributions (view paths):", contribs),
        ("Refused by the pre-commit hook:", refused),
        ("Stale contributions (W1, `layer rebase`):", stale),
    ] {
        if !lines.is_empty() {
            println!("{title}");
            for l in lines {
                println!("{l}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `layer diff`: `git diff` of two trees that hold the view of the layer
/// at view paths. Only the paths that differ go into the trees.
fn diff(git: &Git, revs: &[String], flags: Vec<String>, paths: &[String]) -> Result<ExitCode> {
    let layer = current(git, None)?;
    let remap = remapped(git)?;
    let view = |rev: Option<&str>| -> Result<BTreeMap<String, Oid>> {
        let files = match rev {
            Some(r) => git.ls_tree(r)?,
            None => worktree(git, true)?.files,
        };
        let (repo, _, map) = load_tree(git, files, true, remap.as_deref())?;
        known(&repo, &layer)
            .with_context(|| format!("in {}", rev.unwrap_or("the working tree")))?;
        repo.view(&layer, &mut Vec::new())
            .into_iter()
            .map(|(p, e)| Ok((map.to_view(&p)?, e.oid)))
            .collect()
    };
    let (from, to) = match revs {
        [] => ("HEAD", None),
        [a] => (a.as_str(), None),
        [a, b] => (a.as_str(), Some(b.as_str())),
        _ => bail!("at most two revisions"),
    };
    let (mut a, mut b) = (view(Some(from))?, view(to)?);
    let same: Vec<String> = a
        .iter()
        .filter(|(p, o)| b.get(*p) == Some(*o))
        .map(|(p, _)| p.clone())
        .collect();
    for p in &same {
        a.remove(p);
        b.remove(p);
    }
    let tmp = tempdir()?;
    let trees = (
        git.write_tree(&a, &tmp.join("from.index")),
        git.write_tree(&b, &tmp.join("to.index")),
    );
    fs::remove_dir_all(&tmp)?;
    let mut args = vec!["diff".to_string()];
    args.extend(flags);
    args.extend([trees.0?, trees.1?, "--".to_string()]);
    args.extend(paths.iter().cloned());
    let code = git.run_inherit(&args)?;
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(2)))
}
