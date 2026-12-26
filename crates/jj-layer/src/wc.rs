//! A jj working copy that shows the model B view of one layer (spec §4.3)
//! and maps edits back to repo paths with `layer::writeback`.
//!
//! The commit tree is the whole repo. A `TreeState` (jj's local working
//! copy engine) tracks the *view* tree on disk. `check_out` builds the view
//! tree from the repo tree; `snapshot` diffs the view tree and writes the
//! mapped changes into the repo tree.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{AsyncReadExt as _, StreamExt as _};
use jj_lib::backend::{CopyId, TreeId, TreeValue};
use jj_lib::commit::Commit;
use jj_lib::local_working_copy::{TreeState, TreeStateSettings};
use jj_lib::lock::FileLock;
use jj_lib::matchers::EverythingMatcher;
use jj_lib::merged_tree::MergedTree;
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::object_id::ObjectId as _;
use jj_lib::op_store::OperationId;
use jj_lib::ref_name::{WorkspaceName, WorkspaceNameBuf};
use jj_lib::repo_path::RepoPathBuf;
use jj_lib::settings::UserSettings;
use jj_lib::store::Store;
use jj_lib::working_copy::{
    CheckoutError, CheckoutStats, LockedWorkingCopy, ResetError, SnapshotError, SnapshotOptions,
    SnapshotStats, UntrackedReason, WorkingCopy, WorkingCopyFactory, WorkingCopyStateError,
};
use layer::model::{Blobs, Diag, Kind, Repo};
use layer::writeback::{Change, RepoChange, tree_path, write_back};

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

/// Our state next to jj's `tree_state` file: layer, operation, workspace,
/// the repo tree and its view tree. One `key value` line each.
#[derive(Clone)]
struct LayerState {
    layer: String,
    op: OperationId,
    workspace: WorkspaceNameBuf,
    tree: TreeId,
    /// View of `tree`. It differs from jj's `tree_state` tree only at
    /// refused edits. `None` in a state file from before this field.
    view: Option<TreeId>,
}

impl LayerState {
    const FILE: &str = "layer_state";

    fn save(&self, dir: &std::path::Path) -> Result<(), WorkingCopyStateError> {
        let mut text = format!(
            "layer {}\nop {}\nworkspace {}\ntree {}\n",
            self.layer,
            self.op.hex(),
            self.workspace.as_str(),
            self.tree.hex()
        );
        if let Some(view) = &self.view {
            text.push_str(&format!("view {}\n", view.hex()));
        }
        // Write a temp file, then rename: a crash leaves the old state.
        let tmp = dir.join(format!("{}.tmp", Self::FILE));
        fs::write(&tmp, text).map_err(|e| err("write layer_state", e))?;
        fs::rename(&tmp, dir.join(Self::FILE)).map_err(|e| err("write layer_state", e))
    }

    fn load(dir: &std::path::Path) -> Result<Self, WorkingCopyStateError> {
        let text =
            fs::read_to_string(dir.join(Self::FILE)).map_err(|e| err("read layer_state", e))?;
        let kv: HashMap<&str, &str> = text.lines().filter_map(|l| l.split_once(' ')).collect();
        let get = |k: &str| {
            kv.get(k)
                .copied()
                .ok_or_else(|| err("bad layer_state", other(format!("missing {k}"))))
        };
        let bad = |k: &str| err("bad layer_state", other(format!("bad hex {k}")));
        Ok(Self {
            layer: get("layer")?.to_string(),
            op: OperationId::try_from_hex(get("op")?).ok_or_else(|| bad("op"))?,
            workspace: get("workspace")?.into(),
            tree: TreeId::try_from_hex(get("tree")?).ok_or_else(|| bad("tree"))?,
            view: match kv.get("view") {
                Some(v) => Some(TreeId::try_from_hex(v).ok_or_else(|| bad("view"))?),
                None => None,
            },
        })
    }
}

/// Repo paths and values of a resolved repo tree, plus the blobs that the
/// layer model reads.
pub(crate) struct RepoTree {
    pub(crate) values: BTreeMap<String, TreeValue>,
    blobs: HashMap<String, Vec<u8>>,
}

