//! The layer model of spec/layers.md: load layers from a tree, check them,
//! resolve views. No I/O except through `Blobs`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub type Oid = String;

pub trait Blobs {
    fn read(&mut self, oid: &str) -> Result<Vec<u8>>;
}

pub const LAYER_FILE: &str = "LAYER.toml";
pub const ROOT: &str = ".";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerToml {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub readonly: Vec<String>,
    #[serde(default)]
    pub owners: Vec<String>,
    #[serde(default)]
    pub slots: Vec<String>,
    #[serde(default)]
    pub dropins: Vec<String>,
    #[serde(default)]
    pub sealed: Vec<String>,
    /// Reader names of a secret layer (spec §2). Empty: public.
    #[serde(default)]
    pub readers: Vec<String>,
}

impl LayerToml {
    /// Parse a `LAYER.toml`. The error is the message of an E8 diagnostic.
    /// A byte that is not UTF-8 is an error anywhere in the file (spec §2 rule 9).
    pub fn parse(content: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(content)
            .map_err(|e| format!("not UTF-8 at byte {}", e.valid_up_to()))?;
        toml::from_str(text).map_err(|e: toml::de::Error| e.message().to_string())
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContribToml {
    #[serde(default, rename = "override", skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<Record>,
    #[serde(default, rename = "whiteout", skip_serializing_if = "Vec::is_empty")]
    pub whiteouts: Vec<Record>,
}

impl ContribToml {
    pub fn is_empty(&self) -> bool {
        self.overrides.is_empty() && self.whiteouts.is_empty()
    }

    /// Spec §4.1: equal records count as one. Keeps the first of each.
    pub fn dedup(&mut self) {
        for list in [&mut self.overrides, &mut self.whiteouts] {
            let mut seen = BTreeSet::new();
            list.retain(|r| seen.insert(r.clone()));
        }
    }

    /// Spec §4.1: the paths with more than one record (E8), with the
    /// kinds of their records. Call `dedup` first.
    pub fn duplicates(&self) -> BTreeMap<&str, Vec<&'static str>> {
        let mut kinds: BTreeMap<&str, Vec<&'static str>> = BTreeMap::new();
        for r in &self.overrides {
            kinds.entry(&r.path).or_default().push("override");
        }
        for r in &self.whiteouts {
            kinds.entry(&r.path).or_default().push("whiteout");
        }
        kinds.retain(|_, k| k.len() > 1);
        kinds
    }
}

/// An `[[override]]` or `[[whiteout]]` record (spec §4.1, §4.5).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub path: String,
    /// The layer whose content the view showed below the contributing
    /// layer. `None`: an old record; `base` is then the file of the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub base: Oid,
}

impl Record {
    /// A record whose base is the lower content `lower` (spec §4.5).
    pub fn new(path: &str, lower: &Lower) -> Option<Self> {
        Some(Record {
            path: path.to_string(),
            from: Some(lower.source.clone()),
            base: lower.oid.clone()?,
        })
    }
}

/// What the view of a layer shows at a path without the contribution of
/// that layer (spec §4.5): the lower content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lower {
    /// The owner, or the layer whose contribution wins below.
    pub source: String,
    /// `None`: `source` whites out the path, or the owner has no file.
    pub oid: Option<Oid>,
    /// Repo path of the content: the target, or `<source>/.layer/tree/<target>`.
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Own,
    Override,
    Whiteout,
    Slot,
    Dropin,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Own => "own",
            Kind::Override => "override",
            Kind::Whiteout => "whiteout",
            Kind::Slot => "slot",
            Kind::Dropin => "dropin",
        })
    }
}

/// A valid contribution of a layer to a path another layer owns (spec §4.2).
#[derive(Debug, Clone)]
pub struct Contrib {
    pub target: String,
    pub kind: Kind,
    /// Content blob; `None` for a whiteout.
    pub oid: Option<Oid>,
    /// The record of an override or whiteout.
    pub record: Option<Record>,
    pub stale: bool,
}

#[derive(Debug)]
pub struct Layer {
    pub id: String,
    pub cfg: LayerToml,
    pub contribs: Vec<Contrib>,
    /// Its `LAYER.toml` does not parse (E8): `cfg` is the default, and no
    /// name may read the layer or a layer below it (spec §2 rule 9).
    pub bad: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diag {
    pub code: &'static str,
    pub layer: String,
    pub path: String,
    pub msg: String,
}

impl Diag {
    pub fn new(code: &'static str, layer: &str, path: &str, msg: impl Into<String>) -> Self {
        Self {
            code,
            layer: layer.into(),
            path: path.into(),
            msg: msg.into(),
        }
    }

    pub fn is_error(&self) -> bool {
        self.code.starts_with('E')
    }
}

impl fmt::Display for Diag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}\t{}\t{}\t{}",
            self.code, self.layer, self.path, self.msg
        )
    }
}

/// One file of a resolved view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub source: String,
    pub kind: Kind,
    pub oid: Oid,
    pub stale: bool,
}

pub struct Repo {
    pub files: BTreeMap<String, Oid>,
    pub layers: BTreeMap<String, Layer>,
    pub diags: Vec<Diag>,
    closures: BTreeMap<String, BTreeSet<String>>,
    /// The layers whose `LAYER.toml` and contributions `load_with` did not
    /// read.
    unread: BTreeSet<String>,
}

static EMPTY: BTreeSet<String> = BTreeSet::new();

