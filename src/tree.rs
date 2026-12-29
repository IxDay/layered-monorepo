//! Tree clone (spec §3.5): a partial clone with Git's sparse index that
//! checks out the files of a layer only when you enter it. A layer that
//! is not checked out has no directory on disk: `layer ls` lists the
//! layers from tree objects. The rules (`containing_layer`, `cone_for`,
//! `writable_from`, `layers_under`) are in `model`, so a jj working copy
//! can use them too. This module is the Git client.
//!
//! State, per worktree, in the Git directory: `layer-entered` (the entered
//! layers and their closure), `layer-index` (the layer directories of the
//! HEAD tree, `layer_index`), and `info/sparse-checkout` (cone mode,
//! derived from `layer-entered`). `layer-tree.lock` guards all three.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::git::Git;
use crate::layer_index::{LayerIndex, write_atomic};
use crate::model::{
    Blobs, Cone, LAYER_FILE, LayerToml, Oid, ROOT, cone_for, containing_layer, layer_candidates,
    layer_file_id, prefix, writable_from,
};

/// Git config key: `true` in a tree clone.
pub const TREE_KEY: &str = "layer.tree";
const STATE: &str = "layer-entered";
const INDEX: &str = "layer-index";
const LOCK: &str = "layer-tree.lock";
/// The hooks that `layer clone` installs, and their scripts.
pub const HOOKS: [(&str, &str); 4] = [
    ("pre-commit", "#!/bin/sh\nexec layer hook pre-commit\n"),
    (
        "post-checkout",
        "#!/bin/sh\nexec layer hook post-checkout \"$@\"\n",
    ),
    ("post-merge", "#!/bin/sh\nexec layer hook post-checkout\n"),
    ("post-rewrite", "#!/bin/sh\nexec layer hook post-checkout\n"),
];

pub fn is_tree(git: &Git) -> bool {
    git.run(&["config", "--bool", "--get", TREE_KEY])
        .is_ok_and(|o| o.trim_ascii() == b"true")
}

/// The entered layers of a worktree, in the order of `layer enter`, and
/// the layers of their closures: the layers whose own files are checked
/// out. File format: one `entered <id>` or `closure <id>` line each.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct State {
    pub entered: Vec<String>,
    pub closure: BTreeSet<String>,
}

impl State {
    pub fn parse(text: &str) -> Self {
        let mut s = State::default();
        for line in text.lines() {
            if let Some(id) = line.strip_prefix("entered ") {
                s.entered.push(id.to_string());
            } else if let Some(id) = line.strip_prefix("closure ") {
                s.closure.insert(id.to_string());
            }
        }
        s
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for id in &self.entered {
            out.push_str(&format!("entered {id}\n"));
        }
        for id in &self.closure {
            out.push_str(&format!("closure {id}\n"));
        }
        out
    }

    /// The state of the worktree of `git`. None: the file is missing.
    pub fn read(git: &Git) -> Result<Option<Self>> {
        Self::read_at(&git.git_path(STATE)?)
    }

    fn read_at(path: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Some(Self::parse(&text))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
        }
    }

    fn write(&self, git: &Git) -> Result<()> {
        write_atomic(&git.git_path(STATE)?, self.text().as_bytes())
    }
}

/// The lock of the tree clone state of one worktree, held until drop.
/// Another `layer` command waits for it.
pub struct Lock(PathBuf);

