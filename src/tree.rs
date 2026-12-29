//! Tree clone (spec §3.5): a partial clone that shows the empty directory
//! of each layer and fetches the files of a layer only when you enter it.
//! The rules (`containing_layer`, `cone_for`, `writable_from`) are in
//! `model`, so a jj working copy can use them too. This module is the Git
//! client.
//!
//! State, per worktree, in the Git directory: `layer-entered` (the entered
//! layers and their closure), `layer-index` (the layer directories of the
//! HEAD tree), and `info/sparse-checkout` (cone mode, derived from
//! `layer-entered`). `layer-tree.lock` guards all three.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::git::Git;
use crate::model::{
    Blobs, Cone, LAYER_FILE, LayerToml, Oid, ROOT, cone_for, containing_layer, layer_candidates,
    layer_file_id, prefix, writable_from,
};

/// Git config key: `true` in a tree clone.
pub const TREE_KEY: &str = "layer.tree";
/// The file in the directory of each layer that is not checked out. Git
/// ignores it (`info/exclude`).
pub const MARKER: &str = "LAYER_NOT_ENTERED";
const MARKER_TEXT: &str = "Layer not checked out: run `layer enter` in this directory.\n";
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

/// Replace a file in one step: write a temporary file, then rename it.
fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut f = fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))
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

/// The layer of `path` if the cd hook must enter it: in a tree clone, in a
/// layer, and not checked out. Else `None`. O(depth of the path): a few
/// Git calls that read tree objects, and the state file. Any error (no
/// repo, unborn HEAD, non-UTF-8 path) is `None`.
pub fn stub_layer(git: &Git, path: &Path) -> Option<String> {
    let out = git
        .run(&["rev-parse", "--show-toplevel", "--git-path", STATE])
        .ok()?;
    let out = String::from_utf8(out).ok()?;
    let mut lines = out.lines();
    let top = PathBuf::from(lines.next()?);
    let state_path = git.dir().join(lines.next()?);
    // A tree clone has a state file in each worktree.
    let state = State::read_at(&state_path).ok()??;
    let rp = repo_path(&top, path).ok()??;
    // Paths are relative to the directory of git.
    let git = Git::new(&top);
    let dirs = layer_candidates(&rp);
    let files: Vec<String> = dirs
        .iter()
        .map(|d| format!("{}{LAYER_FILE}", prefix(d)))
        .collect();
    let found = git.tree_blobs("HEAD", files.clone()).ok()?;
    let layers: BTreeSet<&str> = dirs
        .iter()
        .zip(&files)
        .filter(|(_, f)| found.contains_key(*f))
        .map(|(d, _)| d.as_str())
        .collect();
    let layer = containing_layer(&rp, |d| layers.contains(d))?;
    (!state.closure.contains(&layer)).then_some(layer)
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
    top: PathBuf,
    /// The HEAD tree.
    tree: String,
    /// `LAYER.toml` path to blob ID, for each layer.
    files: BTreeMap<String, Oid>,
    pub ids: BTreeSet<String>,
    /// The layer index was built or changed for this tree.
    pub moved: bool,
}

/// Read the layer index of the worktree: `tree <id>`, then one
/// `<blob> <LAYER.toml path>` line per layer.
fn read_index(path: &Path) -> Option<(String, BTreeMap<String, Oid>)> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let tree = lines.next()?.strip_prefix("tree ")?.to_string();
    let mut files = BTreeMap::new();
    for l in lines {
        let (oid, p) = l.split_once(' ')?;
        files.insert(p.to_string(), oid.to_string());
    }
    Some((tree, files))
}

