//! A jj working copy that shows the model B view of one layer (spec §4.3)
//! and maps edits back to repo paths with `layer::writeback`.
//!
//! The commit tree is the whole repo. A `TreeState` (jj's local working
//! copy engine) tracks the *view* tree on disk. `check_out` builds the view
//! tree from the repo tree; `snapshot` diffs the view tree and writes the
//! mapped changes into the repo tree.

use std::collections::{BTreeMap, HashMap};
use std::fs;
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
    SnapshotStats, WorkingCopy, WorkingCopyFactory, WorkingCopyStateError,
};
use layer::model::{Blobs, Kind, Repo};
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

/// Our state next to jj's `tree_state` file: layer, operation, workspace
/// and the repo tree. One `key value` line each.
#[derive(Clone)]
struct LayerState {
    layer: String,
    op: OperationId,
    workspace: WorkspaceNameBuf,
    tree: TreeId,
}

impl LayerState {
    const FILE: &str = "layer_state";

    fn save(&self, dir: &std::path::Path) -> Result<(), WorkingCopyStateError> {
        let text = format!(
            "layer {}\nop {}\nworkspace {}\ntree {}\n",
            self.layer,
            self.op.hex(),
            self.workspace.as_str(),
            self.tree.hex()
        );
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
        Ok(Self {
            store,
            wc_path,
            state_path,
            settings,
            state,
            repo_tree,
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

impl LockedLayerWorkingCopy {
    /// Map the view edits since the last check-out or snapshot to repo
    /// changes. Refused edits fail the snapshot, so nothing is lost.
    async fn write_back(
        &mut self,
        old_view: &MergedTree,
        new_view: &MergedTree,
    ) -> Result<MergedTree, BoxError> {
        let mut changes = BTreeMap::new();
        let mut put_values = HashMap::new();
        let mut diff = old_view.diff(new_view, &EverythingMatcher);
        while let Some(entry) = diff.next().await {
            let path = entry.path.as_internal_file_string().to_string();
            let after = entry.values?.after;
            let change = match after.as_resolved() {
                Some(None) => Change::Delete,
                Some(Some(v)) if id_hex(v).is_some() => {
                    let hex = id_hex(v).unwrap();
                    put_values.insert(path.clone(), v.clone());
                    Change::Put(hex)
                }
                _ => return Err(other(format!("{path}: unsupported file type or conflict"))),
            };
            changes.insert(path, change);
        }

        let mut rt = read_tree(&self.wc.repo_tree).await?;
        let repo = load_repo(&mut rt)?;
        let plan = write_back(&repo, &self.wc.state.layer, &changes, &mut rt)
            .map_err(|e| other(e.to_string()))?;
        if !plan.refused.is_empty() {
            let lines: Vec<String> = plan.refused.iter().map(|d| d.to_string()).collect();
            return Err(other(format!(
                "layer {}: edits refused, revert them:\n{}",
                self.wc.state.layer,
                lines.join("\n")
            )));
        }

        let mut builder = MergedTreeBuilder::new(self.wc.repo_tree.clone());
        for (path, change) in plan.changes {
            let rp = repo_path(&path)?;
            let value = match change {
                RepoChange::Put { from, .. } => Some(put_values[&from].clone()),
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
        Ok(builder.write_tree().await?)
    }

    fn set_repo_tree(&mut self, tree: MergedTree) -> Result<(), BoxError> {
        let ids = tree.tree_ids();
        let id = ids.as_resolved().ok_or_else(|| {
            other("conflicted commits are not supported by the layer working copy")
        })?;
        self.wc.state.tree = id.clone();
        self.wc.repo_tree = tree;
        self.dirty = true;
        Ok(())
    }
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
        let old_view = self.wc.tree_state.current_tree().clone();
        let (changed, stats) = self.wc.tree_state.snapshot(options).await?;
        self.dirty |= changed;
        let new_view = self.wc.tree_state.current_tree().clone();
        if !changed || same(&old_view, &new_view) {
            return Ok((self.wc.repo_tree.clone(), stats));
        }
        let tree = self
            .write_back(&old_view, &new_view)
            .await
            .map_err(snap_err)?;
        // A removed contribution can uncover a lower file: `finish` shows it.
        let view = view_tree(&tree, &self.wc.state.layer)
            .await
            .map_err(snap_err)?;
        if !same(&view, &new_view) {
            self.pending_view = Some(view);
        }
        self.set_repo_tree(tree).map_err(snap_err)?;
        Ok((self.wc.repo_tree.clone(), stats))
    }

    async fn check_out(&mut self, commit: &Commit) -> Result<CheckoutStats, CheckoutError> {
        let tree = commit.tree();
        if same(&tree, &self.wc.repo_tree) {
            return Ok(CheckoutStats::default());
        }
        let view = view_tree(&tree, &self.wc.state.layer)
            .await
            .map_err(co_err)?;
        self.pending_view = None;
        let stats = self.wc.tree_state.check_out(&view).await?;
        self.set_repo_tree(tree).map_err(co_err)?;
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
        self.set_repo_tree(tree).map_err(reset_err)
    }

    async fn recover(&mut self, commit: &Commit) -> Result<(), ResetError> {
        let tree = commit.tree();
        let view = view_tree(&tree, &self.wc.state.layer)
            .await
            .map_err(reset_err)?;
        self.pending_view = None;
        self.wc.tree_state.recover(&view).await?;
        self.set_repo_tree(tree).map_err(reset_err)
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
