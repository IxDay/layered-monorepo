//! Property tests of the pure model (spec §3, §4) on random in-memory
//! repos. A fake blob ID is the content itself.
//!
//! The generator reads its choices from a tape of random numbers: a read
//! past the end gives 0, and 0 is the simplest choice. So proptest shrinks
//! the tape, and with it the repo, to a small case. A failure message
//! prints the files of the repo.
//!
//! The generator computes closures, write access and lower content on its
//! own (the oracle), not with `Repo`, so a property compares the model with
//! an independent reading of the spec.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use layer::explicit::{self, Op};
use layer::model::{Blobs, ContribToml, Kind, Record, Repo, prefix, under};
use layer::rebase::{self, Action};
use layer::remap::Remap;
use layer::writeback::{Change, RepoChange, write_back};
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

struct Mem;

impl Blobs for Mem {
    fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        Ok(oid.as_bytes().to_vec())
    }
}

type Files = BTreeMap<String, String>;

fn load(files: &Files) -> Repo {
    let mut repo = Repo::load(files.clone(), &mut Mem).unwrap();
    repo.load_contribs(&mut Mem).unwrap();
    repo
}

fn dump(files: &Files) -> String {
    let mut out = String::from("files:\n");
    for (p, c) in files {
        out.push_str(&format!("  {p:?} => {c:?}\n"));
    }
    out
}

fn view_oids(repo: &Repo, id: &str) -> Files {
    repo.view(id, &mut Vec::new())
        .into_iter()
        .map(|(p, e)| (p, e.oid))
        .collect()
}

fn errors(repo: &Repo) -> Vec<String> {
    repo.check()
        .iter()
        .filter(|d| d.is_error())
        .map(|d| d.to_string())
        .collect()
}

// ---------------------------------------------------------------- tape

struct Tape {
    data: Vec<u32>,
    pos: usize,
}

impl Tape {
    fn new(data: Vec<u32>) -> Self {
        Self { data, pos: 0 }
    }

    fn next(&mut self) -> u32 {
        let v = self.data.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        v
    }

    /// A number in `0..n` (0 when `n` is 0).
    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { self.next() as usize % n }
    }

    /// True with `pct` percent; false on 0.
    fn chance(&mut self, pct: u32) -> bool {
        self.next() % 100 >= 100 - pct
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> Option<T> {
        if items.is_empty() {
            None
        } else {
            Some(items[self.below(items.len())].clone())
        }
    }
}

fn tape() -> impl Strategy<Value = Vec<u32>> {
    prop::collection::vec(any::<u32>(), 0..512)
}

// ----------------------------------------------------------- generator

#[derive(Debug, Clone, Default)]
struct GLayer {
    id: String,
    include: Vec<String>,
    readonly: Vec<String>,
    slots: Vec<String>,
    dropins: Vec<String>,
    sealed: Vec<String>,
}

struct World {
    /// Bottom-up: a layer includes only layers before it.
    layers: Vec<GLayer>,
    files: Files,
    /// Target -> contributions, lowest first: (layer, content; `None` for
    /// a whiteout).
    contribs: BTreeMap<String, Vec<(String, Option<String>)>>,
    records: BTreeMap<String, ContribToml>,
    counter: usize,
}

fn toml_list(v: &[String]) -> String {
    let items: Vec<String> = v.iter().map(|s| format!("{s:?}")).collect();
    format!("[{}]", items.join(", "))
}

fn tree_of(id: &str, target: &str) -> String {
    format!("{}.layer/tree/{target}", prefix(id))
}

fn contrib_of(id: &str) -> String {
    format!("{}.layer/contrib.toml", prefix(id))
}

impl World {
    fn fresh(&mut self, tag: &str) -> String {
        self.counter += 1;
        format!("{tag}#{}", self.counter)
    }

    fn layer(&self, id: &str) -> &GLayer {
        self.layers.iter().find(|l| l.id == id).unwrap()
    }

    fn ids(&self) -> Vec<String> {
        self.layers.iter().map(|l| l.id.clone()).collect()
    }

    fn owner(&self, path: &str) -> Option<String> {
        self.layers
            .iter()
            .filter(|l| l.id == "." || under(path, &l.id))
            .max_by_key(|l| if l.id == "." { 0 } else { l.id.len() })
            .map(|l| l.id.clone())
    }

    fn is_meta(&self, path: &str, owner: &str) -> bool {
        path.starts_with(&format!("{}.layer/", prefix(owner)))
    }

    fn closure(&self, id: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![id.to_string()];
        while let Some(cur) = stack.pop() {
            if seen.insert(cur.clone()) {
                stack.extend(self.layer(&cur).include.iter().cloned());
            }
        }
        seen
    }

    fn above(&self, x: &str, y: &str) -> bool {
        x != y && self.closure(x).contains(y)
    }