impl Tree {
    /// The layers at HEAD. Reads the layer index of the worktree; when HEAD
    /// has another tree, updates it from the diff of the two trees (a full
    /// walk only the first time). Call it with the lock held.
    pub fn load(git: &Git) -> Result<Self> {
        let top = git.toplevel()?;
        let git = Git::new(&top);
        let tree = git.tree_at("HEAD", ".").context("HEAD has no tree")?;
        let index = git.git_path(INDEX)?;
        let (files, moved) = match read_index(&index) {
            Some((t, files)) if t == tree => (files, false),
            old => {
                let files = match old {
                    Some((t, mut files)) => {
                        git.layer_files_since(&mut files, &t, &tree)?;
                        files
                    }
                    None => git.layer_files(&tree)?,
                };
                let files: BTreeMap<String, Oid> = files
                    .into_iter()
                    .filter(|(p, _)| layer_file_id(p).is_some())
                    .collect();
                if let Some(p) = files.keys().find(|p| p.contains(['\n', '\r'])) {
                    bail!("E8 {p:?}: newline in a layer directory name: not supported");
                }
                let mut text = format!("tree {tree}\n");
                for (p, oid) in &files {
                    text.push_str(&format!("{oid} {p}\n"));
                }
                write_atomic(&index, text.as_bytes())?;
                (files, true)
            }
        };
        let ids = files.keys().filter_map(|p| layer_file_id(p)).collect();
        Ok(Self {
            git,
            top,
            tree,
            files,
            ids,
            moved,
        })
    }

    /// The layer whose own files hold `path`.
    pub fn layer_of(&self, path: &str) -> Option<String> {
        containing_layer(path, |d| self.ids.contains(d))
    }

    /// The layers in `start` and all layers they include (spec §1,
    /// closure). Reads only the `LAYER.toml` of these layers, and fetches
    /// the missing ones in one request per include level.
    pub fn closure(&self, start: &[String]) -> Result<BTreeSet<String>> {
        let mut seen = BTreeSet::new();
        let mut level: Vec<String> = start
            .iter()
            .filter(|id| self.ids.contains(*id))
            .cloned()
            .collect();
        while !level.is_empty() {
            level.retain(|id| seen.insert(id.clone()));
            let oids: Vec<Oid> = level
                .iter()
                .map(|id| self.files[&format!("{}{LAYER_FILE}", prefix(id))].clone())
                .collect();
            self.git.prefetch(&oids)?;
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
    /// with `git read-tree -m -u HEAD HEAD`: the 2-tree merge of `git
    /// checkout`, which keeps staged and local changes and fetches the new
    /// blobs in one request. It refuses (and changes nothing) when a file
    /// with a local change would leave; the old file then comes back. It
    /// keeps an untracked file that is in the way of a new one, and says
    /// so.
    ///
    /// Not `git sparse-checkout reapply`: in cone mode it also looks into
    /// each directory outside the cone that is on disk, so into each empty
    /// layer directory, and deletes it (1.7 s of 2.2 s at 3000 layers).
    /// Not `git checkout`: it runs the post-checkout hook.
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
        let args = ["read-tree", "-m", "-u", "HEAD", "HEAD"].map(String::from);
        let code = self.git.run_inherit(&args)?;
        if code != 0 {
            match old {
                Some(old) => write_atomic(&path, old.as_bytes())?,
                None => fs::remove_file(&path)?,
            }
            bail!("git read-tree -m -u HEAD HEAD failed (exit {code})");
        }
        Ok(())
    }

    /// The directory and marker of each layer in `ids` that is not in
    /// `shown`, if missing.
    fn stubs<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a String>,
        shown: &BTreeSet<String>,
    ) -> Result<()> {
        for id in ids
            .into_iter()
            .filter(|id| *id != ROOT && !shown.contains(*id))
        {
            let dir = self.top.join(id);
            let marker = dir.join(MARKER);
            if marker.exists() {
                continue;
            }
            fs::create_dir_all(&dir)
                .with_context(|| format!("create the directory of layer {id}"))?;
            fs::write(&marker, MARKER_TEXT)
                .with_context(|| format!("write {}", marker.display()))?;
        }
        Ok(())
    }