/// The names of an owner or reader list from the Git host or the gate
/// (`LAYER_OWNERS`, `LAYER_READERS`): separated by commas or ASCII
/// whitespace, so a list from a file (with newlines) gives its names.
pub fn name_set(list: &str) -> BTreeSet<String> {
    list.split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Directory prefix of a layer, with a trailing slash ("" for the root).
pub fn prefix(id: &str) -> String {
    if id == ROOT {
        String::new()
    } else {
        format!("{id}/")
    }
}

pub fn under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

pub fn is_reserved(path: &str) -> bool {
    path == ".layer" || path.starts_with(".layer/") || path.contains("/.layer/")
}

/// The layer ID if `path` is a layer's `LAYER.toml` (not one under `.layer/`).
pub fn layer_file_id(path: &str) -> Option<String> {
    if is_reserved(path) {
        None
    } else if path == LAYER_FILE {
        Some(ROOT.to_string())
    } else {
        path.strip_suffix(LAYER_FILE)
            .and_then(|d| d.strip_suffix('/'))
            .map(str::to_string)
    }
}

/// The other paths whose blobs `Repo::check` reads, given `meta`: the
/// `LAYER.toml` and `.layer/` files of a tree. These are the targets of the
/// `.layer/tree/` files and the paths of the `contrib.toml` records. Load
/// `meta` plus the blobs at these paths, and `check` gives the same result
/// as with the full file list. Extra paths do no harm.
pub fn check_paths(
    meta: &BTreeMap<String, Oid>,
    blobs: &mut dyn Blobs,
) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for (path, oid) in meta {
        for (i, _) in path.match_indices(".layer/") {
            if i > 0 && !path[..i].ends_with('/') {
                continue;
            }
            let rest = &path[i + ".layer/".len()..];
            if let Some(target) = rest.strip_prefix("tree/") {
                out.insert(target.to_string());
            } else if rest == "contrib.toml"
                && let Ok(c) =
                    toml::from_str::<ContribToml>(&String::from_utf8_lossy(&blobs.read(oid)?))
            {
                out.extend(c.overrides.into_iter().map(|r| r.path));
                out.extend(c.whiteouts.into_iter().map(|r| r.path));
            }
        }
    }
    Ok(out)
}

impl Repo {
    pub fn load(files: BTreeMap<String, Oid>, blobs: &mut dyn Blobs) -> Result<Self> {
        Self::load_with(files, blobs, |_| true)
    }

    /// `load`, but read the `LAYER.toml` of a layer only if `reads` gives
    /// true for its ID. Another layer has the default config, and
    /// `load_contribs` reads no contribution of it; it still owns its
    /// files. The view, `winners`, `writable` and the write-back of a layer
    /// read only the configs and contributions of its closure: a caller can
    /// skip the others, for example the nested layers outside the closure
    /// (docs/jj.md §8.6). Diagnostics of a skipped layer are not complete.
    pub fn load_with(
        files: BTreeMap<String, Oid>,
        blobs: &mut dyn Blobs,
        reads: impl Fn(&str) -> bool,
    ) -> Result<Self> {
        let mut repo = Repo {
            files,
            layers: BTreeMap::new(),
            diags: Vec::new(),
            closures: BTreeMap::new(),
            unread: BTreeSet::new(),
        };

        let ids: Vec<String> = repo.files.keys().filter_map(|p| layer_file_id(p)).collect();
        for id in ids {
            let file = format!("{}{LAYER_FILE}", prefix(&id));
            let mut bad = false;
            let cfg = if !reads(&id) {
                repo.unread.insert(id.clone());
                LayerToml::default()
            } else {
                LayerToml::parse(&blobs.read(&repo.files[&file])?).unwrap_or_else(|msg| {
                    repo.diags.push(Diag::new("E8", &id, &file, msg));
                    bad = true;
                    LayerToml::default()
                })
            };
            repo.layers.insert(
                id.clone(),
                Layer {
                    id,
                    cfg,
                    contribs: Vec::new(),
                    bad,
                },
            );
        }

        repo.closures = repo
            .layers
            .keys()
            .map(|id| (id.clone(), repo.compute_closure(id)))
            .collect();
        repo.validate_configs();
        repo.diags.sort();
        repo.diags.dedup();
        Ok(repo)
    }

    /// Load the contributions of all layers (spec §4). Only `check`, `view`,
    /// `override` and `rebase` need them.
    pub fn load_contribs(&mut self, blobs: &mut dyn Blobs) -> Result<()> {
        let ids: Vec<String> = self
            .layers
            .keys()
            .filter(|id| !self.unread.contains(*id))
            .cloned()
            .collect();
        for id in ids {
            let contribs = self.layer_contribs(&id, blobs)?;
            self.layers.get_mut(&id).unwrap().contribs = contribs;
        }
        // Staleness needs the contributions of the lower layers (spec §4.4).
        let mut stale = Vec::new();
        let mut diags = Vec::new();
        for layer in self.layers.values() {
            for (i, c) in layer.contribs.iter().enumerate() {
                let Some(rec) = &c.record else { continue };
                match self.is_stale(&layer.id, rec) {
                    Ok(false) => {}
                    Ok(true) => {
                        stale.push((layer.id.clone(), i));
                        diags.push(Diag::new(
                            "W1",
                            &layer.id,
                            &c.target,
                            format!("stale {}", c.kind),
                        ));
                    }
                    Err(d) => diags.push(d),
                }
            }
        }
        self.diags.extend(diags);
        for (id, i) in stale {
            self.layers.get_mut(&id).unwrap().contribs[i].stale = true;
        }
        self.diags.sort();
        self.diags.dedup();
        Ok(())
    }

