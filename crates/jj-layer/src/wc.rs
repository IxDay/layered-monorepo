//! A jj working copy that shows the model B view of one layer (spec §4.3)
//! and maps edits back to repo paths with `layer::writeback`.
//!
//! The commit tree is the whole repo. A `TreeState` (jj's local working
//! copy engine) tracks the *view* tree on disk. `check_out` builds the view
//! tree from the repo tree; `snapshot` diffs the view tree and writes the
//! mapped changes into the repo tree.
//!
//! Conflicts (docs/jj.md §5, item 2): a conflicted file shows at its view
//! path as the same jj conflict, so `TreeState` writes it with markers and
//! a resolution maps back like any edit. A conflicted `LAYER.toml` or
//! `contrib.toml` that the view needs makes the view fail.
//!
//! Remap (spec §4.6, opt-in per workspace): the view tree, the disk and
//! the sparse patterns use remapped view paths. `layer::remap` maps them
//! to repo view paths before `write_back`, and back for refusals.
//!
//! Entered layers (spec §3.5, `jj layer-enter`): the workspace can show a
//! set of layers. Its view is the view of a layer that includes each
//! entered layer and owns no file (`Repo::add_entered`); the set has an ID
//! of its own (`entered_id`) where one layer has its layer ID.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures::{AsyncReadExt as _, StreamExt as _};
use jj_lib::backend::{CommitId, CopyId, FileId, MergedTreeValue, TreeId, TreeValue};
use jj_lib::commit::Commit;
use jj_lib::conflict_labels::ConflictLabels;
use jj_lib::default_backend_factories::default_backend_factories;
use jj_lib::gitignore::GitIgnoreFile;
use jj_lib::local_working_copy::{TreeState, TreeStateSettings};
use jj_lib::lock::FileLock;
use jj_lib::matchers::{EverythingMatcher, Matcher, PrefixMatcher};
use jj_lib::merge::Merge;
use jj_lib::merged_tree::MergedTree;
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::object_id::ObjectId as _;
use jj_lib::op_store::{self, OpStore, OpStoreError, OperationId, RootOperationData};
use jj_lib::op_walk::closest_common_ancestors;
use jj_lib::operation::Operation;
use jj_lib::ref_name::{WorkspaceName, WorkspaceNameBuf};
use jj_lib::repo_path::{RepoPath, RepoPathBuf, RepoPathComponentBuf};
use jj_lib::settings::UserSettings;
use jj_lib::store::Store;
use jj_lib::store_factories::StoreFactories;
use jj_lib::transaction::Transaction;
use jj_lib::tree::Tree;
use jj_lib::working_copy::{
    CheckoutError, CheckoutStats, LockedWorkingCopy, ResetError, SnapshotError, SnapshotOptions,
    SnapshotStats, UntrackedReason, WorkingCopy, WorkingCopyFactory, WorkingCopyStateError,
};
use jj_lib::workspace::{DefaultWorkspaceLoaderFactory, WorkspaceLoaderFactory as _};
use layer::model::{
    Blobs, ContribToml, Diag, Kind, LAYER_FILE, LayerToml, ROOT, Repo, entered_id, entered_layers,
    entered_of, is_reserved, layer_candidates, layer_file_id, prefix, under, view_name,
};
use layer::remap::Remap;
use layer::writeback::{Change, RepoChange, contrib_file, tree_path, write_back};

use crate::op_desc::{self, OpDesc};
use crate::par_checkout;
use crate::prefetch;
use crate::view_store;

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn err(message: impl Into<String>, e: impl Into<BoxError>) -> WorkingCopyStateError {
    WorkingCopyStateError {
        message: message.into(),
        err: e.into(),
    }
}

fn other(message: impl Into<String>) -> BoxError {
    message.into().into()
}

/// The watchman config that `layer-add` can write at the workspace root
/// (`crate::write_watchmanconfig`).
pub(crate) const WATCHMAN_CONFIG: &str = ".watchmanconfig";

/// `base` plus an ignore of the untracked `.watchmanconfig` at the root,
/// so no snapshot adds it to a commit. A tracked one stays tracked.
pub(crate) fn ignores(base: &Arc<GitIgnoreFile>) -> Result<Arc<GitIgnoreFile>, BoxError> {
    let pattern = format!("/{WATCHMAN_CONFIG}\n");
    Ok(base.chain(RepoPath::root(), Path::new(""), pattern.as_bytes())?)
}

/// A tree as jj stores it: one tree ID per term, and the conflict labels.
type TreeRef = (Merge<TreeId>, ConflictLabels);

fn tree_ref(t: &MergedTree) -> TreeRef {
    let (ids, labels) = t.tree_ids_and_labels();
    (ids.clone(), labels.clone())
}

fn merged_tree(store: &Arc<Store>, (ids, labels): &TreeRef) -> MergedTree {
    MergedTree::new(store.clone(), ids.clone(), labels.clone())
}

/// Our state next to jj's `tree_state` file: layer, remap, operation,
/// workspace, the repo tree and its view tree. One `key value` line each. A
/// conflicted tree has one `tree` line per term and one `tree_label` line
/// per label (the same for `view`).
#[derive(Clone)]
struct LayerState {
    /// A layer ID, or an entered set (`entered_id`, saved as `entered`
    /// lines).
    layer: String,
    /// Remapped view (spec §4.6). `false` in a state file from before
    /// this field.
    remap: bool,
    op: OperationId,
    workspace: WorkspaceNameBuf,
    /// Former names of the workspace (`jj workspace rename`), oldest
    /// first. The operation walk needs them: the attribute key holds the
    /// name.
    former: Vec<WorkspaceNameBuf>,
    tree: TreeRef,
    /// View of `tree`. It differs from jj's `tree_state` tree only at
    /// refused edits. `None` in a state file from before this field.
    view: Option<TreeRef>,
    /// Refused edits at the last snapshot: view path -> (`value_key` of
    /// the disk value, code). An edit stays refused while its disk value
    /// stays the same, even when the rules allow it later.
    refused: BTreeMap<String, (String, &'static str)>,
}

/// Codes of the refusals that `refused` stores.
const CODES: [&str; 9] = ["E1", "E2", "E3", "E4", "E5", "E6", "E7", "E8", "E9"];

/// A key for a disk value: its file IDs, executable bits and absent terms.
pub(crate) fn value_key(value: &MergedTreeValue) -> String {
    let terms: Vec<String> = value
        .iter()
        .map(|t| match t {
            None => "-".into(),
            Some(TreeValue::File { id, executable, .. }) => {
                format!("{}{}", id.hex(), if *executable { "x" } else { "" })
            }
            Some(TreeValue::Symlink(id)) => format!("l{}", id.hex()),
            Some(_) => "?".into(),
        })
        .collect();
    terms.join(",")
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n")
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some(c) => out.push(c),
            None => out.push('\\'),
        }
    }
    out
}

impl LayerState {
    const FILE: &str = "layer_state";

    fn save(&self, dir: &std::path::Path) -> Result<(), WorkingCopyStateError> {
        // An entered set: one `entered` line per layer, no `layer` line.
        let layer = match entered_of(&self.layer) {
            None => format!("layer {}\n", self.layer),
            Some(set) => set.iter().fold("entered_set true\n".into(), |out, id| {
                format!("{out}entered {id}\n")
            }),
        };
        let mut text = format!(
            "{layer}remap {}\nop {}\nworkspace {}\n",
            self.remap,
            self.op.hex(),
            self.workspace.as_str(),
        );
        for name in &self.former {
            text.push_str(&format!("former {}\n", name.as_str()));
        }
        let mut put = |key: &str, (ids, labels): &TreeRef| {
            for id in ids.iter() {
                text.push_str(&format!("{key} {}\n", id.hex()));
            }
            for label in labels.as_slice() {
                text.push_str(&format!("{key}_label {}\n", escape(label)));
            }
        };
        put("tree", &self.tree);
        if let Some(view) = &self.view {
            put("view", view);
        }
        for (path, (key, code)) in &self.refused {
            text.push_str(&format!("refused {key} {code} {}\n", escape(path)));
        }
        // Write a temp file, then rename: a crash leaves the old state.
        let tmp = dir.join(format!("{}.tmp", Self::FILE));
        fs::write(&tmp, text).map_err(|e| err("write layer_state", e))?;
        fs::rename(&tmp, dir.join(Self::FILE)).map_err(|e| err("write layer_state", e))
    }

    fn load(dir: &std::path::Path) -> Result<Self, WorkingCopyStateError> {
        let text =
            fs::read_to_string(dir.join(Self::FILE)).map_err(|e| err("read layer_state", e))?;
        let mut kv: HashMap<&str, Vec<&str>> = HashMap::new();
        for (k, v) in text.lines().filter_map(|l| l.split_once(' ')) {
            kv.entry(k).or_default().push(v);
        }
        let bad = |what: &str, k: &str| err("bad layer_state", other(format!("{what} {k}")));
        let get = |k: &str| {
            kv.get(k)
                .and_then(|v| v.first().copied())
                .ok_or_else(|| bad("missing", k))
        };
        let tree = |k: &str| -> Result<Option<TreeRef>, WorkingCopyStateError> {
            let Some(hexes) = kv.get(k) else {
                return Ok(None);
            };
            let ids = hexes
                .iter()
                .map(|h| TreeId::try_from_hex(h).ok_or_else(|| bad("bad hex", k)))
                .collect::<Result<Vec<_>, _>>()?;
            let labels: Vec<String> = kv
                .get(format!("{k}_label").as_str())
                .map(|v| v.iter().map(|l| unescape(l)).collect())
                .unwrap_or_default();
            if ids.len() % 2 == 0 || !(labels.is_empty() || labels.len() == ids.len()) {
                return Err(bad("bad term count", k));
            }
            Ok(Some((
                Merge::from_vec(ids),
                ConflictLabels::from_vec(labels),
            )))
        };
        let remap = match kv.get("remap").and_then(|v| v.first()) {
            None | Some(&"false") => false,
            Some(&"true") => true,
            Some(_) => return Err(bad("bad value", "remap")),
        };
        let mut refused = BTreeMap::new();
        for line in kv.get("refused").into_iter().flatten() {
            let mut f = line.splitn(3, ' ');
            let (Some(key), Some(code), Some(path)) = (f.next(), f.next(), f.next()) else {
                return Err(bad("bad value", "refused"));
            };
            let code = CODES
                .into_iter()
                .find(|c| *c == code)
                .ok_or_else(|| bad("bad code", "refused"))?;
            refused.insert(unescape(path), (key.to_string(), code));
        }
        let layer = if kv.contains_key("entered_set") {
            let set: Vec<String> = kv
                .get("entered")
                .into_iter()
                .flatten()
                .map(|s| s.to_string())
                .collect();
            entered_id(&set)
        } else {
            get("layer")?.to_string()
        };
        Ok(Self {
            layer,
            remap,
            op: OperationId::try_from_hex(get("op")?).ok_or_else(|| bad("bad hex", "op"))?,
            workspace: get("workspace")?.into(),
            former: kv
                .get("former")
                .map(|v| v.iter().map(|n| (*n).into()).collect())
                .unwrap_or_default(),
            tree: tree("tree")?.ok_or_else(|| bad("missing", "tree"))?,
            view: tree("view")?,
            refused,
        })
    }
}

/// Repo paths and values of a repo tree, plus the blobs that the layer
/// model reads.
pub(crate) struct RepoTree {
    /// Resolved paths.
    pub(crate) values: BTreeMap<String, TreeValue>,
    /// Conflicted paths. The model sees each as a file with a `conflict_oid`.
    conflicts: BTreeMap<String, MergedTreeValue>,
    blobs: HashMap<String, Vec<u8>>,
    /// The closure of the view (`closure_ids`): the layers whose metadata
    /// the model reads (`Repo::load_with`).
    closure: BTreeSet<String>,
}

const CONFLICT: &str = "conflict:";

/// A stand-in blob ID for a conflicted value, unique per value.
fn conflict_oid(value: &MergedTreeValue) -> String {
    let terms: Vec<String> = value
        .iter()
        .map(|t| {
            t.as_ref()
                .map_or("-".into(), |v| id_hex(v).unwrap_or("?".into()))
        })
        .collect();
    format!("{CONFLICT}{}", terms.join(","))
}

impl Blobs for RepoTree {
    fn read(&mut self, oid: &str) -> anyhow::Result<Vec<u8>> {
        if oid.starts_with(CONFLICT) {
            // The model reports E7 for a conflicted override, and E8 for
            // conflicted metadata.
            return Ok(b"<<<<<<< conflict\n".to_vec());
        }
        self.blobs
            .get(oid)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("blob {oid} not prefetched"))
    }
}

fn id_hex(v: &TreeValue) -> Option<String> {
    match v {
        TreeValue::File { id, .. } => Some(id.hex()),
        TreeValue::Symlink(id) => Some(id.hex()),
        _ => None,
    }
}

/// Paths whose content `Repo::load` and `load_contribs` read.
pub(crate) fn model_reads(path: &str) -> bool {
    path == "LAYER.toml"
        || path.ends_with("/LAYER.toml")
        || path.ends_with(".layer/contrib.toml")
        || path.starts_with(".layer/tree/")
        || path.contains("/.layer/tree/")
}

/// The layer of a `model_reads` path: the directory of a `LAYER.toml`, or
/// the directory above the first `.layer/`.
fn meta_layer(path: &str) -> Option<String> {
    if let Some(id) = layer_file_id(path) {
        return Some(id);
    }
    if path.starts_with(".layer/") {
        return Some(ROOT.to_string());
    }
    path.find("/.layer/").map(|i| path[..i].to_string())
}

/// Whether the view of the closure `ids` reads the content of `path`: a
/// `model_reads` path of a closure layer. The model needs no metadata of
/// a nested layer outside the closure, only its `LAYER.toml` path, which
/// the tree gives (`Repo::load_with`).
pub(crate) fn view_reads(path: &str, ids: &BTreeSet<String>) -> bool {
    model_reads(path) && meta_layer(path).is_some_and(|l| ids.contains(&l))
}

pub(crate) async fn read_blob(
    store: &Store,
    path: &RepoPath,
    id: &FileId,
) -> Result<Vec<u8>, BoxError> {
    let mut buf = Vec::new();
    store
        .read_file(path, id)
        .await?
        .read_to_end(&mut buf)
        .await?;
    Ok(buf)
}

/// The include closure of `layer` in `tree`, as `Repo::closure` computes
/// it, from the `LAYER.toml` files of the closure only. For an entered set
/// (`entered_id`): the closures of the entered layers that `tree` has,
/// plus the set's own ID (the view exists, also when empty).
pub(crate) async fn closure_ids(
    tree: &MergedTree,
    layer: &str,
) -> Result<BTreeSet<String>, BoxError> {
    Ok(closure_graph(tree, layer).await?.into_keys().collect())
}

