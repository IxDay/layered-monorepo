//! Write-back of a live model B view (spec §4.3): map changes made to the
//! view of a layer to changes of repo paths. Pure: no I/O except `Blobs`.
//! The rules are in docs/jj.md §2.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};

use crate::model::{Blobs, ContribToml, Diag, Entry, Kind, Oid, Record, Repo, entered_of, prefix};

/// A change of one path: new content, or deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Put(Oid),
    Delete,
}

/// A change of one repo path. `Bytes` is new content the caller must store
/// (a rewritten `contrib.toml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoChange {
    /// Content of the view path `from`; the caller keeps its file mode.
    Put {
        oid: Oid,
        from: String,
    },
    Bytes(Vec<u8>),
    Delete,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub changes: BTreeMap<String, RepoChange>,
    /// Refused view changes. A caller must not apply a plan with refusals.
    pub refused: Vec<Diag>,
}

/// Map view changes of `layer` to repo changes. `repo` must have its
/// contributions loaded and be the tree the view was built from.
pub fn write_back(
    repo: &Repo,
    layer: &str,
    changes: &BTreeMap<String, Change>,
    blobs: &mut dyn Blobs,
) -> Result<Plan> {
    let mut wb = WriteBack {
        repo,
        layer,
        view: repo.view(layer, &mut Vec::new()),
        writable: repo.writable(layer),
        whiteouts: repo
            .winners(layer, &mut Vec::new())
            .into_iter()
            .filter(|(_, (_, c))| c.kind == Kind::Whiteout)
            .map(|(p, (s, _))| (p.to_string(), s.to_string()))
            .collect(),
        contribs: BTreeMap::new(),
        plan: Plan::default(),
    };
    for (path, change) in changes {
        wb.one(path, change, blobs)?;
    }
    for (id, (c, dirty)) in std::mem::take(&mut wb.contribs) {
        if !dirty {
            continue;
        }
        let file = contrib_file(&id);
        let change = if c.is_empty() {
            RepoChange::Delete
        } else {
            RepoChange::Bytes(toml::to_string(&c)?.into_bytes())
        };
        wb.plan.changes.insert(file, change);
    }
    Ok(wb.plan)
}

/// Where layer `id` keeps its records (spec §4.1).
pub fn contrib_file(id: &str) -> String {
    format!("{}.layer/contrib.toml", prefix(id))
}

/// Where layer `id` keeps its contribution to `target` (spec §4.1).
pub fn tree_path(id: &str, target: &str) -> String {
    format!("{}.layer/tree/{target}", prefix(id))
}

struct WriteBack<'a> {
    repo: &'a Repo,
    layer: &'a str,
    view: BTreeMap<String, Entry>,
    writable: BTreeSet<String>,
    /// Whited-out path -> layer of the winning whiteout.
    whiteouts: BTreeMap<String, String>,
    /// Parsed `contrib.toml` per layer, and whether it changed.
    contribs: BTreeMap<String, (ContribToml, bool)>,
    plan: Plan,
}