    /// Spec §3.2: read-only if one include path marks it so.
    fn writable(&self, id: &str) -> BTreeSet<String> {
        let mut ro = BTreeSet::new();
        let mut stack = vec![(id.to_string(), false)];
        let mut seen = BTreeSet::new();
        while let Some((cur, r)) = stack.pop() {
            if !seen.insert((cur.clone(), r)) {
                continue;
            }
            if r {
                ro.insert(cur.clone());
            }
            let l = self.layer(&cur);
            for inc in &l.include {
                stack.push((inc.clone(), r || l.readonly.contains(inc)));
            }
        }
        self.closure(id)
            .into_iter()
            .filter(|l| !ro.contains(l))
            .collect()
    }

    fn sealed(&self, owner: &str, path: &str) -> bool {
        path == format!("{}LAYER.toml", prefix(owner))
            || self.is_meta(path, owner)
            || self
                .layer(owner)
                .sealed
                .iter()
                .any(|s| path == s || under(path, s))
    }

    fn is_slot(&self, owner: &str, path: &str) -> bool {
        self.layer(owner).slots.iter().any(|s| s == path)
    }

    /// Own files of all layers (not `LAYER.toml`), with their owner.
    fn own_files(&self) -> Vec<(String, String)> {
        self.files
            .keys()
            .filter_map(|p| {
                let o = self.owner(p)?;
                let is_cfg = *p == format!("{}LAYER.toml", prefix(&o));
                (!self.is_meta(p, &o) && !is_cfg).then(|| (p.clone(), o))
            })
            .collect()
    }

    /// Spec §4.1: (source, content) that the view of `id` shows at `path`
    /// without the contribution of `id`. Contributions form a chain.
    fn lower(&self, id: &str, path: &str) -> (String, Option<String>) {
        let closure = self.closure(id);
        let cands: Vec<&(String, Option<String>)> = self
            .contribs
            .get(path)
            .into_iter()
            .flatten()
            .filter(|(l, _)| l != id && closure.contains(l))
            .collect();
        match cands
            .iter()
            .find(|(w, _)| cands.iter().all(|(x, _)| x == w || self.above(w, x)))
        {
            Some((l, c)) => (l.clone(), c.clone()),
            None => (self.owner(path).unwrap(), self.files.get(path).cloned()),
        }
    }

    /// A new contribution of `id` at `path` keeps the contributions to
    /// each path a chain, so no view has E6.
    fn can_contribute(&self, id: &str, path: &str) -> bool {
        let closure = self.closure(id);
        self.contribs
            .get(path)
            .into_iter()
            .flatten()
            .all(|(l, _)| l != id && closure.contains(l))
    }

    fn add(&mut self, id: &str, path: &str, content: Option<String>) {
        if let Some(c) = &content {
            self.files.insert(tree_of(id, path), c.clone());
        }
        self.contribs
            .entry(path.to_string())
            .or_default()
            .push((id.to_string(), content));
    }

    /// A record for a contribution of `id` at `path`: with `from`, or
    /// sometimes an old record whose base is the file of the owner.
    fn record(&mut self, t: &mut Tape, path: &str, lower: &str, src: &str) -> Record {
        if t.chance(15) {
            Record {
                path: path.to_string(),
                from: None,
                base: self.files[path].clone(),
            }
        } else {
            Record {
                path: path.to_string(),
                from: Some(src.to_string()),
                base: lower.to_string(),
            }
        }
    }

    fn gen_layers(&mut self, t: &mut Tape) {
        let n = 5 + t.below(8);
        let mut ids: Vec<String> = Vec::new();
        for i in 0..n {
            let id = if i == 0 && t.chance(15) {
                ".".to_string()
            } else if i > 0 && t.chance(30) {
                let parent = ids[t.below(i)].clone();
                if t.chance(30) {
                    format!("{}s0/n{i}", prefix(&parent))
                } else {
                    format!("{}n{i}", prefix(&parent))
                }
            } else {
                format!("l{i}")
            };
            ids.push(id);
        }
        // Bottom-up order, independent of nesting.
        for k in (1..n).rev() {
            let j = t.below(k + 1);
            ids.swap(k, j);
        }
        for k in 0..n {
            let mut l = GLayer {
                id: ids[k].clone(),
                ..GLayer::default()
            };
            for _ in 0..1 + t.below(3) {
                if k == 0 {
                    break;
                }
                let inc = ids[t.below(k)].clone();
                if !l.include.contains(&inc) {
                    if t.chance(40) {
                        l.readonly.push(inc.clone());
                    }
                    l.include.push(inc);
                }
            }
            self.layers.push(l);
        }
    }