impl Lock {
    pub fn take(git: &Git) -> Result<Self> {
        let path = git.git_path(LOCK)?;
        let start = Instant::now();
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut f) => {
                    writeln!(f, "{}", std::process::id())?;
                    return Ok(Lock(path));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if start.elapsed() > Duration::from_secs(60) {
                        bail!(
                            "{} exists: another `layer` command runs in this worktree. \
                             If none runs, remove the file",
                            path.display()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e).with_context(|| format!("create {}", path.display())),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The repo path of `path` (relative to the current directory), or `None`
/// if it is outside the work tree `top`. The path need not exist.
pub fn repo_path(top: &Path, path: &Path) -> Result<Option<String>> {
    let abs = std::env::current_dir()?.join(path);
    let mut base = abs.as_path();
    let mut rest = Vec::new();
    let mut full = loop {
        match base.canonicalize() {
            Ok(r) => break r,
            Err(_) => {
                rest.push(base.file_name().map(|n| n.to_os_string()));
                base = base
                    .parent()
                    .context("no existing directory above the path")?;
            }
        }
    };
    for c in rest.into_iter().rev() {
        match c {
            Some(name) => full.push(name),
            None => {
                full.pop();
            }
        }
    }
    let Ok(rel) = full.strip_prefix(top.canonicalize()?) else {
        return Ok(None);
    };
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => parts.push(n.to_str().context("non-UTF-8 path")?.to_string()),
            Component::ParentDir if parts.pop().is_none() => return Ok(None),
            _ => {}
        }
    }
    Ok(Some(parts.join("/")))
}

/// What `enter` or `leave` did.
pub struct Change {
    /// The layer of the path.
    pub layer: String,
    /// The layers whose files came in or went out.
    pub layers: Vec<String>,
}

/// The layers of a tree clone at HEAD, from tree objects only.
pub struct Tree {
    /// Git at the top of the work tree: pathspecs are relative to it.
    git: Git,
    /// The HEAD tree.
    tree: String,
    /// `LAYER.toml` path to blob ID, for each layer.
    files: BTreeMap<String, Oid>,
    pub ids: BTreeSet<String>,
    /// The layer index was built or changed for this tree.
    pub moved: bool,
}

impl Tree {
    /// The layers at HEAD. Reads the layer index of the worktree; when HEAD
    /// has another tree, updates it from the diff of the two trees (a full
    /// walk only the first time). Call it with the lock held.
    pub fn load(git: &Git) -> Result<Self> {
        Self::load_with(git, true)
    }

    /// The layers at HEAD, for a command that only reads (`layer ls`):
    /// no lock, and the layer index stays as it is, so the next `refresh`
    /// still sees that HEAD moved.
    pub fn read(git: &Git) -> Result<Self> {
        Self::load_with(git, false)
    }

    fn load_with(git: &Git, save: bool) -> Result<Self> {
        let top = git.toplevel()?;
        let git = Git::new(&top);
        let tree = git.tree_at("HEAD", ".").context("HEAD has no tree")?;
        let path = git.git_path(INDEX)?;
        let (index, moved) = match LayerIndex::read(&path) {
            Some(i) if i.tree == tree => (i, false),
            old => {
                let files = match old {
                    Some(LayerIndex { tree: t, mut files }) => {
                        git.layer_files_since(&mut files, &t, &tree)?;
                        files
                    }
                    None => git.layer_files(&tree)?,
                };
                let index = LayerIndex::new(tree, files)?;
                if save {
                    index.write(&path)?;
                }
                (index, true)
            }
        };
        let ids = index.ids();
        Ok(Self {
            git,
            tree: index.tree,
            files: index.files,
            ids,
            moved,
        })
    }

    /// The layer whose own files hold `path`.
    pub fn layer_of(&self, path: &str) -> Option<String> {
        containing_layer(path, |d| self.ids.contains(d))
    }

    /// The layers in `start` and all layers they include (spec §1,
    /// closure). Reads only the `LAYER.toml` of these layers. An include
    /// level whose `LAYER.toml` is not local costs one request, which also
    /// takes the blobs that the cone shows for the closure layers found so
    /// far, except the layers of `local` (checked out already): the trees
    /// are local, so these blobs are known before the `LAYER.toml` is
    /// read (spec §3.5). `apply` fetches the rest in one request.
    pub fn closure(&self, start: &[String], local: &BTreeSet<String>) -> Result<BTreeSet<String>> {
        let mut seen = BTreeSet::new();
        let mut level: Vec<String> = start
            .iter()
            .filter(|id| self.ids.contains(*id))
            .cloned()
            .collect();
        // The layers whose blobs the next request takes along.
        let mut todo = Vec::new();
        while !level.is_empty() {
            level.retain(|id| seen.insert(id.clone()));
            let oids: Vec<Oid> = level
                .iter()
                .map(|id| self.files[&format!("{}{LAYER_FILE}", prefix(id))].clone())
                .collect();
            todo.extend(level.iter().filter(|id| !local.contains(*id)).cloned());
            if !self.git.missing(&oids)?.is_empty() {
                let mut all = self.cone_blobs(&todo)?;
                all.extend(oids.iter().cloned());
                self.git.prefetch(&all.into_iter().collect::<Vec<_>>())?;
                todo.clear();
            }
            let mut blobs = self.git.cat_file()?;
            let mut next = Vec::new();
            for (id, oid) in level.iter().zip(&oids) {
                let cfg = LayerToml::parse(&blobs.read(oid)?)
                    .map_err(|m| anyhow::anyhow!("E8 {id}: {m}"))?;
                next.extend(
                    cfg.include
                        .into_iter()
                        .filter(|i| self.ids.contains(i) && !seen.contains(i)),
                );
            }
            level = next;
        }
        Ok(seen)
    }