impl WriteBack<'_> {
    fn refuse(&mut self, code: &'static str, path: &str, msg: impl Into<String>) {
        self.plan
            .refused
            .push(Diag::new(code, self.layer, path, msg));
    }

    fn put(&mut self, path: String, oid: &Oid, from: &str) {
        let change = RepoChange::Put {
            oid: oid.clone(),
            from: from.to_string(),
        };
        self.plan.changes.insert(path, change);
    }

    /// Whether a layer other than `src` contributes to `path`.
    fn others(&self, path: &str, src: &str) -> bool {
        self.repo
            .closure(self.layer)
            .iter()
            .filter(|l| *l != src)
            .any(|l| {
                self.repo.layers[l]
                    .contribs
                    .iter()
                    .any(|c| c.target == path)
            })
    }

    fn delete(&mut self, path: String) {
        self.plan.changes.insert(path, RepoChange::Delete);
    }

    fn contrib(&mut self, id: &str, blobs: &mut dyn Blobs) -> Result<&mut ContribToml> {
        if !self.contribs.contains_key(id) {
            let c = match self.repo.files.get(&contrib_file(id)) {
                None => ContribToml::default(),
                Some(oid) => {
                    let text = String::from_utf8(blobs.read(oid)?)?;
                    toml::from_str(&text).with_context(|| format!("parse {}", contrib_file(id)))?
                }
            };
            self.contribs.insert(id.to_string(), (c, false));
        }
        let (c, dirty) = self.contribs.get_mut(id).unwrap();
        *dirty = true;
        Ok(c)
    }

    fn one(&mut self, path: &str, change: &Change, blobs: &mut dyn Blobs) -> Result<()> {
        let Some(owner) = self
            .repo
            .owner(path)
            .filter(|o| self.repo.closure(self.layer).contains(*o))
            .map(str::to_string)
        else {
            self.refuse("E1", path, "path is outside the closure");
            return Ok(());
        };
        // Same rule as `Repo::view`: only the owner's `.layer/` is hidden.
        if self.repo.is_meta(path, &owner) {
            self.refuse("E9", path, "the .layer directory is not part of a view");
            return Ok(());
        }
        match (self.view.get(path).cloned(), change) {
            (Some(e), Change::Put(oid)) => self.edit(path, &owner, &e, oid, blobs)?,
            (Some(e), Change::Delete) => self.remove(path, &owner, &e, blobs)?,
            (None, Change::Put(oid)) => self.create(path, &owner, oid, blobs)?,
            (None, Change::Delete) => {}
        }
        Ok(())
    }

    fn check_writable(&mut self, id: &str, path: &str) -> bool {
        if self.writable.contains(id) {
            return true;
        }
        self.refuse("E9", path, format!("{id} is read-only in this view"));
        false
    }

    fn edit(
        &mut self,
        path: &str,
        owner: &str,
        e: &Entry,
        oid: &Oid,
        blobs: &mut dyn Blobs,
    ) -> Result<()> {
        if e.kind == Kind::Own {
            // Explicit copy-on-write: the edit goes to the owner.
            if self.check_writable(owner, path) {
                self.put(path.to_string(), oid, path);
            }
        } else if e.kind == Kind::Override
            && e.oid != *oid
            && self.repo.files.get(path) == Some(oid)
            && !self.others(path, &e.source)
        {
            // Changed back to the lower content: the override is no longer
            // needed. The same content (a mode change) keeps it.
            self.remove(path, owner, e, blobs)?;
        } else if self.check_writable(&e.source, path) {
            // The base of an override does not change: staleness stays visible.
            self.put(tree_path(&e.source, path), oid, path);
        }
        Ok(())
    }

    fn remove(&mut self, path: &str, owner: &str, e: &Entry, blobs: &mut dyn Blobs) -> Result<()> {
        match e.kind {
            // No implicit whiteout: hiding a read-only file is explicit.
            Kind::Own => {
                if self.check_writable(owner, path) {
                    self.delete(path.to_string());
                }
            }
            _ => {
                if !self.check_writable(&e.source, path) {
                    return Ok(());
                }
                self.delete(tree_path(&e.source, path));
                if e.kind == Kind::Override {
                    let c = self.contrib(&e.source, blobs)?;
                    c.overrides.retain(|r| r.path != path);
                }
            }
        }
        Ok(())
    }

    fn create(&mut self, path: &str, owner: &str, oid: &Oid, blobs: &mut dyn Blobs) -> Result<()> {
        if let Some(src) = self.whiteouts.get(path).cloned() {
            return self.recreate(path, owner, &src, oid, blobs);
        }
        let extension = self.repo.extension_kind(owner, path).is_some();
        let entered = entered_of(self.layer);
        let owner_entered = entered
            .as_ref()
            .is_some_and(|e| e.iter().any(|l| l == owner));
        if owner != self.layer && !owner_entered && extension {
            // An entered set (spec §3.5) owns no `.layer/`: the entered
            // layer above the owner contributes, if only one is.
            let home = match &entered {
                None => self.layer.to_string(),
                Some(entered) => {
                    let homes: Vec<&String> = entered
                        .iter()
                        .filter(|l| self.repo.closure(l).contains(owner))
                        .collect();
                    let [home] = homes.as_slice() else {
                        let names: Vec<&str> = homes.iter().map(|l| l.as_str()).collect();
                        self.refuse(
                            "E4",
                            path,
                            format!(
                                "new file at a slot or drop-in of {owner}, and more than one \
                                 entered layer includes {owner} ({}): leave all but one",
                                names.join(", ")
                            ),
                        );
                        return Ok(());
                    };
                    (*home).clone()
                }
            };
            match self.repo.target_owner(&home, path) {
                Ok(_) => self.put(tree_path(&home, path), oid, path),
                Err(d) => self.plan.refused.push(d),
            }
        } else if self.writable.contains(owner) {
            self.put(path.to_string(), oid, path);
        } else {
            self.refuse(
                "E4",
                path,
                format!("new file in {owner} outside a drop-in directory"),
            );
        }
        Ok(())
    }

    /// A new file at a whited-out path: drop the whiteout of `src`, then
    /// add a slot fill or override in `src` unless the lower file shows.
    fn recreate(
        &mut self,
        path: &str,
        owner: &str,
        src: &str,
        oid: &Oid,
        blobs: &mut dyn Blobs,
    ) -> Result<()> {
        if !self.check_writable(src, path) {
            return Ok(());
        }
        self.contrib(src, blobs)?
            .whiteouts
            .retain(|r| r.path != path);
        let lower = self.repo.files[path].clone();
        if *oid == lower && !self.others(path, src) {
            return Ok(());
        }
        self.put(tree_path(src, path), oid, path);
        if self.repo.extension_kind(owner, path) != Some(Kind::Slot) {
            // Spec §4.5: the base is the content the view shows below
            // `src`. Without one (E6, or a whiteout below), the old
            // owner-based record.
            let rec = self
                .repo
                .lower(src, path)
                .ok()
                .and_then(|l| Record::new(path, &l))
                .unwrap_or(Record {
                    path: path.to_string(),
                    from: None,
                    base: lower,
                });
            self.contrib(src, blobs)?.overrides.push(rec);
        }
        Ok(())
    }
}
