//! Random command sequences against a real layer workspace. Each case
//! makes a workspace for a random layer of the fixture (remap on or off),
//! then runs 20-40 random steps: edits through the view, refused edits,
//! `layer-override`, `layer-whiteout`, `layer-restore`, `LAYER.toml`
//! changes, `new`, `edit`, `undo` and rebases with and without conflicts.
//! After each step, with `JJ_LAYER_VERIFY_VIEW=1`:
//!
//! - the disk equals the view of `@` (refused edits not yet restored
//!   aside), built here from the Git objects with the `layer` model;
//! - `layer check` of `@` has no new error, except the expected ones;
//! - no commit contains a refused edit.
//!
//! The oracle for an edit is `layer::writeback::write_back` on the tree
//! of `@`; for `layer-override` and `layer-whiteout` it is
//! `layer::explicit::plan`. So the test checks the working copy (the
//! incremental view, the small write-back, the disk), not these rules.
//!
//! - `JJ_LAYER_SEQ_SEED=<n>,<m>`: run these seeds only.
//! - `JJ_LAYER_SEQ_CASES=<n>`: run seeds 1..=n (default: a fixed set).
//! - `JJ_LAYER_SEQ_SKIP=<i>,<j>`: skip these steps (to shrink by hand;
//!   each step has its own random stream, so the others stay close).
//! - `JJ_LAYER_SEQ_KEEP=1`: keep the directory of a failed case.
//! - `JJ_LAYER_SEQ_VERBOSE=1`: print the steps of each case that passes.

mod common;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Command, Output, Stdio};
use std::rc::Rc;

use common::{Ws, disk};
use layer::explicit::{self, Op};
use layer::git::{CatFile, Git};
use layer::model::{Blobs, ContribToml, Entry, Kind, LAYER_FILE, LayerToml, Record, Repo, prefix};
use layer::remap::Remap;
use layer::writeback::{Change, contrib_file, tree_path, write_back};

const LAYERS: [&str; 4] = ["core", "platform", "platform/web", "product"];

/// Content of each edit that the oracle refuses. No commit may contain it.
const MARK: &str = "refused-edit";

/// Default seeds, split over the tests below so that they run in parallel.
const SEEDS: [u64; 4] = [1, 2, 3, 4];
const SPLIT: u64 = 4;

/// splitmix64: a small deterministic generator, no crate needed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.next() % den < num
    }

    fn pick<T: Clone>(&mut self, v: &[T]) -> Option<T> {
        (!v.is_empty()).then(|| v[self.below(v.len())].clone())
    }
}

/// `@` as the model sees it.
struct State {
    commit: String,
    repo: Repo,
    blobs: CatFile,
    /// Repo view path -> entry.
    view: BTreeMap<String, Entry>,
    map: Remap,
    writable: BTreeSet<String>,
}

impl State {
    fn text(&mut self, oid: &str) -> String {
        String::from_utf8(self.blobs.read(oid).unwrap()).unwrap()
    }

    fn view_path(&self, repo_view: &str) -> Option<String> {
        self.map.to_view(repo_view).ok()
    }

    /// View paths of entries that match `f`.
    fn shown(&self, f: impl Fn(&str, &Entry) -> bool) -> Vec<String> {
        self.view
            .iter()
            .filter(|(p, e)| f(p, e))
            .filter_map(|(p, _)| self.view_path(p))
            .collect()
    }
}

/// What a step expects, for the checks after it.
#[derive(Default)]
struct Out {
    /// `@` changed: a check-out put back the view at refused edits.
    checkout: bool,
    /// A `LAYER.toml` changed: new `layer check` errors are expected.
    metadata: bool,
    /// Repo paths deleted by allowed edits: an error of another layer at
    /// one of them is expected (for example E5 for its whiteout).
    deleted: Vec<String>,
    /// View path -> content that the view of `@` must show.
    expect: Vec<(String, String)>,
    /// View paths that the view of `@` must not show.
    absent: Vec<String>,
}

/// One edit on disk: new content, or delete.
type Act = Option<String>;