/// The include graph of the closure of `layer` in `tree`: each closure
/// layer (`closure_ids`) with its `include` list. An entered set includes
/// its entered layers.
async fn closure_graph(
    tree: &MergedTree,
    layer: &str,
) -> Result<BTreeMap<String, Vec<String>>, BoxError> {
    let mut seen = BTreeMap::new();
    let mut todo = match entered_of(layer) {
        Some(entered) => {
            seen.insert(layer.to_string(), entered.clone());
            entered
        }
        None => vec![layer.to_string()],
    };
    while let Some(id) = todo.pop() {
        if seen.contains_key(&id) {
            continue;
        }
        // Not a layer: a reserved path, or not a valid path.
        let file = format!("{}{LAYER_FILE}", prefix(&id));
        if layer_file_id(&file).as_deref() != Some(id.as_str()) {
            continue;
        }
        let Ok(path) = RepoPathBuf::from_internal_string(&file) else {
            continue;
        };
        let cfg = match tree.path_value(&path).await?.into_resolved() {
            Ok(Some(TreeValue::File { id, .. })) => {
                LayerToml::parse(&read_blob(tree.store(), &path, &id).await?).unwrap_or_default()
            }
            // `Repo::load` fails on a symlink and reports E8 for a conflict.
            Ok(Some(TreeValue::Symlink(_))) | Err(_) => LayerToml::default(),
            Ok(_) => continue,
        };
        todo.extend(cfg.include.iter().cloned());
        seen.insert(id, cfg.include);
    }
    Ok(seen)
}

/// The closure of `id` in an include graph of `closure_graph` (with `id`).
fn graph_closure(graph: &BTreeMap<String, Vec<String>>, id: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut todo = vec![id];
    while let Some(cur) = todo.pop() {
        if !seen.insert(cur.to_string()) {
            continue;
        }
        let include = graph.get(cur).into_iter().flatten();
        todo.extend(
            include
                .filter(|i| graph.contains_key(*i))
                .map(String::as_str),
        );
    }
    seen
}

/// A matcher for the directories of the layers `ids`.
pub(crate) fn closure_matcher(ids: &BTreeSet<String>) -> Result<PrefixMatcher, BoxError> {
    Ok(PrefixMatcher::new(&closure_dirs(ids)?))
}

/// The directories of the layers `ids` (not the ID of an entered set).
fn closure_dirs(ids: &BTreeSet<String>) -> Result<BTreeSet<RepoPathBuf>, BoxError> {
    ids.iter()
        .filter(|id| entered_of(id).is_none())
        .map(|id| match id.as_str() {
            ROOT => Ok(RepoPathBuf::root()),
            _ => repo_path(id),
        })
        .collect()
}

/// `JJ_LAYER_NO_PRUNE=1`: `closure_entries` walks all of each closure
/// directory, as before the pruned walk. To measure both ways.
fn no_prune() -> bool {
    std::env::var_os("JJ_LAYER_NO_PRUNE").is_some_and(|v| v == "1")
}

/// The `LAYER.toml` value in the tree `t` if it makes the directory of
/// `t` a layer for the model (`Repo::load_with`): a file or a symlink,
/// not under `.layer/`.
fn layer_file_in(t: &Tree) -> Option<&TreeValue> {
    let file = format!("{}{LAYER_FILE}", prefix(t.dir().as_internal_file_string()));
    layer_file_id(&file)?;
    let name = RepoPathComponentBuf::new(LAYER_FILE).ok()?;
    t.value(&name)
        .filter(|v| matches!(v, TreeValue::File { .. } | TreeValue::Symlink(_)))
}

/// The entries of `tree` that the model needs for the view of the closure
/// `ids`: the directories of the closure layers minus each nested layer
/// outside `ids`. Of such a nested layer only the `LAYER.toml` comes: its
/// path tells the model that the layer owns the paths below it. So the
/// walk reads the trees of the own files of `ids` plus one tree per
/// nested layer, whatever the size of the nested layers (docs/jj.md
/// §8.6.3). A closure layer below a nested layer is a directory of its
/// own. Each directory is walked once per command (`dir_walks`). A
/// conflicted tree walks all of each directory.
pub(crate) async fn closure_entries(
    tree: &MergedTree,
    ids: &BTreeSet<String>,
) -> Result<Vec<(RepoPathBuf, MergedTreeValue)>, BoxError> {
    let root = match tree.tree_ids().as_resolved() {
        Some(root) if !no_prune() => root.clone(),
        _ => return all_closure_entries(tree, ids).await,
    };
    let dirs = closure_dirs(ids)?;
    let mut out = Vec::new();
    for walk in dir_walks(tree, &root, &dirs).await? {
        let files = walk.files.iter();
        out.extend(files.map(|(p, v)| (p.clone(), Merge::normal(v.clone()))));
        // A nested layer in the closure is a directory of its own.
        for (dir, v) in walk.nested.iter().filter(|(d, _)| !dirs.contains(d)) {
            let file = format!("{}/{LAYER_FILE}", dir.as_internal_file_string());
            out.push((repo_path(&file)?, Merge::normal(v.clone())));
        }
    }
    Ok(out)
}

/// The pruned walk of one directory: its entries down to each nested
/// layer, and each nested layer with the value of its `LAYER.toml`. It
/// does not depend on the closure, so walks of other closures share it.
#[derive(Default)]
struct DirWalk {
    files: Vec<(RepoPathBuf, TreeValue)>,
    nested: Vec<(RepoPathBuf, TreeValue)>,
}

/// The walks of the directories of one root tree. One command reads the
/// same closure more than once: an enter for the prefetch, the E6 check
/// and the view in `finish`. Only the last root tree is kept.
type Walks = Option<(TreeId, HashMap<RepoPathBuf, Arc<DirWalk>>)>;
static WALKS: std::sync::Mutex<Walks> = std::sync::Mutex::new(None);

/// The walk of each directory of `dirs` in the resolved tree `tree` (root
/// tree `root`). A directory walked before in this process comes from
/// `WALKS`. The others are walked together, up to `concurrency` tree
/// reads at once, as `entries_matching` does. `JJ_LAYER_VIEW_LOG` gets
/// one line per walked directory.
async fn dir_walks(
    tree: &MergedTree,
    root: &TreeId,
    dirs: &BTreeSet<RepoPathBuf>,
) -> Result<Vec<Arc<DirWalk>>, BoxError> {
    let mut done = HashMap::new();
    if let Some((id, walks)) = &*WALKS.lock().unwrap_or_else(|e| e.into_inner())
        && id == root
    {
        for d in dirs {
            if let Some(w) = walks.get(d) {
                done.insert(d.clone(), w.clone());
            }
        }
    }
    let (mut starts, mut todo) = (Vec::new(), Vec::new());
    for dir in dirs.iter().filter(|d| !done.contains_key(*d)) {
        let id = if dir.is_root() {
            root.clone()
        } else if let Ok(Some(TreeValue::Tree(id))) = tree.path_value(dir).await?.into_resolved() {
            id
        } else {
            continue;
        };
        todo.push((starts.len(), dir.clone(), id));
        starts.push((dir.clone(), DirWalk::default(), 0));
    }
    let store = tree.store();
    let limit = store.concurrency().max(1);
    let mut reads = futures::stream::FuturesUnordered::new();
    loop {
        while reads.len() < limit
            && let Some((i, dir, id)) = todo.pop()
        {
            let store = store.clone();
            reads.push(async move { (i, store.get_tree(dir, &id).await) });
        }
        let Some((i, t)) = reads.next().await else {
            break;
        };
        let t = t?;
        let (start, walk, trees) = &mut starts[i];
        *trees += 1;
        let dir = t.dir();
        if dir != start.as_ref()
            && let Some(v) = layer_file_in(&t)
        {
            walk.nested.push((dir.to_owned(), v.clone()));
            continue;
        }
        for entry in t.data().entries() {
            let path = dir.join(entry.name());
            match entry.value() {
                TreeValue::Tree(id) => todo.push((i, path, id.clone())),
                v => walk.files.push((path, v.clone())),
            }
        }
    }
    let mut cache = WALKS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.as_ref().is_none_or(|(id, _)| id != root) {
        *cache = Some((root.clone(), HashMap::new()));
    }
    let walks = &mut cache.as_mut().expect("set above").1;
    for (dir, walk, trees) in starts {
        let name = match dir.is_root() {
            true => ROOT,
            false => dir.as_internal_file_string(),
        };
        log_line(&format!(
            "closure walk: {name}: {trees} trees, {} nested layers",
            walk.nested.len()
        ));
        let walk = Arc::new(walk);
        walks.insert(dir.clone(), walk.clone());
        done.insert(dir, walk);
    }
    Ok(dirs.iter().filter_map(|d| done.remove(d)).collect())
}

/// All entries of the directories of the layers `ids` (`closure_matcher`).
pub(crate) async fn all_closure_entries(
    tree: &MergedTree,
    ids: &BTreeSet<String>,
) -> Result<Vec<(RepoPathBuf, MergedTreeValue)>, BoxError> {
    let matcher = closure_matcher(ids)?;
    let mut out = Vec::new();
    let mut entries = tree.entries_matching(&matcher);
    while let Some((path, value)) = entries.next().await {
        out.push((path, value?));
    }
    Ok(out)
}

/// Read the part of a repo tree that the view of `layer` needs: the
/// entries of its include closure (`closure_entries`). Nested layers and
/// all files that the closure layers own or contribute to are in them.
/// Reads the blobs of `view_reads` only.
pub(crate) async fn read_tree(tree: &MergedTree, layer: &str) -> Result<RepoTree, BoxError> {
    let closure = closure_ids(tree, layer).await?;
    let entries = closure_entries(tree, &closure).await?;
    repo_tree(tree.store(), closure, entries).await
}

/// The repo tree of `entries`, for the view of the closure `closure`.
async fn repo_tree(
    store: &Store,
    closure: BTreeSet<String>,
    entries: Vec<(RepoPathBuf, MergedTreeValue)>,
) -> Result<RepoTree, BoxError> {
    let mut values = BTreeMap::new();
    let mut conflicts = BTreeMap::new();
    let mut blobs = HashMap::new();
    for (path, value) in entries {
        let p = path.as_internal_file_string().to_string();
        let v = match value.into_resolved() {
            Ok(Some(v)) => v,
            Ok(None) => continue,
            Err(conflict) => {
                conflicts.insert(p, conflict);
                continue;
            }
        };
        if let TreeValue::File { id, .. } = &v
            && view_reads(&p, &closure)
        {
            blobs.insert(id.hex(), read_blob(store, &path, id).await?);
        }
        values.insert(p, v);
    }
    Ok(RepoTree {
        values,
        conflicts,
        blobs,
        closure,
    })
}

/// The model of a repo tree for the view of `layer` (a layer ID or an
/// entered set, `Repo::add_entered`). It reads the metadata of the closure
/// layers only.
pub(crate) fn load_repo(rt: &mut RepoTree, layer: &str) -> Result<Repo, BoxError> {
    let resolved = rt
        .values
        .iter()
        .filter_map(|(p, v)| id_hex(v).map(|h| (p.clone(), h)));
    let conflicted = rt
        .conflicts
        .iter()
        .map(|(p, v)| (p.clone(), conflict_oid(v)));
    let files = resolved.chain(conflicted).collect();
    let closure = rt.closure.clone();
    let mut repo =
        Repo::load_with(files, rt, |id| closure.contains(id)).map_err(|e| other(e.to_string()))?;
    repo.load_contribs(rt).map_err(|e| other(e.to_string()))?;
    repo.add_entered(layer);
    Ok(repo)
}

/// The contribution conflicts (E6) of the view of an entered set that no
/// view of one entered layer has: two entered layers that do not include
/// each other contribute to the same path (docs/jj.md §8).
pub(crate) fn new_conflicts(repo: &Repo, set: &Selection) -> Vec<String> {
    let mut diags = Vec::new();
    repo.winners(&set.layer, &mut diags);
    let mut own = BTreeSet::new();
    for l in set.layers() {
        let mut d = Vec::new();
        repo.winners(&l, &mut d);
        own.extend(d.into_iter().map(|d| d.path));
    }
    diags
        .into_iter()
        .filter(|d| d.code == "E6" && !own.contains(&d.path))
        .map(|d| format!("{}: {}", d.path, d.msg))
        .collect()
}

/// The layer whose `LAYER.toml` or `contrib.toml` is at `path`.
fn metadata_of(path: &str) -> Option<String> {
    if let Some(id) = layer_file_id(path) {
        return Some(id);
    }
    if path == ".layer/contrib.toml" {
        return Some(ROOT.to_string());
    }
    path.strip_suffix("/.layer/contrib.toml")
        .filter(|id| !is_reserved(id))
        .map(str::to_string)
}

/// Refuse a view that needs conflicted layer metadata. The model has no
/// single answer for it, and a write-back of a rewritten `contrib.toml`
/// would drop the records of the other sides. Metadata of a layer outside
/// the closure does not change the view, so it can stay conflicted.
pub(crate) fn check_metadata(repo: &Repo, rt: &RepoTree, layer: &str) -> Result<(), BoxError> {
    let closure = repo.closure(layer);
    for (path, value) in &rt.conflicts {
        let Some(id) = metadata_of(path) else {
            continue;
        };
        // A side without this layer gives its files to the parent layer.
        let gone = layer_file_id(path).is_some() && value.iter().any(Option::is_none);
        let parent_shown = repo.owner(&id).is_some_and(|o| closure.contains(o));
        if closure.contains(&id) || (gone && parent_shown) {
            return Err(other(format!(
                "{path} has a conflict, and the view of layer {layer} needs it. Resolve it \
                 in a workspace without a layer working copy (for example with `jj resolve`), \
                 then run `jj workspace update-stale` in this workspace"
            )));
        }
    }
    Ok(())
}

/// Set a value that can be a conflict. A conflict must have as many sides
/// as the builder's base tree.
fn set_value(
    builder: &mut MergedTreeBuilder,
    path: RepoPathBuf,
    value: MergedTreeValue,
) -> Result<(), BoxError> {
    match value.into_resolved() {
        Ok(v) => builder.set_or_remove(path, v),
        Err(conflict) => builder
            .set_or_remove_merge(path.clone(), conflict)
            .map_err(|_| {
                other(format!(
                    "{}: the conflict has another number of sides than the commit. Resolve it \
                     in a workspace without a layer working copy",
                    path.as_internal_file_string()
                ))
            })?,
    }
    Ok(())
}

/// The path map of a workspace: identity, or the remap of `layer` in
/// `repo` (spec §4.6). A commit without the layer has an empty view, so
/// it needs no map.
pub(crate) fn path_map(repo: &Repo, layer: &str, remap: bool) -> Result<Remap, BoxError> {
    if remap && entered_of(layer).is_some() {
        return Err(other(
            "a remapped view shows one layer: leave the other layers first",
        ));
    }
    if !remap || !repo.layers.contains_key(layer) {
        return Ok(Remap::identity());
    }
    Remap::new(repo, layer).map_err(|e| other(e.to_string()))
}

/// The view tree of `layer` for a repo tree, written to `store` (the view
/// store of a workspace, `crate::view_store`). A conflicted source path
/// gives the same conflict at its view path. With `remap`, each path is
/// mapped; a collision fails the view.
pub(crate) async fn view_tree(
    tree: &MergedTree,
    layer: &str,
    remap: bool,
    store: &Arc<Store>,
) -> Result<MergedTree, BoxError> {
    let (rt, sources) = view_sources(tree, layer, remap).await?;
    // A commit without the layer (`jj new root()`) has an empty view.
    if sources.is_empty() {
        return Ok(store.empty_merged_tree());
    }
    // The base has the terms and labels of the repo tree, so that its
    // conflicted values fit. `write_tree` simplifies the result.
    let empty = Merge::repeated(store.empty_tree_id().clone(), tree.tree_ids().num_sides());
    let base = MergedTree::new(store.clone(), empty, tree.labels().clone());
    let mut builder = MergedTreeBuilder::new(base);
    for (src, shown) in sources {
        let value = match rt.conflicts.get(&src) {
            Some(conflict) => conflict.clone(),
            None => Merge::resolved(Some(rt.values[&src].clone())),
        };
        set_value(&mut builder, repo_path(&shown)?, value)?;
    }
    Ok(builder.write_tree().await?)
}

