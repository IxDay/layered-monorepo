use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use layer::explicit::{self, Op};
use layer::git::Git;
use layer::model::{Blobs, ContribToml, Kind, Repo, is_reserved, layer_file_id, prefix};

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
    /// Hide a lower file in the view of the current layer (spec §4.5).
    Whiteout {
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
        /// Put the own directory of the layer at the root (spec §4.6).
        #[arg(long)]
        remap: bool,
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
        Cmd::Override { path, layer } => contribute(&git, &cli.rev, layer, &path, Op::Override),
        Cmd::Whiteout { path, layer } => contribute(&git, &cli.rev, layer, &path, Op::Whiteout),
        Cmd::Rebase { layer } => {
            let layer = current(&git, layer)?;
            let (repo, mut blobs) = load(&git, &cli.rev, true)?;
            known(&repo, &layer)?;
            rebase(&git, &repo, &mut blobs, &layer)
        }
        Cmd::JoshFilter {
            layer,
            overlay,
            remap,
        } => {
            let (repo, _) = load(&git, &cli.rev, overlay)?;
            known(&repo, &layer)?;
            let mut diags = repo.diags.clone();
            println!("{}", repo.josh_filter(&layer, overlay, remap, &mut diags)?);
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

/// Record the current layer and install the pre-commit hook. In a Josh
/// clone, also record the directories the filter of `origin` excludes:
/// josh-proxy drops a pushed file under them without an error.
fn setup(git: &Git, layer: &str) -> Result<()> {
    fs::write(git.git_path("layer")?, format!("{layer}\n"))?;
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

/// Directories that the Josh filter in a URL includes (`+dir`) or excludes
/// (`-dir`). The longest matching entry decides for a path.
fn josh_excludes(url: &str) -> Vec<String> {
    let mut out = Vec::new();
    if url.contains(".git:/:") {
        out.push("+".to_string());
    }
    let mut stack = Vec::new();
    let mut rest = url;
    while let Some(c) = rest.chars().next() {
        if let Some(r) = rest.strip_prefix(":exclude[") {
            stack.push(true);
            rest = r;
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
    let excluded: Vec<String> = fs::read_to_string(git.git_path("layer-excluded")?)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let (repo, _) = load(git, rev, false)?;
    known(&repo, layer)?;
    let writable = repo.writable(layer);
    const SHOWN: usize = 20;
    let mut refused = 0;
    for path in git.staged_paths()? {
        let owner = repo.owner(&path);
        let why = if let Some(d) = excluded_dir(&excluded, &path) {
            format!("in {d}, which the filter of this clone drops")
        } else if !owner.is_some_and(|o| writable.contains(o)) {
            format!(
                "not writable from {layer} (owned by {})",
                owner.unwrap_or("no layer")
            )
        } else {
            continue;
        };
        if refused < SHOWN {
            eprintln!("E9\t{layer}\t{path}\t{why}");
        }
        refused += 1;
    }
    if refused > SHOWN {
        eprintln!("E9\t{layer}\t\t{} more paths not shown", refused - SHOWN);
    }
    Ok(exit(refused > 0))
}

/// Env var with the owner names (`owners` entries of `LAYER.toml`) of the
/// pusher, separated by commas or spaces. Only the Git host may set it.
const OWNERS_ENV: &str = "LAYER_OWNERS";
/// Env var: most full tree checks in one push (default below).
const MAX_CHECKS_ENV: &str = "LAYER_MAX_CHECKS";
const MAX_CHECKS: usize = 200;

fn is_zero(oid: &str) -> bool {
    oid.bytes().all(|b| b == b'0')
}

/// An error, compared by code, layer and path (not by message).
type ErrKey = (String, String, String);

/// `layer check` errors and contribution targets at one commit.
#[derive(Default)]
struct State {
    errors: BTreeMap<ErrKey, String>,
    /// Paths whose change can change the errors. Every `.layer/tree/` file
    /// gives a contribution or a diagnostic with its target as path.
    targets: BTreeSet<String>,
}

impl State {
    fn load(git: &Git, rev: &str) -> Result<Self> {
        let (repo, _) = load(git, rev, true)?;
        let diags = repo.check();
        let mut targets: BTreeSet<String> = diags.iter().map(|d| d.path.clone()).collect();
        for l in repo.layers.values() {
            targets.extend(l.contribs.iter().map(|c| c.target.clone()));
        }
        let errors = diags
            .iter()
            .filter(|d| d.is_error())
            .map(|d| {
                (
                    (d.code.to_string(), d.layer.clone(), d.path.clone()),
                    d.to_string(),
                )
            })
            .collect();
        Ok(Self { errors, targets })
    }

    /// `path` can change the result of `layer check`.
    fn relevant(&self, path: &str) -> bool {
        layer_file_id(path).is_some() || is_reserved(path) || self.targets.contains(path)
    }
}

/// Per-commit states, with a limit on full tree checks.
struct States<'a> {
    git: &'a Git,
    map: BTreeMap<String, Rc<State>>,
    loads: usize,
    max: usize,
}

impl States<'_> {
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
        let s = Rc::new(State::load(self.git, rev)?);
        self.map.insert(rev.to_string(), s.clone());
        Ok(s)
    }
}

fn pre_receive(git: &Git) -> Result<ExitCode> {
    let pusher: Option<BTreeSet<String>> = std::env::var(OWNERS_ENV).ok().map(|v| {
        v.split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    });
    let max = match std::env::var(MAX_CHECKS_ENV) {
        Ok(v) => v.parse().with_context(|| format!("{MAX_CHECKS_ENV}={v}"))?,
        Err(_) => MAX_CHECKS,
    };
    let default = git.head_ref();
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let mut states = States {
        git,
        map: BTreeMap::new(),
        loads: 0,
        max,
    };
    let mut refused = 0;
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
        // E10 on the net change of the ref.
        let base = if is_zero(old) {
            git.resolve("HEAD")
        } else {
            Some(old.to_string())
        };
        refused += protected(git, base.as_deref(), new, name, pusher.as_ref())?;

        // S1: each new commit adds no error that none of its parents has.
        for c in git.new_commits(new)? {
            if states.map.contains_key(&c) {
                continue;
            }
            let parents = git.parents(&c)?;
            let mut before = Vec::new();
            for p in &parents {
                before.push(states.get(p)?);
            }
            let simple = parents.len() == 1;
            let after = if simple
                && !git
                    .diff_paths(&parents[0], &c)?
                    .iter()
                    .any(|p| before[0].relevant(p))
            {
                before[0].clone()
            } else {
                states.get(&c)?
            };
            for (key, d) in &after.errors {
                if !before.iter().any(|b| b.errors.contains_key(key)) {
                    eprintln!("{d}\t({} in {name})", &c[..12]);
                    refused += 1;
                }
            }
            states.map.insert(c, after);
        }
    }
    if refused > 0 {
        eprintln!("layer: push refused: {refused} errors (spec §8)");
    }
    Ok(exit(refused > 0))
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

/// E10 for each path that differs between `base` (none: the empty tree) and
/// `new`, is protected at `base` (or at `new` by a layer that `base` does not
/// have), and that the pusher does not own.
fn protected(
    git: &Git,
    base: Option<&str>,
    new: &str,
    name: &str,
    pusher: Option<&BTreeSet<String>>,
) -> Result<usize> {
    let paths = match base {
        Some(b) => git.diff_paths(b, new)?,
        None => git.ls_tree(new)?.into_keys().collect(),
    };
    if paths.is_empty() {
        return Ok(0);
    }
    // repos[0] is the base; repos[1] the new tip (all new layers if no base).
    let mut repos = Vec::new();
    if let Some(b) = base {
        repos.push(load(git, b, false)?.0);
    }
    repos.push(load(git, new, false)?.0);
    let tip = repos.len() - 1;
    let mut seen = BTreeSet::new();
    let mut refused = 0;
    for path in &paths {
        for (i, repo) in repos.iter().enumerate() {
            let Some((layer, what)) = protection(repo, path) else {
                continue;
            };
            if i == tip && tip > 0 && repos[0].layers.contains_key(&layer) {
                continue;
            }
            let owners = repo.resolved_owners(&layer);
            if pusher.is_some_and(|p| owners.iter().any(|o| p.contains(o)))
                || !seen.insert((layer.clone(), path.clone()))
            {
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
            let need = if owners.is_empty() {
                "no owners: refused".to_string()
            } else {
                owners.into_iter().collect::<Vec<_>>().join(",")
            };
            eprintln!("E10\t{layer}\t{path}\t{what} needs an owner ({need}); {who}; in {name}");
            refused += 1;
        }
    }
    Ok(refused)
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

/// `layer override` and `layer whiteout`: apply the shared plan to the
/// working tree. The base comes from `rev`; `contrib.toml` from the disk.
fn contribute(git: &Git, rev: &str, layer: Option<String>, path: &str, op: Op) -> Result<ExitCode> {
    let layer = current(git, layer)?;
    let (repo, mut blobs) = load(git, rev, true)?;
    known(&repo, &layer)?;
    let plan = explicit::plan(&repo, &layer, path, op)?;
    let dest = git.dir().join(&plan.tree);
    match &plan.content {
        Some(oid) => {
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(&dest, blobs.read(oid)?)?;
        }
        None if dest.exists() => fs::remove_file(&dest)?,
        None => {}
    }
    let file = git.dir().join(plan.contrib_file());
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
        // Spec §4.4: a record with `from` follows the view below the
        // layer; an old record follows the file of the owner.
        let (from, lower) = match &rec.from {
            None => (None, Some(repo.files[&c.target].clone())),
            Some(_) => {
                let l = repo
                    .lower(layer, &c.target)
                    .map_err(|d| anyhow::anyhow!("{d}"))?;
                (Some(l.source), l.oid)
            }
        };
        let Some(lower) = lower else {
            println!(
                "W1\t{layer}\t{}\tstale override: {} whites out the path below; review by hand",
                c.target,
                from.unwrap_or_default()
            );
            continue;
        };
        if lower == rec.base {
            // Same content from another layer: only the record changes.
            rec.from = from;
            println!("merged\t{}", c.target);
            continue;
        }
        let lower = &lower;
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
        rec.from = from;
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