struct Case {
    ws: Ws,
    layer: String,
    remap: bool,
    rng: Rng,
    /// Step number, for unique contents.
    n: usize,
    /// Commands run, for `JJ_TIMESTAMP`.
    clock: std::cell::Cell<u32>,
    log: Rc<RefCell<Vec<String>>>,
    /// Refused edits still on disk: view path -> disk content.
    pending: BTreeMap<String, Act>,
    /// `layer check` errors seen as expected, "code layer path".
    allowed: BTreeSet<String>,
    /// Commits of `@` after each step, in order.
    commits: Vec<String>,
    /// The sparse pattern of the workspace: one view directory, or all.
    sparse: Option<String>,
    /// Lists removed from a `LAYER.toml`, to put back later.
    saved: BTreeMap<(String, &'static str), Vec<String>>,
}

fn oid(content: &str) -> String {
    let mut child = Command::new("git")
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(content.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn toml_text(c: &LayerToml) -> String {
    let mut s = String::new();
    for (k, v) in [
        ("include", &c.include),
        ("readonly", &c.readonly),
        ("owners", &c.owners),
        ("slots", &c.slots),
        ("dropins", &c.dropins),
        ("sealed", &c.sealed),
    ] {
        if k == "include" || !v.is_empty() {
            let items: Vec<String> = v.iter().map(|x| format!("{x:?}")).collect();
            s.push_str(&format!("{k} = [{}]\n", items.join(", ")));
        }
    }
    s
}

/// Step kinds and their weights.
const KINDS: &[(&str, usize)] = &[
    ("edit-own", 10),
    ("create-own", 6),
    ("delete-own", 4),
    ("edit-contrib", 6),
    ("delete-contrib", 4),
    ("revert-override", 3),
    ("new-dropin", 3),
    ("recreate-whiteout", 3),
    ("refused", 8),
    ("mixed", 5),
    ("override", 6),
    ("whiteout", 5),
    ("layer-toml-view", 3),
    ("layer-toml-full", 3),
    ("new", 5),
    ("edit-earlier", 4),
    ("undo", 4),
    ("conflict-rebase", 4),
    ("rebase-lower", 3),
    ("chmod", 4),
    ("file-to-dir", 2),
    ("rm-dir", 3),
    ("rewrite", 4),
    ("contrib-full", 4),
    ("sparse", 3),
    ("clone", 2),
];

impl Case {
    fn say(&self, text: String) {
        self.log.borrow_mut().push(text);
    }

    fn dir(&self) -> std::path::PathBuf {
        self.ws.dir()
    }

    /// Each command gets its own commit timestamp. Else the same edit
    /// again after `jj undo`, in the same second, makes a commit that
    /// already exists, and jj fails ("Newly-created commit ... already
    /// exists"), also with the stock working copy.
    fn jj(&self, args: &[&str]) -> Output {
        let t = self.clock.get() + 1;
        self.clock.set(t);
        let ts = format!(
            "2030-01-01T{:02}:{:02}:{:02}Z",
            t / 3600,
            t / 60 % 60,
            t % 60
        );
        self.ws.jj_env(&self.dir(), args, &[("JJ_TIMESTAMP", ts)])
    }

    /// Run a jj command in the workspace; it must succeed without an
    /// internal error. Returns stdout and stderr.
    fn run(&self, args: &[&str]) -> (String, String) {
        let out = self.jj(args);
        let err = stderr(&out);
        assert!(out.status.success(), "jj {args:?} failed: {err}");
        assert_clean(&err, args);
        (String::from_utf8(out.stdout).unwrap(), err)
    }

    fn mono(&self, args: &[&str]) -> String {
        self.ws.ok(&self.ws.mono(), args)
    }

    fn commit_of(&self, rev: &str) -> Vec<String> {
        let (out, _) = self.run(&["log", "--no-graph", "-r", rev, "-T", "commit_id ++ \"\\n\""]);
        out.lines().map(str::to_string).collect()
    }

    /// Mode of each file of `commit`.
    fn modes(&self, commit: &str) -> BTreeMap<String, String> {
        let store = Git::new(self.ws.tmp.path().join("mono/.jj/repo/store/git"));
        let out = store.run(&["ls-tree", "-r", commit]).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .filter_map(|l| {
                let (meta, path) = l.split_once('\t')?;
                Some((path.to_string(), meta.split(' ').next()?.to_string()))
            })
            .collect()
    }

    /// Load `@` (this snapshots).
    fn state(&self) -> State {
        let commit = self.commit_of("@").remove(0);
        self.load(commit)
    }

    fn load(&self, commit: String) -> State {
        let git = Git::new(self.ws.tmp.path().join("mono/.jj/repo/store/git"));
        let files = git.ls_tree(&commit).unwrap();
        let mut blobs = git.cat_file().unwrap();
        let mut repo = Repo::load(files, &mut blobs).unwrap();
        repo.load_contribs(&mut blobs).unwrap();
        let view = repo.view(&self.layer, &mut Vec::new());
        let map = if self.remap && repo.layers.contains_key(&self.layer) {
            Remap::new(&repo, &self.layer).unwrap()
        } else {
            Remap::identity()
        };
        let writable = repo.writable(&self.layer);
        State {
            commit,
            repo,
            blobs,
            view,
            map,
            writable,
        }
    }

    /// Run one random step.
    fn step(&mut self) -> Out {
        let mut st = self.state();
        let total: usize = KINDS.iter().map(|(_, w)| w).sum();
        loop {
            let mut r = self.rng.below(total);
            let kind = KINDS
                .iter()
                .find(|(_, w)| {
                    if r < *w {
                        return true;
                    }
                    r -= w;
                    false
                })
                .unwrap()
                .0;
            if let Some(out) = self.try_kind(kind, &mut st) {
                return out;
            }
        }
    }

    /// Paths that a new edit must not touch: pending refused edits.
    fn free(&self, v: &[String]) -> Vec<String> {
        v.iter()
            .filter(|p| !self.pending.contains_key(*p) && self.in_sparse(p))
            .cloned()
            .collect()
    }

    /// Whether view path `v` is in the sparse patterns.
    fn in_sparse(&self, v: &str) -> bool {
        self.sparse
            .as_ref()
            .is_none_or(|d| v == d || v.starts_with(&format!("{d}/")))
    }

    fn content(&self, i: usize) -> String {
        format!("e{}-{i}\n", self.n)
    }

    /// One edit of `kind`, or `None` if it has no candidate.
    fn pick_edit(&mut self, kind: &str, st: &mut State) -> Option<(String, Act)> {
        let layer = self.layer.clone();
        let w = st.writable.clone();
        let is_meta = |p: &str| p.ends_with(LAYER_FILE);
        let c = self.content(0);
        match kind {
            "edit-own" | "delete-own" => {
                let v = self.free(
                    &st.shown(|p, e| e.kind == Kind::Own && w.contains(&e.source) && !is_meta(p)),
                );
                let v = self.rng.pick(&v)?;
                Some((v, (kind == "edit-own").then_some(c)))
            }
            "create-own" => {
                let ids: Vec<String> = w.iter().cloned().collect();
                let id = self.rng.pick(&ids)?;
                let sub = match self.rng.below(3) {
                    0 => String::new(),
                    k => format!("d{k}/"),
                };
                let p = format!("{}{sub}new{}.txt", prefix(&id), self.n);
                Some((st.view_path(&p)?, Some(c)))
            }
            "edit-contrib" | "delete-contrib" => {
                let v = self.free(&st.shown(|_, e| e.kind != Kind::Own));
                let v = self.rng.pick(&v)?;
                Some((v, (kind == "edit-contrib").then_some(c)))
            }
            "revert-override" => {
                // Back to the lower content, with no other contribution.
                let repo = &st.repo;
                let closure = repo.closure(&layer);
                let cands: Vec<String> = st
                    .view
                    .iter()
                    .filter(|(p, e)| {
                        e.kind == Kind::Override
                            && repo.files.contains_key(*p)
                            && closure
                                .iter()
                                .filter(|l| {
                                    repo.layers[*l].contribs.iter().any(|c| c.target == **p)
                                })
                                .count()
                                == 1
                    })
                    .map(|(p, _)| p.clone())
                    .collect();
                let p = self.rng.pick(&cands)?;
                let v = st.view_path(&p)?;
                if self.pending.contains_key(&v) {
                    return None;
                }
                let lower = st.repo.files[&p].clone();
                Some((v, Some(st.text(&lower))))
            }
            "new-dropin" => {
                let mut dirs = Vec::new();
                for id in st.repo.closure(&layer) {
                    if *id != layer {
                        dirs.extend(st.repo.layers[id].cfg.dropins.iter().cloned());
                    }
                }
                let d = self.rng.pick(&dirs)?;
                Some((st.view_path(&format!("{d}/n{}.conf", self.n))?, Some(c)))
            }
            "recreate-whiteout" => {
                let gone: Vec<String> = st
                    .repo
                    .winners(&layer, &mut Vec::new())
                    .into_iter()
                    .filter(|(_, (_, c))| c.kind == Kind::Whiteout)
                    .filter_map(|(p, _)| st.view_path(p))
                    .collect();
                let v = self.rng.pick(&self.free(&gone))?;
                Some((v, Some(c)))
            }
            "refused" => {
                let ro: Vec<String> = st
                    .repo
                    .closure(&layer)
                    .iter()
                    .filter(|l| !w.contains(*l))
                    .cloned()
                    .collect();
                match self.rng.below(5) {
                    // Edit or delete a file of a read-only layer.
                    0 | 1 => {
                        let v = self.free(&st.shown(|_, e| !w.contains(&e.source)));
                        let v = self.rng.pick(&v)?;
                        Some((v, (self.rng.chance(2, 3)).then_some(c)))
                    }
                    // A new file in a read-only layer (E4).
                    2 => {
                        let id = self.rng.pick(&ro)?;
                        let p = format!("{}refused{}.txt", prefix(&id), self.n);
                        Some((st.view_path(&p)?, Some(c)))
                    }
                    // A path under `.layer/` of the own layer (E9).
                    3 => {
                        let p = format!("{}.layer/x{}.txt", prefix(&layer), self.n);
                        Some((st.view_path(&p)?, Some(c)))
                    }
                    // A path outside the closure (E1).
                    _ => Some((format!("outside/x{}.txt", self.n), Some(c))),
                }
            }
            _ => unreachable!("{kind}"),
        }
    }

    fn try_kind(&mut self, kind: &str, st: &mut State) -> Option<Out> {
        match kind {
            "mixed" => {
                let kinds = [
                    "edit-own",
                    "create-own",
                    "delete-own",
                    "edit-contrib",
                    "delete-contrib",
                    "refused",
                    "new-dropin",
                ];
                let mut acts: BTreeMap<String, Act> = BTreeMap::new();
                for i in 0..2 + self.rng.below(2) {
                    let k = self.rng.pick(&kinds).unwrap();
                    if let Some((v, a)) = self.pick_edit(k, st) {
                        acts.insert(v, a.map(|_| self.content(i)));
                    }
                }
                if acts.len() < 2 {
                    return None;
                }
                self.writes(kind, st, acts, false)
            }
            "override" | "whiteout" => self.explicit(kind, st),
            "layer-toml-view" => self.layer_toml_view(st),
            "layer-toml-full" => self.layer_toml_full(st),
            "new" => {
                let args: &[&str] = match self.rng.below(3) {
                    0 => &["new"],
                    1 => &["commit", "-m", "step"],
                    _ => &["new", "@-"],
                };
                if args == ["new", "@-"] && !self.allow_parent_errors() {
                    return None;
                }
                self.say(format!("jj {}", args.join(" ")));
                self.run(args);
                Some(Out {
                    checkout: true,
                    ..Out::default()
                })
            }
            "edit-earlier" => {
                let cands: Vec<String> = self
                    .commits
                    .iter()
                    .filter(|c| **c != st.commit)
                    .cloned()
                    .collect();
                let c = self.rng.pick(&cands)?;
                let rev = format!("{c} & mutable() & ~conflicts()");
                if self.commit_of(&rev).is_empty() {
                    return None;
                }
                let i = self.commits.iter().position(|x| *x == c).unwrap();
                self.say(format!("jj edit <commit after step {i}>"));
                self.run(&["edit", &c]);
                Some(Out {
                    checkout: true,
                    ..Out::default()
                })
            }
            "undo" => {
                self.say("jj undo".into());
                let out = self.jj(&["undo"]);
                let err = stderr(&out);
                if !out.status.success() {
                    // jj undoes only operations of this workspace.
                    assert!(err.contains("Refusing to undo operation"), "jj undo: {err}");
                    self.say("(refused: an operation of another workspace)".into());
                    return Some(Out::default());
                }
                assert_clean(&err, &["undo"]);
                self.fix_conflicts(st);
                Some(Out::default())
            }
            "conflict-rebase" => self.conflict_rebase(st),
            "chmod" => self.chmod(st),
            "file-to-dir" => self.file_to_dir(st),
            "rm-dir" => self.rm_dir(st),
            "rewrite" => self.rewrite(),
            "contrib-full" => self.contrib_full(st),
            "sparse" => self.set_sparse(st),
            "clone" => self.clone_ws(),
            "rebase-lower" => self.rebase_lower(st),
            _ => {
                let (v, a) = self.pick_edit(kind, st)?;
                self.writes(kind, st, BTreeMap::from([(v, a)]), false)
            }
        }
    }

    /// The view paths that the working copy must refuse when the disk has
    /// `acts` (plus the pending refused edits): `write_back` on `@`, with
    /// the same split as the working copy (allowed edits land on their
    /// own if they map cleanly without the refused ones). A pending edit
    /// that `acts` does not touch stays refused, even if the rules allow
    /// it now.
    fn predict(&self, st: &mut State, acts: &BTreeMap<String, Act>) -> BTreeSet<String> {
        let mut refused = BTreeSet::new();
        let mut changes = BTreeMap::new();
        let mut back = BTreeMap::new();
        let mut sticky = BTreeSet::new();
        for (v, a) in self.pending.iter().chain(acts) {
            match st.map.to_repo(v) {
                Ok(r) => {
                    let change = match a {
                        Some(c) => Change::Put(oid(c)),
                        None => Change::Delete,
                    };
                    changes.insert(r.clone(), change);
                    if acts.contains_key(v) {
                        sticky.remove(&r);
                    } else {
                        sticky.insert(r.clone());
                    }
                    back.insert(r, v.clone());
                }
                Err(_) => {
                    refused.insert(v.clone());
                }
            }
        }
        let layer = &self.layer;
        let plan = write_back(&st.repo, layer, &changes, &mut st.blobs).unwrap();
        let mut r: BTreeSet<String> = plan.refused.iter().map(|d| d.path.clone()).collect();
        r.extend(sticky);
        if !r.is_empty() {
            let allowed: BTreeMap<String, Change> = changes
                .iter()
                .filter(|(p, _)| !r.contains(*p))
                .map(|(p, c)| (p.clone(), c.clone()))
                .collect();
            let plan = write_back(&st.repo, layer, &allowed, &mut st.blobs).unwrap();
            if !plan.refused.is_empty() || !r.iter().all(|p| changes.contains_key(p)) {
                r = changes.keys().cloned().collect();
            }
        }
        refused.extend(r.iter().map(|p| back[p].clone()));
        refused
    }

    fn put_disk(&self, v: &str, a: &Act) {
        let p = self.dir().join(v);
        match a {
            Some(c) => {
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, c).unwrap();
            }
            None => {
                let _ = fs::remove_file(&p);
                // Remove empty parents, as `rm -r` would: a file can take
                // the place of the directory.
                let root = self.dir();
                let mut dir = p.parent();
                while let Some(d) = dir.filter(|d| *d != root) {
                    if fs::remove_dir(d).is_err() {
                        break;
                    }
                    dir = d.parent();
                }
            }
        }
    }

    /// Edit the disk, snapshot, and check the refusals against the oracle.
    /// A refused edit gets the `MARK` content.
    fn writes(
        &mut self,
        kind: &str,
        st: &mut State,
        mut acts: BTreeMap<String, Act>,
        metadata: bool,
    ) -> Option<Out> {
        // Paths outside the sparse patterns are not on disk.
        if acts.keys().any(|v| !self.in_sparse(v)) {
            return None;
        }
        // A file on disk where a write needs a directory, and the step
        // does not delete it.
        for v in acts.iter().filter(|(_, a)| a.is_some()).map(|(v, _)| v) {
            let mut d = v.as_str();
            while let Some((parent, _)) = d.rsplit_once('/') {
                let deleted = matches!(acts.get(parent), Some(None));
                if self.dir().join(parent).is_file() && !deleted {
                    return None;
                }
                d = parent;
            }
        }
        let first = self.predict(st, &acts);
        for (v, a) in acts.iter_mut() {
            if first.contains(v)
                && let Some(c) = a
            {
                *c = format!("{MARK} {c}");
            }
        }
        let refused = self.predict(st, &acts);
        let shown: Vec<String> = acts
            .iter()
            .map(|(v, a)| match a {
                Some(c) => format!("write {v} = {:?}", c.trim_end()),
                None => format!("rm {v}"),
            })
            .collect();
        self.say(format!("{kind}: {}", shown.join("; ")));
        // Deletes first: a file can replace a directory.
        for (v, a) in acts.iter().filter(|(_, a)| a.is_none()) {
            self.put_disk(v, a);
        }
        for (v, a) in acts.iter().filter(|(_, a)| a.is_some()) {
            self.put_disk(v, a);
        }
        let (_, err) = self.run(&["status"]);
        let warned = err.contains("refused these edits");
        if refused.is_empty() {
            assert!(!warned, "no refusal expected: {err}");
        } else {
            assert!(warned, "refusals of {refused:?} expected: {err}");
            for v in &refused {
                assert!(err.contains(&format!(" {v}: ")), "{v} not refused: {err}");
            }
        }
        let mut out = Out {
            metadata,
            ..Out::default()
        };
        for (v, a) in acts {
            if refused.contains(&v) {
                self.pending.insert(v, a);
                continue;
            }
            match a {
                Some(c) => out.expect.push((v, c)),
                None => {
                    if let Ok(r) = st.map.to_repo(&v) {
                        out.deleted.push(r);
                    }
                }
            }
        }
        if !self.pending.is_empty() && self.rng.chance(1, 2) {
            self.restore();
        }
        Some(out)
    }

    /// `jj layer-restore`, of all refused edits or of some.
    fn restore(&mut self) {
        let all: Vec<String> = self.pending.keys().cloned().collect();
        let paths: Vec<String> = if self.rng.chance(1, 2) {
            Vec::new()
        } else {
            all.iter()
                .filter(|_| self.rng.chance(1, 2))
                .cloned()
                .collect()
        };
        let restored = if paths.is_empty() { all } else { paths.clone() };
        self.say(format!("jj layer-restore {}", paths.join(" ")));
        let mut args = vec!["layer-restore"];
        args.extend(paths.iter().map(String::as_str));
        let (_, err) = self.run(&args);
        for v in &restored {
            assert!(err.contains(&format!("Restored {v}\n")), "{v}: {err}");
            let a = self.pending.remove(v).unwrap();
            self.check_copy(v, &a);
        }
    }

    /// A refused edit that the view replaced has a copy in `refused/`.
    fn check_copy(&self, v: &str, a: &Act) {
        if let Some(c) = a {
            let copy = self.dir().join(".jj/working_copy/refused").join(v);
            assert_eq!(
                fs::read_to_string(&copy).ok().as_ref(),
                Some(c),
                "copy of {v}"
            );
        }
    }

    /// Put back all refused edits (before a sparse change).
    fn restore_all(&mut self) {
        while !self.pending.is_empty() {
            self.restore();
        }
    }

    fn explicit(&mut self, kind: &str, st: &mut State) -> Option<Out> {
        let layer = self.layer.clone();
        let op = if kind == "override" {
            Op::Override
        } else {
            Op::Whiteout
        };
        let mut cands: Vec<String> = st
            .view
            .keys()
            .filter(|p| st.repo.owner(p) != Some(layer.as_str()))
            .cloned()
            .collect();
        if cands.is_empty() || self.rng.chance(1, 5) {
            // Any view path, or a path that is not there.
            cands = st.view.keys().cloned().collect();
            cands.push(format!("{}gone{}.txt", prefix(&layer), self.n));
            if let Some(id) = st.repo.closure(&layer).iter().find(|l| **l != layer) {
                cands.push(format!("{}gone{}.txt", prefix(id), self.n));
            }
        }
        let p = self.rng.pick(&cands)?;
        let v = st.view_path(&p)?;
        let mut plan = explicit::plan(&st.repo, &layer, &p, op);
        // The command refuses to rewrite an invalid `contrib.toml`.
        if let Some(blob) = st.repo.files.get(&contrib_file(&layer)).cloned()
            && toml::from_str::<ContribToml>(&st.text(&blob)).is_err()
        {
            plan = Err(anyhow::anyhow!("invalid contrib.toml"));
        }
        self.say(format!(
            "jj layer-{kind} {v} (expect {})",
            if plan.is_ok() { "ok" } else { "refusal" }
        ));
        let out = self.jj(&[&format!("layer-{kind}"), &v]);
        let err = stderr(&out);
        let mut res = Out::default();
        match plan {
            Ok(plan) => {
                assert!(out.status.success(), "layer-{kind} {v}: {err}");
                assert_clean(&err, &[kind, &v]);
                res.checkout = true;
                match plan.content {
                    Some(blob) => res.expect.push((v, st.text(&blob))),
                    None => res.absent.push(v),
                }
            }
            Err(_) => {
                assert_eq!(out.status.code(), Some(1), "layer-{kind} {v}: {err}");
                assert!(!err.contains("Internal error") && !err.contains("JJ_LAYER_VERIFY_VIEW"));
                assert_eq!(
                    self.commit_of("@"),
                    std::slice::from_ref(&st.commit),
                    "a refusal changed @"
                );
            }
        }
        Some(res)
    }

    /// Change a list of `c` at random. `None` if nothing to change.
    fn change_toml(&mut self, id: &str, c: &mut LayerToml, full: bool) -> Option<String> {
        let n = self.n;
        let choice = self.rng.below(if full { 4 } else { 3 });
        let dropins = !c.dropins.is_empty() || self.saved.contains_key(&(id.into(), "dropins"));
        let mut toggle = |field: &'static str, list: &mut Vec<String>| -> Option<String> {
            let key = (id.to_string(), field);
            if !list.is_empty() {
                self.saved.insert(key, std::mem::take(list));
                Some(format!("remove {field}"))
            } else {
                *list = self.saved.remove(&key)?;
                Some(format!("put back {field}"))
            }
        };
        match choice {
            0 => {
                c.owners = vec![format!("@team{n}")];
                Some(format!("owners = @team{n}"))
            }
            1 if !c.include.is_empty() => {
                if c.readonly.is_empty() {
                    c.readonly = c.include.clone();
                    Some("readonly = include".into())
                } else {
                    c.readonly.clear();
                    Some("readonly = []".into())
                }
            }
            2 => {
                // readonly must stay a part of include.
                let d = toggle("include", &mut c.include)?;
                let _ = toggle("readonly", &mut c.readonly);
                Some(d)
            }
            3 if dropins => toggle("dropins", &mut c.dropins),
            3 => toggle("slots", &mut c.slots),
            _ => None,
        }
    }

    /// A file becomes a directory, or a directory becomes a file.
    fn file_to_dir(&mut self, st: &mut State) -> Option<Out> {
        let own = self.free(&st.shown(|p, e| {
            e.kind == Kind::Own && st.writable.contains(&e.source) && !p.ends_with(LAYER_FILE)
        }));
        let all = st.shown(|_, _| true);
        let v = self.rng.pick(&own)?;
        let mut acts = BTreeMap::new();
        match v.rsplit_once('/').filter(|_| self.rng.chance(1, 2)) {
            Some((d, _)) => {
                let d = d.to_string();
                let under: Vec<&String> = all
                    .iter()
                    .filter(|x| x.starts_with(&format!("{d}/")))
                    .collect();
                if under.iter().any(|x| !own.contains(x)) {
                    return None;
                }
                for x in under {
                    acts.insert(x.clone(), None);
                }
                acts.insert(d, Some(self.content(0)));
            }
            None => {
                acts.insert(v.clone(), None);
                acts.insert(format!("{v}/inner{}.txt", self.n), Some(self.content(1)));
            }
        }
        self.writes("file-to-dir", st, acts, false)
    }

    /// `rm -r` of a directory of the view: allowed and refused deletes in
    /// one snapshot.
    fn rm_dir(&mut self, st: &mut State) -> Option<Out> {
        let mut dirs = BTreeSet::new();
        for v in st.shown(|_, _| true) {
            let mut d = v.as_str();
            while let Some((parent, _)) = d.rsplit_once('/') {
                dirs.insert(parent.to_string());
                d = parent;
            }
        }
        let dirs: Vec<String> = dirs.into_iter().collect();
        let d = self.rng.pick(&dirs)?;
        let acts: BTreeMap<String, Act> = self
            .free(&st.shown(|_, _| true))
            .into_iter()
            .filter(|x| x.starts_with(&format!("{d}/")))
            .map(|x| (x, None))
            .collect();
        if acts.is_empty()
            || acts
                .keys()
                .any(|x| self.pending.keys().any(|p| p.starts_with(x.as_str())))
        {
            return None;
        }
        // A removed `LAYER.toml` changes the closure. Refused edits on disk
        // stay refused (`predict`).
        let metadata = acts.keys().any(|x| x.ends_with(LAYER_FILE));
        self.writes(&format!("rm-dir {d}"), st, acts, metadata)
    }

    /// The errors of the one parent of `@` are expected: it can be a
    /// commit from `mono` with errors of its own (`mono_commit`). False if
    /// `@` has more than one parent.
    fn allow_parent_errors(&mut self) -> bool {
        let parents = self.commit_of("@-");
        let [parent] = parents.as_slice() else {
            return false;
        };
        let st = self.load(parent.clone());
        for d in st.repo.check().iter().filter(|d| d.is_error()) {
            self.allowed
                .insert(format!("{} {} {}", d.code, d.layer, d.path));
        }
        true
    }

    /// `jj abandon`, `jj squash`, `jj restore`, `jj restore --from`.
    fn rewrite(&mut self) -> Option<Out> {
        let args: Vec<String> = match self.rng.below(4) {
            // `@` gets the tree of its parent.
            0 => {
                self.allow_parent_errors();
                vec!["abandon".into()]
            }
            1 => {
                if self.commit_of("@- & mutable()").len() != 1 {
                    return None;
                }
                vec!["squash".into()]
            }
            2 => {
                self.allow_parent_errors();
                vec!["restore".into()]
            }
            _ => {
                let c = self.rng.pick(&self.commits.clone())?;
                if self.commit_of(&format!("{c} & ~conflicts()")).is_empty() {
                    return None;
                }
                vec!["restore".into(), "--from".into(), c]
            }
        };
        let shown = match args.get(2) {
            Some(c) => {
                let i = self.commits.iter().position(|x| x == c).unwrap();
                format!("jj restore --from <commit after step {i}>")
            }
            None => format!("jj {}", args.join(" ")),
        };
        self.say(shown);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args);
        Some(Out::default())
    }