/// The view of `layer` for a repo tree, as a map from the repo path of
/// each visible file (the owner's file or a `.layer/tree/` file) to its
/// view path. With `remap`, each view path is mapped; a collision fails.
pub(crate) async fn view_sources(
    tree: &MergedTree,
    layer: &str,
    remap: bool,
) -> Result<(RepoTree, BTreeMap<String, String>), BoxError> {
    let (rt, _, sources) = view_model(tree, layer, remap).await?;
    Ok((rt, sources))
}

/// `view_sources`, and the model of the view.
pub(crate) async fn view_model(
    tree: &MergedTree,
    layer: &str,
    remap: bool,
) -> Result<(RepoTree, Repo, BTreeMap<String, String>), BoxError> {
    let mut rt = read_tree(tree, layer).await?;
    let repo = load_repo(&mut rt, layer)?;
    check_metadata(&repo, &rt, layer)?;
    if verify() {
        let entries = all_closure_entries(tree, &rt.closure).await?;
        let mut full = repo_tree(tree.store(), rt.closure.clone(), entries).await?;
        let full = load_repo(&mut full, layer)?;
        let (mut d1, mut d2) = (Vec::new(), Vec::new());
        if repo.view(layer, &mut d1) != full.view(layer, &mut d2)
            || d1 != d2
            || repo.closure_fileset(layer) != full.closure_fileset(layer)
        {
            return Err(other(format!(
                "JJ_LAYER_VERIFY_VIEW: the view of layer {layer} from the pruned walk differs \
                 from the view from all of the closure directories"
            )));
        }
    }
    let map = path_map(&repo, layer, remap)?;
    let mut sources = BTreeMap::new();
    for (path, e) in repo.view(layer, &mut Vec::new()) {
        let src = match e.kind {
            Kind::Own => path.clone(),
            _ => tree_path(&e.source, &path),
        };
        let shown = map.to_view(&path).map_err(|e| other(e.to_string()))?;
        sources.insert(src, shown);
    }
    Ok((rt, repo, sources))
}

/// Whether the repo tree has a layer with this ID.
pub async fn has_layer(tree: &MergedTree, layer: &str) -> Result<bool, BoxError> {
    Ok(closure_ids(tree, layer).await?.contains(layer))
}

/// Above this many paths, an incremental update falls back to a full
/// build: each path costs one lookup per closure layer. Measured break-even
/// (docs/jj.md §7.6): about 20,000 paths for a 385k-file view.
const PATCH_LIMIT: usize = 20_000;

/// `PATCH_LIMIT`, or `JJ_LAYER_PATCH_LIMIT` to measure both ways.
fn patch_limit() -> usize {
    std::env::var("JJ_LAYER_PATCH_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(PATCH_LIMIT)
}

/// `JJ_LAYER_VERIFY_VIEW=1`: also run the full build after each
/// incremental one and fail if the results differ. The tests set it.
pub(crate) fn verify() -> bool {
    std::env::var_os("JJ_LAYER_VERIFY_VIEW").is_some_and(|v| v == "1")
}

/// `JJ_LAYER_VIEW_LOG=<file>`: append one line per view update and
/// write-back, `incremental` or `full: <reason>`. For tests and timings.
fn log_view(what: &str, how: Result<(), &str>) {
    log_line(&match how {
        Ok(()) => format!("{what} incremental"),
        Err(reason) => format!("{what} full: {reason}"),
    });
}

/// Append a line to `JJ_LAYER_VIEW_LOG`, if set.
pub(crate) fn log_line(line: &str) {
    let Some(file) = std::env::var_os("JJ_LAYER_VIEW_LOG") else {
        return;
    };
    let line = format!("{line}\n");
    let _ = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| f.write_all(line.as_bytes()));
}

/// Why an incremental update is not sure: the full build runs instead.
type Fallback = &'static str;

/// The content of the file at `path` in a resolved tree; `None` if absent.
/// `Err(Fallback)` for another kind of value.
async fn file_content(
    tree: &MergedTree,
    path: &str,
) -> Result<Result<Option<Vec<u8>>, Fallback>, BoxError> {
    let rp = repo_path(path)?;
    Ok(match tree.path_value(&rp).await?.into_resolved() {
        Ok(None) => Ok(None),
        Ok(Some(TreeValue::File { id, .. })) => Ok(Some(read_blob(tree.store(), &rp, &id).await?)),
        _ => Err("metadata is not a file"),
    })
}

/// Override and whiteout bases per target path of a `contrib.toml`, parsed
/// as `Repo::load_contribs` does (invalid TOML: no records).
fn contrib_records(content: Option<&[u8]>) -> BTreeMap<String, (Vec<String>, Vec<String>)> {
    let parsed: ContribToml = content
        .and_then(|c| toml::from_str(&String::from_utf8_lossy(c)).ok())
        .unwrap_or_default();
    let mut out: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
    for r in parsed.overrides {
        out.entry(r.path).or_default().0.push(r.base);
    }
    for r in parsed.whiteouts {
        out.entry(r.path).or_default().1.push(r.base);
    }
    out
}

/// The `LAYER.toml` fields that the view reads: `include` (the closure),
/// `slots`, `dropins` and `sealed` (which contributions are valid).
/// `owners` and `readonly` do not change the view.
fn view_fields(content: &[u8]) -> [Vec<String>; 4] {
    let c = LayerToml::parse(content).unwrap_or_default();
    [c.include, c.slots, c.dropins, c.sealed]
}

/// What a change of the `LAYER.toml` or `contrib.toml` at `path` from
/// `old` to `new` changes in the view, besides `path` itself. `ids` is the
/// closure of the layer in `new`, `entered` the layers of `ids` that are
/// not in the closure in `old` (`ClosureMoves`). Adds to `targets` the
/// repo view paths whose entry can change, and to `prefixes` the changed
/// `slots`, `dropins` and `sealed` entries: these decide which
/// contributions at or below them are valid.
///
/// - `contrib.toml` of a closure layer: the targets whose records differ.
///   The model reads a record only at its target.
/// - `contrib.toml` of another layer: none. Only closure layers
///   contribute to the view.
/// - `LAYER.toml` of a closure layer in both trees: the changed `slots`,
///   `dropins` and `sealed` entries. An `include` change changes the
///   closure graph, which `closure_targets` reads.
/// - Metadata of a layer outside the closure or of an `entered` layer:
///   none. `closure_targets` re-resolves all paths of an entered layer.
/// - An added or removed `LAYER.toml` changes the owner of paths: a
///   full build.
///
/// It reads no blob of a layer outside the closure: a partial clone does
/// not fetch them (`view_reads`). It reads no blob of `old` for an
/// `entered` layer: `old` did not need it.
async fn metadata_targets(
    old: &MergedTree,
    new: &MergedTree,
    ids: &BTreeSet<String>,
    entered: &BTreeSet<String>,
    path: &str,
    targets: &mut BTreeSet<String>,
    prefixes: &mut BTreeSet<String>,
) -> Result<Result<(), Fallback>, BoxError> {
    if let Some(id) = layer_file_id(path)
        && (!ids.contains(&id) || entered.contains(&id))
    {
        let rp = repo_path(path)?;
        let present = (
            old.path_value(&rp).await?.is_present(),
            new.path_value(&rp).await?.is_present(),
        );
        return Ok(match present {
            (true, true) => Ok(()),
            _ => Err("a LAYER.toml was added or removed"),
        });
    }
    if metadata_of(path).is_none_or(|id| !ids.contains(&id) || entered.contains(&id)) {
        return Ok(Ok(()));
    }
    let (before, after) = match (
        file_content(old, path).await?,
        file_content(new, path).await?,
    ) {
        (Ok(b), Ok(a)) => (b, a),
        (Err(e), _) | (_, Err(e)) => return Ok(Err(e)),
    };
    if layer_file_id(path).is_some() {
        let (Some(b), Some(a)) = (before, after) else {
            return Ok(Err("a LAYER.toml was added or removed"));
        };
        // `include` (index 0): `closure_targets`.
        let (b, a) = (view_fields(&b), view_fields(&a));
        for (b, a) in b.iter().zip(&a).skip(1) {
            let changed = b.iter().filter(|s| !a.contains(s));
            prefixes.extend(changed.chain(a.iter().filter(|s| !b.contains(s))).cloned());
        }
        return Ok(Ok(()));
    }
    let (b, a) = (
        contrib_records(before.as_deref()),
        contrib_records(after.as_deref()),
    );
    // A record at an invalid path matches no file.
    targets.extend(
        b.keys()
            .chain(a.keys())
            .filter(|t| b.get(*t) != a.get(*t) && RepoPathBuf::from_internal_string(*t).is_ok())
            .cloned(),
    );
    Ok(Ok(()))
}

/// The targets of the contributions of layer `id` in `tree`: its
/// `.layer/tree/` files and its `contrib.toml` records. Nothing for the ID
/// of an entered set. `Err(Fallback)` if its `contrib.toml` is not a file.
async fn contrib_targets(
    tree: &MergedTree,
    id: &str,
) -> Result<Result<BTreeSet<String>, Fallback>, BoxError> {
    let mut out = BTreeSet::new();
    if entered_of(id).is_some() {
        return Ok(Ok(out));
    }
    let dir = format!("{}.layer/tree", prefix(id));
    let matcher = PrefixMatcher::new([repo_path(&dir)?]);
    let mut entries = tree.entries_matching(&matcher);
    while let Some((path, value)) = entries.next().await {
        value?;
        out.extend(view_targets(path.as_internal_file_string()).skip(1));
    }
    match file_content(tree, &contrib_file(id)).await? {
        Ok(content) => {
            let records = contrib_records(content.as_deref()).into_keys();
            out.extend(records.filter(|t| RepoPathBuf::from_internal_string(t).is_ok()));
        }
        Err(e) => return Ok(Err(e)),
    }
    Ok(Ok(out))
}

/// How the closure of the view changed from `old` to `new`.
struct ClosureMoves {
    /// Layers in the closure in `new` only.
    entered: BTreeSet<String>,
    /// Layers in the closure in `old` only.
    left: BTreeSet<String>,
    /// Layers in both closures whose own closure changed, each with the
    /// layers that came into or left it.
    changed: BTreeMap<String, BTreeSet<String>>,
}

impl ClosureMoves {
    fn of(old: &BTreeMap<String, Vec<String>>, new: &BTreeMap<String, Vec<String>>) -> Self {
        let entered = new.keys().filter(|l| !old.contains_key(*l)).cloned();
        let left = old.keys().filter(|l| !new.contains_key(*l)).cloned();
        let mut changed = BTreeMap::new();
        for id in old.keys().filter(|l| new.contains_key(*l)) {
            let (b, a) = (graph_closure(old, id), graph_closure(new, id));
            if b != a {
                changed.insert(id.clone(), b.symmetric_difference(&a).cloned().collect());
            }
        }
        ClosureMoves {
            entered: entered.collect(),
            left: left.collect(),
            changed,
        }
    }

    fn is_empty(&self) -> bool {
        self.entered.is_empty() && self.left.is_empty() && self.changed.is_empty()
    }
}

/// Repo view paths whose view entry can change when the closure graph
/// changes as `moves` tells (spec §4.3), with the layers of `old` and
/// `new` the same (an added or removed `LAYER.toml` makes `patch_view`
/// fall back):
///
/// - An entered or a left layer: its own files and its contributions. The
///   pruned walk of just these layers (`closure_entries`) lists them; a
///   left layer in `old`, whose metadata is local.
/// - A layer X whose own closure changed by the layers D: its
///   contributions decide the view only where they are valid (E1: the
///   owner is in the closure of X) and where they win (the order of X and
///   each layer of D changed). So its contributions at a path that a layer
///   of D owns or contributes to. Other paths keep their owner, their
///   valid contributions and their winner.
///
/// Reads tree objects, and the `contrib.toml` of the layers it lists.
async fn closure_targets(
    old: &MergedTree,
    new: &MergedTree,
    moves: &ClosureMoves,
    limit: usize,
    targets: &mut BTreeSet<String>,
) -> Result<Result<(), Fallback>, BoxError> {
    for (tree, ids) in [(new, &moves.entered), (old, &moves.left)] {
        if ids.is_empty() {
            continue;
        }
        for (path, _) in closure_entries(tree, ids).await? {
            targets.extend(view_targets(path.as_internal_file_string()));
            if targets.len() > limit {
                return Ok(Err("too many paths"));
            }
        }
        for id in ids {
            match contrib_targets(tree, id).await? {
                Ok(t) => targets.extend(t),
                Err(e) => return Ok(Err(e)),
            }
        }
    }
    let mut contribs: HashMap<&str, BTreeSet<String>> = HashMap::new();
    let mut layers = HashMap::new();
    for (id, delta) in &moves.changed {
        let own = match contrib_targets(new, id).await? {
            Ok(t) => t,
            Err(e) => return Ok(Err(e)),
        };
        if own.is_empty() {
            continue;
        }
        for d in delta {
            if !contribs.contains_key(d.as_str()) {
                let tree = if moves.left.contains(d) { old } else { new };
                match contrib_targets(tree, d).await? {
                    Ok(t) => contribs.insert(d, t),
                    Err(e) => return Ok(Err(e)),
                };
            }
        }
        for t in own {
            let shared = delta.iter().any(|d| contribs[d.as_str()].contains(&t));
            if shared
                || owner_of(new, &mut layers, &t)
                    .await?
                    .is_some_and(|o| delta.contains(&o))
            {
                targets.insert(t);
            }
        }
        if targets.len() > limit {
            return Ok(Err("too many paths"));
        }
    }
    Ok(Ok(()))
}

/// Repo view paths whose view entry can change when the `slots`,
/// `dropins` or `sealed` entries `prefixes` changed: the contributions of
/// the closure layers `ids` at or below each entry (spec §4.2). An entry
/// that is no valid path matches no path (`Repo::sealed_entry`).
async fn prefix_targets(
    new: &MergedTree,
    ids: &BTreeSet<String>,
    prefixes: &BTreeSet<String>,
    targets: &mut BTreeSet<String>,
) -> Result<Result<(), Fallback>, BoxError> {
    let prefixes: Vec<&String> = prefixes
        .iter()
        .filter(|s| !s.is_empty() && RepoPathBuf::from_internal_string(*s).is_ok())
        .collect();
    if prefixes.is_empty() {
        return Ok(Ok(()));
    }
    let ids = ids.iter().filter(|id| entered_of(id).is_none());
    let mut dirs = Vec::new();
    for id in ids.clone() {
        for s in &prefixes {
            dirs.push(repo_path(&tree_path(id, s))?);
        }
    }
    let matcher = PrefixMatcher::new(&dirs);
    let mut entries = new.entries_matching(&matcher);
    while let Some((path, value)) = entries.next().await {
        value?;
        targets.extend(view_targets(path.as_internal_file_string()));
    }
    for id in ids {
        let content = match file_content(new, &contrib_file(id)).await? {
            Ok(c) => c,
            Err(e) => return Ok(Err(e)),
        };
        let records = contrib_records(content.as_deref()).into_keys();
        targets.extend(records.filter(|t| {
            prefixes.iter().any(|s| t == *s || under(t, s))
                && RepoPathBuf::from_internal_string(t).is_ok()
        }));
    }
    Ok(Ok(()))
}

