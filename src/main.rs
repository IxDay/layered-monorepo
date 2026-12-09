use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use layer::git::Git;
use layer::model::{Blobs, ContribToml, Kind, Record, Repo, prefix};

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
            fs::write(git.git_path("layer")?, format!("{layer}\n"))?;
            install_hook(&git)?;
            print!("{patterns}");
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