    /// The layer that owns `path`: the deepest layer directory above it.
    pub fn owner(&self, path: &str) -> Option<&str> {
        let mut dir = path;
        while let Some((parent, _)) = dir.rsplit_once('/') {
            if let Some((id, _)) = self.layers.get_key_value(parent) {
                return Some(id);
            }
            dir = parent;
        }
        self.layers.get_key_value(ROOT).map(|(id, _)| id.as_str())
    }

    /// Own files are the owner's files minus its `.layer/` directory.
    pub fn is_meta(&self, path: &str, owner: &str) -> bool {
        path.starts_with(&format!("{}.layer/", prefix(owner)))
    }

    pub fn closure(&self, id: &str) -> &BTreeSet<String> {
        self.closures.get(id).unwrap_or(&EMPTY)
    }

    fn compute_closure(&self, id: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![id.to_string()];
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if let Some(layer) = self.layers.get(&cur) {
                stack.extend(
                    layer
                        .cfg
                        .include
                        .iter()
                        .filter(|i| self.layers.contains_key(*i))
                        .cloned(),
                );
            }
        }
        seen
    }

    /// X is above Y if Y is in the closure of X (spec §3.4).
    pub fn above(&self, x: &str, y: &str) -> bool {
        x != y && self.closure(x).contains(y)
    }

    /// Spec §3.2: a layer is read-only if any include path marks it so.
    /// For an entered set (`entered_id`): spec §3.5, each entered layer
    /// and the layers of their closures that no include path marks
    /// read-only.
    pub fn writable(&self, id: &str) -> BTreeSet<String> {
        let cfg = |l: &str| self.layers.get(l).map(|x| &x.cfg);
        match entered_of(id) {
            None => writable_from(&[id.to_string()], cfg),
            Some(entered) => {
                let mut out = writable_from(&entered, cfg);
                out.extend(entered.into_iter().filter(|e| self.layers.contains_key(e)));
                out
            }
        }
    }

    /// Add the layer of an entered set (`entered_id`): it includes each
    /// entered layer that the tree has, and owns no file. So `view`,
    /// `winners`, `writable` and `closure` work for the set as for one
    /// layer (spec §3.5). Its closure does not hold its own ID. Nothing
    /// for a layer ID.
    pub fn add_entered(&mut self, id: &str) {
        let Some(entered) = entered_of(id) else {
            return;
        };
        let include: Vec<String> = entered
            .into_iter()
            .filter(|e| self.layers.contains_key(e))
            .collect();
        let closure = include
            .iter()
            .flat_map(|i| self.closure(i).iter().cloned())
            .collect();
        let cfg = LayerToml {
            include,
            ..LayerToml::default()
        };
        self.layers.insert(
            id.to_string(),
            Layer {
                id: id.to_string(),
                cfg,
                contribs: Vec::new(),
                bad: false,
            },
        );
        self.closures.insert(id.to_string(), closure);
    }

    fn validate_configs(&mut self) {
        let mut diags = Vec::new();
        for layer in self.layers.values() {
            let file = format!("{}{LAYER_FILE}", prefix(&layer.id));
            if layer.id.contains(['\n', '\r']) {
                diags.push(Diag::new(
                    "E8",
                    &layer.id,
                    &file,
                    "newline in a layer directory name: not supported",
                ));
            }
            for inc in &layer.cfg.include {
                if !self.layers.contains_key(inc) {
                    diags.push(Diag::new(
                        "E8",
                        &layer.id,
                        &file,
                        format!("unknown layer {inc}"),
                    ));
                }
            }
            for ro in &layer.cfg.readonly {
                if !layer.cfg.include.contains(ro) {
                    diags.push(Diag::new(
                        "E8",
                        &layer.id,
                        &file,
                        format!("readonly {ro} is not included"),
                    ));
                }
            }
            let marks = [
                ("slots", &layer.cfg.slots),
                ("dropins", &layer.cfg.dropins),
                ("sealed", &layer.cfg.sealed),
            ];
            for (field, paths) in marks {
                for p in paths {
                    if self.owner(p) != Some(&layer.id) {
                        diags.push(Diag::new(
                            "E8",
                            &layer.id,
                            &file,
                            format!("{field} entry {p} is not an own path"),
                        ));
                    }
                }
            }
            if layer
                .cfg
                .include
                .iter()
                .any(|i| self.closure(i).contains(&layer.id))
            {
                diags.push(Diag::new("E8", &layer.id, &file, "include cycle"));
            }
            if !self.is_secret(&layer.id) {
                for inc in layer
                    .cfg
                    .include
                    .iter()
                    .filter(|i| self.layers.contains_key(*i) && self.is_secret(i))
                {
                    diags.push(Diag::new(
                        "E11",
                        &layer.id,
                        &file,
                        format!("public layer includes secret layer {inc}"),
                    ));
                }
            }
        }
        self.diags.extend(diags);
    }

    pub fn is_sealed(&self, owner: &str, path: &str) -> bool {
        path == format!("{}{LAYER_FILE}", prefix(owner))
            || self.is_meta(path, owner)
            || self.sealed_entry(owner, path)
    }

    /// Owners of a layer plus the owners of every layer whose directory
    /// contains it (like Google OWNERS files).
    pub fn resolved_owners(&self, id: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut cur = Some(id);
        while let Some(dir) = cur {
            if let Some(l) = self.layers.get(dir) {
                out.extend(l.cfg.owners.iter().cloned());
            }
            cur = match dir.rsplit_once('/') {
                Some((parent, _)) => Some(parent),
                None if dir != ROOT => Some(ROOT),
                None => None,
            };
        }
        out
    }

    /// The `readers` lists that guard a layer: its own and those of each
    /// layer whose directory contains it (spec §2). Empty lists are left out.
    /// A layer whose `LAYER.toml` does not parse gives an empty list, which
    /// no name meets (spec §2 rule 9).
    fn reader_lists(&self, id: &str) -> Vec<&[String]> {
        let mut out = Vec::new();
        let mut cur = Some(id);
        while let Some(dir) = cur {
            if let Some(l) = self.layers.get(dir) {
                if l.bad {
                    out.push(&[][..]);
                } else if !l.cfg.readers.is_empty() {
                    out.push(l.cfg.readers.as_slice());
                }
            }
            cur = match dir.rsplit_once('/') {
                Some((parent, _)) => Some(parent),
                None if dir != ROOT => Some(ROOT),
                None => None,
            };
        }
        out
    }

    /// For the server hooks (spec §8): a layer whose `LAYER.toml` does not
    /// parse here but parses at `base` gets the readers and owners it has
    /// at `base`. So a push that breaks it shows its E8 to the readers at
    /// the base, not an E12. A layer that is bad at `base` too, or that
    /// `base` does not have, stays bad: nobody reads it (spec §2 rule 9).
    pub fn keep_base_readers(&mut self, base: &Repo) {
        for (id, l) in self.layers.iter_mut().filter(|(_, l)| l.bad) {
            if let Some(b) = base.layers.get(id)
                && !b.bad
                && !base.unread.contains(id)
            {
                l.cfg.readers = b.cfg.readers.clone();
                l.cfg.owners = b.cfg.owners.clone();
                l.bad = false;
            }
        }
    }

    /// A layer is secret when it or a layer whose directory contains it
    /// has `readers`.
    pub fn is_secret(&self, id: &str) -> bool {
        !self.reader_lists(id).is_empty()
    }

    /// `names` may read the own files of a layer: they meet every `readers`
    /// list that guards it.
    pub fn can_read(&self, id: &str, names: &BTreeSet<String>) -> bool {
        self.reader_lists(id)
            .iter()
            .all(|list| list.iter().any(|r| names.contains(r)))
    }

    /// The layers whose whole closure `names` may read, so whose model A
    /// Josh filter shows nothing hidden (docs/secret-layers.md §2.1).
    pub fn readable_layers(&self, names: &BTreeSet<String>) -> Vec<&str> {
        self.layers
            .keys()
            .filter(|id| self.closure(id).iter().all(|l| self.can_read(l, names)))
            .map(String::as_str)
            .collect()
    }

    /// `path` is in a `sealed` entry of `owner`'s `LAYER.toml`.
    pub fn sealed_entry(&self, owner: &str, path: &str) -> bool {
        self.layers[owner]
            .cfg
            .sealed
            .iter()
            .any(|s| path == s || under(path, s))
    }

    /// Spec §4.2: `Slot` or `Dropin` when `target` is an extension point of
    /// `owner`; `None` when a contribution there must be an override.
    pub fn extension_kind(&self, owner: &str, target: &str) -> Option<Kind> {
        let cfg = &self.layers[owner].cfg;
        if cfg.slots.iter().any(|s| s == target) {
            Some(Kind::Slot)
        } else if !self.files.contains_key(target) && cfg.dropins.iter().any(|d| under(target, d)) {
            Some(Kind::Dropin)
        } else {
            None
        }
    }

    /// Common checks of spec §4.2 (E1, E2). Returns the owner when they pass.
    pub fn target_owner(&self, layer: &str, path: &str) -> Result<String, Diag> {
        let owner = match self.owner(path) {
            Some(o) if o != layer && self.closure(layer).contains(o) => o.to_string(),
            _ => {
                return Err(Diag::new(
                    "E1",
                    layer,
                    path,
                    "target is not owned by an included layer",
                ));
            }
        };
        if self.is_sealed(&owner, path) {
            return Err(Diag::new(
                "E2",
                layer,
                path,
                format!("path is sealed by {owner}"),
            ));
        }
        Ok(owner)
    }

    fn layer_contribs(&mut self, id: &str, blobs: &mut dyn Blobs) -> Result<Vec<Contrib>> {
        let base = format!("{}.layer/", prefix(id));
        let contrib_file = format!("{base}contrib.toml");
        let tree = format!("{base}tree/");

        let mut records = match self.files.get(&contrib_file) {
            None => ContribToml::default(),
            Some(oid) => {
                let text = String::from_utf8_lossy(&blobs.read(oid)?).into_owned();
                toml::from_str(&text).unwrap_or_else(|e: toml::de::Error| {
                    self.diags
                        .push(Diag::new("E8", id, &contrib_file, e.message().to_string()));
                    ContribToml::default()
                })
            }
        };
        let mut diags = Vec::new();
        // Spec §4.1: a path with more than one record is E8. The view keeps
        // its contribution (last override, first whiteout), with no record:
        // no W1 and no rebase until one record is left.
        records.dedup();
        let dups: BTreeSet<String> = records
            .duplicates()
            .into_iter()
            .map(|(path, kinds)| {
                diags.push(Diag::new(
                    "E8",
                    id,
                    path,
                    format!(
                        "{} records for one path in {contrib_file} ({}): keep one",
                        kinds.len(),
                        kinds.join(", ")
                    ),
                ));
                path.to_string()
            })
            .collect();
        let record = |rec: &Record| (!dups.contains(&rec.path)).then(|| rec.clone());
        let overrides: BTreeMap<&str, &Record> = records
            .overrides
            .iter()
            .map(|r| (r.path.as_str(), r))
            .collect();

        let mut out = Vec::new();
        let mut used = BTreeSet::new();
        let targets: Vec<(String, Oid)> = self
            .files
            .range(tree.clone()..)
            .map_while(|(p, oid)| p.strip_prefix(&tree).map(|t| (t.to_string(), oid.clone())))
            .collect();

        for (target, oid) in targets {
            let owner = match self.target_owner(id, &target) {
                Ok(o) => o,
                Err(d) => {
                    diags.push(d);
                    continue;
                }
            };
            let (kind, record) = if let Some(k) = self.extension_kind(&owner, &target) {
                (k, None)
            } else if self.files.contains_key(&target) {
                let Some(rec) = overrides.get(target.as_str()) else {
                    diags.push(Diag::new("E3", id, &target, "override without a record"));
                    continue;
                };
                used.insert(target.clone());
                if has_conflict_markers(&blobs.read(&oid)?) {
                    diags.push(Diag::new("E7", id, &target, "unresolved conflict"));
                }
                (Kind::Override, record(rec))
            } else {
                diags.push(Diag::new(
                    "E4",
                    id,
                    &target,
                    format!("new file in {owner} outside a drop-in directory"),
                ));
                continue;
            };
            out.push(Contrib {
                target,
                kind,
                oid: Some(oid),
                record,
                stale: false,
            });
        }

        for path in overrides.keys().filter(|p| !used.contains(**p)) {
            diags.push(Diag::new(
                "E8",
                id,
                &contrib_file,
                format!("override record for {path} has no override file"),
            ));
        }

        for rec in &records.whiteouts {
            if out.iter().any(|c| c.target == rec.path) {
                if !dups.contains(&rec.path) {
                    diags.push(Diag::new(
                        "E8",
                        id,
                        &rec.path,
                        "whiteout and content for one path",
                    ));
                }
                continue;
            }
            if let Err(d) = self.target_owner(id, &rec.path) {
                diags.push(d);
                continue;
            }
            if !self.files.contains_key(&rec.path) {
                diags.push(Diag::new(
                    "E5",
                    id,
                    &rec.path,
                    "whiteout of a path that does not exist",
                ));
                continue;
            }
            out.push(Contrib {
                target: rec.path.clone(),
                kind: Kind::Whiteout,
                oid: None,
                record: record(rec),
                stale: false,
            });
        }

        self.diags.extend(diags);
        Ok(out)
    }

    /// Resolve the view of a layer (spec §4.3). E6 diagnostics go to `diags`.
    pub fn view(&self, id: &str, diags: &mut Vec<Diag>) -> BTreeMap<String, Entry> {
        let closure = self.closure(id);
        let mut view = BTreeMap::new();
        for (path, oid) in &self.files {
            if let Some(owner) = self.owner(path).filter(|o| closure.contains(*o))
                && !self.is_meta(path, owner)
            {
                let entry = Entry {
                    source: owner.to_string(),
                    kind: Kind::Own,
                    oid: oid.clone(),
                    stale: false,
                };
                view.insert(path.clone(), entry);
            }
        }

        for (path, (source, c)) in self.winners(id, diags) {
            match &c.oid {
                None => {
                    view.remove(path);
                }
                Some(oid) => {
                    let entry = Entry {
                        source: source.to_string(),
                        kind: c.kind,
                        oid: oid.clone(),
                        stale: c.stale,
                    };
                    view.insert(path.to_string(), entry);
                }
            }
        }
        view
    }

    /// The winning contribution for each contributed path of a view (spec
    /// §4.3 steps 2-4). E6 diagnostics go to `diags`.
    pub fn winners(&self, id: &str, diags: &mut Vec<Diag>) -> BTreeMap<&str, (&str, &Contrib)> {
        let mut by_path: BTreeMap<&str, Vec<(&str, &Contrib)>> = BTreeMap::new();
        for layer in self.closure(id).iter().map(|l| &self.layers[l]) {
            for c in &layer.contribs {
                by_path.entry(&c.target).or_default().push((&layer.id, c));
            }
        }
        let mut out = BTreeMap::new();
        for (path, cands) in by_path {
            let winner = cands
                .iter()
                .find(|(w, _)| cands.iter().all(|(x, _)| x == w || self.above(w, x)));
            let Some((source, c)) = winner else {
                let names: Vec<&str> = cands.iter().map(|(l, _)| *l).collect();
                diags.push(Diag::new(
                    "E6",
                    id,
                    path,
                    format!("unordered contributions from {}", names.join(", ")),
                ));
                continue;
            };
            out.insert(path, (*source, *c));
        }
        out
    }

    /// The lower content of `path` for `layer` (spec §4.5): the view of
    /// `layer` without its own contribution. E6 when the winner below is
    /// not unique.
    pub fn lower(&self, layer: &str, path: &str) -> Result<Lower, Diag> {
        let cands: Vec<(&str, &Contrib)> = self
            .closure(layer)
            .iter()
            .filter(|l| *l != layer)
            .flat_map(|l| {
                let lay = &self.layers[l];
                lay.contribs
                    .iter()
                    .filter(|c| c.target == path)
                    .map(move |c| (lay.id.as_str(), c))
            })
            .collect();
        let winner = cands
            .iter()
            .find(|(w, _)| cands.iter().all(|(x, _)| x == w || self.above(w, x)));
        match winner {
            Some((source, c)) => Ok(Lower {
                source: source.to_string(),
                oid: c.oid.clone(),
                path: format!("{}.layer/tree/{path}", prefix(source)),
            }),
            None if cands.is_empty() => Ok(Lower {
                source: self.owner(path).unwrap_or(ROOT).to_string(),
                oid: self.files.get(path).cloned(),
                path: path.to_string(),
            }),
            None => {
                let names: Vec<&str> = cands.iter().map(|(l, _)| *l).collect();
                Err(Diag::new(
                    "E6",
                    layer,
                    path,
                    format!("unordered lower contributions from {}", names.join(", ")),
                ))
            }
        }
    }

    /// Spec §4.4: a record is stale when the lower content is not its
    /// base. A record with `from` follows the view below `layer`; an old
    /// record without `from` follows the file of the owner.
    pub fn is_stale(&self, layer: &str, rec: &Record) -> Result<bool, Diag> {
        let Some(from) = &rec.from else {
            return Ok(self.files.get(&rec.path) != Some(&rec.base));
        };
        let lower = self.lower(layer, &rec.path)?;
        Ok(lower.source != *from || lower.oid.as_ref() != Some(&rec.base))
    }

    /// All diagnostics: load-time ones plus E6 from the view of each layer.
    pub fn check(&self) -> Vec<Diag> {
        let mut diags = self.diags.clone();
        for id in self.layers.keys() {
            self.winners(id, &mut diags);
        }
        diags.sort();
        diags.dedup();
        diags
    }

    /// Josh filter for the closure of a layer (spec §3.1). Without `overlay`,
    /// each part keeps the `.layer/` of its layer, as a sparse checkout does.
    /// With `overlay`, every `.layer/` is hidden, and
    /// contributed paths are cut from their owner and mapped from
    /// `.layer/tree/`, so each output path has one source. E6 goes to `diags`.
    /// With `remap`, the own directory of `id` goes to the root (spec §4.6);
    /// a remap error refuses the filter.
    pub fn josh_filter(
        &self,
        id: &str,
        overlay: bool,
        remap: bool,
        diags: &mut Vec<Diag>,
    ) -> Result<String> {
        let remap = remap && id != ROOT;
        if remap {
            let map = crate::remap::Remap::new(self, id)?;
            for path in self.files.keys() {
                if self.owner(path) == Some(id) && !self.is_meta(path, id) {
                    map.to_view(path)?;
                }
            }
        }
        let mut maps = Vec::new();
        let mut cut: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        if overlay {
            for (path, (source, c)) in self.winners(id, diags) {
                let path = josh_path(path)?;
                cut.entry(self.owner(path).unwrap()).or_default().push(path);
                if c.kind != Kind::Whiteout {
                    maps.push(format!("::{path}={}.layer/tree/{path}", prefix(source)));
                }
            }
        }
        let mut parts = Vec::new();
        for lid in self.closure(id) {
            let pre = prefix(josh_path(lid)?);
            // Spec §3.3: a model A clone of L can edit the `.layer/` of each
            // writable layer; read-only ones show for the view and E9.
            let mut excl = Vec::new();
            if overlay {
                excl.push(format!("::{pre}.layer/"));
            }
            for n in self.layers.keys() {
                if n != lid && (lid == ROOT || under(n, lid)) {
                    excl.push(format!("::{}/", josh_path(n)?));
                }
            }
            for p in cut.get(lid.as_str()).into_iter().flatten() {
                excl.push(format!("::{p}"));
            }
            let select = if lid == ROOT {
                ":/".to_string()
            } else if remap && lid == id {
                // `:/<dir>` puts the directory at the root; excludes after
                // it are relative to it.
                for e in &mut excl {
                    *e = e.replacen(&format!("::{pre}"), "::", 1);
                }
                format!(":/{}", josh_path(lid)?)
            } else {
                format!("::{pre}")
            };
            if excl.is_empty() {
                parts.push(select);
            } else {
                parts.push(format!("{select}:exclude[{}]", excl.join(",")));
            }
        }
        parts.extend(maps);
        Ok(format!(":[{}]", parts.join(",")))
    }

    /// jj fileset of the repo paths that can give the view of `id` its
    /// content at the repo view paths `targets` (files or directories):
    /// each target, and its `.layer/tree/` path in each layer of the
    /// closure. Intersect it with `closure_fileset`. An empty target is
    /// the root: all paths.
    pub fn target_fileset(&self, id: &str, targets: &[String]) -> String {
        let mut terms = Vec::new();
        for t in targets {
            if t.is_empty() {
                return "all()".to_string();
            }
            terms.push(quote(t));
            for lid in self.closure(id) {
                terms.push(quote(&format!("{}.layer/tree/{t}", prefix(lid))));
            }
        }
        if terms.is_empty() {
            "none()".to_string()
        } else {
            terms.join(" | ")
        }
    }

    /// jj fileset of the own files, `.layer/` and `LAYER.toml` of each layer
    /// in the closure of `id` (spec §3.1): each layer directory minus its
    /// nested layers. A nested layer of the closure is its own term. A
    /// layer below a nested layer is not named: the nested layer cuts it
    /// out. So the fileset is the same when `files` has only the top
    /// nested layers of the closure layers (a pruned walk, docs/jj.md
    /// §8.6.3).
    pub fn closure_fileset(&self, id: &str) -> String {
        let mut terms = Vec::new();
        for lid in self.closure(id) {
            let select = if lid == ROOT {
                "all()".to_string()
            } else {
                quote(lid)
            };
            let below = |n: &String| n != lid && (lid == ROOT || under(n, lid));
            let nested: Vec<String> = self
                .layers
                .keys()
                .filter(|n| below(n))
                .filter(|n| {
                    !layer_candidates(n)
                        .iter()
                        .skip(1)
                        .any(|a| below(a) && self.layers.contains_key(a))
                })
                .map(|n| quote(n))
                .collect();
            if nested.is_empty() {
                terms.push(select);
            } else {
                terms.push(format!("({select} ~ ({}))", nested.join(" | ")));
            }
        }
        if terms.is_empty() {
            "none()".to_string()
        } else {
            terms.join(" | ")
        }
    }

    /// Non-cone sparse-checkout patterns for the closure of a layer (spec §3.1).
    pub fn sparse_patterns(&self, id: &str) -> Vec<String> {
        sparse_patterns_for(self.layers.keys(), self.closure(id))
    }
}