    /// `jj sparse set` to one directory of the view, or `jj sparse reset`.
    fn set_sparse(&mut self, st: &mut State) -> Option<Out> {
        let mut dirs = BTreeSet::new();
        for v in st.shown(|_, _| true) {
            if let Some((d, _)) = v.split_once('/') {
                dirs.insert(d.to_string());
            }
        }
        let dirs: Vec<String> = dirs.into_iter().collect();
        self.restore_all();
        match &self.sparse {
            Some(_) if self.rng.chance(1, 2) => {
                self.say("jj sparse reset".into());
                self.run(&["sparse", "reset"]);
                self.sparse = None;
            }
            _ => {
                let d = self.rng.pick(&dirs)?;
                self.say(format!("jj sparse set --clear --add {d}"));
                self.run(&["sparse", "set", "--clear", "--add", &d]);
                self.sparse = Some(d);
            }
        }
        Some(Out::default())
    }

    /// `jj layer-add --from .`: the new workspace shows the view of its
    /// `@`, from a clone of the files or a check-out.
    fn clone_ws(&mut self) -> Option<Out> {
        let name: &'static str = Box::leak(format!("clone{}", self.n).into_boxed_str());
        self.say(format!("jj layer-add ../{name} --from ."));
        self.run(&["layer-add", &format!("../{name}"), "--from", "."]);
        let main = self.ws.name.replace(name);
        // The clone keeps the sparse patterns of the source. Its `@` is on
        // the parents of the source `@`, which can have errors of their
        // own (a commit from `mono`).
        let pending = std::mem::take(&mut self.pending);
        let commits = self.commits.clone();
        self.check(&Out {
            metadata: true,
            ..Out::default()
        });
        self.ws.name.set(main);
        self.commits = commits;
        self.pending = pending;
        Some(Out::default())
    }

