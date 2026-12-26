//! Remapped view (spec §4.6): the own directory of a layer at the root,
//! each included layer at its own layer ID. A pure, invertible map between
//! view paths (what a remapped workspace shows) and repo view paths (the
//! keys of `Repo::view`).

use anyhow::{Result, bail};

use crate::model::{ROOT, Repo, prefix, under};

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
}

/// Whether a file at view path `view` and the directory of layer `dir`
/// need the same path: equal, or one inside the other.
fn clash(view: &str, dir: &str) -> bool {
    view == dir || under(view, dir) || under(dir, view)
}
