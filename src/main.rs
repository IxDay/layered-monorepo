use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use layer::git::Git;
use layer::model::{Blobs, ContribToml, Kind, Record, Repo, is_reserved, layer_file_id, prefix};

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
    /// Record the layer of a per-layer (Josh) clone and install the
    /// pre-commit hook. No sparse-checkout.
    Setup { layer: String },
    /// Copy a lower file into the current layer as an override.
    Override {
        path: String,
        #[arg(long)]
        layer: Option<String>,
    },
    /// 3-way merge each stale override of the current layer (spec §4.4).
    Rebase {
        #[arg(long)]
        layer: Option<String>,
    },
    /// Print the Josh filter for the closure of a layer.
    JoshFilter {
        layer: String,
        /// Map the view's contributions onto their targets (model B).
        #[arg(long)]
        overlay: bool,
    },
    /// Git hook entry points.
    Hook {
        #[command(subcommand)]
        hook: HookCmd,
    },
}

#[derive(Subcommand)]
enum HookCmd {
    /// Refuse commits that change files that are not writable (E9).
    PreCommit,
    /// Server side: refuse pushes that add `layer check` errors, or change
    /// a protected path without its owner (E10). Spec §8.
    PreReceive,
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
fn load(git: &Git, rev: &str, contribs: bool) -> Result<(Repo, impl Blobs)> {
    let files = git.ls_tree(rev)?;
    let mut blobs = git.cat_file()?;
    let mut repo = Repo::load(files, &mut blobs)?;
    if contribs {
        repo.load_contribs(&mut blobs)?;
    }
    Ok((repo, blobs))
}

fn run(cli: Cli) -> Result<ExitCode> {
    let git = Git::new(&cli.repo);
    match cli.cmd {
        Cmd::Check => {
            let (repo, _) = load(&git, &cli.rev, true)?;
            let diags = repo.check();
            for d in &diags {
                println!("{d}");
            }
            Ok(exit(diags.iter().any(|d| d.is_error())))
        }
        Cmd::View { layer, out } => {
            let (repo, mut blobs) = load(&git, &cli.rev, true)?;
            known(&repo, &layer)?;
            let mut diags = repo.diags.clone();
            let view = repo.view(&layer, &mut diags);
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
            let (repo, _) = load(&git, &cli.rev, false)?;
            known(&repo, &layer)?;
            let patterns = repo.sparse_patterns(&layer).join("\n") + "\n";
            // A `clone --no-checkout` has no index: sparse-checkout alone writes no files.
            let unborn = !git.git_path("index")?.exists();
            git.run_stdin(
                &["sparse-checkout", "set", "--no-cone", "--stdin"],
                patterns.as_bytes(),
            )?;
            if unborn {
                git.run(&["checkout", "-q"])?;
            }
            setup(&git, &layer)?;
            print!("{patterns}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Setup { layer } => {
            let (repo, _) = load(&git, &cli.rev, false)?;
            known(&repo, &layer)?;
            setup(&git, &layer)?;
            println!("{layer}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Override { path, layer } => {
            let layer = current(&git, layer)?;
            let (repo, mut blobs) = load(&git, &cli.rev, true)?;
            known(&repo, &layer)?;
            override_path(&git, &repo, &mut blobs, &layer, &path)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Rebase { layer } => {
            let layer = current(&git, layer)?;
            let (repo, mut blobs) = load(&git, &cli.rev, true)?;
            known(&repo, &layer)?;
            rebase(&git, &repo, &mut blobs, &layer)
        }
        Cmd::JoshFilter { layer, overlay } => {
            let (repo, _) = load(&git, &cli.rev, overlay)?;
            known(&repo, &layer)?;
            let mut diags = repo.diags.clone();
            println!("{}", repo.josh_filter(&layer, overlay, &mut diags)?);
            for d in diags.iter().filter(|d| d.is_error()) {
                eprintln!("{d}");
            }
            Ok(exit(diags.iter().any(|d| d.is_error())))
        }
        Cmd::Hook {
            hook: HookCmd::PreCommit,
        } => pre_commit(&git, &cli.rev),
        Cmd::Hook {
            hook: HookCmd::PreReceive,
        } => pre_receive(&git),
    }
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

/// Record the current layer and install the pre-commit hook.
fn setup(git: &Git, layer: &str) -> Result<()> {
    fs::write(git.git_path("layer")?, format!("{layer}\n"))?;
    install_hook(git)
}

fn install_hook(git: &Git) -> Result<()> {
    let hook = git.git_path("hooks/pre-commit")?;
    if hook.exists() {
        eprintln!(
            "layer: {} exists, not replaced; add `layer hook pre-commit` to it",
            hook.display()
        );
        return Ok(());
    }
    fs::create_dir_all(hook.parent().unwrap())?;
    fs::write(&hook, "#!/bin/sh\nexec layer hook pre-commit\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn pre_commit(git: &Git, rev: &str) -> Result<ExitCode> {
    let Ok(text) = fs::read_to_string(git.git_path("layer")?) else {
        return Ok(ExitCode::SUCCESS);
    };
    let layer = text.trim();
    if git.run(&["rev-parse", "--verify", "-q", rev]).is_err() {
        return Ok(ExitCode::SUCCESS);
    }
    let (repo, _) = load(git, rev, false)?;
    known(&repo, layer)?;
    let writable = repo.writable(layer);
    const SHOWN: usize = 20;
    let mut refused = 0;
    for path in git.staged_paths()? {
        let owner = repo.owner(&path);
        if !owner.is_some_and(|o| writable.contains(o)) {
            if refused < SHOWN {
                let owner = owner.unwrap_or("no layer");
                eprintln!("E9\t{layer}\t{path}\tnot writable from {layer} (owned by {owner})");
            }
            refused += 1;
        }
    }
    if refused > SHOWN {
        eprintln!("E9\t{layer}\t\t{} more paths not shown", refused - SHOWN);
    }
    Ok(exit(refused > 0))
}

/// Env var with the owner names (`owners` entries of `LAYER.toml`) of the
/// pusher, separated by commas or spaces. The Git host sets it.
const OWNERS_ENV: &str = "LAYER_OWNERS";

fn is_zero(oid: &str) -> bool {
    oid.bytes().all(|b| b == b'0')
}

/// Layers, errors and contribution targets at one commit.
#[derive(Default)]
struct State {
    repo: Option<Repo>,
    errors: BTreeSet<String>,
    /// Paths whose change can change the errors: contribution targets.
    targets: BTreeSet<String>,
}

impl State {
    fn load(git: &Git, rev: &str) -> Result<Self> {
        let (repo, _) = load(git, rev, true)?;
        let diags = repo.check();
        let mut targets: BTreeSet<String> = diags.iter().map(|d| d.path.clone()).collect();
        for path in repo.files.keys() {
            let tree = path
                .strip_prefix(".layer/tree/")
                .or_else(|| path.split_once("/.layer/tree/").map(|(_, t)| t));
            targets.extend(tree.map(str::to_string));
        }
        for l in repo.layers.values() {
            targets.extend(l.contribs.iter().map(|c| c.target.clone()));
        }
        let errors = diags
            .iter()
            .filter(|d| d.is_error())
            .map(|d| d.to_string())
            .collect();
        Ok(Self {
            repo: Some(repo),
            errors,
            targets,
        })
    }

    /// `path` can change the result of `layer check`.
    fn relevant(&self, path: &str) -> bool {
        layer_file_id(path).is_some() || is_reserved(path) || self.targets.contains(path)
    }
}

fn pre_receive(git: &Git) -> Result<ExitCode> {
    let pusher: Option<BTreeSet<String>> = std::env::var(OWNERS_ENV).ok().map(|v| {
        v.split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    });
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let mut states: BTreeMap<String, Rc<State>> = BTreeMap::new();
    let empty = Rc::new(State::default());
    let mut refused = 0;
    for line in input.lines() {
        let [_old, new, name] = line.split(' ').collect::<Vec<_>>()[..] else {
            bail!("bad pre-receive line: {line}");
        };
        if is_zero(new) {
            continue;
        }
        for c in git.new_commits(new)? {
            if states.contains_key(&c) {
                continue;
            }
            let parents = git.parents(&c)?;
            let before = match parents.first() {
                Some(p) => match states.get(p) {
                    Some(s) => s.clone(),
                    None => Rc::new(State::load(git, p)?),
                },
                None => empty.clone(),
            };
            let merge = parents.len() > 1;
            let paths = match parents.first() {
                Some(_) => git.changed_paths(&c, merge)?,
                None => Vec::new(),
            };
            let short = &c[..12];
            if let Some(repo) = &before.repo {
                refused += protected(repo, short, &paths, pusher.as_ref());
            }
            // S1: each commit adds no error to its first parent. A commit
            // that touches nothing relevant keeps the parent's state.
            let after = if parents.is_empty() || merge || paths.iter().any(|p| before.relevant(p)) {
                Rc::new(State::load(git, &c)?)
            } else {
                before.clone()
            };
            for d in after.errors.difference(&before.errors) {
                eprintln!("{d}\t({short} in {name})");
                refused += 1;
            }
            states.insert(c, after);
        }
    }
    if refused > 0 {
        eprintln!("layer: push refused: {refused} errors (spec §8)");
    }
    Ok(exit(refused > 0))
}

/// E10 for each changed path that is protected at the parent `repo` and
/// that the pusher does not own.
fn protected(
    repo: &Repo,
    commit: &str,
    paths: &[String],
    pusher: Option<&BTreeSet<String>>,
) -> usize {
    let mut refused = 0;
    for path in paths {
        let (layer, what) = match layer_file_id(path) {
            Some(id) if repo.layers.contains_key(&id) => (id, "layer file"),
            Some(_) => match repo.owner(path) {
                Some(o) => (o.to_string(), "new layer inside"),
                None => continue,
            },
            None => match repo.owner(path) {
                Some(o) if is_reserved(path) => (o.to_string(), ".layer/ path"),
                Some(o) if repo.sealed_entry(o, path) => (o.to_string(), "sealed path"),
                _ => continue,
            },
        };
        let owners = &repo.layers[&layer].cfg.owners;
        if owners.is_empty() || pusher.is_some_and(|p| owners.iter().any(|o| p.contains(o))) {
            continue;
        }
        let who = pusher.map_or_else(
            || format!("{OWNERS_ENV} not set"),
            |p| {
                format!(
                    "pusher owns {}",
                    p.iter().cloned().collect::<Vec<_>>().join(",")
                )
            },
        );
        eprintln!(
            "E10\t{layer}\t{path}\t{commit}: {what} needs an owner ({}); {who}",
            owners.join(",")
        );
        refused += 1;
    }
    refused
}

fn contrib_path(git: &Git, layer: &str) -> PathBuf {
    git.dir()
        .join(format!("{}.layer/contrib.toml", prefix(layer)))
}

fn read_contrib(path: &Path) -> Result<ContribToml> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ContribToml::default()),
        Err(e) => Err(e.into()),
    }
}

fn write_contrib(path: &Path, contrib: &ContribToml) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, toml::to_string(contrib)?)?;
    Ok(())
}

fn override_path(
    git: &Git,
    repo: &Repo,
    blobs: &mut impl Blobs,
    layer: &str,
    path: &str,
) -> Result<()> {
    let owner = repo
        .target_owner(layer, path)
        .map_err(|d| anyhow::anyhow!("{d}"))?;
    let Some(lower) = repo.files.get(path) else {
        bail!("{path} does not exist at {owner}; to add a file use a drop-in directory");
    };
    if repo.layers[layer].contribs.iter().any(|c| c.target == path) {
        bail!("{layer} already contributes {path}");
    }
    let dest = git
        .dir()
        .join(format!("{}.layer/tree/{path}", prefix(layer)));
    fs::create_dir_all(dest.parent().unwrap())?;
    fs::write(&dest, blobs.read(lower)?)?;

    if repo.layers[&owner].cfg.slots.iter().any(|s| s == path) {
        println!("slot\t{path}\t{}", dest.display());
        return Ok(());
    }
    let file = contrib_path(git, layer);
    let mut contrib = read_contrib(&file)?;
    contrib.overrides.retain(|r| r.path != path);
    contrib.overrides.push(Record {
        path: path.to_string(),
        base: lower.clone(),
    });
    write_contrib(&file, &contrib)?;
    println!("override\t{path}\t{}", dest.display());
    Ok(())
}

fn rebase(git: &Git, repo: &Repo, blobs: &mut impl Blobs, layer: &str) -> Result<ExitCode> {
    let file = contrib_path(git, layer);
    let mut contrib = read_contrib(&file)?;
    let tmp = tempdir()?;
    let mut conflicts = false;
    for c in repo.layers[layer].contribs.iter().filter(|c| c.stale) {
        if c.kind == Kind::Whiteout {
            println!(
                "W1\t{layer}\t{}\tstale whiteout: review, then update its base by hand",
                c.target
            );
            continue;
        }
        let Some(rec) = contrib.overrides.iter_mut().find(|r| r.path == c.target) else {
            continue;
        };
        let lower = &repo.files[&c.target];
        let ours = git
            .dir()
            .join(format!("{}.layer/tree/{}", prefix(layer), c.target));
        let base = tmp.join("base");
        let theirs = tmp.join("lower");
        fs::write(&base, blobs.read(&rec.base)?)?;
        fs::write(&theirs, blobs.read(lower)?)?;
        let out = Command::new("git")
            .args([
                "merge-file",
                "-p",
                "-L",
                "override",
                "-L",
                "base",
                "-L",
                "lower",
            ])
            .args([&ours, &base, &theirs])
            .output()?;
        let code = out.status.code().context("git merge-file killed")?;
        if !(0..=127).contains(&code) {
            bail!(
                "git merge-file {}: {}",
                c.target,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        fs::write(&ours, &out.stdout)?;
        rec.base = lower.clone();
        if code == 0 {
            println!("merged\t{}", c.target);
        } else {
            println!(
                "E7\t{layer}\t{}\tconflict: resolve the markers in {}",
                c.target,
                ours.display()
            );
            conflicts = true;
        }
    }
    write_contrib(&file, &contrib)?;
    fs::remove_dir_all(&tmp)?;
    Ok(exit(conflicts))
}

fn tempdir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("layer-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}