fn resolved(t: &MergedTree) -> bool {
    t.tree_ids().is_resolved()
}

/// The part of a resolved `tree` that the model needs for the view at
/// `targets` (repo view paths) in the closure `ids`: the metadata of each
/// closure layer, and for each target its file, the contributions of the
/// closure layers to it and each `LAYER.toml` above it (blobs of
/// `view_reads` only). With these, the model gives the same entries at
/// `targets` as with the full tree.
async fn read_paths(
    tree: &MergedTree,
    ids: &BTreeSet<String>,
    targets: &BTreeSet<String>,
) -> Result<RepoTree, BoxError> {
    let mut paths = BTreeSet::new();
    for id in ids {
        paths.insert(format!("{}{LAYER_FILE}", prefix(id)));
        paths.insert(contrib_file(id));
    }
    for t in targets {
        paths.insert(t.clone());
        paths.insert(LAYER_FILE.to_string());
        let mut dir = t.as_str();
        while let Some((parent, _)) = dir.rsplit_once('/') {
            paths.insert(format!("{parent}/{LAYER_FILE}"));
            dir = parent;
        }
        paths.extend(ids.iter().map(|id| tree_path(id, t)));
    }
    let mut rt = RepoTree {
        values: BTreeMap::new(),
        conflicts: BTreeMap::new(),
        blobs: HashMap::new(),
        closure: ids.clone(),
    };
    for p in paths {
        let Ok(path) = RepoPathBuf::from_internal_string(&p) else {
            continue;
        };
        let value = tree.path_value(&path).await?;
        let v = match value.as_resolved() {
            Some(Some(v)) => v,
            Some(None) => continue,
            None => return Err(other(format!("{p}: unexpected conflict"))),
        };
        if let TreeValue::File { id, .. } = v
            && view_reads(&p, ids)
        {
            rt.blobs
                .insert(id.hex(), read_blob(tree.store(), &path, id).await?);
        }
        if id_hex(v).is_some() {
            rt.values.insert(p, v.clone());
        }
    }
    Ok(rt)
}

/// Repo view paths whose view entry can change when repo path `p`
/// changes: `p`, and the target of `p` as a contribution.
fn view_targets(p: &str) -> impl Iterator<Item = String> + '_ {
    const TREE: &str = ".layer/tree/";
    let targets = p
        .match_indices(TREE)
        .filter(|(i, _)| *i == 0 || p.as_bytes()[i - 1] == b'/')
        .map(|(i, _)| p[i + TREE.len()..].to_string());
    std::iter::once(p.to_string()).chain(targets)
}