    /// Flip the executable bit of a file whose edit is allowed.
    fn chmod(&mut self, st: &mut State) -> Option<Out> {
        let files = self.free(&st.shown(|_, _| true));
        let v = self.rng.pick(&files)?;
        let f = self.dir().join(&v);
        let content = fs::read_to_string(&f).ok()?;
        if !self
            .predict(st, &BTreeMap::from([(v.clone(), Some(content))]))
            .is_empty()
        {
            return None;
        }
        let mode = fs::metadata(&f).unwrap().permissions().mode() ^ 0o111;
        self.say(format!("chmod {:o} {v}", mode & 0o777));
        fs::set_permissions(&f, fs::Permissions::from_mode(mode)).unwrap();
        let (_, err) = self.run(&["status"]);
        assert!(!err.contains("refused these edits"), "chmod {v}: {err}");
        // An allowed mode change stays.
        let now = fs::metadata(&f).unwrap().permissions().mode();
        assert_eq!(now & 0o111, mode & 0o111, "mode of {v} after the snapshot");
        Some(Out::default())
    }

    /// Change the `contrib.toml` or a `.layer/tree/` file of a closure
    /// layer in `@`, from `mono`.
    fn contrib_full(&mut self, st: &mut State) -> Option<Out> {
        let layer = self.layer.clone();
        let ids: Vec<String> = st.repo.closure(&layer).iter().cloned().collect();
        let id = self.rng.pick(&ids)?;
        let file = contrib_file(&id);
        let old = match st.repo.files.get(&file).cloned() {
            Some(b) => st.text(&b),
            None => String::new(),
        };
        let parsed = toml::from_str::<ContribToml>(&old);
        let valid = parsed.is_ok();
        let mut c = parsed.unwrap_or_default();
        // Lower files of `id`: own files of the other layers of its closure.
        let lower: Vec<String> = st
            .repo
            .files
            .keys()
            .filter(|p| {
                st.repo
                    .owner(p)
                    .is_some_and(|o| o != id && st.repo.closure(&id).contains(o))
                    && !p.ends_with(LAYER_FILE)
                    && !p.contains(".layer/")
            })
            .cloned()
            .collect();
        let n = self.n;
        let record = |c: &mut ContribToml, t: &str, whiteout: bool| {
            let base = st.repo.files[t].clone();
            c.whiteouts.retain(|r| r.path != t);
            c.overrides.retain(|r| r.path != t);
            // An old record (no `from`): its base is the file of the owner.
            let r = Record {
                path: t.to_string(),
                from: None,
                base,
            };
            if whiteout {
                c.whiteouts.push(r);
            } else {
                c.overrides.push(r);
            }
            toml::to_string(c).unwrap()
        };
        let (what, files): (String, Vec<(String, Act)>) = match self.rng.below(5) {
            0 if !c.overrides.is_empty() || !c.whiteouts.is_empty() => {
                // Drop a record; an override file stays (E3).
                let k = self.rng.below(c.overrides.len() + c.whiteouts.len());
                let r = if k < c.overrides.len() {
                    c.overrides.remove(k)
                } else {
                    c.whiteouts.remove(k - c.overrides.len())
                };
                let text = toml::to_string(&c).unwrap();
                (
                    format!("drop the record of {}", r.path),
                    vec![(file, Some(text))],
                )
            }
            1 => {
                let t = self.rng.pick(&lower)?;
                let text = record(&mut c, &t, true);
                let tree = tree_path(&id, &t);
                (
                    format!("whiteout {t}"),
                    vec![(file, Some(text)), (tree, None)],
                )
            }
            2 => {
                let t = self.rng.pick(&lower)?;
                let text = record(&mut c, &t, false);
                let tree = tree_path(&id, &t);
                let body = format!("o{n}\n");
                (
                    format!("override {t}"),
                    vec![(file, Some(text)), (tree, Some(body))],
                )
            }
            3 => {
                // A tree file with no record: E3, or a slot fill or drop-in.
                let t = self.rng.pick(&lower)?;
                let tree = tree_path(&id, &t);
                (
                    format!("tree file {tree}"),
                    vec![(tree, Some(format!("t{n}\n")))],
                )
            }
            _ => {
                let text = if valid {
                    "[[override]\n".to_string()
                } else {
                    String::new()
                };
                (format!("contrib.toml = {text:?}"), vec![(file, Some(text))])
            }
        };
        self.say(format!("contrib-full: {id}: {what} in mono at @"));
        self.mono(&["workspace", "update-stale"]);
        self.mono(&["edit", &st.commit]);
        for (p, content) in &files {
            let f = self.ws.mono().join(p);
            match content {
                Some(t) => {
                    fs::create_dir_all(f.parent().unwrap()).unwrap();
                    fs::write(f, t).unwrap();
                }
                None => {
                    let _ = fs::remove_file(f);
                }
            }
        }
        self.mono(&["status"]);
        self.mono(&["new", "main"]);
        self.run(&["workspace", "update-stale"]);
        Some(Out {
            checkout: true,
            metadata: true,
            ..Out::default()
        })
    }