    /// The blobs that the cone of a closure with `layers` shows for them:
    /// the own files of each layer (its directory without its nested
    /// layers), and the direct files of each directory above it. Reads
    /// tree objects only.
    fn cone_blobs(&self, layers: &[String]) -> Result<BTreeSet<Oid>> {
        let mut cat = self.git.trees()?;
        let spec = |d: &str| {
            if d == ROOT {
                self.tree.clone()
            } else {
                format!("{}:{d}", self.tree)
            }
        };
        let mut out = BTreeSet::new();
        let mut above = BTreeSet::new();
        for l in layers {
            above.extend(layer_candidates(l).into_iter().skip(1));
            let mut todo = vec![l.clone()];
            while let Some(d) = todo.pop() {
                for e in cat.entries(&spec(&d))?.unwrap_or_default() {
                    if e.is_blob() {
                        out.insert(e.oid);
                    } else if e.mode == "40000" {
                        let child = format!("{}{}", prefix(&d), String::from_utf8_lossy(&e.name));
                        if !self.ids.contains(&child) {
                            todo.push(child);
                        }
                    }
                }
            }
        }
        for d in above {
            let entries = cat.entries(&spec(&d))?.unwrap_or_default();
            out.extend(entries.into_iter().filter(|e| e.is_blob()).map(|e| e.oid));
        }
        Ok(out)
    }

    /// The cone of `set`. Reads the trees between a layer of `set` and
    /// each nested layer outside `set`, nothing else.
    pub fn cone(&self, set: &BTreeSet<String>) -> Result<Cone> {
        let mut cat = self.git.trees()?;
        cone_for(&self.ids, set, |d| {
            let spec = if d == ROOT {
                self.tree.clone()
            } else {
                format!("{}:{d}", self.tree)
            };
            Ok(cat.subdirs(&spec)?.unwrap_or_default())
        })
    }

    /// Set the sparse-checkout file to `cone` and update the work tree
    /// with `git sparse-checkout reapply`. It fetches the new blobs in one
    /// request. With the sparse index, it reads and writes only the
    /// entries of the cone and one entry per directory outside it. As in
    /// Git's cone mode, it removes a directory outside the cone that holds
    /// only ignored files (build output); it keeps one with an untracked
    /// file and warns. It keeps a file with a local change that leaves
    /// (`leave` refuses that first). On failure the old file comes back.
    ///
    /// Not `git read-tree -m -u HEAD HEAD`: with the sparse index, it
    /// fails when a sparse directory entry comes into the cone ("unknown
    /// file mode"). Not `git checkout`: it runs the post-checkout hook.
    fn apply(&self, cone: &Cone) -> Result<()> {
        let path = self.git.git_path("info/sparse-checkout")?;
        let text = cone.file();
        let old = fs::read_to_string(&path).ok();
        if old.as_deref() == Some(text.as_str()) {
            return Ok(());
        }
        fs::create_dir_all(path.parent().unwrap())?;
        write_atomic(&path, text.as_bytes())?;
        // Its messages go to the terminal: for example a file in the way
        // that Git keeps.
        let args = ["sparse-checkout", "reapply"].map(String::from);
        let code = self.git.run_inherit(&args)?;
        if code != 0 {
            match old {
                Some(old) => write_atomic(&path, old.as_bytes())?,
                None => fs::remove_file(&path)?,
            }
            bail!("git sparse-checkout reapply failed (exit {code})");
        }
        Ok(())
    }

    /// Check out `next` (the closure of `next.entered`) after `old`. The
    /// state goes first: after a crash, the next command or hook applies it.
    /// If Git refuses, the old state comes back.
    fn switch(&self, old: &State, next: &State) -> Result<()> {
        next.write(&self.git)?;
        if let Err(e) = self.cone(&next.closure).and_then(|c| self.apply(&c)) {
            old.write(&self.git)?;
            return Err(e);
        }
        Ok(())
    }

