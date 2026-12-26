//! Remapped view (spec §4.6): the own directory of a layer at the root,
//! each included layer at its own layer ID. A pure, invertible map between
//! view paths (what a remapped workspace shows) and repo view paths (the
//! keys of `Repo::view`).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use crate::model::{Blobs, LAYER_FILE, LayerToml, Oid, ROOT, Repo, prefix, under};

/// Path map of one view. `Remap::identity()` keeps every path.
#[derive(Debug, Clone, Default)]
pub struct Remap {
    /// The remapped layer; `None` for the identity map.
    layer: Option<String>,
    /// The other layers of the closure, deepest first.
    included: Vec<String>,
}

impl Remap {
    pub fn identity() -> Self {
        Self::default()
    }

    /// The map for the closure of `layer` in `repo`. The root layer is
    /// already at the root: its map is the identity. A closure that
    /// includes the root layer is refused: its files would share the root
    /// with the files of `layer`.
    pub fn new(repo: &Repo, layer: &str) -> Result<Self> {
        if layer == ROOT {
            return Ok(Self::identity());
        }
        let closure = repo.closure(layer);
        if closure.contains(ROOT) {
            bail!(
                "layer {layer} includes the root layer, so its own files cannot move to the \
                 root: use a workspace without remap"
            );
        }
        let mut included: Vec<String> = closure.iter().filter(|c| *c != layer).cloned().collect();
        included.sort_by_key(|c| std::cmp::Reverse(c.len()));
        Ok(Self {
            layer: Some(layer.to_string()),
            included,
        })
    }

    /// The map of a clone that shows the remapped view of `layer`, from the
    /// clone's own tree (clone paths): the `LAYER.toml` of `layer` is at the
    /// root, and each included layer's is at its layer ID. Same closure walk
    /// as `Repo`: an include with no `LAYER.toml` is skipped.
    pub fn from_clone(
        layer: &str,
        files: &BTreeMap<String, Oid>,
        blobs: &mut dyn Blobs,
    ) -> Result<Self> {
        if layer == ROOT {
            return Ok(Self::identity());
        }
        let mut found = BTreeSet::new();
        let mut stack = vec![layer.to_string()];
        while let Some(id) = stack.pop() {
            if found.contains(&id) {
                continue;
            }
            if id == ROOT {
                bail!("layer {layer} includes the root layer, so a remapped clone cannot show it");
            }
            let file = if id == layer {
                LAYER_FILE.to_string()
            } else {
                format!("{}{LAYER_FILE}", prefix(&id))
            };
            let Some(oid) = files.get(&file) else {
                if id == layer {
                    bail!("no {LAYER_FILE} at the root: not a remapped clone of {layer}");
                }
                continue;
            };
            // A bad file is E8 later, when `Repo` loads the mapped tree.
            let cfg = LayerToml::parse(&blobs.read(oid)?).unwrap_or_default();
            stack.extend(cfg.include);
            found.insert(id);
        }
        let mut included: Vec<String> = found.into_iter().filter(|c| c != layer).collect();
        included.sort_by_key(|c| std::cmp::Reverse(c.len()));
        Ok(Self {
            layer: Some(layer.to_string()),
            included,
        })
    }

    pub fn is_identity(&self) -> bool {
        self.layer.is_none()
    }

    /// View path of a repo view path. The path can be a directory: the
    /// directory of an included layer keeps its path, and the directory of
    /// the remapped layer maps to the root (`""`).
    pub fn to_view(&self, path: &str) -> Result<String> {
        let Some(layer) = &self.layer else {
            return Ok(path.to_string());
        };
        // The deepest layer of the closure that is or contains the path
        // decides.
        let deepest = self
            .included
            .iter()
            .chain(std::iter::once(layer))
            .filter(|c| path == c.as_str() || under(path, c))
            .max_by_key(|c| c.len());
        match deepest {
            None => bail!("{path} is outside the closure of layer {layer}"),
            Some(c) if c != layer => Ok(path.to_string()),
            Some(_) if path == layer => Ok(String::new()),
            Some(_) => {
                let view = &path[prefix(layer).len()..];
                if let Some(i) = self.included.iter().find(|i| clash(view, i)) {
                    bail!(
                        "{path} of layer {layer} would show at {view}, where the remap puts \
                         layer {i}: rename it, or use a workspace without remap"
                    );
                }
                Ok(view.to_string())
            }
        }
    }

    /// Repo view path of a view path (a file or a directory). The result
    /// maps back to `path`.
    pub fn to_repo(&self, path: &str) -> Result<String> {
        let Some(layer) = &self.layer else {
            return Ok(path.to_string());
        };
        let repo = if path.is_empty() {
            layer.clone()
        } else if self.included.iter().any(|i| path == i || under(path, i)) {
            path.to_string()
        } else {
            format!("{}{path}", prefix(layer))
        };
        match self.to_view(&repo) {
            Ok(back) if back == path => Ok(repo),
            Ok(back) => {
                bail!("{path} has no repo path: the remap shows {repo} at {back}, not at {path}")
            }
            Err(e) => bail!("{path} has no repo path: {e}"),
        }
    }

    /// `to_repo` for a path that can be a directory: the repo directory
    /// that holds the paths of other layers whose views are under `dir`.
    /// An included layer, or a directory above one, keeps its path. A
    /// directory of the remapped layer that holds an included layer is
    /// refused: that layer shows at its own ID, not under `dir`.
    pub fn dir_to_repo(&self, dir: &str) -> Result<String> {
        if self.included.iter().any(|i| i == dir || under(i, dir)) {
            return Ok(dir.to_string());
        }
        let repo = self.to_repo(dir)?;
        if let Some(i) = self.included.iter().find(|i| under(i, &repo)) {
            bail!(
                "{dir} is the directory {repo} of layer {}, but layer {i} in it shows at \
                 {i}, not under {dir}: name a path of {i} instead",
                self.layer.as_deref().unwrap_or_default()
            );
        }
        Ok(repo)
    }
}

/// Whether a file at view path `view` and the directory of layer `dir`
/// need the same path: equal, or one inside the other.
fn clash(view: &str, dir: &str) -> bool {
    view == dir || under(view, dir) || under(dir, view)
}