    /// Change the own `LAYER.toml` through the view.
    fn layer_toml_view(&mut self, st: &mut State) -> Option<Out> {
        let layer = self.layer.clone();
        let file = format!("{}{LAYER_FILE}", prefix(&layer));
        let blob = st.repo.files.get(&file)?.clone();
        let v = st.view_path(&file)?;
        let old = st.text(&blob);
        let key = (layer.clone(), "text");
        let (what, text) = match LayerToml::parse(old.as_bytes()) {
            Err(_) => {
                let text = self.saved.remove(&key)?.remove(0);
                ("put back a valid file".to_string(), text)
            }
            Ok(_) if self.rng.chance(1, 6) => {
                self.saved.insert(key, vec![old]);
                ("invalid TOML".to_string(), "include = [\n".to_string())
            }
            Ok(mut c) => {
                let what = self.change_toml(&layer, &mut c, false)?;
                (what, toml_text(&c))
            }
        };
        let kind = format!("layer-toml-view ({what})");
        self.writes(&kind, st, BTreeMap::from([(v, Some(text))]), true)
    }

    /// Change the `LAYER.toml` of a closure layer in `@`, from the full
    /// workspace `mono`; then update the stale layer workspace.
    fn layer_toml_full(&mut self, st: &mut State) -> Option<Out> {
        let ids: Vec<String> = st.repo.closure(&self.layer).iter().cloned().collect();
        let id = self.rng.pick(&ids)?;
        let file = format!("{}{LAYER_FILE}", prefix(&id));
        let blob = st.repo.files.get(&file)?.clone();
        let mut c = LayerToml::parse(st.text(&blob).as_bytes()).ok()?;
        let what = self.change_toml(&id, &mut c, true)?;
        self.say(format!("layer-toml-full: {file} ({what}) in mono at @"));
        self.mono(&["workspace", "update-stale"]);
        self.mono(&["edit", &st.commit]);
        fs::write(self.ws.mono().join(&file), toml_text(&c)).unwrap();
        self.mono(&["status"]);
        self.mono(&["new", "main"]);
        self.run(&["workspace", "update-stale"]);
        Some(Out {
            checkout: true,
            metadata: true,
            ..Out::default()
        })
    }