    fn gen_files(&mut self, t: &mut Tape) {
        let ids = self.ids();
        for (k, id) in ids.iter().enumerate() {
            let pre = prefix(id);
            let mut subs = vec![
                String::new(),
                "s0/".to_string(),
                "s1/".to_string(),
                "s0/t/".to_string(),
            ];
            // Directory names that clash with other layers (spec §4.6).
            for other in ids.iter().filter(|o| *o != id && *o != ".") {
                subs.push(format!("{other}/"));
                subs.push(format!("{}/", other.split('/').next().unwrap()));
            }
            let mut slots = Vec::new();
            let mut sealed = Vec::new();
            let mut dropins = Vec::new();
            for j in 0..1 + t.below(4) {
                let sub = t.pick(&subs).unwrap();
                let path = format!("{pre}{sub}f{j}");
                if self.owner(&path).as_deref() != Some(id) || self.files.contains_key(&path) {
                    continue;
                }
                let c = self.fresh("own");
                self.files.insert(path.clone(), c);
                if t.chance(25) {
                    slots.push(path.clone());
                }
                if t.chance(15) {
                    sealed.push(path);
                }
            }
            if t.chance(50) {
                let dir = format!("{pre}d");
                if self.owner(&format!("{dir}/x")).as_deref() == Some(id) {
                    for j in 0..t.below(3) {
                        let c = self.fresh("own");
                        self.files.insert(format!("{dir}/f{j}"), c);
                    }
                    if t.chance(15) {
                        sealed.push(dir.clone());
                    }
                    dropins.push(dir);
                }
            }
            if t.chance(10) {
                sealed.push(format!("{pre}s1"));
            }
            let l = &mut self.layers[k];
            l.slots = slots;
            l.sealed = sealed;
            l.dropins = dropins;
            let text = format!(
                "include = {}\nreadonly = {}\nslots = {}\ndropins = {}\nsealed = {}\n",
                toml_list(&l.include),
                toml_list(&l.readonly),
                toml_list(&l.slots),
                toml_list(&l.dropins),
                toml_list(&l.sealed),
            );
            self.files.insert(format!("{pre}LAYER.toml"), text);
        }
    }

    fn gen_contribs(&mut self, t: &mut Tape) {
        for id in self.ids() {
            let others: BTreeSet<String> =
                self.closure(&id).into_iter().filter(|l| *l != id).collect();
            let targets: Vec<(String, String)> = self
                .own_files()
                .into_iter()
                .filter(|(p, o)| others.contains(o) && !self.sealed(o, p))
                .collect();
            for _ in 0..t.below(7) {
                match t.below(4) {
                    0 => {
                        let cands: Vec<_> = targets
                            .iter()
                            .filter(|(p, o)| !self.is_slot(o, p))
                            .cloned()
                            .collect();
                        let Some((p, _)) = t.pick(&cands) else {
                            continue;
                        };
                        let (src, lower) = self.lower(&id, &p);
                        let Some(lower) = lower else { continue };
                        if !self.can_contribute(&id, &p) {
                            continue;
                        }
                        // An explicit override starts as a copy of the lower content.
                        let c = if t.chance(30) {
                            lower.clone()
                        } else {
                            self.fresh("ovr")
                        };
                        let rec = self.record(t, &p, &lower, &src);
                        self.records
                            .entry(id.clone())
                            .or_default()
                            .overrides
                            .push(rec);
                        self.add(&id, &p, Some(c));
                    }
                    1 => {
                        let Some((p, _)) = t.pick(&targets) else {
                            continue;
                        };
                        let (src, lower) = self.lower(&id, &p);
                        let Some(lower) = lower else { continue };
                        if !self.can_contribute(&id, &p) {
                            continue;
                        }
                        let rec = self.record(t, &p, &lower, &src);
                        self.records
                            .entry(id.clone())
                            .or_default()
                            .whiteouts
                            .push(rec);
                        self.add(&id, &p, None);
                    }
                    2 => {
                        let cands: Vec<_> = targets
                            .iter()
                            .filter(|(p, o)| self.is_slot(o, p))
                            .cloned()
                            .collect();
                        let Some((p, _)) = t.pick(&cands) else {
                            continue;
                        };
                        if self.can_contribute(&id, &p) {
                            let c = self.fresh("slot");
                            self.add(&id, &p, Some(c));
                        }
                    }
                    _ => {
                        let dirs: Vec<(String, String)> = others
                            .iter()
                            .flat_map(|o| {
                                self.layer(o)
                                    .dropins
                                    .iter()
                                    .map(move |d| (o.clone(), d.clone()))
                            })
                            .filter(|(o, d)| !self.sealed(o, d))
                            .collect();
                        let Some((_, dir)) = t.pick(&dirs) else {
                            continue;
                        };
                        let existing: Vec<String> = self
                            .contribs
                            .keys()
                            .filter(|p| under(p, &dir) && !self.files.contains_key(*p))
                            .cloned()
                            .collect();
                        let p = match t.chance(40).then(|| t.pick(&existing)).flatten() {
                            Some(p) => p,
                            None => {
                                let name = self.fresh("x").replace('#', "");
                                format!("{dir}/{name}")
                            }
                        };
                        if self.can_contribute(&id, &p) {
                            let c = self.fresh("drop");
                            self.add(&id, &p, Some(c));
                        }
                    }
                }
            }
        }
        for (id, c) in &self.records {
            self.files
                .insert(contrib_of(id), toml::to_string(c).unwrap());
        }
    }

