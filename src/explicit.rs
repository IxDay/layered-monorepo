//! Explicit override and whiteout (spec §4.5): the plan that `layer
//! override`, `layer whiteout`, `jj layer-override` and `jj layer-whiteout`
//! share. Pure: each caller applies the plan to its own storage.

use anyhow::{Context, Result, bail};

use crate::model::{ContribToml, Kind, Lower, Oid, Record, Repo};
use crate::writeback::{contrib_file, tree_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Override,
    Whiteout,
}

/// The changes in the contributing layer for one explicit contribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub layer: String,
    /// `Override`, `Slot` (an override of a slot is a slot fill) or `Whiteout`.
    pub kind: Kind,
    pub target: String,
    /// `<layer>/.layer/tree/<target>`.
    pub tree: String,
    /// `Some`: write this blob (the lower content) at `tree`. `None`:
    /// delete `tree` if it exists.
    pub content: Option<Oid>,
    /// The content that the view shows below `layer`: the source of
    /// `content` and the `from` and `base` of the new record.
    pub lower: Lower,
}

impl Plan {
    /// `<layer>/.layer/contrib.toml`.
    pub fn contrib_file(&self) -> String {
        contrib_file(&self.layer)
    }

    /// Replace the records of the target in the layer's `contrib.toml`.
    pub fn apply(&self, c: &mut ContribToml) {
        c.overrides.retain(|r| r.path != self.target);
        c.whiteouts.retain(|r| r.path != self.target);
        let Some(rec) = Record::new(&self.target, &self.lower) else {
            return;
        };
        match self.kind {
            Kind::Override => c.overrides.push(rec),
            Kind::Whiteout => c.whiteouts.push(rec),
            _ => {}
        }
    }

    /// The new `contrib.toml` from the old one (`None`: no file). `None`
    /// when no record is left: delete the file.
    pub fn rewrite_contrib(&self, old: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        let mut c: ContribToml = match old {
            Some(bytes) => toml::from_str(std::str::from_utf8(bytes)?)
                .with_context(|| format!("parse {}", self.contrib_file()))?,
            None => ContribToml::default(),
        };
        self.apply(&mut c);
        if c.is_empty() {
            return Ok(None);
        }
        Ok(Some(toml::to_string(&c)?.into_bytes()))
    }
}

/// Plan an explicit override or whiteout of `path` by `layer` (spec §4.5).
/// `repo` must have its contributions loaded. A refusal starts with its
/// spec code when one applies (E1, E2, E4, E5, E6).
pub fn plan(repo: &Repo, layer: &str, path: &str, op: Op) -> Result<Plan> {
    let owner = repo
        .target_owner(layer, path)
        .map_err(|d| anyhow::anyhow!("{d}"))?;
    if !repo.files.contains_key(path) {
        let (code, msg) = match op {
            Op::Override => ("E4", "add a new file only in a drop-in directory"),
            Op::Whiteout => ("E5", "whiteout of a path that does not exist"),
        };
        bail!("{code}\t{layer}\t{path}\t{owner} has no file here: {msg}");
    }
    let lower = repo
        .lower(layer, path)
        .map_err(|d| anyhow::anyhow!("{d}"))?;
    let Some(oid) = lower.oid.clone() else {
        bail!(
            "{layer}\t{path}\t{} whites out this path: the view has no file here",
            lower.source
        );
    };
    let tree = tree_path(layer, path);
    let current = repo.layers[layer]
        .contribs
        .iter()
        .find(|c| c.target == path)
        .map(|c| c.kind);
    let kind = match (op, current) {
        (Op::Whiteout, Some(Kind::Whiteout)) => bail!("{layer} already whites out {path}"),
        (Op::Override, Some(k)) if k != Kind::Whiteout => {
            bail!("{layer} already contributes {path}: edit {tree}")
        }
        (Op::Whiteout, _) => Kind::Whiteout,
        (Op::Override, _) if repo.layers[&owner].cfg.slots.iter().any(|s| s == path) => Kind::Slot,
        (Op::Override, _) => Kind::Override,
    };
    Ok(Plan {
        layer: layer.to_string(),
        kind,
        target: path.to_string(),
        tree,
        content: (kind != Kind::Whiteout).then_some(oid),
        lower,
    })
}