/// Non-cone sparse-checkout patterns that select the own files and the
/// `.layer/` directory of each layer in `set` (spec §3.1, §3.5). `ids` are
/// all layer IDs of the tree. A nested layer outside `set` is excluded.
/// Deeper rules come later, so they win.
pub fn sparse_patterns_for<'a>(
    ids: impl IntoIterator<Item = &'a String>,
    set: &BTreeSet<String>,
) -> Vec<String> {
    let mut rules: Vec<(usize, String)> = Vec::new();
    for lid in ids {
        let depth = if lid == ROOT {
            0
        } else {
            lid.split('/').count()
        };
        if set.contains(lid) {
            rules.push((depth, sparse_rule(lid)));
        } else if set.iter().any(|c| c == ROOT || under(lid, c)) {
            rules.push((depth, format!("!/{}/", glob_escape(lid))));
        }
    }
    rules.sort();
    rules.into_iter().map(|(_, r)| r).collect()
}

/// The pattern of `sparse_patterns_for` that selects layer `id`.
pub fn sparse_rule(id: &str) -> String {
    if id == ROOT {
        "/*".into()
    } else {
        format!("/{}/", glob_escape(id))
    }
}

/// A directory name as a literal in a sparse-checkout pattern: Git reads
/// `\`, `*`, `?` and `[` as glob characters, in cone mode too. A newline
/// cannot be in a pattern: `Repo::load` and the tree clone refuse such a
/// layer with E8.
pub fn glob_escape(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '\\' | '*' | '?' | '[') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Spec §3 rule 2 for the layers `starts` together: the layers of their
/// closures that no include path from a start marks read-only. `cfg`
/// gives the `LAYER.toml` of a layer, `None` if it is not a layer. A
/// start is writable unless an include path marks it read-only.
pub fn writable_from<'a>(
    starts: &[String],
    cfg: impl Fn(&str) -> Option<&'a LayerToml>,
) -> BTreeSet<String> {
    let mut closure = BTreeSet::new();
    let mut readonly = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<(String, bool)> = starts
        .iter()
        .filter(|s| cfg(s).is_some())
        .map(|s| (s.clone(), false))
        .collect();
    while let Some((cur, ro)) = stack.pop() {
        if !seen.insert((cur.clone(), ro)) {
            continue;
        }
        closure.insert(cur.clone());
        if ro {
            readonly.insert(cur.clone());
        }
        let Some(c) = cfg(&cur) else { continue };
        for inc in c.include.iter().filter(|i| cfg(i).is_some()) {
            stack.push((inc.clone(), ro || c.readonly.contains(inc)));
        }
    }
    closure.difference(&readonly).cloned().collect()
}