    /// Spec §4.3 by the oracle: the view of `id`, path -> content.
    fn view(&self, id: &str) -> Files {
        let closure = self.closure(id);
        let mut view: Files = self
            .files
            .iter()
            .filter(|(p, _)| {
                self.owner(p)
                    .is_some_and(|o| closure.contains(&o) && !self.is_meta(p, &o))
            })
            .map(|(p, c)| (p.clone(), c.clone()))
            .collect();
        for (p, cs) in &self.contribs {
            let top = cs
                .iter()
                .filter(|(l, _)| closure.contains(l))
                .find(|(w, _)| {
                    cs.iter()
                        .filter(|(x, _)| closure.contains(x))
                        .all(|(x, _)| x == w || self.above(w, x))
                });
            match top {
                Some((_, Some(c))) => {
                    view.insert(p.clone(), c.clone());
                }
                Some((_, None)) => {
                    view.remove(p);
                }
                None => {}
            }
        }
        view
    }
}

fn gen_world(t: &mut Tape) -> World {
    let mut w = World {
        layers: Vec::new(),
        files: Files::new(),
        contribs: BTreeMap::new(),
        records: BTreeMap::new(),
        counter: 0,
    };
    w.gen_layers(t);
    w.gen_files(t);
    w.gen_contribs(t);
    w
}

fn apply(files: &Files, changes: &BTreeMap<String, RepoChange>) -> Files {
    let mut out = files.clone();
    for (p, c) in changes {
        match c {
            RepoChange::Put { oid, .. } => {
                out.insert(p.clone(), oid.clone());
            }
            RepoChange::Bytes(b) => {
                out.insert(p.clone(), String::from_utf8(b.clone()).unwrap());
            }
            RepoChange::Delete => {
                out.remove(p);
            }
        }
    }
    out
}

fn is_layer_file(w: &World, path: &str) -> bool {
    w.owner(path)
        .is_some_and(|o| path == format!("{}LAYER.toml", prefix(&o)))
}

// ---------------------------------------------------------- properties

/// A generated repo is valid, and each view equals the oracle view.
fn check_stability(t: &mut Tape) -> Result<(), TestCaseError> {
    let w = gen_world(t);
    let repo = load(&w.files);
    let diags: Vec<String> = repo.check().iter().map(|d| d.to_string()).collect();
    prop_assert!(diags.is_empty(), "{diags:#?}\n{}", dump(&w.files));
    for id in w.ids() {
        prop_assert_eq!(
            view_oids(&repo, &id),
            w.view(&id),
            "view of {}\n{}",
            id,
            dump(&w.files)
        );
    }
    Ok(())
}

/// One edit of the view and the expected answer of `write_back`.
struct Edit {
    path: String,
    change: Change,
    /// `None`: allowed. `Some(code)`: refused with that code.
    refused: Option<&'static str>,
}

fn gen_edits(w: &mut World, t: &mut Tape, id: &str, repo: &Repo) -> Vec<Edit> {
    let view = repo.view(id, &mut Vec::new());
    let writable = w.writable(id);
    let closure: Vec<String> = w.closure(id).into_iter().collect();
    let entries: Vec<String> = view
        .keys()
        .filter(|p| !is_layer_file(w, p))
        .cloned()
        .collect();
    let contribs: Vec<String> = entries
        .iter()
        .filter(|p| view[*p].kind != Kind::Own)
        .cloned()
        .collect();
    let whited: Vec<(String, String)> = repo
        .winners(id, &mut Vec::new())
        .into_iter()
        .filter(|(_, (_, c))| c.kind == Kind::Whiteout)
        .map(|(p, (s, _))| (p.to_string(), s.to_string()))
        .collect();
    let ro = |l: &str, code| (!writable.contains(l)).then_some(code);
    let mut edits: Vec<Edit> = Vec::new();
    for _ in 0..1 + t.below(6) {
        let edit = match t.below(7) {
            // Edit a file of the view: own, override, slot fill, drop-in.
            k @ (0 | 1) => {
                let pool = if k == 0 { &entries } else { &contribs };
                let Some(p) = t.pick(pool) else { continue };
                let e = &view[&p];
                let content = if e.kind == Kind::Override && t.chance(30) {
                    w.files[&p].clone()
                } else {
                    w.fresh("edit")
                };
                Edit {
                    refused: ro(&e.source, "E9"),
                    path: p,
                    change: Change::Put(content),
                }
            }
            // Delete an own file.
            2 => {
                let own: Vec<_> = entries
                    .iter()
                    .filter(|p| view[*p].kind == Kind::Own)
                    .cloned()
                    .collect();
                let Some(p) = t.pick(&own) else { continue };
                Edit {
                    refused: ro(&view[&p].source, "E9"),
                    path: p,
                    change: Change::Delete,
                }
            }
            // A new own file of the layer.
            3 => {
                let sub = if t.chance(50) { "s0/" } else { "" };
                let name = w.fresh("new").replace('#', "");
                Edit {
                    path: format!("{}{sub}{name}", prefix(id)),
                    change: Change::Put(w.fresh("new")),
                    refused: None,
                }
            }
            // A new file in an included layer, outside a drop-in directory.
            4 => {
                let Some(x) = t.pick(&closure) else { continue };
                let name = w.fresh("new").replace('#', "");
                let path = format!("{}{name}", prefix(&x));
                if w.owner(&path).as_deref() != Some(&x) {
                    continue;
                }
                Edit {
                    path,
                    change: Change::Put(w.fresh("new")),
                    refused: ro(&x, "E4"),
                }
            }
            // A new drop-in file in a drop-in directory of a lower layer.
            5 => {
                let dirs: Vec<(String, String)> = closure
                    .iter()
                    .filter(|o| *o != id)
                    .flat_map(|o| {
                        w.layer(o)
                            .dropins
                            .iter()
                            .map(move |d| (o.clone(), d.clone()))
                    })
                    .collect();
                let Some((o, dir)) = t.pick(&dirs) else {
                    continue;
                };
                let name = w.fresh("new").replace('#', "");
                let path = format!("{dir}/{name}");
                Edit {
                    refused: w.sealed(&o, &path).then_some("E2"),
                    path,
                    change: Change::Put(w.fresh("new")),
                }
            }
            // A new file at a whited-out path.
            _ => {
                let Some((p, s)) = t.pick(&whited) else {
                    continue;
                };
                let content = if t.chance(30) {
                    w.files[&p].clone()
                } else {
                    w.fresh("again")
                };
                Edit {
                    refused: ro(&s, "E9"),
                    path: p,
                    change: Change::Put(content),
                }
            }
        };
        if !edits.iter().any(|e| e.path == edit.path) {
            edits.push(edit);
        }
    }
    edits
}