    /// A commit on `parent` in `mono` that writes `files`.
    fn mono_commit(&self, parent: &str, files: &[(String, String)]) -> String {
        self.mono(&["workspace", "update-stale"]);
        self.mono(&["new", parent, "-m", "other side"]);
        for (p, c) in files {
            let f = self.ws.mono().join(p);
            // The parent can have a file where `p` needs a directory, or a
            // directory at `p` (a file-to-dir step). `mono` checked it out.
            let mono = self.ws.mono();
            for dir in f.ancestors().skip(1).take_while(|d| *d != mono) {
                if dir.is_file() {
                    fs::remove_file(dir).unwrap();
                }
            }
            if f.is_dir() {
                fs::remove_dir_all(&f).unwrap();
            }
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, c).unwrap();
        }
        let id = self
            .mono(&["log", "--no-graph", "-r", "@", "-T", "commit_id"])
            .trim()
            .to_string();
        self.mono(&["new", "main"]);
        id
    }

    /// Edit a writable file of the layer, rebase `@` onto a commit that
    /// edits the same repo path, then resolve the conflict in the view.
    fn conflict_rebase(&mut self, st: &mut State) -> Option<Out> {
        let layer = self.layer.clone();
        let cands: Vec<(String, String)> = st
            .view
            .iter()
            .filter(|(p, e)| e.source == layer && !p.ends_with(LAYER_FILE))
            .filter_map(|(p, e)| {
                let src = match e.kind {
                    Kind::Own => p.clone(),
                    _ => tree_path(&e.source, p),
                };
                Some((st.view_path(p)?, src))
            })
            .filter(|(v, _)| !self.pending.contains_key(v))
            .collect();
        let (v, src) = self.rng.pick(&cands)?;
        let parents = self.commit_of("@-");
        let [parent] = parents.as_slice() else {
            return None;
        };
        // A content conflict needs the file on both sides. A path that `@`
        // made (a file-to-dir step) gives a file/directory conflict.
        if !self.load(parent.clone()).repo.files.contains_key(&src) {
            return None;
        }
        let n = self.n;
        let ours = format!("ours{n}\n");
        let acts = BTreeMap::from([(v.clone(), Some(ours))]);
        if !self.predict(st, &acts).is_empty() {
            return None;
        }
        let mut out = self.writes("conflict-rebase: ours", st, acts, false)?;
        let theirs = format!("theirs{n}\n");
        let other = self.mono_commit(parent, &[(src.clone(), theirs)]);
        self.say(format!(
            "conflict-rebase: mono writes {src} on @-; jj rebase -r @ -o it"
        ));
        self.run(&["rebase", "-r", "@", "-o", &other]);
        let conflicts = self.ws.conflicts();
        assert!(
            conflicts.contains(&src),
            "no conflict at {src}: {conflicts:?}"
        );
        let text = fs::read_to_string(self.dir().join(&v)).unwrap();
        assert!(text.contains("<<<<<<<"), "{v}: {text}");
        if self.rng.chance(1, 3) {
            // An edit that keeps the markers keeps the conflict.
            self.say(format!("conflict-rebase: edit {v}, keep the markers"));
            fs::write(self.dir().join(&v), text.replace("theirs", "other")).unwrap();
            self.run(&["status"]);
            let conflicts = self.ws.conflicts();
            assert!(
                conflicts.contains(&src),
                "conflict at {src} lost: {conflicts:?}"
            );
        }
        let fixed = format!("resolved{n}\n");
        self.say(format!("conflict-rebase: resolve {v}"));
        fs::write(self.dir().join(&v), &fixed).unwrap();
        self.run(&["status"]);
        out.checkout = true;
        out.expect = vec![(v, fixed)];
        Some(out)
    }

    /// Rebase `@` onto a commit that changes a lower file (an override
    /// target can become stale).
    fn rebase_lower(&mut self, st: &mut State) -> Option<Out> {
        let layer = self.layer.clone();
        let cands: Vec<String> = st
            .view
            .iter()
            .filter(|(_, e)| e.kind != Kind::Own || e.source != layer)
            .map(|(p, _)| p.clone())
            .filter(|p| st.repo.files.contains_key(p) && !p.ends_with(LAYER_FILE))
            .collect();
        let p = self.rng.pick(&cands)?;
        let parents = self.commit_of("@-");
        let [parent] = parents.as_slice() else {
            return None;
        };
        let other = self.mono_commit(parent, &[(p.clone(), format!("lower{}\n", self.n))]);
        self.say(format!(
            "rebase-lower: mono writes {p} on @-; jj rebase -r @ -o it"
        ));
        self.run(&["rebase", "-r", "@", "-o", &other]);
        self.fix_conflicts(st);
        Some(Out {
            checkout: true,
            ..Out::default()
        })
    }

    /// Resolve the conflicts of `@` in the view, or leave `@` if that is
    /// not possible.
    fn fix_conflicts(&mut self, st: &State) {
        let conflicts = self.ws.conflicts();
        if conflicts.is_empty() {
            return;
        }
        self.say(format!("resolve conflicts {conflicts:?}"));
        for p in &conflicts {
            let target = match p.find(".layer/tree/") {
                Some(i) => &p[i + ".layer/tree/".len()..],
                None => p.as_str(),
            };
            // A path outside the sparse patterns is not on disk.
            if let Ok(v) = st.map.to_view(target)
                && self.in_sparse(&v)
            {
                self.put_disk(&v, &Some(format!("fix{}\n", self.n)));
            }
        }
        self.run(&["status"]);
        if !self.ws.conflicts().is_empty() {
            self.say("jj new main (conflicts left)".into());
            self.run(&["new", "main"]);
        }
    }

    /// The checks after each step.
    fn check(&mut self, out: &Out) {
        let template = format!(
            "commit_id ++ \" \" ++ if(current_working_copy, \"@\", \"-\") ++ \" \" ++ \
             if(conflict, \"C\", \"-\") ++ \" \" ++ \
             if(self.contained_in('diff_lines(\"{MARK}\")'), \"R\", \"-\") ++ \"\\n\""
        );
        let revs = format!("@ | diff_lines(\"{MARK}\")");
        let args = ["log", "--no-graph", "-r", &revs, "-T", &template];
        let (log, err) = self.run(&args);
        if self.pending.is_empty() {
            assert!(!err.contains("refused"), "no refused edit expected: {err}");
        }
        let mut commit = None;
        for line in log.lines() {
            let f: Vec<&str> = line.split(' ').collect();
            assert_eq!(f[3], "-", "commit {} has a refused edit", f[0]);
            if f[1] == "@" {
                assert_eq!(f[2], "-", "@ has a conflict");
                commit = Some(f[0].to_string());
            }
        }
        let mut st = self.load(commit.expect("no @"));

        // The disk equals the view of `@`, except at pending refused edits.
        let entries: Vec<(String, String)> = st
            .view
            .iter()
            .map(|(p, e)| (p.clone(), e.oid.clone()))
            .collect();
        let mut want = BTreeMap::new();
        for (p, oid) in entries {
            let v = st.map.to_view(&p).unwrap();
            want.insert(v, st.text(&oid));
        }
        let mut got = BTreeMap::new();
        disk(&self.dir(), &self.dir(), &mut got);
        for (v, a) in std::mem::take(&mut self.pending) {
            if got.get(&v) == a.as_ref() && want.get(&v) == got.get(&v) {
                // The view now equals the edit (a refused delete of a file
                // that left the view): no edit anymore.
                continue;
            }
            if got.get(&v) == a.as_ref() {
                assert!(!out.checkout, "the check-out kept the refused edit at {v}");
                want.remove(&v);
                got.remove(&v);
                self.pending.insert(v, a);
            } else {
                self.check_copy(&v, &a);
            }
        }
        want.retain(|v, _| self.in_sparse(v));
        assert_eq!(got, want, "disk != view of @");
        // The same executable bits.
        let modes = self.modes(&st.commit);
        for (p, e) in &st.view {
            let v = st.map.to_view(p).unwrap();
            if !want.contains_key(&v) {
                continue;
            }
            let src = match e.kind {
                Kind::Own => p.clone(),
                _ => tree_path(&e.source, p),
            };
            let exec = modes.get(&src).is_some_and(|m| m == "100755");
            let mode = fs::metadata(self.dir().join(&v))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o100 != 0, exec, "executable bit of {v}");
        }
        for (v, c) in out.expect.iter().filter(|(v, _)| self.in_sparse(v)) {
            assert_eq!(want.get(v), Some(c), "view of @ at {v}");
        }
        for v in &out.absent {
            assert!(!want.contains_key(v), "view of @ shows {v}");
        }

        // No new `layer check` error, except the expected ones.
        for d in st.repo.check().iter().filter(|d| d.is_error()) {
            let key = format!("{} {} {}", d.code, d.layer, d.path);
            // A delete of a lower file can break a contribution of another
            // layer to it (E5 for a whiteout, E8 for an override record).
            let broken = out.deleted.iter().any(|r| {
                (d.path == *r || d.msg.contains(r.as_str()))
                    && st.repo.owner(r) != Some(d.layer.as_str())
            });
            let expected = out.metadata || broken;
            assert!(
                expected || self.allowed.contains(&key),
                "new error {d} after the step"
            );
            self.allowed.insert(key);
        }
        if self.commits.last() != Some(&st.commit) {
            self.commits.push(st.commit.clone());
        }
    }
}