/// A cone-mode sparse checkout (spec §3.5): `recursive` directories show
/// all files below them; `parents` show only their direct files. `.` is
/// the root.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cone {
    pub recursive: BTreeSet<String>,
    pub parents: BTreeSet<String>,
}

impl Cone {
    /// The sparse-checkout file, as `git sparse-checkout set --cone`
    /// writes it. Git also accepts a parent with no recursive directory
    /// below it, which `set` cannot write.
    pub fn file(&self) -> String {
        if self.recursive.contains(ROOT) {
            return "/*\n".into();
        }
        let mut out = String::from("/*\n!/*/\n");
        for d in self.parents.iter().filter(|d| *d != ROOT) {
            let d = glob_escape(d);
            out.push_str(&format!("/{d}/\n!/{d}/*/\n"));
        }
        for d in &self.recursive {
            out.push_str(&format!("/{}/\n", glob_escape(d)));
        }
        out
    }

    /// The checkout has the file at repo path `path`.
    pub fn shows(&self, path: &str) -> bool {
        let parent = path.rsplit_once('/').map_or(ROOT, |(p, _)| p);
        self.parents.contains(parent)
            || parent == ROOT
            || layer_candidates(path)
                .iter()
                .skip(1)
                .any(|d| self.recursive.contains(d))
    }
}