    /// Enter the layer of `path`: add it to the entered layers and check
    /// out the own files of their closures. Nested layers stay empty.
    pub fn enter(&self, path: &str) -> Result<Change> {
        let layer = self
            .layer_of(path)
            .with_context(|| format!("{path:?} is in no layer"))?;
        let old = State::read(&self.git)?.unwrap_or_default();
        let mut next = old.clone();
        if !next.entered.contains(&layer) {
            next.entered.push(layer.clone());
        }
        next.closure = self.closure(&next.entered, &old.closure)?;
        let added = next.closure.difference(&old.closure).cloned().collect();
        self.switch(&old, &next)?;
        Ok(Change {
            layer,
            layers: added,
        })
    }

    /// Leave the layer of `path`, which `enter` named: remove its files and
    /// those of the layers that only it includes. Refused if a file that
    /// leaves the checkout has a local change, or is untracked.
    pub fn leave(&self, path: &str) -> Result<Change> {
        let layer = self
            .layer_of(path)
            .with_context(|| format!("{path:?} is in no layer"))?;
        let old = State::read(&self.git)?.unwrap_or_default();
        if !old.entered.contains(&layer) {
            bail!("layer {layer} is not entered: `layer enter` did not name it");
        }
        let mut next = old.clone();
        next.entered.retain(|n| *n != layer);
        next.closure = self.closure(&next.entered, &old.closure)?;
        let (was, will) = (self.cone(&old.closure)?, self.cone(&next.closure)?);
        let changed: Vec<String> = self
            .git
            .status_paths()?
            .into_iter()
            .filter(|p| was.shows(p) && !will.shows(p))
            .collect();
        if !changed.is_empty() {
            for p in changed.iter().take(20) {
                eprintln!("{p}\tchanged");
            }
            bail!(
                "{} local changes in the files that leave: commit, stash or remove them first",
                changed.len()
            );
        }
        let gone = old.closure.difference(&next.closure).cloned().collect();
        self.switch(&old, &next)?;
        Ok(Change {
            layer,
            layers: gone,
        })
    }