fn changes_of<'a>(edits: impl Iterator<Item = &'a Edit>) -> BTreeMap<String, Change> {
    edits.map(|e| (e.path.clone(), e.change.clone())).collect()
}

/// Write-back of allowed edits gives a repo whose view is the edited view.
/// Refused edits are reported with their code and change nothing.
fn writeback_roundtrip(t: &mut Tape) -> Result<(), TestCaseError> {
    let mut w = gen_world(t);
    let repo = load(&w.files);
    let ids = w.ids();
    let id = ids[t.below(ids.len())].clone();
    let edits = gen_edits(&mut w, t, &id, &repo);
    let ctx = || format!("layer {id}\n{}", dump(&w.files));

    let allowed: Vec<&Edit> = edits.iter().filter(|e| e.refused.is_none()).collect();
    let refused: Vec<&Edit> = edits.iter().filter(|e| e.refused.is_some()).collect();
    let want_refused: BTreeSet<(String, String)> = refused
        .iter()
        .map(|e| (e.path.clone(), e.refused.unwrap().to_string()))
        .collect();
    let got = |plan: &layer::writeback::Plan| -> BTreeSet<(String, String)> {
        plan.refused
            .iter()
            .map(|d| (d.path.clone(), d.code.to_string()))
            .collect()
    };

    let mut want = view_oids(&repo, &id);
    for e in &allowed {
        match &e.change {
            Change::Put(oid) => want.insert(e.path.clone(), oid.clone()),
            Change::Delete => want.remove(&e.path),
        };
    }
    let changes = changes_of(allowed.iter().copied());
    let plan = write_back(&repo, &id, &changes, &mut Mem).unwrap();
    prop_assert!(
        plan.refused.is_empty(),
        "edits {changes:?}\nrefused {:?}\n{}",
        plan.refused,
        ctx()
    );
    let after = load(&apply(&w.files, &plan.changes));
    prop_assert_eq!(
        view_oids(&after, &id),
        want,
        "edits {:?}\nplan {:?}\n{}",
        changes,
        plan.changes,
        ctx()
    );
    // Errors after the write-back are only in views outside the closure
    // (another layer's contribution to a file the edit removed).
    let closure = w.closure(&id);
    for d in after.check().iter().filter(|d| d.is_error()) {
        prop_assert!(
            !closure.contains(&d.layer),
            "new error {d}\nedits {changes:?}\nplan {:?}\n{}",
            plan.changes,
            ctx()
        );
    }

    let changes = changes_of(refused.iter().copied());
    let plan = write_back(&repo, &id, &changes, &mut Mem).unwrap();
    prop_assert!(
        plan.changes.is_empty(),
        "refused edits changed {:?}\n{}",
        plan.changes,
        ctx()
    );
    prop_assert_eq!(&got(&plan), &want_refused, "edits {:?}\n{}", changes, ctx());

    let changes = changes_of(edits.iter());
    let plan = write_back(&repo, &id, &changes, &mut Mem).unwrap();
    prop_assert_eq!(&got(&plan), &want_refused, "edits {:?}\n{}", changes, ctx());
    Ok(())
}