/// The cone that shows the own files and the `.layer/` directory of each
/// layer in `set` (spec §3.1, §3.5). `ids` are all layer IDs of the tree.
/// `subdirs` lists the subdirectory names of a directory of the tree.
///
/// A layer with no nested layer outside `set` is a recursive directory.
/// Else it is a parent, and each subdirectory that holds no such nested
/// layer is recursive; a subdirectory that holds one is split the same
/// way. So `subdirs` runs only on the directories between a layer and a
/// nested layer that is left out. Cone mode also shows the direct files
/// of each directory above a shown directory: these belong to other
/// layers, and the pre-commit hook refuses their edits (E9).
pub fn cone_for(
    ids: &BTreeSet<String>,
    set: &BTreeSet<String>,
    mut subdirs: impl FnMut(&str) -> Result<Vec<String>>,
) -> Result<Cone> {
    let mut holds = BTreeSet::new();
    for e in ids.iter().filter(|i| !set.contains(*i)) {
        holds.extend(layer_candidates(e).into_iter().skip(1));
    }
    let mut cone = Cone::default();
    for l in set.iter().filter(|l| ids.contains(*l)) {
        let mut todo = vec![l.clone()];
        while let Some(d) = todo.pop() {
            if !holds.contains(&d) {
                cone.recursive.insert(d);
                continue;
            }
            for c in subdirs(&d)? {
                let child = format!("{}{c}", prefix(&d));
                if !ids.contains(&child) {
                    todo.push(child);
                }
            }
            cone.parents.insert(d);
        }
    }
    // A directory below a recursive one adds nothing; each shown directory
    // needs its parents.
    let below = |d: &str, rec: &BTreeSet<String>| {
        layer_candidates(d).iter().skip(1).any(|a| rec.contains(a))
    };
    let rec = cone.recursive.clone();
    cone.recursive.retain(|d| !below(d, &rec));
    cone.parents.retain(|d| !rec.contains(d) && !below(d, &rec));
    let shown: Vec<String> = cone
        .recursive
        .iter()
        .chain(&cone.parents)
        .cloned()
        .collect();
    for d in shown {
        cone.parents
            .extend(layer_candidates(&d).into_iter().skip(1));
    }
    if cone.recursive.contains(ROOT) {
        cone.parents.clear();
    }
    Ok(cone)
}