impl Blobs for RepoTree {
    fn read(&mut self, oid: &str) -> anyhow::Result<Vec<u8>> {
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
fn model_reads(path: &str) -> bool {
    path == "LAYER.toml"
        || path.ends_with("/LAYER.toml")
        || path.ends_with(".layer/contrib.toml")
        || path.starts_with(".layer/tree/")
        || path.contains("/.layer/tree/")
}

pub(crate) async fn read_tree(tree: &MergedTree) -> Result<RepoTree, BoxError> {
    let store = tree.store();
    let mut values = BTreeMap::new();
    let mut blobs = HashMap::new();
    let mut entries = tree.entries();
    while let Some((path, value)) = entries.next().await {
        let value = value?;
        let Some(Some(v)) = value.as_resolved() else {
            return Err(other(format!(
                "{}: conflicted files are not supported by the layer working copy",
                path.as_internal_file_string()
            )));
        };
        let p = path.as_internal_file_string().to_string();
        if let TreeValue::File { id, .. } = v
            && model_reads(&p)
        {
            let mut buf = Vec::new();
            store
                .read_file(&path, id)
                .await?
                .read_to_end(&mut buf)
                .await?;
            blobs.insert(id.hex(), buf);
        }
        values.insert(p, v.clone());
    }
    Ok(RepoTree { values, blobs })
}

pub(crate) fn load_repo(rt: &mut RepoTree) -> Result<Repo, BoxError> {
    let files = rt
        .values
        .iter()
        .filter_map(|(p, v)| id_hex(v).map(|h| (p.clone(), h)))
        .collect();
    let mut repo = Repo::load(files, rt).map_err(|e| other(e.to_string()))?;
    repo.load_contribs(rt).map_err(|e| other(e.to_string()))?;
    Ok(repo)
}

/// The view tree of `layer` for a repo tree.
async fn view_tree(tree: &MergedTree, layer: &str) -> Result<MergedTree, BoxError> {
    let mut rt = read_tree(tree).await?;
    let repo = load_repo(&mut rt)?;
    // A commit without the layer (`jj new root()`) has an empty view.
    let mut builder = MergedTreeBuilder::new(tree.store().empty_merged_tree());
    for (path, e) in repo.view(layer, &mut Vec::new()) {
        let src = match e.kind {
            Kind::Own => path.clone(),
            _ => tree_path(&e.source, &path),
        };
        builder.set_or_remove(repo_path(&path)?, Some(rt.values[&src].clone()));
    }
    Ok(builder.write_tree().await?)
}

/// Whether the repo tree has a layer with this ID.
pub async fn has_layer(tree: &MergedTree, layer: &str) -> Result<bool, BoxError> {
    let mut rt = read_tree(tree).await?;
    Ok(load_repo(&mut rt)?.layers.contains_key(layer))
}

pub(crate) fn repo_path(p: &str) -> Result<RepoPathBuf, BoxError> {
    Ok(RepoPathBuf::from_internal_string(p)?)
}

fn same(a: &MergedTree, b: &MergedTree) -> bool {
    a.tree_ids_and_labels() == b.tree_ids_and_labels()
}

pub struct LayerWorkingCopy {
    store: Arc<Store>,
    wc_path: PathBuf,
    state_path: PathBuf,
    settings: TreeStateSettings,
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

    fn settings(s: &UserSettings) -> Result<TreeStateSettings, WorkingCopyStateError> {
        TreeStateSettings::try_from_user_settings(s).map_err(|e| err("tree state settings", e))
    }

    fn open(
        store: Arc<Store>,
        wc_path: PathBuf,
        state_path: PathBuf,
        settings: TreeStateSettings,
    ) -> Result<Self, WorkingCopyStateError> {
        let state = LayerState::load(&state_path)?;
        let tree_state = TreeState::load(
            store.clone(),
            wc_path.clone(),
            state_path.clone(),
            &settings,
        )
        .map_err(|e| err("load tree state", e))?;
        let repo_tree = MergedTree::resolved(store.clone(), state.tree.clone());
        let view = match &state.view {
            Some(id) => MergedTree::resolved(store.clone(), id.clone()),
            None => tree_state.current_tree().clone(),
        };
        Ok(Self {
            store,
            wc_path,
            state_path,
            settings,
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
        let wc = Self::open(
            self.store.clone(),
            self.wc_path.clone(),
            self.state_path.clone(),
            self.settings.clone(),
        )?;
        Ok(Box::new(LockedLayerWorkingCopy {
            old_op: wc.state.op.clone(),
            old_tree: wc.repo_tree.clone(),
            wc,
            dirty: false,
            pending_view: None,
            _lock: lock,
        }))
    }
}

/// Builds layer working copies. `layer` is set only to init a new one.
pub struct LayerWorkingCopyFactory {
    pub layer: Option<String>,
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
        let settings = LayerWorkingCopy::settings(settings)?;
        TreeState::init(
            store.clone(),
            working_copy_path.clone(),
            state_path.clone(),
            &settings,
        )
        .map_err(|e| err("init tree state", e))?;
        LayerState {
            layer,
            op: operation_id,
            workspace: workspace_name,
            tree: store.empty_tree_id().clone(),
            view: Some(store.empty_tree_id().clone()),
        }
        .save(&state_path)?;
        Ok(Box::new(LayerWorkingCopy::open(
            store,
            working_copy_path,
            state_path,
            settings,
        )?))
    }

    fn load_working_copy(
        &self,
        store: Arc<Store>,
        working_copy_path: PathBuf,
        state_path: PathBuf,
        settings: &UserSettings,
    ) -> Result<Box<dyn WorkingCopy>, WorkingCopyStateError> {
        let settings = LayerWorkingCopy::settings(settings)?;
        Ok(Box::new(LayerWorkingCopy::open(
            store,
            working_copy_path,
            state_path,
            settings,
        )?))
    }
}

struct LockedLayerWorkingCopy {
    wc: LayerWorkingCopy,
    old_op: OperationId,
    old_tree: MergedTree,
    dirty: bool,
    /// View to write to disk in `finish`, after jj commits the operation.
    pending_view: Option<MergedTree>,
    _lock: FileLock,
}

/// View edits mapped to a new repo tree.
struct Mapped {
    tree: MergedTree,
    /// Refused edits: they stay on disk and out of the commit.
    refused: Vec<Diag>,
    /// Disk value of each view path whose edit is not in `tree`.
    kept: Vec<(RepoPathBuf, Option<TreeValue>)>,
}

impl LockedLayerWorkingCopy {
    /// Map the view edits (`view` -> `disk`) to repo changes. Allowed edits
    /// go into the new tree; refused edits are only reported.
    async fn write_back(
        &mut self,
        view: &MergedTree,
        disk: &MergedTree,
    ) -> Result<Mapped, BoxError> {
        let mut changes = BTreeMap::new();
        let mut after_values = HashMap::new();
        let mut diff = view.diff(disk, &EverythingMatcher);
        while let Some(entry) = diff.next().await {
            let path = entry.path.as_internal_file_string().to_string();
            let after = entry.values?.after;
            let (change, value) = match after.as_resolved() {
                Some(None) => (Change::Delete, None),
                Some(Some(v)) if id_hex(v).is_some() => {
                    (Change::Put(id_hex(v).unwrap()), Some(v.clone()))
                }
                _ => return Err(other(format!("{path}: unsupported file type or conflict"))),
            };
            changes.insert(path.clone(), change);
            after_values.insert(path, value);
        }

        let mut rt = read_tree(&self.wc.repo_tree).await?;
        let repo = load_repo(&mut rt)?;
        let layer = self.wc.state.layer.clone();
        let map = |changes: &BTreeMap<String, Change>, rt: &mut RepoTree| {
            write_back(&repo, &layer, changes, rt).map_err(|e| other(e.to_string()))
        };
        let mut plan = map(&changes, &mut rt)?;
        let mut refused = std::mem::take(&mut plan.refused);
        let mut kept: BTreeSet<String> = refused.iter().map(|d| d.path.clone()).collect();
        if !refused.is_empty() {
            // Map the allowed edits again on their own: a plan with
            // refusals must not be applied (`Plan::refused`).
            let allowed = changes
                .iter()
                .filter(|(p, _)| !kept.contains(*p))
                .map(|(p, c)| (p.clone(), c.clone()))
                .collect();
            plan = map(&allowed, &mut rt)?;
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
                    Some(TreeValue::File {
                        id,
                        executable: false,
                        copy_id: CopyId::placeholder(),
                    })
                }
                RepoChange::Delete => None,
            };
            builder.set_or_remove(rp, value);
        }
        let kept = kept
            .into_iter()
            .map(|p| Ok((repo_path(&p)?, after_values[&p].clone())))
            .collect::<Result<_, BoxError>>()?;
        Ok(Mapped {
            tree: builder.write_tree().await?,
            refused,
            kept,
        })
    }

    /// Copy the files of refused edits to `.jj/working_copy/refused/`
    /// before a check-out replaces them with the view.
    async fn save_refused(&self) -> Result<(), BoxError> {
        let dir = self.wc.state_path.join("refused");
        let mut saved = Vec::new();
        let mut diff = self
            .wc
            .view
            .diff(self.wc.tree_state.current_tree(), &EverythingMatcher);
        while let Some(entry) = diff.next().await {
            if entry.values?.after.is_absent() {
                continue;
            }
            let dst = entry.path.to_fs_path(&dir)?;
            fs::create_dir_all(dst.parent().unwrap())?;
            fs::copy(entry.path.to_fs_path(&self.wc.wc_path)?, dst)?;
            saved.push(entry.path.as_internal_file_string().to_string());
        }
        if !saved.is_empty() {
            let mut text = format!(
                "Warning: The check-out replaced refused edits with the view. Copies are in {}:\n",
                dir.display()
            );
            for p in saved {
                text.push_str(&format!("  {p}\n"));
            }
            let _ = std::io::stderr().write_all(text.as_bytes());
        }
        Ok(())
    }

    /// Set the repo tree and its view tree.
    fn set_trees(&mut self, tree: MergedTree, view: MergedTree) -> Result<(), BoxError> {
        let resolved = |t: &MergedTree| {
            t.tree_ids().as_resolved().cloned().ok_or_else(|| {
                other("conflicted commits are not supported by the layer working copy")
            })
        };
        self.wc.state.tree = resolved(&tree)?;
        self.wc.state.view = Some(resolved(&view)?);
        self.wc.repo_tree = tree;
        self.wc.view = view;
        self.dirty = true;
        Ok(())
    }
}

/// Print refused edits as a jj warning. jj-cli shows no message from a
/// working copy, so write to stderr in its format.
fn warn_refused(layer: &str, refused: &[Diag]) {
    let mut text =
        format!("Warning: Layer {layer} refused these edits. They are not in the commit:\n");
    for d in refused {
        text.push_str(&format!("  {} {}: {}\n", d.code, d.path, d.msg));
    }
    text.push_str(
        "Hint: Undo the edits by hand, or check out a commit (for example `jj abandon` or \
         `jj new`). A check-out puts back the view and keeps a copy of each refused file in \
         .jj/working_copy/refused/.\n",
    );
    let _ = std::io::stderr().write_all(text.as_bytes());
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
        let (changed, mut stats) = self.wc.tree_state.snapshot(options).await?;
        self.dirty |= changed;
        // The disk differs from the view at new edits and at edits refused
        // before, so a refusal shows again on each snapshot.
        let disk = self.wc.tree_state.current_tree().clone();
        let view = self.wc.view.clone();
        if same(&view, &disk) {
            return Ok((self.wc.repo_tree.clone(), stats));
        }
        let mapped = self.write_back(&view, &disk).await.map_err(snap_err)?;
        let new_view = if same(&mapped.tree, &self.wc.repo_tree) {
            view
        } else {
            view_tree(&mapped.tree, &self.wc.state.layer)
                .await
                .map_err(snap_err)?
        };
        // Disk after `finish`: the new view (a removed contribution can
        // uncover a lower file), with the refused edits left as they are.
        let mut target = new_view.clone();
        if !mapped.refused.is_empty() {
            warn_refused(&self.wc.state.layer, &mapped.refused);
            let mut builder = MergedTreeBuilder::new(new_view.clone());
            for (path, value) in mapped.kept {
                if value.is_some() {
                    // `jj status` lists it as untracked.
                    stats
                        .untracked_paths
                        .insert(path.clone(), UntrackedReason::FileNotAutoTracked);
                }
                builder.set_or_remove(path, value);
            }
            target = builder.write_tree().await.map_err(|e| snap_err(e.into()))?;
        }
        if !same(&target, &disk) {
            self.pending_view = Some(target);
        }
        self.set_trees(mapped.tree, new_view).map_err(snap_err)?;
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
        let view = view_tree(&tree, &self.wc.state.layer)
            .await
            .map_err(co_err)?;
        self.save_refused().await.map_err(co_err)?;
        self.pending_view = None;
        let stats = self.wc.tree_state.check_out(&view).await?;
        self.set_trees(tree, view).map_err(co_err)?;
        Ok(stats)
    }