/// No edit: no change. A put of the same content on each writable path of
/// the view (what a mode-only change sends) changes no content.
fn no_edit_identity(t: &mut Tape) -> Result<(), TestCaseError> {
    let w = gen_world(t);
    let repo = load(&w.files);
    for id in w.ids() {
        let plan = write_back(&repo, &id, &BTreeMap::new(), &mut Mem).unwrap();
        prop_assert!(plan.changes.is_empty() && plan.refused.is_empty());

        let writable = w.writable(&id);
        let changes: BTreeMap<String, Change> = repo
            .view(&id, &mut Vec::new())
            .into_iter()
            .filter(|(_, e)| writable.contains(&e.source))
            .map(|(p, e)| (p, Change::Put(e.oid)))
            .collect();
        let plan = write_back(&repo, &id, &changes, &mut Mem).unwrap();
        prop_assert!(plan.refused.is_empty(), "{:?}", plan.refused);
        let after = apply(&w.files, &plan.changes);
        prop_assert_eq!(
            &after,
            &w.files,
            "layer {}\nplan {:?}\n{}",
            id,
            plan.changes,
            dump(&w.files)
        );
    }
    Ok(())
}

/// Spec §4.6 rule 4, by the oracle: the view path of own path `rel` of
/// `id` clashes with an included layer.
fn clashes(w: &World, id: &str, rel: &str) -> bool {
    w.closure(id)
        .iter()
        .filter(|x| *x != id)
        .any(|x| rel == x || under(rel, x) || under(x, rel))
}

/// The deepest layer of the closure of `id` whose directory holds `path`.
fn deepest(w: &World, id: &str, path: &str) -> String {
    w.closure(id)
        .into_iter()
        .filter(|c| c == "." || under(path, c))
        .max_by_key(|c| if c == "." { 0 } else { c.len() })
        .unwrap()
}

/// The remap is a bijection on each view, and `dir_to_repo` of each view
/// directory holds exactly the files of that directory.
fn remap_bijection(t: &mut Tape) -> Result<(), TestCaseError> {
    let w = gen_world(t);
    let repo = load(&w.files);
    for id in w.ids() {
        let ctx = || format!("layer {id}\n{}", dump(&w.files));
        let map = Remap::new(&repo, &id);
        let refused = id != "." && w.closure(&id).contains(".");
        prop_assert_eq!(map.is_err(), refused, "{}", ctx());
        let Ok(map) = map else { continue };

        let mut views: BTreeMap<String, String> = BTreeMap::new();
        for p in repo.view(&id, &mut Vec::new()).into_keys() {
            let own = id != "." && deepest(&w, &id, &p) == id;
            let rel = if own {
                p[prefix(&id).len()..].to_string()
            } else {
                p.clone()
            };
            let got = map.to_view(&p);
            if own && clashes(&w, &id, &rel) {
                prop_assert!(got.is_err(), "{p} -> {got:?} must clash\n{}", ctx());
                continue;
            }
            let v = got.map_err(|e| TestCaseError::fail(format!("{p}: {e}\n{}", ctx())))?;
            prop_assert_eq!(&v, &rel, "to_view {}\n{}", p, ctx());
            let back = map.to_repo(&v);
            prop_assert_eq!(back.ok(), Some(p.clone()), "to_repo {}\n{}", v, ctx());
            prop_assert!(
                views.insert(v.clone(), p.clone()).is_none(),
                "{v}\n{}",
                ctx()
            );
        }

        let dirs: BTreeSet<String> = views
            .keys()
            .flat_map(|v| {
                let parts: Vec<&str> = v.split('/').collect();
                (1..parts.len())
                    .map(|n| parts[..n].join("/"))
                    .collect::<Vec<_>>()
            })
            .collect();
        for d in dirs {
            let included: Vec<String> = w.closure(&id).into_iter().filter(|x| *x != id).collect();
            let keeps = included.iter().any(|x| *x == d || under(x, &d));
            // An own directory that holds an included layer has no repo
            // directory with exactly its paths: refused.
            let own_dir = format!("{}{d}", prefix(&id));
            let refuse = !keeps && included.iter().any(|x| under(x, &own_dir));
            let r = match map.dir_to_repo(&d) {
                Err(_) if refuse => continue,
                Err(e) => return Err(TestCaseError::fail(format!("dir {d}: {e}\n{}", ctx()))),
                Ok(r) if refuse => {
                    return Err(TestCaseError::fail(format!(
                        "dir {d} -> {r} must be refused\n{}",
                        ctx()
                    )));
                }
                Ok(r) => r,
            };
            // `layer rebase <dir>` selects contribution targets: paths of
            // other layers. They are under `r` exactly when their view is
            // under `d`. The own directory of the layer can be under `r` too
            // (`r` is then a parent of it), but no target is there.
            // An own file in a view directory that also holds an included
            // layer (`l0/f` beside `l0/n1/`) is not under `r`: spec §4.6
            // rule 4 does not say if such a shared directory is a clash.
            let shared = w.closure(&id).iter().any(|x| *x != id && under(x, &d));
            for (v, p) in &views {
                let own = id != "." && deepest(&w, &id, p) == id;
                let (in_view, in_repo) = (under(v, &d), under(p, &r));
                let ok = if own {
                    !in_view || in_repo || shared
                } else {
                    in_view == in_repo
                };
                prop_assert!(ok, "dir {d} -> {r}: view {v} is repo {p}\n{}", ctx());
            }
        }
    }
    Ok(())
}