/// The layer whose own files hold `path` (a repo path; `""` or `.` is the
/// root): the deepest layer directory at or above it (spec §3.5).
/// `is_layer` tells if a directory (`.` for the root) has a `LAYER.toml`.
pub fn containing_layer(path: &str, mut is_layer: impl FnMut(&str) -> bool) -> Option<String> {
    let path = path.trim_matches('/');
    let mut dir = if path.is_empty() { ROOT } else { path };
    loop {
        if is_layer(dir) {
            return Some(dir.to_string());
        }
        if dir == ROOT {
            return None;
        }
        dir = dir.rsplit_once('/').map_or(ROOT, |(parent, _)| parent);
    }
}

/// The directories that `containing_layer` asks about for `path`, from
/// the deepest to the root.
pub fn layer_candidates(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    containing_layer(path, |d| {
        out.push(d.to_string());
        false
    });
    out
}

/// The view ID of a set of entered layers (spec §3.5, jj layer
/// workspace): the layer ID for one layer. Else a newline and the IDs,
/// each after a newline (no ID: one newline). A layer ID has no newline
/// (E8), so it is no layer ID, and `entered_of` gives the set back.
pub fn entered_id<'a>(entered: impl IntoIterator<Item = &'a String>) -> String {
    let set: BTreeSet<&String> = entered.into_iter().collect();
    match set.iter().next() {
        Some(one) if set.len() == 1 => (*one).clone(),
        _ => set.iter().fold(String::from("\n"), |mut out, id| {
            if out.len() > 1 {
                out.push('\n');
            }
            out.push_str(id);
            out
        }),
    }
}