/// No internal error and no failed check of the incremental view.
fn assert_clean(err: &str, args: &[&str]) {
    for bad in ["Internal error", "JJ_LAYER_VERIFY_VIEW", "Error:"] {
        assert!(!err.contains(bad), "jj {args:?}: {err}");
    }
}

fn env_list(name: &str) -> Vec<u64> {
    std::env::var(name)
        .ok()
        .map(|v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect())
        .unwrap_or_default()
}

/// Run one case. Panics on the first failed check.
fn run_case(seed: u64, log: Rc<RefCell<Vec<String>>>, keep: &RefCell<Option<std::path::PathBuf>>) {
    let mut rng = Rng(seed);
    let layer = LAYERS[rng.below(LAYERS.len())].to_string();
    let remap = rng.chance(1, 2);
    let steps = 20 + rng.below(21);
    let skip = env_list("JJ_LAYER_SEQ_SKIP");
    log.borrow_mut().push(format!(
        "jj layer-add ws {layer}{}; jj new main",
        if remap { " --remap" } else { "" }
    ));
    let ws = if remap {
        Ws::remapped(&layer)
    } else {
        Ws::new(&layer)
    };
    *keep.borrow_mut() = Some(ws.tmp.path().to_path_buf());
    let mut case = Case {
        ws,
        layer,
        remap,
        rng: Rng(0),
        n: 0,
        clock: std::cell::Cell::new(0),
        log,
        pending: BTreeMap::new(),
        allowed: BTreeSet::new(),
        commits: Vec::new(),
        sparse: None,
        saved: BTreeMap::new(),
    };
    // The errors of the fixture are expected.
    case.check(&Out {
        metadata: true,
        ..Out::default()
    });
    for i in 1..=steps {
        case.n = i;
        case.rng = Rng(seed.wrapping_mul(1_000_003).wrapping_add(i as u64));
        if skip.contains(&(i as u64)) {
            continue;
        }
        case.say(format!("--- step {i}"));
        let out = case.step();
        case.check(&out);
    }
}