fn apply_explicit(files: &mut Files, p: &explicit::Plan) {
    match &p.content {
        Some(oid) => files.insert(p.tree.clone(), oid.clone()),
        None => files.remove(&p.tree),
    };
    let old = files.get(&p.contrib_file()).map(|s| s.as_bytes().to_vec());
    match p.rewrite_contrib(old.as_deref()).unwrap() {
        Some(b) => files.insert(p.contrib_file(), String::from_utf8(b).unwrap()),
        None => files.remove(&p.contrib_file()),
    };
}

fn records_of(files: &Files, id: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let c: ContribToml = files
        .get(&contrib_of(id))
        .map(|t| toml::from_str(t).unwrap())
        .unwrap_or_default();
    let fmt = |r: &Record| format!("{} {:?} {}", r.path, r.from, r.base);
    (
        c.overrides.iter().map(fmt).collect(),
        c.whiteouts.iter().map(fmt).collect(),
    )
}

/// Override, whiteout, override of one path equals one override, and the
/// view shows the lower content.
fn explicit_cycle(t: &mut Tape) -> Result<(), TestCaseError> {
    let w = gen_world(t);
    let repo = load(&w.files);
    let ids = w.ids();
    let id = ids[t.below(ids.len())].clone();
    let closure = w.closure(&id);
    let targets: Vec<String> = w
        .own_files()
        .into_iter()
        .filter(|(_, o)| *o != id && closure.contains(o))
        .map(|(p, _)| p)
        .collect();
    let Some(p) = t.pick(&targets) else {
        return Ok(());
    };
    let ctx = || format!("layer {id} path {p}\n{}", dump(&w.files));
    let Ok(first) = explicit::plan(&repo, &id, &p, Op::Override) else {
        return Ok(());
    };
    let lower = repo.lower(&id, &p).unwrap().oid.unwrap();
    let mut once = w.files.clone();
    apply_explicit(&mut once, &first);
    let r1 = load(&once);
    prop_assert_eq!(
        view_oids(&r1, &id).get(&p).cloned(),
        Some(lower.clone()),
        "{}",
        ctx()
    );

    let wo = explicit::plan(&r1, &id, &p, Op::Whiteout)
        .map_err(|e| TestCaseError::fail(format!("whiteout: {e}\n{}", ctx())))?;
    let mut files = once.clone();
    apply_explicit(&mut files, &wo);
    let r2 = load(&files);
    prop_assert!(!view_oids(&r2, &id).contains_key(&p), "{}", ctx());

    let again = explicit::plan(&r2, &id, &p, Op::Override)
        .map_err(|e| TestCaseError::fail(format!("override again: {e}\n{}", ctx())))?;
    apply_explicit(&mut files, &again);
    let r3 = load(&files);
    prop_assert_eq!(
        view_oids(&r3, &id).get(&p).cloned(),
        Some(lower.clone()),
        "{}",
        ctx()
    );
    prop_assert_eq!(records_of(&files, &id), records_of(&once, &id), "{}", ctx());
    let strip = |f: &Files| {
        let mut f = f.clone();
        f.remove(&contrib_of(&id));
        f
    };
    prop_assert_eq!(strip(&files), strip(&once), "{}", ctx());
    prop_assert_eq!(errors(&r3), errors(&r1), "{}", ctx());
    Ok(())
}

/// A 3-way merge of whole contents, enough for in-memory blobs.
fn merge3(base: &str, lower: &str, ours: &str) -> String {
    if ours == base || ours == lower {
        lower.to_string()
    } else if lower == base {
        ours.to_string()
    } else {
        format!("<<<<<<< ours\n{ours}\n=======\n{lower}\n>>>>>>> lower\n")
    }
}

fn apply_rebase(files: &mut Files, plan: &rebase::Plan) {
    if plan.steps.is_empty() {
        return;
    }
    for s in &plan.steps {
        if let Action::Merge {
            base, lower, ours, ..
        } = &s.action
        {
            files.insert(s.tree.clone(), merge3(base, lower, ours));
        }
    }
    let old = files[&plan.contrib_file()].clone();
    let new = plan.rewrite_contrib(old.as_bytes()).unwrap();
    files.insert(plan.contrib_file(), String::from_utf8(new).unwrap());
}

