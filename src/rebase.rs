//! Rebase of stale overrides and whiteouts (spec §4.4): the plan that
//! `layer rebase` and `jj layer-rebase` share. Pure: each caller does the
//! 3-way merges and writes the result to its own storage.

use anyhow::{Context, Result, bail};

use crate::model::{ContribToml, Diag, Kind, Oid, Record, Repo, under};
use crate::writeback::{contrib_file, tree_path};

/// What the rebase does for one stale contribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The lower blob is the base: only `from` changes.
    Source,
    /// 3-way merge of the override: `merge(base, lower, ours)`. The result
    /// replaces the file at `Step::tree`.
    Merge {
        base: Oid,
        /// The current lower blob, at repo path `lower_path`.
        lower: Oid,
        lower_path: String,
        /// The override content at `Step::tree`.
        ours: Oid,
    },
    /// A stale whiteout that the user accepts: only the record changes.
    Accept,
}

/// One stale contribution and its new record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub target: String,
    pub kind: Kind,
    /// `<layer>/.layer/tree/<target>`.
    pub tree: String,
    pub action: Action,
    pub old: Record,
    /// The record after the rebase: `base` is the current lower blob, and
    /// `from` its source (an old record stays without `from`).
    pub new: Record,
    /// The layer that gives the current lower content (the owner for an
    /// old record).
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub layer: String,
    pub steps: Vec<Step>,
    /// W1 for each stale contribution that the rebase does not change: a
    /// whiteout without `accept`, or a layer below whites out the path.
    pub skipped: Vec<Diag>,
}

/// Short form of a blob ID for messages.
fn short(oid: &str) -> &str {
    &oid[..oid.len().min(12)]
}

impl Plan {
    /// `<layer>/.layer/contrib.toml`.
    pub fn contrib_file(&self) -> String {
        contrib_file(&self.layer)
    }

    /// Replace the records of the steps in `c`. Each record in `c` must
    /// equal the one the plan was made from (`Step::old`): else `c` is not
    /// the `contrib.toml` of the planned tree, for example an uncommitted
    /// change, and the step would drop that change or do nothing.
    pub fn apply(&self, c: &mut ContribToml) -> Result<()> {
        for s in &self.steps {
            let list = match s.kind {
                Kind::Whiteout => &mut c.whiteouts,
                _ => &mut c.overrides,
            };
            if list.iter().any(|r| r.path == s.target && *r != s.old) {
                bail!(
                    "the {} record of {} is not the one the rebase was planned from",
                    s.kind,
                    s.target
                );
            }
            let Some(i) = list.iter().position(|r| r.path == s.target) else {
                bail!("no {} record of {}", s.kind, s.target);
            };
            // Equal copies count as one record (spec §4.1): keep one, so
            // the rewrite does not leave a copy with the old base.
            list[i] = s.new.clone();
            let mut first = true;
            list.retain(|r| r.path != s.target || std::mem::take(&mut first));
        }
        Ok(())
    }

    /// The new `contrib.toml` from the old one (see `apply`).
    pub fn rewrite_contrib(&self, old: &[u8]) -> Result<Vec<u8>> {
        let mut c: ContribToml = toml::from_str(std::str::from_utf8(old)?)
            .with_context(|| format!("parse {}", self.contrib_file()))?;
        self.apply(&mut c)?;
        Ok(toml::to_string(&c)?.into_bytes())
    }
}

impl Step {
    /// The report line of a step. `conflict`: the merge left a conflict.
    pub fn report(&self, layer: &str, conflict: bool) -> String {
        match &self.action {
            Action::Accept => format!(
                "accepted\t{}\twhiteout now hides {}",
                self.target,
                describe(&self.new, &self.source)
            ),
            _ if conflict => format!("E7\t{layer}\t{}\tconflict", self.target),
            _ => format!("merged\t{}", self.target),
        }
    }
}

/// `<from> <blob>` of a record; `owner` names the source of an old record.
fn describe(rec: &Record, owner: &str) -> String {
    let from = rec.from.as_deref().unwrap_or(owner);
    format!("{from} {}", short(&rec.base))
}

/// Plan the rebase of the stale contributions of `layer` (spec §4.4).
/// `paths`: repo paths of targets, or directories above them; empty means
/// all. A path that matches no override or whiteout of `layer` is an
/// error. `accept`: refresh the record of each matched stale whiteout.
/// `repo` must have its contributions loaded.
pub fn plan(repo: &Repo, layer: &str, paths: &[String], accept: bool) -> Result<Plan> {
    let Some(l) = repo.layers.get(layer) else {
        bail!("unknown layer {layer}");
    };
    let matches = |t: &str| paths.is_empty() || paths.iter().any(|p| t == p || under(t, p));
    for p in paths {
        let hit = l
            .contribs
            .iter()
            .any(|c| c.record.is_some() && (c.target == *p || under(&c.target, p)));
        if !hit {
            // A duplicated path (spec §4.1) has no record to rebase.
            if let Some(d) = repo
                .diags
                .iter()
                .find(|d| d.code == "E8" && d.layer == layer && d.path == *p)
            {
                bail!("{d}");
            }
            bail!("{layer} has no override or whiteout at {p}");
        }
    }
    let mut steps = Vec::new();
    let mut skipped = Vec::new();
    for c in l.contribs.iter().filter(|c| c.stale && matches(&c.target)) {
        let Some(old) = &c.record else { continue };
        // Spec §4.4: a record with `from` follows the view below the
        // layer; an old record follows the file of the owner.
        let owner = repo.owner(&c.target).unwrap_or_default();
        let (from, lower, lower_path) = match &old.from {
            None => (None, repo.files.get(&c.target).cloned(), c.target.clone()),
            Some(_) => {
                let lw = repo
                    .lower(layer, &c.target)
                    .map_err(|d| anyhow::anyhow!("{d}"))?;
                (Some(lw.source), lw.oid, lw.path)
            }
        };
        let source = from.as_deref().unwrap_or(owner).to_string();
        let Some(lower) = lower else {
            skipped.push(Diag::new(
                "W1",
                layer,
                &c.target,
                format!(
                    "stale {}: {source} whites out the path below; review by hand",
                    c.kind
                ),
            ));
            continue;
        };
        let new = Record {
            path: c.target.clone(),
            from,
            base: lower.clone(),
        };
        let action = if c.kind == Kind::Whiteout {
            if !accept {
                skipped.push(Diag::new(
                    "W1",
                    layer,
                    &c.target,
                    format!(
                        "stale whiteout: the lower content changed from {} to {}; review it, \
                         then rebase it with --accept",
                        describe(old, owner),
                        describe(&new, owner),
                    ),
                ));
                continue;
            }
            Action::Accept
        } else if lower == old.base {
            Action::Source
        } else {
            Action::Merge {
                base: old.base.clone(),
                lower,
                lower_path,
                ours: c.oid.clone().context("override without content")?,
            }
        };
        steps.push(Step {
            target: c.target.clone(),
            kind: c.kind,
            tree: tree_path(layer, &c.target),
            action,
            old: old.clone(),
            new,
            source,
        });
    }
    Ok(Plan {
        layer: layer.to_string(),
        steps,
        skipped,
    })
}