impl Drop for Case {
    /// `JJ_LAYER_SEQ_KEEP=1`: keep the directory of a failed case.
    fn drop(&mut self) {
        if std::thread::panicking() && std::env::var_os("JJ_LAYER_SEQ_KEEP").is_some() {
            let tmp = std::mem::replace(&mut self.ws.tmp, tempfile::tempdir().unwrap());
            let _ = tmp.keep();
        }
    }
}

/// Run the seeds of part `part` of `SPLIT`; report every failed seed.
fn run_part(part: u64) {
    let seeds: Vec<u64> = if std::env::var_os("JJ_LAYER_SEQ_SEED").is_some() {
        env_list("JJ_LAYER_SEQ_SEED")
    } else if let Ok(n) = std::env::var("JJ_LAYER_SEQ_CASES") {
        (1..=n.parse::<u64>().expect("JJ_LAYER_SEQ_CASES")).collect()
    } else {
        SEEDS.to_vec()
    };
    let mut failed = Vec::new();
    for seed in seeds.into_iter().filter(|s| s % SPLIT == part) {
        let log = Rc::new(RefCell::new(Vec::new()));
        let keep = RefCell::new(None);
        let res = catch_unwind(AssertUnwindSafe(|| run_case(seed, log.clone(), &keep)));
        let Err(e) = res else {
            if std::env::var_os("JJ_LAYER_SEQ_VERBOSE").is_some() {
                eprintln!("seed {seed}:\n  {}", log.borrow().join("\n  "));
            }
            continue;
        };
        let msg = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        let mut text = format!("FAILED seed {seed} (replay: JJ_LAYER_SEQ_SEED={seed})\n");
        for l in log.borrow().iter() {
            text.push_str(&format!("  {l}\n"));
        }
        text.push_str(&format!("  => {msg}\n"));
        if std::env::var_os("JJ_LAYER_SEQ_KEEP").is_some()
            && let Some(dir) = keep.borrow().as_ref()
        {
            text.push_str(&format!("  kept {}\n", dir.display()));
        }
        eprintln!("{text}");
        failed.push(seed);
    }
    assert!(failed.is_empty(), "failed seeds: {failed:?}");
}

#[test]
fn sequences_0() {
    run_part(0);
}

#[test]
fn sequences_1() {
    run_part(1);
}

#[test]
fn sequences_2() {
    run_part(2);
}

#[test]
fn sequences_3() {
    run_part(3);
}