/// Make some contributions stale: change the file of an owner, change the
/// content of a contribution, or drop a contribution.
fn make_stale(w: &mut World, t: &mut Tape) {
    for _ in 0..1 + t.below(3) {
        match t.below(4) {
            // Change the lower content of a record.
            3 => {
                let recs: Vec<(String, String)> = w
                    .records
                    .iter()
                    .flat_map(|(l, c)| {
                        c.overrides
                            .iter()
                            .chain(&c.whiteouts)
                            .map(move |r| (l.clone(), r.path.clone()))
                    })
                    .collect();
                let Some((l, p)) = t.pick(&recs) else {
                    continue;
                };
                let c = w.fresh("changed");
                match w.lower(&l, &p) {
                    (_, None) => {}
                    (src, Some(_)) if w.owner(&p).as_deref() == Some(&src) => {
                        w.files.insert(p, c);
                    }
                    (src, Some(_)) => {
                        w.files.insert(tree_of(&src, &p), c);
                    }
                }
            }
            0 => {
                if let Some((p, _)) = t.pick(&w.own_files()) {
                    let c = w.fresh("changed");
                    w.files.insert(p, c);
                }
            }
            1 => {
                let trees: Vec<(String, String)> = w
                    .contribs
                    .iter()
                    .flat_map(|(p, cs)| {
                        cs.iter()
                            .filter(|(_, c)| c.is_some())
                            .map(move |(l, _)| (l.clone(), p.clone()))
                    })
                    .collect();
                if let Some((l, p)) = t.pick(&trees) {
                    let c = w.fresh("changed");
                    w.files.insert(tree_of(&l, &p), c);
                }
            }
            _ => {
                let all: Vec<(String, String)> = w
                    .contribs
                    .iter()
                    .flat_map(|(p, cs)| cs.iter().map(move |(l, _)| (l.clone(), p.clone())))
                    .collect();
                let Some((l, p)) = t.pick(&all) else { continue };
                w.files.remove(&tree_of(&l, &p));
                if let Some(c) = w.records.get_mut(&l) {
                    c.overrides.retain(|r| r.path != p);
                    c.whiteouts.retain(|r| r.path != p);
                    if c.is_empty() {
                        w.files.remove(&contrib_of(&l));
                    } else {
                        w.files.insert(contrib_of(&l), toml::to_string(c).unwrap());
                    }
                }
                w.contribs.get_mut(&p).unwrap().retain(|(x, _)| *x != l);
            }
        }
    }
}

/// A fresh repo needs no rebase. After a rebase of each layer, bottom-up,
/// a second rebase does nothing, and only the reported cases stay stale.
fn rebase_idempotence(t: &mut Tape) -> Result<(), TestCaseError> {
    let mut w = gen_world(t);
    let repo = load(&w.files);
    for id in w.ids() {
        let plan = rebase::plan(&repo, &id, &[], true).unwrap();
        prop_assert!(
            plan.steps.is_empty() && plan.skipped.is_empty(),
            "fresh {id}: {plan:?}\n{}",
            dump(&w.files)
        );
    }

    make_stale(&mut w, t);
    let accept = t.chance(50);
    let start = w.files.clone();
    let ctx = |files: &Files| {
        format!(
            "accept {accept}\nstart {}\nnow {}",
            dump(&start),
            dump(files)
        )
    };
    let mut files = w.files.clone();
    let mut skipped = BTreeSet::new();
    for id in w.ids() {
        let repo = load(&files);
        let plan = rebase::plan(&repo, &id, &[], accept).unwrap();
        skipped.extend(
            plan.skipped
                .iter()
                .map(|d| (d.layer.clone(), d.path.clone())),
        );
        apply_rebase(&mut files, &plan);
        let again = rebase::plan(&load(&files), &id, &[], accept).unwrap();
        prop_assert!(again.steps.is_empty(), "{id}: {again:?}\n{}", ctx(&files));
        prop_assert_eq!(&again.skipped, &plan.skipped, "{}", ctx(&files));
    }
    let repo = load(&files);
    for id in w.ids() {
        let again = rebase::plan(&repo, &id, &[], accept).unwrap();
        prop_assert!(again.steps.is_empty(), "{id}: {again:?}\n{}", ctx(&files));
    }
    for d in repo.check() {
        let ok = match d.code {
            "W1" => skipped.contains(&(d.layer.clone(), d.path.clone())),
            "E7" => true,
            _ => false,
        };
        prop_assert!(ok, "after rebase: {d}\n{}", ctx(&files));
    }
    Ok(())
}

fn config(cases: u32) -> ProptestConfig {
    ProptestConfig {
        // PROPTEST_CASES=<n> runs a deeper search.
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(cases),
        failure_persistence: None,
        max_shrink_iters: 20_000,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config(256))]

    #[test]
    fn prop_check_stability(data in tape()) {
        check_stability(&mut Tape::new(data))?;
    }

    #[test]
    fn prop_writeback_roundtrip(data in tape()) {
        writeback_roundtrip(&mut Tape::new(data))?;
    }

    #[test]
    fn prop_no_edit_identity(data in tape()) {
        no_edit_identity(&mut Tape::new(data))?;
    }

    #[test]
    fn prop_remap_bijection(data in tape()) {
        remap_bijection(&mut Tape::new(data))?;
    }

    #[test]
    fn prop_explicit_cycle(data in tape()) {
        explicit_cycle(&mut Tape::new(data))?;
    }

    #[test]
    fn prop_rebase_idempotence(data in tape()) {
        rebase_idempotence(&mut Tape::new(data))?;
    }
}
