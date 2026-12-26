use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use layer::explicit::{self, Op};
use layer::git::Git;
use layer::model::{Blobs, ROOT, Repo, is_reserved, layer_file_id, under};
use layer::rebase;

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
        Cmd::Rebase {
            paths,
            accept,
            layer,
        } => {
            let layer = current(&git, layer)?;
            let (repo, mut blobs) = load(&git, &cli.rev, true)?;
            known(&repo, &layer)?;
            let plan = rebase::plan(&repo, &layer, &paths, accept)?;
            rebase(&git, &plan, &mut blobs)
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
        Cmd::Acl { names, url, ids } => {
            let (repo, _) = load(&git, &cli.rev, false)?;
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
/// Env var with the reader names (`readers` entries) of the pusher. Only
/// the Git host or the gate may set it.
const READERS_ENV: &str = "LAYER_READERS";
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

/// Names separated by commas or spaces.
fn name_set(v: &str) -> BTreeSet<String> {
    v.split([',', ' '])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn pre_receive(git: &Git) -> Result<ExitCode> {
    let pusher: Option<BTreeSet<String>> = std::env::var(OWNERS_ENV).ok().map(|v| name_set(&v));
    // Missing: the pusher reads no secret layer (fail closed).
    let readers = name_set(&std::env::var(READERS_ENV).unwrap_or_default());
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
        let base = if is_zero(old) {
            git.resolve("HEAD")
        } else {
            Some(old.to_string())
        };
        let mut repos = Vec::new();
        if let Some(b) = &base {
            repos.push(load(git, b, false)?.0);
        }
        repos.push(load(git, new, false)?.0);
        let hidden = Hidden::new(&repos, &readers);
        // E10 on the net change of the ref.
        refused += protected(
            git,
            base.as_deref(),
            new,
            name,
            pusher.as_ref(),
            &repos,
            &hidden,
        )?;
        // S3: hidden layers keep their content.
        refused += hidden.kept(git, base.as_deref(), new, name)?;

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
                    hidden.report(&key.0, d, &format!("\t({} in {name})", &c[..12]));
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

/// The directories of the layers that the pusher may not read, at the base
/// and at the new tip (spec §8, S3).
struct Hidden {
    dirs: Vec<String>,
}

const E12: &str = "E12\t\t\tpush changes a layer the pusher may not read";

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

    /// Print a diagnostic. It names no hidden layer or path: if its text
    /// has a hidden layer ID, only the code shows.
    fn report(&self, code: &str, body: &str, suffix: &str) {
        if self
            .dirs
            .iter()
            .any(|d| d == ROOT || body.contains(d.as_str()))
        {
            eprintln!("{code}\t\t\terror in a hidden layer{suffix}");
        } else {
            eprintln!("{body}{suffix}");
        }
    }

    /// The tree (or blob) ID of each hidden directory at `rev`.
    fn trees(&self, git: &Git, rev: &str) -> Vec<Option<String>> {
        self.dirs.iter().map(|d| git.tree_at(rev, d)).collect()
    }

    /// S3: each pushed commit takes each hidden directory from a parent (a
    /// root commit: from the base); a merge whose parents differ there
    /// takes the server's 3-way merge, with no conflict. A push that is not
    /// a fast-forward keeps each hidden directory of the base. Returns the
    /// number of errors.
    fn kept(&self, git: &Git, base: Option<&str>, new: &str, name: &str) -> Result<usize> {
        if self.dirs.is_empty() {
            return Ok(0);
        }
        let none = vec![None; self.dirs.len()];
        let at_base = base.map_or_else(|| none.clone(), |b| self.trees(git, b));
        let mut refused = 0;
        for c in git.new_commits(new)? {
            let mine = self.trees(git, &c);
            let parents = git.parents(&c)?;
            let ok = match parents.as_slice() {
                [] => mine == at_base,
                [p] => mine == self.trees(git, p),
                ps => self.merge_kept(git, ps, &mine)?,
            };
            if !ok {
                eprintln!("{E12}\t({} in {name})", &c[..12]);
                refused += 1;
            }
        }
        if let Some(b) = base
            && !git.is_ancestor(b, new)?
            && self.trees(git, new) != at_base
        {
            eprintln!("{E12}\t(net change of {name}, not a fast-forward)");
            refused += 1;
        }
        Ok(refused)
    }

    fn merge_kept(&self, git: &Git, parents: &[String], mine: &[Option<String>]) -> Result<bool> {
        let at: Vec<Vec<Option<String>>> = parents.iter().map(|p| self.trees(git, p)).collect();
        let mut merged = None;
        for (i, dir) in self.dirs.iter().enumerate() {
            if at.iter().all(|t| t[i] == at[0][i]) {
                if mine[i] != at[0][i] {
                    return Ok(false);
                }
                continue;
            }
            // The parents differ here: only the server's merge keeps the
            // hidden changes of both. The pusher cannot resolve a conflict.
            let [a, b] = parents else { return Ok(false) };
            if merged.is_none() {
                merged = Some(git.merge_tree(a, b)?);
            }
            let Some(Some((tree, conflicts))) = &merged else {
                return Ok(false);
            };
            if conflicts.iter().any(|p| dir == ROOT || under(p, dir)) {
                return Ok(false);
            }
            if mine[i] != git.tree_at(tree, dir) {
                return Ok(false);
            }
        }
        Ok(true)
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

/// E10 for each path that differs between `base` (none: the empty tree) and
/// `new`, is protected at `base` (or at `new` by a layer that `base` does not
/// have), and that the pusher does not own.
/// `repos[0]` is the base; the last one the new tip (all new layers if no
/// base).
fn protected(
    git: &Git,
    base: Option<&str>,
    new: &str,
    name: &str,
    pusher: Option<&BTreeSet<String>>,
    repos: &[Repo],
    hidden: &Hidden,
) -> Result<usize> {
    let paths = match base {
        Some(b) => git.diff_paths(b, new)?,
        None => git.ls_tree(new)?.into_keys().collect(),
    };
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
            hidden.report(
                "E10",
                &format!("E10\t{layer}\t{path}\t{what} needs an owner ({need}); {who}"),
                &format!("; in {name}"),
            );
            refused += 1;
        }
    }
    Ok(refused)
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

/// `layer rebase`: apply the shared plan (spec §4.4) to the working tree.
/// The merge uses `git merge-file`; a conflict keeps markers in the file.
fn rebase(git: &Git, plan: &rebase::Plan, blobs: &mut impl Blobs) -> Result<ExitCode> {
    for d in &plan.skipped {
        println!("{d}");
    }
    if plan.steps.is_empty() {
        return Ok(exit(!plan.skipped.is_empty()));
    }
    let tmp = tempdir()?;
    let mut conflicts = false;
    for step in &plan.steps {
        let conflict = match &step.action {
            rebase::Action::Merge { base, lower, .. } => {
                let ours = git.dir().join(&step.tree);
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
            let file = git.dir().join(&step.tree);
            println!("{line}: resolve the markers in {}", file.display());
        } else {
            println!("{line}");
        }
        conflicts |= conflict;
    }
    let file = git.dir().join(plan.contrib_file());
    let old = fs::read(&file).with_context(|| format!("read {}", file.display()))?;
    fs::write(&file, plan.rewrite_contrib(&old)?)?;
    fs::remove_dir_all(&tmp)?;
    Ok(exit(conflicts || !plan.skipped.is_empty()))
}

fn tempdir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("layer-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}
