//! Tree clone (spec §3.5): a partial clone that shows the empty directory
//! of each layer and fetches the files of a layer only when you enter it.
//! The rules (`containing_layer`, `sparse_patterns_for`) are in `model`, so
//! a jj working copy can use them too. This module is the Git client.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git::Git;
use crate::model::{
    Blobs, LAYER_FILE, LayerToml, Oid, ROOT, containing_layer, layer_candidates, layer_file_id,
    prefix, sparse_patterns_for, sparse_rule,
};

/// Git config key: `true` in a tree clone.
pub const TREE_KEY: &str = "layer.tree";
/// Git config key, one value per layer that `layer enter` named.
pub const ENTERED_KEY: &str = "layer.entered";
/// The pattern for "no file": Git reads an empty pattern list as "top
/// directory files only".
const NOTHING: &str = "!/*";

pub fn is_tree(git: &Git) -> bool {
    git.run(&["config", "--bool", "--get", TREE_KEY])
        .is_ok_and(|o| o.trim_ascii() == b"true")
}

/// The layers that `layer enter` named, in order.
pub fn entered(git: &Git) -> Result<Vec<String>> {
    // Exit 1: the key is not set.
    let (_, out) = git.run_code(&["config", "--get-all", ENTERED_KEY])?;
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

fn set_entered(git: &Git, layers: &[String]) -> Result<()> {
    git.run_code(&["config", "--unset-all", ENTERED_KEY])?;
    for l in layers {
        git.run(&["config", "--add", ENTERED_KEY, l])?;
    }
    Ok(())
}

/// The lines of the sparse-checkout file.
fn sparse_lines(git: &Git) -> Result<Vec<String>> {
    match fs::read_to_string(git.git_path("info/sparse-checkout")?) {
        Ok(text) => Ok(text.lines().map(str::to_string).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Set the sparse patterns. Git fetches the missing blobs of the new
/// files in one request and writes them.
fn apply(git: &Git, patterns: &[String]) -> Result<()> {
    let mut text = if patterns.is_empty() {
        NOTHING.to_string()
    } else {
        patterns.join("\n")
    };
    text.push('\n');
    git.run_stdin(
        &["sparse-checkout", "set", "--no-cone", "--stdin"],
        text.as_bytes(),
    )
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
/// layer, and not yet in the sparse patterns. Else `None`, fast: a few Git
/// calls that read no blob.
pub fn stub_layer(git: &Git, path: &Path) -> Result<Option<String>> {
    let Ok(top) = git.toplevel() else {
        return Ok(None);
    };
    if !is_tree(git) {
        return Ok(None);
    }
    let Some(rp) = repo_path(&top, path)? else {
        return Ok(None);
    };
    // Pathspecs and `--git-path` are relative to the directory of git.
    let git = &Git::new(&top);
    let dirs = layer_candidates(&rp);
    let files: Vec<String> = dirs
        .iter()
        .map(|d| format!("{}{LAYER_FILE}", prefix(d)))
        .collect();
    let found = git.existing_files("HEAD", &files)?;
    let layers: BTreeSet<&str> = dirs
        .iter()
        .zip(&files)
        .filter(|(_, f)| found.contains_key(*f))
        .map(|(d, _)| d.as_str())
        .collect();
    let Some(layer) = containing_layer(&rp, |d| layers.contains(d)) else {
        return Ok(None);
    };
    if sparse_lines(git)?.contains(&sparse_rule(&layer)) {
        return Ok(None);
    }
    Ok(Some(layer))
}

/// What `enter` or `leave` did.
pub struct Change {
    /// The layer of the path.
    pub layer: String,
    /// The layers whose files came in or went out.
    pub layers: Vec<String>,
}

/// The layers of a tree clone at one revision, from tree objects only.
pub struct Tree {
    /// Git at the top of the work tree: pathspecs are relative to it.
    git: Git,
    top: PathBuf,
    /// `LAYER.toml` path to blob ID, for each layer.
    files: BTreeMap<String, Oid>,
    pub ids: BTreeSet<String>,
}

impl Tree {
    /// The layers at `rev`. Reads paths from tree objects, no blob.
    pub fn load(git: &Git, rev: &str) -> Result<Self> {
        let top = git.toplevel()?;
        let git = Git::new(&top);
        let files: BTreeMap<String, Oid> = git
            .layer_files(rev)?
            .into_iter()
            .filter(|(p, _)| layer_file_id(p).is_some())
            .collect();
        let ids = files.keys().filter_map(|p| layer_file_id(p)).collect();
        Ok(Self {
            git,
            top,
            files,
            ids,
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

    /// Create the directory of each layer. Git shows no empty directory,
    /// so `git status` stays clean and a commit cannot hold one.
    ///
    /// To list untracked files, `git status` reads the `.gitignore` of each
    /// directory above a layer directory, from the index if it is not on
    /// disk. Fetch these blobs in one request here, not one by one there.
    pub fn skeleton(&self) -> Result<usize> {
        let mut above = BTreeSet::new();
        for id in self.ids.iter().filter(|id| *id != ROOT) {
            fs::create_dir_all(self.top.join(id))
                .with_context(|| format!("create the directory of layer {id}"))?;
            above.extend(layer_candidates(id).into_iter().skip(1));
        }
        let ignores: Vec<String> = above
            .iter()
            .map(|d| format!("{}.gitignore", prefix(d)))
            .collect();
        let found = self.git.existing_files("HEAD", &ignores)?;
        self.git
            .prefetch(&found.into_values().collect::<Vec<_>>())?;
        Ok(self.ids.len())
    }

    /// The entered layers that still exist, and the layer of `path`.
    fn names(&self, path: &str) -> Result<(Vec<String>, String)> {
        let layer = self
            .layer_of(path)
            .with_context(|| format!("{path:?} is in no layer"))?;
        let mut names = entered(&self.git)?;
        names.retain(|n| self.ids.contains(n));
        Ok((names, layer))
    }

    /// Enter the layer of `path`: add it to the entered layers, set the
    /// sparse patterns to the closures of all entered layers, and check out
    /// their own files. Nested layers stay empty.
    pub fn enter(&self, path: &str) -> Result<Change> {
        let (mut names, layer) = self.names(path)?;
        if !names.contains(&layer) {
            names.push(layer.clone());
        }
        let set = self.closure(&names)?;
        let patterns = sparse_patterns_for(&self.ids, &set);
        let before = sparse_lines(&self.git)?;
        let added = set
            .iter()
            .filter(|l| !before.contains(&sparse_rule(l)))
            .cloned()
            .collect();
        if before != patterns {
            apply(&self.git, &patterns)?;
        }
        set_entered(&self.git, &names)?;
        self.skeleton()?;
        Ok(Change {
            layer,
            layers: added,
        })
    }

    /// Leave the layer of `path`, which `enter` named: remove its files and
    /// those of the layers that only it includes. Refused if one of them
    /// has a local change.
    pub fn leave(&self, path: &str) -> Result<Change> {
        let (mut names, layer) = self.names(path)?;
        if !names.contains(&layer) {
            bail!("layer {layer} is not entered: `layer enter` did not name it");
        }
        let old = self.closure(&names)?;
        names.retain(|n| *n != layer);
        let new = self.closure(&names)?;
        let gone: Vec<String> = old.difference(&new).cloned().collect();
        let changed: Vec<String> = self
            .git
            .status_paths()?
            .into_iter()
            .filter(|p| self.layer_of(p).is_some_and(|l| gone.contains(&l)))
            .collect();
        if !changed.is_empty() {
            for p in changed.iter().take(20) {
                eprintln!("{p}\tchanged");
            }
            bail!(
                "{} local changes in the layers that leave: commit, stash or remove them first",
                changed.len()
            );
        }
        apply(&self.git, &sparse_patterns_for(&self.ids, &new))?;
        set_entered(&self.git, &names)?;
        self.skeleton()?;
        Ok(Change {
            layer,
            layers: gone,
        })
    }
}

/// Make a fresh `git clone --filter=blob:none --no-checkout` a tree clone:
/// no file checked out, the empty directory of each layer.
pub fn init(git: &Git) -> Result<usize> {
    // A `clone --no-checkout` has no index: check out after the patterns.
    let unborn = !git.git_path("index")?.exists();
    apply(git, &[])?;
    if unborn {
        git.run(&["checkout", "-q"])?;
    }
    git.run(&["config", TREE_KEY, "true"])?;
    Tree::load(git, "HEAD")?.skeleton()
}