    /// Remove the marker of each layer in `ids`.
    fn unstub<'a>(&self, ids: impl IntoIterator<Item = &'a String>) -> Result<()> {
        for id in ids.into_iter().filter(|id| *id != ROOT) {
            match fs::remove_file(self.top.join(id).join(MARKER)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Create the directory and marker of each layer that is not checked
    /// out. Git shows no empty directory and ignores the marker, so `git
    /// status` stays clean and a commit cannot hold them.
    ///
    /// To list untracked files, `git status` reads the `.gitignore` of each
    /// directory it goes into:
    /// each layer directory (it holds the marker) and each directory above
    /// one, from the index if the file is not on disk. Fetch these blobs in
    /// one request here, not one by one there.
    fn skeleton(&self, shown: &BTreeSet<String>) -> Result<()> {
        self.stubs(&self.ids, shown)?;
        let mut above = BTreeSet::new();
        for id in self.ids.iter().filter(|id| *id != ROOT) {
            above.extend(layer_candidates(id));
        }
        let ignores = above.iter().map(|d| format!("{}.gitignore", prefix(d)));
        let found = self.git.tree_blobs(&self.tree, ignores)?;
        self.git.prefetch(&found.into_values().collect::<Vec<_>>())
    }

    /// Check out `next` (the closure of `next.entered`) after `old`. The
    /// state goes first: after a crash, the next command or hook applies it.
    /// If Git refuses, the old state comes back. Then the markers of the
    /// layers that left; after a HEAD move, the whole skeleton.
    fn switch(&self, old: &State, next: &State) -> Result<()> {
        next.write(&self.git)?;
        self.unstub(next.closure.difference(&old.closure))?;
        if let Err(e) = self.cone(&next.closure).and_then(|c| self.apply(&c)) {
            old.write(&self.git)?;
            self.stubs(next.closure.difference(&old.closure), &old.closure)?;
            return Err(e);
        }
        if self.moved {
            self.skeleton(&next.closure)
        } else {
            self.stubs(old.closure.difference(&next.closure), &next.closure)
        }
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
        next.closure = self.closure(&next.entered)?;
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
        next.closure = self.closure(&next.entered)?;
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
    /// changed), apply them, and create the directories of new layers.
    /// Nothing to do if the HEAD tree did not change.
    pub fn refresh(&self) -> Result<()> {
        if !self.moved {
            return Ok(());
        }
        let old = State::read(&self.git)?.unwrap_or_default();
        let mut next = old.clone();
        next.closure = self.closure(&next.entered)?;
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
        // Without this, each Git command looks for files outside the
        // cone: a stat per skipped file (1M on a 1M-file repo).
        ("sparse.expectFilesOutsideOfPatterns", "true"),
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

/// Add the marker name to `info/exclude` (shared by all worktrees).
fn exclude_marker(git: &Git) -> Result<()> {
    let path = git.git_path("info/exclude")?;
    let text = fs::read_to_string(&path).unwrap_or_default();
    let line = format!("/**/{MARKER}");
    if text.lines().any(|l| l == line) {
        return Ok(());
    }
    fs::create_dir_all(path.parent().unwrap())?;
    let mut f = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)?;
    if !text.is_empty() && !text.ends_with('\n') {
        writeln!(f)?;
    }
    writeln!(
        f,
        "# Tree clone: layer directories that are not checked out\n{line}"
    )?;
    Ok(())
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
/// cone mode, only the files at the top checked out, the empty directory of
/// each layer. Returns the number of layers.
///
/// No sparse index: Git 2.56 does not support a directory on disk inside a
/// sparse directory entry, and each empty layer directory is one. With
/// it, `git status` expands the whole index each time, `git checkout` of
/// another commit fails with "oops in prep_exclude" (the marker), and
/// without the marker it stages false changes (docs/scale.md).
pub fn init(git: &Git, fsmonitor: bool) -> Result<usize> {
    let top = git.toplevel()?;
    let git = &Git::new(&top);
    let _lock = Lock::take(git)?;
    // Writes `/*` and `!/*/` and sets the per-worktree keys
    // (`extensions.worktreeConfig`).
    git.run(&["sparse-checkout", "init", "--cone", "--no-sparse-index"])?;
    settings(git, fsmonitor)?;
    exclude_marker(git)?;
    // A `clone --no-checkout` has no index: this writes it.
    git.run(&["read-tree", "-mu", "HEAD"])?;
    State::default().write(git)?;
    let t = Tree::load(git)?;
    t.apply(&t.cone(&BTreeSet::new())?)?;
    t.skeleton(&BTreeSet::new())?;
    // Last: the hooks must not run during the steps above.
    install_hooks(git)?;
    Ok(t.ids.len())
}

/// `layer hook post-checkout`: refresh the tree clone after HEAD moved.
/// Nothing in another checkout.
pub fn post_checkout(git: &Git) -> Result<()> {
    if !is_tree(git) {
        return Ok(());
    }
    let _lock = Lock::take(git)?;
    Tree::load(git)?.refresh()
}