    fn rename_workspace(&mut self, new_name: WorkspaceNameBuf) {
        self.wc.state.workspace = new_name;
        self.dirty = true;
    }

    async fn reset(&mut self, commit: &Commit) -> Result<(), ResetError> {
        let tree = commit.tree();
        let view = view_tree(&tree, &self.wc.state.layer)
            .await
            .map_err(reset_err)?;
        self.pending_view = None;
        self.wc.tree_state.reset(&view).await?;
        self.set_trees(tree, view).map_err(reset_err)
    }

    async fn recover(&mut self, commit: &Commit) -> Result<(), ResetError> {
        let tree = commit.tree();
        let view = view_tree(&tree, &self.wc.state.layer)
            .await
            .map_err(reset_err)?;
        self.pending_view = None;
        self.wc.tree_state.recover(&view).await?;
        self.set_trees(tree, view).map_err(reset_err)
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
        if let Some(view) = self.pending_view.take() {
            self.wc
                .tree_state
                .check_out(&view)
                .await
                .map_err(|e| err("show uncovered files", e))?;
            self.dirty = true;
        }
        if self.dirty {
            self.wc
                .tree_state
                .save()
                .map_err(|e| err("save tree state", e))?;
        }
        self.wc.state.op = operation_id;
        self.wc.state.save(&self.wc.state_path)?;
        Ok(Box::new(self.wc))
    }
}