/// The entered layers of a view ID that `entered_id` made for no layer or
/// for two or more; `None` for a layer ID.
pub fn entered_of(id: &str) -> Option<Vec<String>> {
    let rest = id.strip_prefix('\n')?;
    Some(
        rest.split('\n')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// The entered layers of a view ID: the set, or the one layer.
pub fn entered_layers(id: &str) -> Vec<String> {
    entered_of(id).unwrap_or_else(|| vec![id.to_string()])
}

/// A view ID for messages: `layer <id>` or `layers <a>, <b>`.
pub fn view_name(id: &str) -> String {
    match entered_of(id) {
        None => format!("layer {id}"),
        Some(e) if e.is_empty() => "no entered layer".to_string(),
        Some(e) => format!("layers {}", e.join(", ")),
    }
}

/// The layers at or below `path` (a repo path; `""` or `.` is the whole
/// tree) in a tree clone, each with its state (spec §3.5, `layer ls`):
/// `entered`, `closure` (checked out through an entered layer) or `out`
/// (not checked out). `ids` are all layer IDs of the tree; `closure`
/// holds the entered layers too.
pub fn layers_under<'a>(
    ids: &'a BTreeSet<String>,
    entered: &[String],
    closure: &BTreeSet<String>,
    path: &str,
) -> Vec<(&'static str, &'a str)> {
    let path = path.trim_matches('/');
    let under = |id: &str| {
        path.is_empty()
            || path == ROOT
            || id == path
            || id.strip_prefix(path).is_some_and(|r| r.starts_with('/'))
    };
    ids.iter()
        .filter(|id| under(id))
        .map(|id| {
            let state = if entered.contains(id) {
                "entered"
            } else if closure.contains(id) {
                "closure"
            } else {
                "out"
            };
            (state, id.as_str())
        })
        .collect()
}

/// Josh filter syntax reserves these characters; generated filters do not quote.
fn josh_path(path: &str) -> Result<&str> {
    if path.contains([
        ':', ',', '[', ']', '=', '"', '*', ' ', '\t', '\r', '\n', '(', ')', '<', '>', '$', '#',
        '~', '+',
    ]) {
        anyhow::bail!("path {path:?} needs quoting in a Josh filter, not supported");
    }
    Ok(path)
}

/// A jj fileset pattern for one repo path (a file or a directory).
fn quote(p: &str) -> String {
    format!("root:\"{}\"", p.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn has_conflict_markers(content: &[u8]) -> bool {
    content
        .split(|b| *b == b'\n')
        .any(|line| line.starts_with(b"<<<<<<< ") || line == b"<<<<<<<")
}