/// Whether a change at repo path `p` of a closure directory of `ids` can
/// change the view in the resolved `tree`: `p` is a `LAYER.toml`, or the
/// deepest layer directory above it is in `ids`. A path below a nested
/// layer outside `ids` changes no view entry: only closure layers own and
/// contribute. An added or removed `LAYER.toml` makes `patch_view` fall
/// back, so `tree` has the layers of the old tree. `cache` keeps whether
/// a directory is a layer.
async fn owned_by(
    tree: &MergedTree,
    cache: &mut HashMap<String, bool>,
    ids: &BTreeSet<String>,
    p: &str,
) -> Result<bool, BoxError> {
    if layer_file_id(p).is_some() {
        return Ok(true);
    }
    for d in layer_candidates(p).into_iter().skip(1) {
        if ids.contains(&d) {
            return Ok(true);
        }
        if is_layer(tree, cache, &d).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether directory `d` of the resolved `tree` is a layer for the model
/// (`cache` keeps the answer).
async fn is_layer(
    tree: &MergedTree,
    cache: &mut HashMap<String, bool>,
    d: &str,
) -> Result<bool, BoxError> {
    if let Some(b) = cache.get(d) {
        return Ok(*b);
    }
    let file = format!("{}{LAYER_FILE}", prefix(d));
    let b = layer_file_id(&file).is_some()
        && matches!(
            tree.path_value(&repo_path(&file)?).await?.as_resolved(),
            Some(Some(TreeValue::File { .. } | TreeValue::Symlink(_)))
        );
    cache.insert(d.to_string(), b);
    Ok(b)
}

/// The owner of repo path `p` in the resolved `tree` (`Repo::owner`).
async fn owner_of(
    tree: &MergedTree,
    cache: &mut HashMap<String, bool>,
    p: &str,
) -> Result<Option<String>, BoxError> {
    for d in layer_candidates(p).into_iter().skip(1) {
        if is_layer(tree, cache, &d).await? {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

/// The closure of `layer` in `tree` if an incremental update can use it:
/// `tree` is resolved and has the layer.
async fn patch_closure(
    tree: &MergedTree,
    layer: &str,
) -> Result<Option<BTreeSet<String>>, BoxError> {
    if !resolved(tree) {
        return Ok(None);
    }
    let ids = closure_ids(tree, layer).await?;
    Ok(ids.contains(layer).then_some(ids))
}

/// The view of `new`, as a patch of `old_view` (the view of `old`) at the
/// paths that differ between `old` and `new`. `MergedTree::diff` skips
/// equal subtrees, so the cost is O(changes). A changed `LAYER.toml` or
/// `contrib.toml` adds the targets of `metadata_targets`, a changed
/// closure those of `closure_targets`, and a changed `slots`, `dropins`
/// or `sealed` entry those of `prefix_targets`. `Err(Fallback)` when only
/// a full build is sure: a tree has a conflict, the layer is missing in
/// `old` or `new`, a `LAYER.toml` was added or removed, the closure of a
/// remapped view changed (the map changes), too many paths differ, or a
/// path does not map to the view.
async fn patch_view(
    old: &MergedTree,
    old_view: &MergedTree,
    new: &MergedTree,
    layer: &str,
    remap: bool,
) -> Result<Result<MergedTree, Fallback>, BoxError> {
    if !resolved(old) || !resolved(old_view) {
        return Ok(Err("conflict"));
    }
    if !resolved(new) {
        return Ok(Err("conflict or no layer"));
    }
    let graph = closure_graph(new, layer).await?;
    if !graph.contains_key(layer) {
        return Ok(Err("conflict or no layer"));
    }
    let old_graph = closure_graph(old, layer).await?;
    if !old_graph.contains_key(layer) {
        return Ok(Err("no layer in the old tree"));
    }
    let ids: BTreeSet<String> = graph.keys().cloned().collect();
    let moves = ClosureMoves::of(&old_graph, &graph);
    if remap && !moves.is_empty() {
        return Ok(Err("the closure of a remapped view changed"));
    }
    // Only the dirs of the two closures can change the view (`read_tree`
    // reads no more), so the diff skips the rest of the repo. It sees an
    // added or removed `LAYER.toml` in a left layer too.
    let mut dirs = ids.clone();
    dirs.extend(moves.left.iter().cloned());
    let matcher = closure_matcher(&dirs)?;
    let limit = patch_limit();
    let mut targets = BTreeSet::new();
    let mut metadata = Vec::new();
    let mut layer_dirs = HashMap::new();
    let mut diff = old.diff(new, &matcher);
    while let Some(entry) = diff.next().await {
        entry.values?;
        let p = entry.path.as_internal_file_string();
        if metadata_of(p).is_some() {
            metadata.push(p.to_string());
        }
        if !owned_by(new, &mut layer_dirs, &ids, p).await? {
            continue;
        }
        targets.extend(view_targets(p));
        if targets.len() > limit {
            return Ok(Err("too many paths"));
        }
    }
    let mut prefixes = BTreeSet::new();
    for p in &metadata {
        let found = metadata_targets(
            old,
            new,
            &ids,
            &moves.entered,
            p,
            &mut targets,
            &mut prefixes,
        );
        if let Err(e) = found.await? {
            return Ok(Err(e));
        }
    }
    if !moves.is_empty()
        && let Err(e) = closure_targets(old, new, &moves, limit, &mut targets).await?
    {
        return Ok(Err(e));
    }
    if let Err(e) = prefix_targets(new, &ids, &prefixes, &mut targets).await? {
        return Ok(Err(e));
    }
    if targets.len() > limit {
        return Ok(Err("too many paths"));
    }
    log_line(&format!("view patch: {} paths", targets.len()));
    let mut rt = read_paths(new, &ids, &targets).await?;
    let repo = load_repo(&mut rt, layer)?;
    let map = path_map(&repo, layer, remap)?;
    let view = repo.view(layer, &mut Vec::new());
    let mut builder = MergedTreeBuilder::new(old_view.clone());
    for t in &targets {
        // A path that was in the old view maps: a remapped view that gets
        // here has the same closure, so the same map.
        let shown = map.to_view(t);
        match (view.get(t), shown) {
            (Some(e), Ok(shown)) => {
                let src = match e.kind {
                    Kind::Own => t.clone(),
                    _ => tree_path(&e.source, t),
                };
                builder.set_or_remove(repo_path(&shown)?, Some(rt.values[&src].clone()));
            }
            (Some(_), Err(_)) => return Ok(Err("a path does not map to the view")),
            (None, Ok(shown)) => {
                // Remove a file only: a record can name a directory.
                let shown = repo_path(&shown)?;
                let is_file = matches!(
                    old_view.path_value(&shown).await?.as_resolved(),
                    Some(Some(v)) if id_hex(v).is_some()
                );
                if is_file {
                    builder.set_or_remove(shown, None);
                }
            }
            (None, Err(_)) => {}
        }
    }
    Ok(Ok(builder.write_tree().await?))
}

/// The view of `new`: a patch of `old_view` when it is sure, else a full
/// build. `old_view` is the exact view of `old`, or `None`. Both write to
/// `store`, the view store of `old_view`.
async fn next_view(
    old: &MergedTree,
    old_view: Option<&MergedTree>,
    new: &MergedTree,
    layer: &str,
    remap: bool,
    store: &Arc<Store>,
) -> Result<MergedTree, BoxError> {
    let patched = match old_view {
        Some(old_view) => patch_view(old, old_view, new, layer, remap).await?,
        None => Err("no exact old view"),
    };
    log_view("view", patched.as_ref().map(|_| ()).map_err(|e| *e));
    let Ok(patched) = patched else {
        return view_tree(new, layer, remap, store).await;
    };
    if verify() {
        let full = view_tree(new, layer, remap, store).await?;
        if !same(&patched, &full) {
            return Err(other(format!(
                "JJ_LAYER_VERIFY_VIEW: the incremental view {:?} differs from the full view \
                 {:?}",
                patched.tree_ids(),
                full.tree_ids()
            )));
        }
    }
    Ok(patched)
}

pub(crate) fn repo_path(p: &str) -> Result<RepoPathBuf, BoxError> {
    Ok(RepoPathBuf::from_internal_string(p)?)
}

fn same(a: &MergedTree, b: &MergedTree) -> bool {
    a.tree_ids_and_labels() == b.tree_ids_and_labels()
}

/// What a workspace shows: a layer, remapped or not, or a set of entered
/// layers (`layer` is then an `entered_id`, and `remap` is false).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub layer: String,
    pub remap: bool,
}

/// The operation attribute that records the selection of a workspace. Each
/// operation that changes it (`jj layer-add`, `jj layer-switch`) sets it.
/// One key per workspace, so workspaces do not share a selection.
fn selection_key(workspace: &WorkspaceName) -> String {
    format!("jj-layer:{}", workspace.as_str())
}

/// Record that `workspace` shows `s` from the operation of `tx` on.
pub fn record_selection(tx: &mut Transaction, workspace: &WorkspaceName, s: &Selection) {
    tx.set_attribute(selection_key(workspace), s.to_attribute());
}

impl Selection {
    /// The selection of an entered set (spec §3.5): no remap with more
    /// than one layer, or none.
    pub fn entered(set: &BTreeSet<String>, remap: bool) -> Self {
        Self {
            layer: entered_id(set),
            remap: remap && set.len() == 1,
        }
    }

    /// The entered layers: the set, or the one layer.
    pub fn layers(&self) -> BTreeSet<String> {
        entered_layers(&self.layer).into_iter().collect()
    }

    /// The attribute value: `remap=<bool> layer=<id>` for one layer (the
    /// form from before entered sets, which older binaries read), else
    /// `remap=false entered=<id>` with a newline between the IDs.
    fn to_attribute(&self) -> String {
        match entered_of(&self.layer) {
            None => format!("remap={} layer={}", self.remap, self.layer),
            Some(set) => format!("remap={} entered={}", self.remap, set.join("\n")),
        }
    }

    fn from_attribute(value: &str) -> Result<Self, BoxError> {
        let bad = || other(format!("bad jj-layer operation attribute: {value:?}"));
        let (remap, rest) = value
            .strip_prefix("remap=")
            .and_then(|v| v.split_once(' '))
            .ok_or_else(bad)?;
        let remap = match remap {
            "true" => true,
            "false" => false,
            _ => return Err(bad()),
        };
        if let Some(layer) = rest.strip_prefix("layer=") {
            return Ok(Self {
                layer: layer.to_string(),
                remap,
            });
        }
        let set: BTreeSet<String> = rest
            .strip_prefix("entered=")
            .ok_or_else(bad)?
            .split('\n')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        Ok(Self::entered(&set, remap))
    }

    /// A delta against `base`: the side only adds or only removes layers,
    /// and keeps the remap (`jj layer-enter`, `jj layer-leave`). Any other
    /// change replaces the selection (`jj layer-switch`).
    fn is_delta(&self, base: &Self) -> bool {
        let (old, new) = (base.layers(), self.layers());
        self.remap == base.remap && (new.is_superset(&old) || new.is_subset(&old))
    }

    /// The 3-way set merge of deltas: the entered layers of `base`, plus
    /// the layers that a side added, minus the layers that a side removed.
    fn merge_sets(base: &Self, sides: &[&Self]) -> Self {
        let old = base.layers();
        let mut added = BTreeSet::new();
        let mut removed = BTreeSet::new();
        for s in sides {
            let set = s.layers();
            added.extend(set.difference(&old).cloned());
            removed.extend(old.difference(&set).cloned());
        }
        let set: BTreeSet<String> = old
            .union(&added)
            .filter(|l| !removed.contains(*l))
            .cloned()
            .collect();
        Self::entered(&set, base.remap)
    }

    /// The merge of concurrent selections (docs/jj.md §8.2), before the
    /// E6 check of a set merge. `kept`: the side whose `@` the merge
    /// operation kept.
    fn merge(base: &Self, sides: &[&Self], kept: usize) -> Merge3 {
        // Distinct changes: two sides with the same change count once.
        let mut changed: Vec<&Self> = Vec::new();
        for s in sides {
            if *s != base && !changed.contains(s) {
                changed.push(s);
            }
        }
        match changed.as_slice() {
            [] => Merge3::Side(kept),
            [one] => Merge3::Side(sides.iter().position(|s| s == one).unwrap_or(kept)),
            _ if changed.iter().all(|s| s.is_delta(base)) => {
                Merge3::Sets(Self::merge_sets(base, &changed))
            }
            _ => Merge3::Side(kept),
        }
    }
}

/// The result of `Selection::merge`.
#[derive(Debug, PartialEq, Eq)]
enum Merge3 {
    /// The whole selection of one side, by index.
    Side(usize),
    /// The set merge of deltas.
    Sets(Selection),
}

/// The warning of a merge of concurrent selections that took the whole
/// selection `shown` of one side: it names the other changed sides.
/// `why`: a reason before the list, or empty. `None`: no side dropped.
fn merge_warning(
    workspace: &WorkspaceName,
    base: Option<&Selection>,
    sides: &[Option<&Selection>],
    shown: &Selection,
    why: &str,
) -> Option<String> {
    let mut dropped: Vec<String> = Vec::new();
    for s in sides.iter().flatten() {
        let name = view_name(&s.layer);
        if Some(*s) != base && *s != shown && !dropped.contains(&name) {
            dropped.push(name);
        }
    }
    let ws = workspace.as_symbol();
    if dropped.is_empty() {
        return None;
    }
    Some(format!(
        "Warning: Concurrent operations changed the layers of workspace {ws}. {why}It shows \
         {}, the selection of its working-copy commit. Dropped: {}.\nHint: Run `jj \
         layer-switch <layer>` or `jj layer-enter <path>` to show a dropped layer again.\n",
        view_name(&shown.layer),
        dropped.join("; "),
    ))
}

/// The warning of a set merge that left no entered layer, though no side
/// asked for that (two concurrent leaves of the last layers).
fn empty_warning(
    workspace: &WorkspaceName,
    sides: &[Option<&Selection>],
    merged: &Selection,
) -> Option<String> {
    let empty = |s: &Selection| entered_of(&s.layer).is_some_and(|e| e.is_empty());
    if !empty(merged) || sides.iter().flatten().any(|s| empty(s)) {
        return None;
    }
    Some(format!(
        "Warning: Concurrent operations left each entered layer of workspace {}. It shows no \
         entered layer now.\nHint: Run `jj layer-enter <path>` or `jj layer-switch <layer>` to \
         show a layer again.\n",
        workspace.as_symbol()
    ))
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Finds the selection of one workspace at an operation, from the
/// operation log. The rules follow how jj-cli makes each view (the
/// descriptions are in `op_desc.rs`). The selection moves only with `@`:
/// `jj layer-switch` always rewrites `@`.
///
/// - An operation with the attribute: its value.
/// - `undo`, `redo`: the selection at the restored operation.
/// - `op restore`: the selection at the restored operation if it put back
///   its `@` (`--what repo`), else at the parent (`--what
///   remote-tracking`).
/// - `op revert <S>`: if it put back the `@` of the parent of `S` (`--what
///   repo`), a 3-way merge: if the parent has the selection of `S`, the
///   selection of the parent of `S`; else the selection of the parent.
///   Else (`--what remote-tracking`, or `@` changed after `S`): the
///   parent.
/// - `workspace rename`: the parent, under the old name.
/// - A merge of concurrent operations: against the common ancestor, a
///   set merge of enters and leaves, else the side of the `@` that the
///   merge kept (`OpLayers::merge`).
/// - Any other operation: the selection at its parent.
///
/// The attribute key holds the workspace name, so the walk carries the
/// name that the workspace has at each operation.
///
/// `None`: the walk found no attribute (a workspace from before
/// attributes, or an abandoned history).
struct OpLayers {
    ops: Arc<dyn OpStore>,
    /// The commit store, for the E6 check of a set merge.
    store: Arc<Store>,
    /// The operation of the working copy and its selection.
    seed: (OperationId, Selection),
    /// Known selections, by operation and workspace name at it.
    known: HashMap<(OperationId, WorkspaceNameBuf), Found>,
    /// Former names of the workspace, newest first: from `layer_state` and
    /// from the renames that the walk went through.
    former: Vec<WorkspaceNameBuf>,
}

/// A selection from the operation log, and the warnings of the merges
/// that chose it (`merge_warning`). `finish` prints them once.
#[derive(Clone, Debug, Default)]
struct Found {
    sel: Option<Selection>,
    warnings: Vec<String>,
}

impl Found {
    fn of(sel: Selection) -> Self {
        Self {
            sel: Some(sel),
            warnings: Vec::new(),
        }
    }
}

impl OpLayers {
    fn at(
        &mut self,
        id: OperationId,
        name: WorkspaceNameBuf,
    ) -> BoxFuture<'_, Result<Found, BoxError>> {
        Box::pin(async move {
            let key = (id, name);
            if let Some(s) = self.known.get(&key) {
                return Ok(s.clone());
            }
            let s = self.walk(key.0.clone(), key.1.clone()).await?;
            self.known.insert(key, s.clone());
            Ok(s)
        })
    }

    async fn read(&self, id: &OperationId) -> Result<Option<op_store::Operation>, BoxError> {
        match self.ops.read_operation(id).await {
            Ok(op) => Ok(Some(op)),
            // `jj op abandon` removed it: no answer from this side.
            Err(OpStoreError::ObjectNotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn view(&self, id: &OperationId) -> Result<Option<op_store::View>, BoxError> {
        Ok(match self.read(id).await? {
            Some(op) => Some(self.ops.read_view(&op.view_id).await?),
            None => None,
        })
    }

    /// A loop along single parents, so a long log does not recurse.
    async fn walk(
        &mut self,
        mut id: OperationId,
        mut name: WorkspaceNameBuf,
    ) -> Result<Found, BoxError> {
        loop {
            if id == self.seed.0 {
                return Ok(Found::of(self.seed.1.clone()));
            }
            if let Some(s) = self.known.get(&(id.clone(), name.clone())) {
                return Ok(s.clone());
            }
            if id == *self.ops.root_operation_id() {
                return Ok(Found::default());
            }
            let Some(op) = self.read(&id).await? else {
                return Ok(Found::default());
            };
            if let Some(v) = op.metadata.attributes.get(&selection_key(&name)) {
                return Selection::from_attribute(v).map(Found::of);
            }
            let parent = match op.parents.as_slice() {
                [p] => Some(p.clone()),
                _ => None,
            };
            match op_desc::parse(&op.metadata.description) {
                OpDesc::Undo(target) | OpDesc::Redo(target) => {
                    if let Some(target) = OperationId::try_from_hex(target) {
                        id = target;
                        continue;
                    }
                }
                OpDesc::Restore(target) => {
                    if let (Some(target), Some(parent)) =
                        (OperationId::try_from_hex(target), &parent)
                    {
                        id = if self.restored(&op, &target, &name).await? {
                            target
                        } else {
                            parent.clone()
                        };
                        continue;
                    }
                }
                OpDesc::Revert(reverted) => {
                    if let (Some(reverted), Some(parent)) =
                        (OperationId::try_from_hex(reverted), parent)
                    {
                        return self.revert(&op, parent, reverted, name).await;
                    }
                }
                OpDesc::Rename => {
                    if let Some(parent) = &parent
                        && let Some(old) = self.renamed_from(&op, parent, &name).await?
                    {
                        if !self.former.contains(&old) {
                            self.former.push(old.clone());
                        }
                        name = old;
                    }
                }
                // Created before this workspace had an attribute.
                OpDesc::AddWorkspace(symbol) => {
                    if symbol == name.as_symbol().to_string() {
                        return Ok(Found::default());
                    }
                }
                OpDesc::Other => {}
            }
            match op.parents.as_slice() {
                [] => return Ok(Found::default()),
                [parent] => id = parent.clone(),
                parents => return self.merge(&op, parents.to_vec(), name).await,
            }
        }
    }

    /// `op restore` put back the `@` of the target (`--what repo`).
    /// `--what remote-tracking` keeps the parent's.
    async fn restored(
        &self,
        op: &op_store::Operation,
        target: &OperationId,
        name: &WorkspaceName,
    ) -> Result<bool, BoxError> {
        let now = self.ops.read_view(&op.view_id).await?;
        let target = self.view(target).await?;
        Ok(target.is_some()
            && self.wc_commit(Some(&now), name) == self.wc_commit(target.as_ref(), name))
    }

    /// The old name, if `op` renamed workspace `name`: the name in the
    /// parent's view with the same working-copy commit.
    async fn renamed_from(
        &self,
        op: &op_store::Operation,
        parent: &OperationId,
        name: &WorkspaceName,
    ) -> Result<Option<WorkspaceNameBuf>, BoxError> {
        let now = self.ops.read_view(&op.view_id).await?;
        let Some(before) = self.view(parent).await? else {
            return Ok(None);
        };
        let Some(commit) = now.wc_commit_ids.get(name) else {
            return Ok(None);
        };
        if before.wc_commit_ids.contains_key(name) {
            return Ok(None);
        }
        Ok(before
            .wc_commit_ids
            .iter()
            .find(|(n, c)| *c == commit && !now.wc_commit_ids.contains_key(*n))
            .map(|(n, _)| n.clone()))
    }

    /// The name of workspace `name` in `view`: `name` if the view has it,
    /// else the newest former name that the view has.
    fn name_in(&self, view: Option<&op_store::View>, name: &WorkspaceName) -> WorkspaceNameBuf {
        let has = |n: &WorkspaceName| view.is_some_and(|v| v.wc_commit_ids.contains_key(n));
        if has(name) {
            return name.to_owned();
        }
        self.former
            .iter()
            .find(|n| has(n))
            .cloned()
            .unwrap_or_else(|| name.to_owned())
    }

    /// The working-copy commit of workspace `name` in `view`.
    fn wc_commit(&self, view: Option<&op_store::View>, name: &WorkspaceName) -> Option<CommitId> {
        let name = self.name_in(view, name);
        view?.wc_commit_ids.get(&name).cloned()
    }

    async fn revert(
        &mut self,
        op: &op_store::Operation,
        parent: OperationId,
        reverted: OperationId,
        name: WorkspaceNameBuf,
    ) -> Result<Found, BoxError> {
        let view = self.ops.read_view(&op.view_id).await?;
        let parent_view = self.view(&parent).await?;
        let now = self.at(parent, name.clone()).await?;
        let Some(reverted_op) = self.read(&reverted).await? else {
            return Ok(now);
        };
        let [before] = reverted_op.parents.as_slice() else {
            return Ok(now);
        };
        let reverted_view = self.ops.read_view(&reverted_op.view_id).await?;
        let before_view = self.view(before).await?;
        // The layer moves only with `@`: the revert put back the `@` of
        // the parent of `S`. Not so with `--what remote-tracking`, or after
        // an operation that changed `@` again.
        let wc = self.wc_commit(Some(&view), &name);
        if wc == self.wc_commit(parent_view.as_ref(), &name)
            || wc != self.wc_commit(before_view.as_ref(), &name)
        {
            return Ok(now);
        }
        let name = self.name_in(Some(&reverted_view), &name);
        let at_reverted = self.at(reverted, name.clone()).await?;
        let name = self.name_in(before_view.as_ref(), &name);
        let before = self.at(before.clone(), name).await?;
        Ok(if now.sel == at_reverted.sel {
            before
        } else {
            now
        })
    }

    /// A merge of concurrent operations (docs/jj.md §8.2). Against the
    /// common ancestor: enters and leaves only give a set merge, if it has
    /// no new E6. Else the whole selection of the side whose `@` the merge
    /// kept, so the selection follows the commit that jj shows. At a
    /// conflict, jj-lib keeps the `@` of its first parent and shows the
    /// other `@` as a divergent rewrite. A side with no answer (an
    /// abandoned history) follows the same rule.
    async fn merge(
        &mut self,
        op: &op_store::Operation,
        parents: Vec<OperationId>,
        name: WorkspaceNameBuf,
    ) -> Result<Found, BoxError> {
        let view = self.ops.read_view(&op.view_id).await?;
        let kept_wc = self.wc_commit(Some(&view), &name);
        let mut sides = Vec::new();
        let mut kept = None;
        for (i, p) in parents.iter().enumerate() {
            let side_view = self.view(p).await?;
            if kept.is_none()
                && kept_wc.is_some()
                && self.wc_commit(side_view.as_ref(), &name) == kept_wc
            {
                kept = Some(i);
            }
            let n = self.name_in(side_view.as_ref(), &name);
            sides.push(self.at(p.clone(), n).await?);
        }
        let kept = kept.unwrap_or(0);
        if sides.iter().all(|s| s.sel == sides[0].sel) {
            return Ok(sides.swap_remove(kept));
        }
        let mut heads = Vec::new();
        for p in &parents {
            if let Some(data) = self.read(p).await? {
                heads.push(Operation::new(self.ops.clone(), p.clone(), data));
            }
        }
        let (first, rest) = heads
            .split_first()
            .ok_or_else(|| other("no merge parents"))?;
        let base = match closest_common_ancestors([first.clone()], rest.iter().cloned())
            .await?
            .first()
        {
            Some(op) => {
                let view = self.view(op.id()).await?;
                let n = self.name_in(view.as_ref(), &name);
                self.at(op.id().clone(), n).await?.sel
            }
            None => None,
        };
        let sels: Vec<Option<Selection>> = sides.iter().map(|s| s.sel.clone()).collect();
        let refs: Vec<Option<&Selection>> = sels.iter().map(Option::as_ref).collect();
        let mut why = String::new();
        let pick = match (&base, refs.iter().all(Option::is_some)) {
            (Some(b), true) => {
                let known: Vec<&Selection> = refs.iter().flatten().copied().collect();
                match Selection::merge(b, &known, kept) {
                    Merge3::Side(i) => Some(i),
                    Merge3::Sets(set) => match self.new_e6(&view, &name, b, &set).await {
                        Some(reason) => {
                            why = reason;
                            Some(kept)
                        }
                        None => {
                            let mut warnings: Vec<String> = sides
                                .iter()
                                .filter(|s| s.sel.as_ref() != Some(b))
                                .flat_map(|s| s.warnings.clone())
                                .collect();
                            warnings.extend(empty_warning(&name, &refs, &set));
                            return Ok(Found {
                                sel: Some(set),
                                warnings,
                            });
                        }
                    },
                }
            }
            // Partial knowledge: the one known side that changed, else the
            // kept side if it changed, else the first that changed.
            _ => {
                let changed: Vec<usize> = (0..refs.len())
                    .filter(|&i| refs[i].is_some() && refs[i] != base.as_ref())
                    .collect();
                match changed.first() {
                    None => None,
                    Some(_) if changed.contains(&kept) => Some(kept),
                    Some(&first) => Some(first),
                }
            }
        };
        let Some(i) = pick else {
            return Ok(Found {
                sel: base,
                warnings: Vec::new(),
            });
        };
        let mut found = sides.swap_remove(i);
        if let Some(shown) = &found.sel {
            found
                .warnings
                .extend(merge_warning(&name, base.as_ref(), &refs, shown, &why));
        }
        Ok(found)
    }

    /// Why a set merge falls back to the kept side: a new E6 in the view
    /// of `set` at the kept `@`, or an error of that check. `None` if the
    /// set adds no layer to `base`: a leave only warns about an E6, as
    /// `jj layer-leave` does.
    async fn new_e6(
        &self,
        view: &op_store::View,
        name: &WorkspaceName,
        base: &Selection,
        set: &Selection,
    ) -> Option<String> {
        if set.layers().is_subset(&base.layers()) {
            return None;
        }
        let id = self.wc_commit(Some(view), name)?;
        let check = async {
            let tree = self.store.get_commit_async(&id).await?.tree();
            prefetch::prefetch_view(&tree, &set.layer, None).await?;
            let mut rt = read_tree(&tree, &set.layer).await?;
            let repo = load_repo(&mut rt, &set.layer)?;
            Ok::<_, BoxError>(new_conflicts(&repo, set))
        };
        let name = view_name(&set.layer);
        match check.await {
            Ok(c) if c.is_empty() => None,
            Ok(c) => Some(format!(
                "The merge of the entered layers ({name}) has a contribution conflict (E6): \
                 {}. ",
                c.join("; ")
            )),
            Err(e) => Some(format!(
                "The E6 check of the merged entered layers ({name}) failed: {e}. "
            )),
        }
    }
}

pub struct LayerWorkingCopy {
    store: Arc<Store>,
    /// Store of the view trees (`crate::view_store`): `tree_state` and
    /// `view` read and write their trees there.
    view_store: Arc<Store>,
    wc_path: PathBuf,
    state_path: PathBuf,
    settings: TreeStateSettings,
    /// To read the operation log in `finish`.
    user_settings: UserSettings,
    stores: ExtraStores,
    state: LayerState,
    repo_tree: MergedTree,
    /// View of `repo_tree`. The disk can differ at refused edits.
    view: MergedTree,
    tree_state: TreeState,
}

impl LayerWorkingCopy {
    pub const NAME: &str = "layer";

    pub fn layer(&self) -> &str {
        &self.state.layer
    }

    /// Whether the view is remapped (spec §4.6).
    pub fn remap(&self) -> bool {
        self.state.remap
    }

    /// View of the repo tree. The disk differs from it at refused edits.
    pub(crate) fn view(&self) -> &MergedTree {
        &self.view
    }

    /// The repo tree of the last check-out or snapshot.
    pub(crate) fn repo_tree(&self) -> &MergedTree {
        &self.repo_tree
    }

    /// Store of the view trees (`crate::view_store`).
    pub(crate) fn view_store(&self) -> &Arc<Store> {
        &self.view_store
    }

    /// The state directory (`.jj/working_copy`).
    pub(crate) fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// Tree on disk at the last snapshot.
    pub(crate) fn disk(&self) -> &MergedTree {
        self.tree_state.current_tree()
    }

    /// The view of `tree` if `tree` is the repo tree of the last check-out
    /// or snapshot. Saves a rebuild of the view.
    pub(crate) fn view_of(&self, tree: &MergedTree) -> Option<&MergedTree> {
        self.exact_view().filter(|_| same(&self.repo_tree, tree))
    }

    /// The view if it is exact: a state file from before the `view` field
    /// has none.
    fn exact_view(&self) -> Option<&MergedTree> {
        self.state.view.is_some().then_some(&self.view)
    }

    /// Copy the files of refused edits (disk differs from view) that
    /// `matcher` matches to `.jj/working_copy/refused/`, before the view
    /// replaces them.
    pub(crate) async fn save_refused(&self, matcher: &dyn Matcher) -> Result<(), BoxError> {
        let dir = self.state_path.join("refused");
        let mut saved = Vec::new();
        let mut diff = self.view.diff(self.disk(), matcher);
        while let Some(entry) = diff.next().await {
            if entry.values?.after.is_absent() {
                continue;
            }
            let dst = entry.path.to_fs_path(&dir)?;
            fs::create_dir_all(dst.parent().unwrap())?;
            fs::copy(entry.path.to_fs_path(&self.wc_path)?, dst)?;
            saved.push(entry.path.as_internal_file_string().to_string());
        }
        if !saved.is_empty() {
            let mut text = format!(
                "Warning: The view replaced refused edits. Copies are in {}:\n",
                dir.display()
            );
            for p in saved {
                text.push_str(&format!("  {p}\n"));
            }
            let _ = std::io::stderr().write_all(text.as_bytes());
        }
        Ok(())
    }

    /// The view is exact and the disk at the last snapshot equals it (no
    /// refused edits).
    pub(crate) fn disk_is_view(&self) -> bool {
        self.exact_view().is_some_and(|v| same(v, self.disk()))
    }

    /// Same operation, repo tree, view and disk.
    pub(crate) fn same_state(&self, other: &Self) -> bool {
        self.state.op == other.state.op
            && same(&self.repo_tree, &other.repo_tree)
            && same(&self.view, &other.view)
            && same(self.disk(), other.disk())
    }

    /// The trees of this state in the view store: the view and the disk
    /// tree (it differs at refused edits). The repo tree is in the backend.
    fn view_roots(&self) -> Vec<TreeId> {
        let (view, disk) = (self.view.tree_ids(), self.disk().tree_ids());
        view.iter().chain(disk.iter()).cloned().collect()
    }

    /// `jj layer-gc`: remove the view trees that the state does not need,
    /// under the working-copy lock.
    pub(crate) async fn gc_view_store(
        &self,
        grace: std::time::Duration,
    ) -> Result<view_store::GcStats, BoxError> {
        let _lock = FileLock::lock(self.state_path.join("working_copy.lock"))?;
        let wc = self.reopen()?;
        view_store::gc(&wc.view_store, &wc.state_path, wc.view_roots(), grace).await
    }

    /// Run `gc` on the view store if it passed its threshold. Keep the
    /// trees of the state before the command too: a command of this
    /// workspace that started without the lock may still read them. A
    /// failure only prints a warning: the operation is already done.
    async fn auto_gc(&self, old_roots: &[TreeId]) {
        let why = match view_store::needs_gc(&self.state_path) {
            Ok(false) => return,
            Ok(true) => {
                let roots = self
                    .view_roots()
                    .into_iter()
                    .chain(old_roots.iter().cloned());
                let gc = view_store::gc(
                    &self.view_store,
                    &self.state_path,
                    roots,
                    view_store::GC_GRACE,
                );
                match gc.await {
                    Ok(s) => {
                        log_line(&format!(
                            "view-store gc: {} removed, {} left",
                            s.removed, s.left
                        ));
                        return;
                    }
                    Err(e) => e,
                }
            }
            Err(e) => e.into(),
        };
        let _ = writeln!(
            std::io::stderr(),
            "Warning: Cannot clean the view store: {why}"
        );
    }

    /// Run `f` with the working-copy lock held, on the state read after
    /// taking the lock.
    pub(crate) fn with_lock<T>(
        &self,
        f: impl FnOnce(&Self) -> T,
    ) -> Result<T, WorkingCopyStateError> {
        let _lock = FileLock::lock(self.state_path.join("working_copy.lock"))
            .map_err(|e| err("lock working copy", e))?;
        let wc = self.reopen()?;
        Ok(f(&wc))
    }

    /// Read the state files again.
    fn reopen(&self) -> Result<Self, WorkingCopyStateError> {
        Self::open(
            self.store.clone(),
            self.wc_path.clone(),
            self.state_path.clone(),
            &self.user_settings,
            self.stores,
        )
    }

    /// The layer and remap of this workspace at operation `op`, from the
    /// operation log (`OpLayers`). `None`: no operation sets them.
    pub(crate) async fn selection_at(
        &self,
        op: &OperationId,
    ) -> Result<Option<Selection>, BoxError> {
        Ok(self.found_at(op).await?.sel)
    }

    /// `selection_at`, with the warnings of the merges that chose it.
    async fn found_at(&self, op: &OperationId) -> Result<Found, BoxError> {
        if *op == self.state.op {
            return Ok(Found::of(self.selection()));
        }
        let repo_path = DefaultWorkspaceLoaderFactory
            .create(&self.wc_path)?
            .repo_path()
            .to_owned();
        let root = RootOperationData {
            root_commit_id: self.store.root_commit_id().clone(),
        };
        // In a block: `StoreFactories` is not `Send`, so it must not live
        // across the await below.
        let ops: Arc<dyn OpStore> = {
            let mut factories = default_backend_factories();
            factories.merge((self.stores)());
            Arc::from(factories.load_op_store(
                &self.user_settings,
                &repo_path.join("op_store"),
                root,
            )?)
        };
        let mut walk = OpLayers {
            ops,
            store: self.store.clone(),
            seed: (self.state.op.clone(), self.selection()),
            known: HashMap::new(),
            former: self.state.former.iter().rev().cloned().collect(),
        };
        walk.at(op.clone(), self.state.workspace.clone()).await
    }

    pub(crate) fn selection(&self) -> Selection {
        Selection {
            layer: self.state.layer.clone(),
            remap: self.state.remap,
        }
    }

    fn open(
        store: Arc<Store>,
        wc_path: PathBuf,
        state_path: PathBuf,
        user_settings: &UserSettings,
        stores: ExtraStores,
    ) -> Result<Self, WorkingCopyStateError> {
        let settings = TreeStateSettings::try_from_user_settings(user_settings)
            .map_err(|e| err("tree state settings", e))?;
        let state = LayerState::load(&state_path)?;
        let view_store = view_store::open(&store, &state_path);
        let tree_state = TreeState::load(
            view_store.clone(),
            wc_path.clone(),
            state_path.clone(),
            &settings,
        )
        .map_err(|e| err("load tree state", e))?;
        let repo_tree = merged_tree(&store, &state.tree);
        let view = match &state.view {
            Some(view) => merged_tree(&view_store, view),
            None => tree_state.current_tree().clone(),
        };
        Ok(Self {
            store,
            view_store,
            wc_path,
            state_path,
            settings,
            user_settings: user_settings.clone(),
            stores,
            state,
            repo_tree,
            view,
            tree_state,
        })
    }
}

#[async_trait(?Send)]
impl WorkingCopy for LayerWorkingCopy {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn workspace_name(&self) -> &WorkspaceName {
        &self.state.workspace
    }

    fn operation_id(&self) -> &OperationId {
        &self.state.op
    }

    fn tree(&self) -> Result<&MergedTree, WorkingCopyStateError> {
        Ok(&self.repo_tree)
    }

    fn sparse_patterns(&self) -> Result<&[RepoPathBuf], WorkingCopyStateError> {
        Ok(self.tree_state.sparse_patterns())
    }

    async fn start_mutation(&self) -> Result<Box<dyn LockedWorkingCopy>, WorkingCopyStateError> {
        let lock = FileLock::lock(self.state_path.join("working_copy.lock"))
            .map_err(|e| err("lock working copy", e))?;
        // Re-read the state after taking the lock.
        let wc = self.reopen()?;
        Ok(Box::new(LockedLayerWorkingCopy {
            old_op: wc.state.op.clone(),
            old_tree: wc.repo_tree.clone(),
            old_roots: wc.view_roots(),
            wc,
            dirty: false,
            pending_view: None,
            adopted: None,
            left: Vec::new(),
            _lock: lock,
        }))
    }
}

/// Give the new working copy in `state_path` the tree state, repo tree and
/// view of `src`, after a clone of its files. Its operation and workspace
/// stay. The file states hold mtime and size, which a clone keeps. The
/// view store comes too: the trees of the tree state are there.
pub(crate) fn adopt_state(
    src: &LayerWorkingCopy,
    state_path: &std::path::Path,
) -> Result<(), WorkingCopyStateError> {
    view_store::copy(&src.state_path, state_path).map_err(|e| err("copy the view store", e))?;
    let tmp = state_path.join("tree_state.tmp");
    fs::copy(src.state_path.join("tree_state"), &tmp).map_err(|e| err("copy tree_state", e))?;
    fs::rename(&tmp, state_path.join("tree_state")).map_err(|e| err("copy tree_state", e))?;
    let mut state = LayerState::load(state_path)?;
    state.tree = src.state.tree.clone();
    state.view = src.state.view.clone();
    state.save(state_path)
}

/// Store factories on top of jj's defaults, for example jj-server's
/// (`crates/jj-layer-server`). A `fn`, because `StoreFactories` is not
/// `Send` or `Sync`.
pub type ExtraStores = fn() -> StoreFactories;

/// Builds layer working copies. `layer` is set only to init a new one.
pub struct LayerWorkingCopyFactory {
    pub layer: Option<String>,
    /// Remapped view of a new working copy (spec §4.6).
    pub remap: bool,
    /// To open the operation store of the repo.
    pub stores: ExtraStores,
}

impl WorkingCopyFactory for LayerWorkingCopyFactory {
    fn init_working_copy(
        &self,
        store: Arc<Store>,
        working_copy_path: PathBuf,
        state_path: PathBuf,
        operation_id: OperationId,
        workspace_name: WorkspaceNameBuf,
        settings: &UserSettings,
    ) -> Result<Box<dyn WorkingCopy>, WorkingCopyStateError> {
        let layer = self
            .layer
            .clone()
            .ok_or_else(|| err("init layer working copy", other("no layer given")))?;
        let tree_settings = TreeStateSettings::try_from_user_settings(settings)
            .map_err(|e| err("tree state settings", e))?;
        TreeState::init(
            view_store::open(&store, &state_path),
            working_copy_path.clone(),
            state_path.clone(),
            &tree_settings,
        )
        .map_err(|e| err("init tree state", e))?;
        LayerState {
            layer,
            remap: self.remap,
            op: operation_id,
            workspace: workspace_name,
            former: Vec::new(),
            tree: tree_ref(&store.empty_merged_tree()),
            view: Some(tree_ref(&store.empty_merged_tree())),
            refused: BTreeMap::new(),
        }
        .save(&state_path)?;
        Ok(Box::new(LayerWorkingCopy::open(
            store,
            working_copy_path,
            state_path,
            settings,
            self.stores,
        )?))
    }

    fn load_working_copy(
        &self,
        store: Arc<Store>,
        working_copy_path: PathBuf,
        state_path: PathBuf,
        settings: &UserSettings,
    ) -> Result<Box<dyn WorkingCopy>, WorkingCopyStateError> {
        Ok(Box::new(LayerWorkingCopy::open(
            store,
            working_copy_path,
            state_path,
            settings,
            self.stores,
        )?))
    }
}

struct LockedLayerWorkingCopy {
    wc: LayerWorkingCopy,
    old_op: OperationId,
    old_tree: MergedTree,
    /// `LayerWorkingCopy::view_roots` before the command.
    old_roots: Vec<TreeId>,
    dirty: bool,
    /// View to write to disk in `finish`, after jj commits the operation.
    pending_view: Option<MergedTree>,
    /// State directory of a parallel first check-out (`par_checkout`).
    /// `finish` moves its tree state into place.
    adopted: Option<PathBuf>,
    /// Layers that a selection change took out of the view: `finish`
    /// removes their directories if only ignored files are left.
    left: Vec<String>,
    _lock: FileLock,
}

/// View edits mapped to a new repo tree.
struct Mapped {
    tree: MergedTree,
    /// Refused edits: they stay on disk and out of the commit.
    refused: Vec<Diag>,
    /// Disk value of each view path whose edit is not in `tree`.
    kept: Vec<(RepoPathBuf, MergedTreeValue)>,
}

impl LockedLayerWorkingCopy {
    /// The part of the repo tree that `write_back` needs for the edits
    /// `view` -> `disk`: `read_paths` at their repo view paths. `None`
    /// when only a full read is sure (see `patch_view`).
    async fn read_for_edits(
        &self,
        view: &MergedTree,
        disk: &MergedTree,
    ) -> Result<Option<RepoTree>, BoxError> {
        let (tree, layer) = (&self.wc.repo_tree, &self.wc.state.layer);
        if self.wc.exact_view().is_none() || !resolved(view) || !resolved(disk) {
            return Ok(None);
        }
        let Some(ids) = patch_closure(tree, layer).await? else {
            return Ok(None);
        };
        let mut meta = read_paths(tree, &ids, &BTreeSet::new()).await?;
        let map = path_map(&load_repo(&mut meta, layer)?, layer, self.wc.state.remap)?;
        let limit = patch_limit();
        let mut targets = BTreeSet::new();
        let mut diff = view.diff(disk, &EverythingMatcher);
        while let Some(entry) = diff.next().await {
            entry.values?;
            // A path with no repo view path is refused before the model.
            if let Ok(p) = map.to_repo(entry.path.as_internal_file_string()) {
                targets.insert(p);
            }
            if targets.len() > limit {
                return Ok(None);
            }
        }
        Ok(Some(read_paths(tree, &ids, &targets).await?))
    }

    /// `write_back` from the paths of the edits only when it is sure, else
    /// from the full read.
    async fn map_edits(
        &mut self,
        view: &MergedTree,
        disk: &MergedTree,
    ) -> Result<Mapped, BoxError> {
        let layer = self.wc.state.layer.clone();
        let Some(mut rt) = self.read_for_edits(view, disk).await? else {
            log_view("write-back", Err("not sure"));
            let mut rt = read_tree(&self.wc.repo_tree, &layer).await?;
            return self.write_back(&mut rt, view, disk).await;
        };
        log_view("write-back", Ok(()));
        let mapped = self.write_back(&mut rt, view, disk).await?;
        if verify() {
            let mut full = read_tree(&self.wc.repo_tree, &layer).await?;
            let check = self.write_back(&mut full, view, disk).await?;
            if !same(&check.tree, &mapped.tree) || check.refused != mapped.refused {
                return Err(other(format!(
                    "JJ_LAYER_VERIFY_VIEW: the write-back from the edited paths gives {:?} and \
                     {:?}, the full write-back {:?} and {:?}",
                    mapped.tree.tree_ids(),
                    mapped.refused,
                    check.tree.tree_ids(),
                    check.refused
                )));
            }
        }
        Ok(mapped)
    }

    /// Map the view edits (`view` -> `disk`) to repo changes. Allowed edits
    /// go into the new tree; refused edits are only reported. In a
    /// remapped view, each view path first maps to its repo view path; a
    /// path with no repo view path is refused (E1).
    async fn write_back(
        &mut self,
        rt: &mut RepoTree,
        view: &MergedTree,
        disk: &MergedTree,
    ) -> Result<Mapped, BoxError> {
        let repo = load_repo(rt, &self.wc.state.layer)?;
        let layer = self.wc.state.layer.clone();
        let remap = path_map(&repo, &layer, self.wc.state.remap)?;

        // Keyed by repo view path; `shown` gives back the view path.
        let mut changes = BTreeMap::new();
        let mut after_values = HashMap::new();
        let mut shown = HashMap::new();
        let mut unmapped = Vec::new();
        let mut diff = view.diff(disk, &EverythingMatcher);
        while let Some(entry) = diff.next().await {
            let path = entry.path.as_internal_file_string().to_string();
            let after = entry.values?.after;
            // A conflict that is still there after an edit maps like a
            // file: it goes to the same repo path as its resolution would.
            let is_tree = |t: &Option<TreeValue>| matches!(t, Some(TreeValue::Tree(_)));
            let change = match after.as_resolved() {
                Some(None) => Change::Delete,
                Some(Some(v)) if id_hex(v).is_some() => Change::Put(id_hex(v).unwrap()),
                None if !after.iter().any(is_tree) => Change::Put(conflict_oid(&after)),
                _ => return Err(other(format!("{path}: unsupported file type"))),
            };
            let rv = match remap.to_repo(&path) {
                Ok(rv) => rv,
                Err(e) => {
                    unmapped.push((Diag::new("E1", &layer, &path, e.to_string()), after));
                    continue;
                }
            };
            changes.insert(rv.clone(), change);
            after_values.insert(rv.clone(), after);
            shown.insert(rv, path);
        }

        let map = |changes: &BTreeMap<String, Change>, rt: &mut RepoTree| {
            write_back(&repo, &layer, changes, rt).map_err(|e| other(e.to_string()))
        };
        let mut plan = map(&changes, rt)?;
        let mut refused = std::mem::take(&mut plan.refused);
        let mut kept: BTreeSet<String> = refused.iter().map(|d| d.path.clone()).collect();
        // A refused edit whose file did not change stays refused, even if
        // the rules allow it now (a `LAYER.toml` edit made its layer
        // writable). It lands only after the user edits it again.
        for rv in changes.keys() {
            match self.wc.state.refused.get(&shown[rv]) {
                Some((key, code)) if !kept.contains(rv) && *key == value_key(&after_values[rv]) => {
                    refused.push(Diag::new(code, &layer, rv, NOW_ALLOWED));
                    kept.insert(rv.clone());
                }
                _ => {}
            }
        }
        if !refused.is_empty() {
            // Map the allowed edits again on their own: a plan with
            // refusals must not be applied (`Plan::refused`).
            let allowed = changes
                .iter()
                .filter(|(p, _)| !kept.contains(*p))
                .map(|(p, c)| (p.clone(), c.clone()))
                .collect();
            plan = map(&allowed, rt)?;
            if !plan.refused.is_empty() || !kept.iter().all(|p| changes.contains_key(p)) {
                // Not a clean split: keep all edits out of the commit.
                refused.append(&mut plan.refused);
                plan.changes.clear();
                kept = changes.keys().cloned().collect();
            }
        }

        let mut builder = MergedTreeBuilder::new(self.wc.repo_tree.clone());
        for (path, change) in plan.changes {
            let rp = repo_path(&path)?;
            let value = match change {
                RepoChange::Put { from, .. } => after_values[&from].clone(),
                RepoChange::Bytes(bytes) => {
                    let id = self.wc.store.write_file(&rp, &mut bytes.as_slice()).await?;
                    Merge::normal(TreeValue::File {
                        id,
                        executable: false,
                        copy_id: CopyId::placeholder(),
                    })
                }
                RepoChange::Delete => Merge::absent(),
            };
            set_value(&mut builder, rp, value)?;
        }
        // Report and keep refused edits at their view paths.
        for d in &mut refused {
            if let Some(v) = shown.get(&d.path) {
                d.path = v.clone();
            }
        }
        let mut kept = kept
            .into_iter()
            .map(|p| Ok((repo_path(&shown[&p])?, after_values[&p].clone())))
            .collect::<Result<Vec<_>, BoxError>>()?;
        for (d, after) in unmapped {
            kept.push((repo_path(&d.path)?, after));
            refused.push(d);
        }
        Ok(Mapped {
            tree: builder.write_tree().await?,
            refused,
            kept,
        })
    }

    /// Show `s` for the repo tree: `finish` writes the new view to disk.
    /// Refused edits are saved first, as a check-out does.
    async fn switch(&mut self, s: Selection) -> Result<(), BoxError> {
        prefetch::prefetch_view(&self.wc.repo_tree, &s.layer, None).await?;
        let view = view_tree(&self.wc.repo_tree, &s.layer, s.remap, &self.wc.view_store).await?;
        // The directories of the layers that leave the view, at real paths.
        if !s.remap && !self.wc.state.remap {
            let old = closure_ids(&self.wc.repo_tree, &self.wc.state.layer).await?;
            let new = closure_ids(&self.wc.repo_tree, &s.layer).await?;
            self.left = old
                .difference(&new)
                .filter(|l| entered_of(l).is_none() && *l != ROOT)
                .cloned()
                .collect();
        }
        self.wc.save_refused(&EverythingMatcher).await?;
        self.wc.state.layer = s.layer;
        self.wc.state.remap = s.remap;
        self.pending_view = Some(view.clone());
        let tree = self.wc.repo_tree.clone();
        self.set_trees(tree, view);
        Ok(())
    }

    /// Set the repo tree and its view tree.
    fn set_trees(&mut self, tree: MergedTree, view: MergedTree) {
        self.wc.state.tree = tree_ref(&tree);
        self.wc.state.view = Some(tree_ref(&view));
        self.wc.repo_tree = tree;
        self.wc.view = view;
        self.dirty = true;
    }
}

/// The reason of a refusal that only an earlier snapshot made.
const NOW_ALLOWED: &str = "refused before, and the file did not change since. The rules allow \
     the edit now: edit the file again to commit it, or run `jj layer-restore`";

/// Print refused edits as a jj warning. jj-cli shows no message from a
/// working copy, so write to stderr in its format.
fn warn_refused(layer: &str, refused: &[Diag]) {
    // "Layer product", "Layers a, b".
    let name = view_name(layer);
    let name = format!("{}{}", name[..1].to_uppercase(), &name[1..]);
    let mut text = format!("Warning: {name} refused these edits. They are not in the commit:\n");
    for d in refused {
        text.push_str(&format!("  {} {}: {}\n", d.code, d.path, d.msg));
    }
    text.push_str(
        "Hint: Run `jj layer-restore` to put back the view at these paths, or undo the edits \
         by hand. Both `jj layer-restore` and a check-out keep a copy of each refused file in \
         .jj/working_copy/refused/.\n",
    );
    let _ = std::io::stderr().write_all(text.as_bytes());
}

/// After `layer` left the view (spec §3.5): a layer that is not checked
/// out has no directory. Before the check-out of the new view, list the
/// files under its directory that the check-out leaves (not tracked in
/// `disk`) and that no ignore rule names. `None`: no directory, or the new
/// view has paths in it. The ignore rules are the `.gitignore` files on
/// disk; a file that only a global ignore names counts as not ignored.
async fn left_files(
    root: &Path,
    disk: &MergedTree,
    view: &MergedTree,
    layer: &str,
) -> Result<Option<Vec<String>>, BoxError> {
    let rp = repo_path(layer)?;
    let dir = rp.to_fs_path(root)?;
    if !dir.is_dir() || view.path_value(&rp).await?.is_present() {
        return Ok(None);
    }
    let mut ignores = ignores(&GitIgnoreFile::empty())?;
    let mut above = RepoPathBuf::root();
    for name in layer.split('/') {
        ignores = ignores.chain_with_file(&above, above.to_fs_path(root)?.join(".gitignore"))?;
        above = repo_path(&match above.is_root() {
            true => name.to_string(),
            false => format!("{}/{name}", above.as_internal_file_string()),
        })?;
    }
    let mut found = Vec::new();
    kept_files(&dir, layer, &ignores, &mut found)?;
    let mut kept = Vec::new();
    for p in found {
        let tracked = match repo_path(&p) {
            Ok(rp) => disk.path_value(&rp).await?.is_present(),
            Err(_) => false,
        };
        if !tracked {
            kept.push(p);
        }
    }
    Ok(Some(kept))
}

/// After the check-out: remove the directory of a layer that left if only
/// ignored files are left in it (for example build output), as Git's cone
/// mode does, then each empty directory above it. A directory with
/// another file (`kept`) stays, with a warning.
fn remove_left_dir(root: &Path, layer: &str, kept: &[String]) -> Result<(), BoxError> {
    let dir = repo_path(layer)?.to_fs_path(root)?;
    if !dir.is_dir() {
        return Ok(());
    }
    if !kept.is_empty() {
        let mut text = format!(
            "Warning: Kept {}: layer {layer} left the view, and these files in it are not \
             ignored:\n",
            dir.display()
        );
        for p in kept.iter().take(20) {
            text.push_str(&format!("  {p}\n"));
        }
        let _ = std::io::stderr().write_all(text.as_bytes());
        return Ok(());
    }
    fs::remove_dir_all(&dir)?;
    let mut up = dir.parent();
    while let Some(d) = up.filter(|d| *d != root) {
        if fs::remove_dir(d).is_err() {
            break;
        }
        up = d.parent();
    }
    Ok(())
}

/// The files under `dir` (repo path `path`) that `ignores` and the
/// `.gitignore` files below do not ignore.
fn kept_files(
    dir: &Path,
    path: &str,
    ignores: &Arc<GitIgnoreFile>,
    out: &mut Vec<String>,
) -> Result<(), BoxError> {
    let ignores = ignores.chain_with_file(&repo_path(path)?, dir.join(".gitignore"))?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let child = format!("{path}/{}", name.to_string_lossy());
        let Ok(rp) = repo_path(&child) else {
            out.push(child);
            continue;
        };
        if entry.file_type()?.is_dir() {
            if !ignores.matches_dir(&rp) {
                kept_files(&entry.path(), &child, &ignores, out)?;
            }
        } else if !ignores.matches_file(&rp) {
            out.push(child);
        }
    }
    Ok(())
}

fn snap_err(e: BoxError) -> SnapshotError {
    SnapshotError::Other {
        message: "layer working copy".into(),
        err: e,
    }
}

fn co_err(e: BoxError) -> CheckoutError {
    CheckoutError::Other {
        message: "layer working copy".into(),
        err: e,
    }
}

fn reset_err(e: BoxError) -> ResetError {
    ResetError::Other {
        message: "layer working copy".into(),
        err: e,
    }
}

#[async_trait]
impl LockedWorkingCopy for LockedLayerWorkingCopy {
    fn old_operation_id(&self) -> &OperationId {
        &self.old_op
    }

    fn old_tree(&self) -> &MergedTree {
        &self.old_tree
    }

    async fn snapshot(
        &mut self,
        options: &SnapshotOptions,
    ) -> Result<(MergedTree, SnapshotStats), SnapshotError> {
        let options = SnapshotOptions {
            base_ignores: ignores(&options.base_ignores).map_err(snap_err)?,
            ..options.clone()
        };
        let (changed, mut stats) = self.wc.tree_state.snapshot(&options).await?;
        self.dirty |= changed;
        // The disk differs from the view at new edits and at edits refused
        // before, so a refusal shows again on each snapshot.
        let disk = self.wc.tree_state.current_tree().clone();
        let view = self.wc.view.clone();
        if same(&view, &disk) {
            self.wc.state.refused.clear();
            return Ok((self.wc.repo_tree.clone(), stats));
        }
        let (layer, remap) = (self.wc.state.layer.clone(), self.wc.state.remap);
        let mapped = self.map_edits(&view, &disk).await.map_err(snap_err)?;
        let new_view = if same(&mapped.tree, &self.wc.repo_tree) {
            view
        } else {
            // An edit of an `include` brings layers whose blobs, also their
            // `LAYER.toml`, a partial clone does not have yet.
            let mut diff = self.wc.repo_tree.diff(&mapped.tree, &EverythingMatcher);
            let mut layer_file = false;
            while let Some(entry) = diff.next().await {
                entry.values.map_err(|e| snap_err(e.into()))?;
                layer_file |= layer_file_id(entry.path.as_internal_file_string()).is_some();
            }
            if layer_file {
                prefetch::prefetch_view(&mapped.tree, &layer, Some(&self.wc.repo_tree))
                    .await
                    .map_err(snap_err)?;
            }
            let old_view = self.wc.exact_view();
            next_view(
                &self.wc.repo_tree,
                old_view,
                &mapped.tree,
                &layer,
                remap,
                &self.wc.view_store,
            )
            .await
            .map_err(snap_err)?
        };
        // Disk after `finish`: the new view (a removed contribution can
        // uncover a lower file), with the refused edits left as they are.
        let mut target = new_view.clone();
        // Remember each refused edit with its disk value (see
        // `LayerState::refused`). Edits kept out with them are not refused.
        let keys: HashMap<String, String> = mapped
            .kept
            .iter()
            .map(|(p, v)| (p.as_internal_file_string().to_string(), value_key(v)))
            .collect();
        self.wc.state.refused = mapped
            .refused
            .iter()
            .filter_map(|d| Some((d.path.clone(), (keys.get(&d.path)?.clone(), d.code))))
            .collect();
        if !mapped.refused.is_empty() {
            warn_refused(&self.wc.state.layer, &mapped.refused);
            let mut builder = MergedTreeBuilder::new(new_view.clone());
            for (path, value) in mapped.kept {
                if value.is_present() {
                    // `jj status` lists it as untracked.
                    stats
                        .untracked_paths
                        .insert(path.clone(), UntrackedReason::FileNotAutoTracked);
                }
                set_value(&mut builder, path, value).map_err(snap_err)?;
            }
            target = builder.write_tree().await.map_err(|e| snap_err(e.into()))?;
        }
        if !same(&target, &disk) {
            self.pending_view = Some(target);
        }
        self.set_trees(mapped.tree, new_view);
        Ok((self.wc.repo_tree.clone(), stats))
    }

    async fn check_out(&mut self, commit: &Commit) -> Result<CheckoutStats, CheckoutError> {
        let tree = commit.tree();
        // Refused edits make the disk differ from the view: a check-out
        // puts back the view there too.
        if same(&tree, &self.wc.repo_tree) && same(&self.wc.view, self.wc.tree_state.current_tree())
        {
            return Ok(CheckoutStats::default());
        }
        let (layer, remap) = (&self.wc.state.layer, self.wc.state.remap);
        prefetch::prefetch_view(&tree, layer, Some(&self.wc.repo_tree))
            .await
            .map_err(co_err)?;
        let view = next_view(
            &self.wc.repo_tree,
            self.wc.exact_view(),
            &tree,
            layer,
            remap,
            &self.wc.view_store,
        )
        .await
        .map_err(co_err)?;
        self.wc
            .save_refused(&EverythingMatcher)
            .await
            .map_err(co_err)?;
        self.pending_view = None;
        self.wc.state.refused.clear();
        let parallel = if par_checkout::is_first(&self.wc.tree_state) {
            let wc = &self.wc;
            let r = par_checkout::first_check_out(
                &wc.view_store,
                &wc.state_path,
                &wc.settings,
                &wc.tree_state,
                &view,
                verify(),
            );
            Some(r.await.map_err(co_err)?)
        } else {
            None
        };
        let stats = match parallel {
            None => self.wc.tree_state.check_out(&view).await?,
            Some(Ok(adopted)) => {
                log_line(&format!("checkout parallel: {} files", adopted.files));
                self.wc.tree_state = adopted.tree_state;
                self.adopted = Some(adopted.dir);
                CheckoutStats {
                    added_files: adopted.files.try_into().unwrap_or(u32::MAX),
                    ..CheckoutStats::default()
                }
            }
            Some(Err(why)) => {
                log_line(&format!("checkout jj: {why}"));
                self.wc.tree_state.check_out(&view).await?
            }
        };
        self.set_trees(tree, view);
        Ok(stats)
    }

    fn rename_workspace(&mut self, new_name: WorkspaceNameBuf) {
        let old = std::mem::replace(&mut self.wc.state.workspace, new_name);
        self.wc.state.former.retain(|n| *n != old);
        self.wc.state.former.push(old);
        self.dirty = true;
    }

    async fn reset(&mut self, commit: &Commit) -> Result<(), ResetError> {
        let tree = commit.tree();
        prefetch::prefetch_view(&tree, &self.wc.state.layer, None)
            .await
            .map_err(reset_err)?;
        let view = view_tree(
            &tree,
            &self.wc.state.layer,
            self.wc.state.remap,
            &self.wc.view_store,
        )
        .await
        .map_err(reset_err)?;
        self.pending_view = None;
        self.wc.tree_state.reset(&view).await?;
        self.set_trees(tree, view);
        Ok(())
    }

    async fn recover(&mut self, commit: &Commit) -> Result<(), ResetError> {
        let tree = commit.tree();
        prefetch::prefetch_view(&tree, &self.wc.state.layer, None)
            .await
            .map_err(reset_err)?;
        let view = view_tree(
            &tree,
            &self.wc.state.layer,
            self.wc.state.remap,
            &self.wc.view_store,
        )
        .await
        .map_err(reset_err)?;
        self.pending_view = None;
        self.wc.tree_state.recover(&view).await?;
        self.set_trees(tree, view);
        Ok(())
    }

    fn sparse_patterns(&self) -> Result<&[RepoPathBuf], WorkingCopyStateError> {
        Ok(self.wc.tree_state.sparse_patterns())
    }

    async fn set_sparse_patterns(
        &mut self,
        new_sparse_patterns: Vec<RepoPathBuf>,
    ) -> Result<CheckoutStats, CheckoutError> {
        self.dirty = true;
        self.wc
            .tree_state
            .set_sparse_patterns(new_sparse_patterns)
            .await
    }

    async fn finish(
        mut self: Box<Self>,
        operation_id: OperationId,
    ) -> Result<Box<dyn WorkingCopy>, WorkingCopyStateError> {
        // The selection lives in the operation log: `layer_state` caches
        // the selection at its operation. jj gives the operation only here,
        // so a change (`jj layer-switch`, `jj undo` of it, `jj op restore`)
        // shows on disk here.
        let found = self
            .wc
            .found_at(&operation_id)
            .await
            .map_err(|e| err("read the layer from the operation log", e))?;
        // The walk starts at the operation of the last `finish`, so each
        // merge warning shows once: here, when its selection applies.
        for w in &found.warnings {
            let _ = std::io::stderr().write_all(w.as_bytes());
        }
        if let Some(s) = found.sel
            && s != self.wc.selection()
        {
            self.switch(s)
                .await
                .map_err(|e| err("switch the layer", e))?;
        }
        // Before the check-out: the `.gitignore` files are still on disk.
        let mut left = Vec::new();
        for layer in std::mem::take(&mut self.left) {
            let kept = left_files(&self.wc.wc_path, self.wc.disk(), &self.wc.view, &layer)
                .await
                .map_err(|e| err("read the directory of a layer that left", e))?;
            left.extend(kept.map(|k| (layer, k)));
        }
        if let Some(view) = self.pending_view.take() {
            self.wc
                .tree_state
                .check_out(&view)
                .await
                .map_err(|e| err("show uncovered files", e))?;
            self.dirty = true;
        }
        for (layer, kept) in left {
            remove_left_dir(&self.wc.wc_path, &layer, &kept)
                .map_err(|e| err("remove the directory of a layer that left", e))?;
        }
        if self.dirty {
            self.wc
                .tree_state
                .save()
                .map_err(|e| err("save tree state", e))?;
        }
        if let Some(dir) = self.adopted.take() {
            // The parallel check-out saved its tree state in `dir`.
            let wc = &mut self.wc;
            fs::rename(dir.join("tree_state"), wc.state_path.join("tree_state"))
                .map_err(|e| err("move tree state", e))?;
            fs::remove_dir_all(&dir).map_err(|e| err("move tree state", e))?;
            wc.tree_state = TreeState::load(
                wc.view_store.clone(),
                wc.wc_path.clone(),
                wc.state_path.clone(),
                &wc.settings,
            )
            .map_err(|e| err("load tree state", e))?;
        }
        self.wc.state.op = operation_id;
        self.wc.state.save(&self.wc.state_path)?;
        self.wc.auto_gc(&self.old_roots).await;
        Ok(Box::new(self.wc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(ids: &[&str], remap: bool) -> Selection {
        let set: BTreeSet<String> = ids.iter().map(|s| s.to_string()).collect();
        Selection::entered(&set, remap)
    }

    #[test]
    fn old_attribute_reads_as_one_layer() {
        let s = Selection::from_attribute("remap=true layer=a b").unwrap();
        assert_eq!(s, sel(&["a b"], true));
        assert_eq!(s.to_attribute(), "remap=true layer=a b");
        assert!(Selection::from_attribute("remap=yes layer=a").is_err());
        assert!(Selection::from_attribute("remap=false other=a").is_err());
    }

    #[test]
    fn entered_attribute_round_trip() {
        for s in [
            sel(&[], false),
            sel(&["a"], false),
            sel(&["a", "b c"], false),
        ] {
            let back = Selection::from_attribute(&s.to_attribute()).unwrap();
            assert_eq!(back, s, "{:?}", s.to_attribute());
        }
        assert_eq!(
            sel(&["a", "b"], false).to_attribute(),
            "remap=false entered=a\nb"
        );
        // No remap with more than one layer.
        assert_eq!(sel(&["a", "b"], true), sel(&["a", "b"], false));
    }

    fn sets(s: Selection) -> Merge3 {
        Merge3::Sets(s)
    }

    #[test]
    fn merge_adds_and_removes_per_side() {
        let base = sel(&["a", "b"], false);
        let enter = sel(&["a", "b", "c"], false);
        let leave = sel(&["a"], false);
        assert_eq!(
            Selection::merge(&base, &[&enter, &leave], 0),
            sets(sel(&["a", "c"], false))
        );
        let other = sel(&["a", "b", "d"], false);
        assert_eq!(
            Selection::merge(&base, &[&enter, &other], 1),
            sets(sel(&["a", "b", "c", "d"], false))
        );
        // Parent order does not change a set merge.
        assert_eq!(
            Selection::merge(&base, &[&leave, &enter], 1),
            sets(sel(&["a", "c"], false))
        );
    }

    #[test]
    fn merge_of_three_sides() {
        let base = sel(&["a"], false);
        let b = sel(&["a", "b"], false);
        let c = sel(&["a", "c"], false);
        let none = sel(&[], false);
        assert_eq!(
            Selection::merge(&base, &[&b, &c, &none], 0),
            sets(sel(&["b", "c"], false))
        );
        // An unchanged side adds nothing.
        assert_eq!(
            Selection::merge(&base, &[&b, &base, &c], 1),
            sets(sel(&["a", "b", "c"], false))
        );
        // One switch among three: the kept side, whole.
        let x = sel(&["x"], false);
        assert_eq!(Selection::merge(&base, &[&b, &x, &c], 2), Merge3::Side(2));
        // The same change on two sides counts once.
        assert_eq!(
            Selection::merge(&base, &[&x, &base, &x], 1),
            Merge3::Side(0)
        );
    }

    #[test]
    fn merge_of_switches() {
        let base = sel(&["a"], false);
        // One side switched, the other did not: the switch.
        let x = sel(&["x"], false);
        assert_eq!(Selection::merge(&base, &[&x, &base], 1), Merge3::Side(0));
        // Both switched: the side of the kept `@`, never the union.
        let y = sel(&["y"], false);
        assert_eq!(Selection::merge(&base, &[&x, &y], 0), Merge3::Side(0));
        assert_eq!(Selection::merge(&base, &[&x, &y], 1), Merge3::Side(1));
        // A remap toggle of one layer stays.
        let remapped = sel(&["a"], true);
        assert_eq!(
            Selection::merge(&base, &[&base, &remapped], 0),
            Merge3::Side(1)
        );
    }

    #[test]
    fn merge_of_a_switch_and_a_delta() {
        let base = sel(&["a"], false);
        let x = sel(&["x"], false);
        let enter = sel(&["a", "b"], false);
        assert!(!x.is_delta(&base));
        assert!(enter.is_delta(&base));
        assert_eq!(Selection::merge(&base, &[&x, &enter], 1), Merge3::Side(1));
        assert_eq!(Selection::merge(&base, &[&x, &enter], 0), Merge3::Side(0));
        // A remap toggle is a replace, also next to a set change.
        let remapped = sel(&["a"], true);
        assert!(!remapped.is_delta(&base));
        assert_eq!(
            Selection::merge(&base, &[&enter, &remapped], 1),
            Merge3::Side(1)
        );
        // A switch that keeps one old layer and adds one: a replace.
        let base = sel(&["a", "b"], false);
        let switch = sel(&["a", "c"], false);
        assert!(!switch.is_delta(&base));
    }

    #[test]
    fn merge_of_old_and_set_attributes() {
        // The old form for one layer and the set form mix: `layer=a` is
        // the set {a}.
        let base = Selection::from_attribute("remap=false layer=a").unwrap();
        let enter = Selection::from_attribute("remap=false entered=a\nb").unwrap();
        let leave = Selection::from_attribute("remap=false entered=").unwrap();
        assert!(enter.is_delta(&base) && leave.is_delta(&base));
        assert_eq!(
            Selection::merge(&base, &[&enter, &leave], 0),
            sets(sel(&["b"], false))
        );
        // The leave of a remapped layer drops the remap: a replace.
        let remapped = Selection::from_attribute("remap=true layer=a").unwrap();
        assert!(!leave.is_delta(&remapped));
    }

    #[test]
    fn merge_warning_names_the_dropped_side() {
        let ws = WorkspaceNameBuf::from("ws");
        let base = sel(&["a"], false);
        let x = sel(&["x"], false);
        let y = sel(&["y", "z"], false);
        let w = merge_warning(&ws, Some(&base), &[Some(&x), Some(&y)], &x, "").unwrap();
        assert!(
            w.starts_with("Warning: Concurrent operations changed the layers of workspace ws.")
        );
        assert!(w.contains("It shows layer x,"), "{w}");
        assert!(w.contains("Dropped: layers y, z."), "{w}");
        assert!(w.contains("Hint: Run `jj layer-switch <layer>`"), "{w}");
        assert_eq!(w.lines().count(), 2, "{w}");
        // A fall back gives its reason first.
        let w = merge_warning(&ws, Some(&base), &[Some(&x), Some(&y)], &x, "E6 here. ").unwrap();
        assert!(w.contains("workspace ws. E6 here. It shows"), "{w}");
        // One side changed: no warning.
        assert_eq!(
            merge_warning(&ws, Some(&base), &[Some(&x), Some(&base)], &x, ""),
            None
        );
        // Partial knowledge: an unknown side drops nothing.
        assert_eq!(merge_warning(&ws, None, &[Some(&x), None], &x, ""), None);
    }

    #[test]
    fn merge_warning_for_an_empty_result() {
        let ws = WorkspaceNameBuf::from("ws");
        let base = sel(&["a", "b"], false);
        let a = sel(&["a"], false);
        let b = sel(&["b"], false);
        let none = sel(&[], false);
        assert_eq!(Selection::merge(&base, &[&a, &b], 0), sets(none.clone()));
        let w = empty_warning(&ws, &[Some(&a), Some(&b)], &none).unwrap();
        assert!(w.contains("left each entered layer of workspace ws"), "{w}");
        // A side that left all layers asked for the empty set.
        assert_eq!(empty_warning(&ws, &[Some(&none), Some(&a)], &none), None);
        // A set merge with layers left: no warning.
        let ab = sel(&["a", "b", "c"], false);
        assert_eq!(empty_warning(&ws, &[Some(&a), Some(&b)], &ab), None);
    }
}