    /// After HEAD moved: recompute the closures (an `include` may have
    /// changed) and apply them. Nothing to do if the HEAD tree did not
    /// change.
    pub fn refresh(&self) -> Result<()> {
        if !self.moved {
            return Ok(());
        }
        let old = State::read(&self.git)?.unwrap_or_default();
        let mut next = old.clone();
        next.closure = self.closure(&next.entered, &old.closure)?;
        self.switch(&old, &next)
    }
}

/// The layers that a commit in a tree clone may change (spec §3.5): the
/// entered layers, and the layers of their closures that no include path
/// marks read-only (spec §3 rule 2). Reads the `LAYER.toml` of the closure
/// at `rev` only, one request per include level.
pub fn writable(git: &Git, rev: &str, entered: &[String]) -> Result<BTreeSet<String>> {
    let mut cfgs: BTreeMap<String, LayerToml> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut level: Vec<String> = entered.to_vec();
    while !level.is_empty() {
        level.retain(|id| seen.insert(id.clone()));
        let file = |id: &str| format!("{}{LAYER_FILE}", prefix(id));
        let found = git.tree_blobs(rev, level.iter().map(|id| file(id)))?;
        git.prefetch(&found.values().cloned().collect::<Vec<_>>())?;
        let mut blobs = git.cat_file()?;
        let mut next = Vec::new();
        for id in &level {
            // Not a layer at `rev`, or a reserved path.
            let Some(oid) = found.get(&file(id)) else {
                continue;
            };
            if layer_file_id(&file(id)).as_deref() != Some(id.as_str()) {
                continue;
            }
            let cfg =
                LayerToml::parse(&blobs.read(oid)?).map_err(|m| anyhow::anyhow!("E8 {id}: {m}"))?;
            next.extend(cfg.include.iter().cloned());
            cfgs.insert(id.clone(), cfg);
        }
        level = next;
    }
    let mut out = writable_from(entered, |l| cfgs.get(l));
    out.extend(entered.iter().filter(|e| cfgs.contains_key(*e)).cloned());
    Ok(out)
}

/// The layer of each path at `rev` (`None`: in no layer). Reads tree
/// objects only: one lookup per directory above a path.
pub fn owners(git: &Git, rev: &str, paths: &[String]) -> Result<Vec<Option<String>>> {
    let mut dirs = BTreeSet::new();
    for p in paths {
        dirs.extend(layer_candidates(p));
    }
    let found = git.tree_blobs(
        rev,
        dirs.iter().map(|d| format!("{}{LAYER_FILE}", prefix(d))),
    )?;
    Ok(paths
        .iter()
        .map(|p| {
            containing_layer(p, |d| {
                found.contains_key(&format!("{}{LAYER_FILE}", prefix(d)))
            })
        })
        .collect())
}

/// Git settings of a tree clone, set by `layer clone` (docs/usage.md §3.5).
fn settings(git: &Git, fsmonitor: bool) -> Result<()> {
    let mut keys = vec![
        (TREE_KEY, "true"),
        // Like `feature.manyFiles`: cache untracked directories, and a
        // smaller index (prefix-compressed paths).
        ("core.untrackedCache", "true"),
        ("index.version", "4"),
        // `git fetch` (also the lazy fetch of `layer enter`) then runs
        // `git maintenance run --auto`: it packs the small packs of each
        // fetch into one with a multi-pack-index, without a rewrite of the
        // big first pack.
        ("maintenance.auto", "true"),
        ("maintenance.strategy", "incremental"),
    ];
    if fsmonitor {
        keys.push(("core.fsmonitor", "true"));
    }
    for (k, v) in keys {
        git.run(&["config", k, v])?;
    }
    Ok(())
}

/// Git's own file system monitor daemon is in this Git build.
pub fn fsmonitor_supported(git: &Git) -> bool {
    git.run(&["version", "--build-options"])
        .is_ok_and(|o| String::from_utf8_lossy(&o).contains("fsmonitor--daemon"))
}

/// Install the hooks of a tree clone. An existing other hook stays; a
/// warning names it.
fn install_hooks(git: &Git) -> Result<()> {
    for (name, script) in HOOKS {
        let hook = git.git_path(&format!("hooks/{name}"))?;
        if fs::read_to_string(&hook).is_ok_and(|h| h == script) {
            continue;
        }
        if hook.exists() {
            eprintln!(
                "layer: {} exists, not replaced; add `{}` to it",
                hook.display(),
                script
                    .lines()
                    .nth(1)
                    .unwrap_or_default()
                    .trim_start_matches("exec ")
            );
            continue;
        }
        fs::create_dir_all(hook.parent().unwrap())?;
        fs::write(&hook, script)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

/// Make a fresh `git clone --filter=blob:none --no-checkout` a tree clone:
/// cone mode with the sparse index, only the files at the top checked
/// out. No directory of a layer: `layer ls` lists them. Returns the number
/// of layers.
///
/// Git 2.56 does not support a directory on disk inside a sparse
/// directory entry (docs/scale.md, "Tree clone"), so the clone makes
/// none.
pub fn init(git: &Git, fsmonitor: bool) -> Result<usize> {
    let top = git.toplevel()?;
    let git = &Git::new(&top);
    let _lock = Lock::take(git)?;
    // Writes `/*` and `!/*/` and sets the per-worktree keys
    // (`extensions.worktreeConfig`, `index.sparse`).
    git.run(&["sparse-checkout", "init", "--cone", "--sparse-index"])?;
    settings(git, fsmonitor)?;
    // A `clone --no-checkout` has no index: this writes it.
    git.run(&["read-tree", "-mu", "HEAD"])?;
    State::default().write(git)?;
    let t = Tree::load(git)?;
    t.apply(&t.cone(&BTreeSet::new())?)?;
    // Last: the hooks must not run during the steps above.
    install_hooks(git)?;
    Ok(t.ids.len())
}

/// `layer hook post-checkout`: refresh the tree clone after HEAD moved.
/// Nothing in another checkout. `checkout`: called by the post-checkout
/// hook, not by post-merge or post-rewrite. Nothing then while a rebase
/// runs: Git keeps the index of the rebase in memory, and a new directory
/// on disk inside one of its sparse directory entries stops it ("oops in
/// prep_exclude"). The post-rewrite hook refreshes at the end, or the
/// post-checkout hook of `git rebase --abort`.
pub fn post_checkout(git: &Git, checkout: bool) -> Result<()> {
    if !is_tree(git) {
        return Ok(());
    }
    if checkout {
        for dir in ["rebase-merge", "rebase-apply"] {
            if git.git_path(dir)?.exists() {
                return Ok(());
            }
        }
    }
    let _lock = Lock::take(git)?;
    Tree::load(git)?.refresh()
}
