//! A per-workspace store for view trees (docs/jj.md §4).
//!
//! No commit names a view tree, so it must not go to the repo's backend:
//! on Git these are unreferenced objects, on jj-server they are uploaded
//! and kept. `open` gives a `Store` whose backend writes trees as loose
//! Git objects in `.jj/working_copy/view-store/` and forwards all else
//! (files, symlinks, copies, commits) to the repo's backend. A read of a
//! tree tries the local objects first, then the backend, so commit trees
//! and the view trees of an older workspace stay readable.
//!
//! The tree IDs are Git tree IDs, the same as the Git and jj-server
//! backends give. A backend with other tree IDs, or a tree with a copy
//! ID, keeps the old path: the tree goes to the backend.
//!
//! `gc` removes the objects that the state of the working copy does not
//! reach. A check-out, an undo and an op restore build their view from
//! the commit and the current view, so an older view tree is not needed.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures::AsyncRead;
use futures::stream::BoxStream;
use gix::objs::Write as _;
use gix::objs::bstr::BString;
use gix::objs::tree::{Entry, EntryKind};
use jj_lib::backend::{
    Backend, BackendError, BackendResult, ChangeId, Commit, CommitId, CopyHistory, CopyId,
    CopyRecord, FileId, RelatedCopy, SigningFn, SymlinkId, Tree, TreeId, TreeValue,
};
use jj_lib::object_id::ObjectId as _;
use jj_lib::repo_path::{RepoPath, RepoPathBuf, RepoPathComponentBuf};
use jj_lib::signing::Signer;
use jj_lib::store::Store;

/// The directory of the view store in `.jj/working_copy/`.
pub(crate) const DIR: &str = "view-store";

/// The Git ID of the empty tree.
const GIT_EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// The view store of the working copy whose state is in `state_path`.
pub(crate) fn open(repo: &Arc<Store>, state_path: &Path) -> Arc<Store> {
    let git_ids = repo.empty_tree_id().hex() == GIT_EMPTY_TREE;
    if git_ids {
        // gix writes into the directory but does not create it. A failure
        // shows at the first write.
        let _ = std::fs::create_dir_all(state_path.join(DIR));
    }
    let backend = ViewBackend {
        repo: repo.clone(),
        local: git_ids
            .then(|| gix::odb::loose::Store::at(state_path.join(DIR), gix::hash::Kind::Sha1)),
    };
    Store::new(
        Box::new(backend),
        Signer::new(None, vec![]),
        repo.merge_options().clone(),
    )
}

/// Copy the view store of `src` (a state path) to `dst`: a hard link per
/// object, or a copy across volumes. Objects never change after their
/// write, so the two stores can share them.
pub(crate) fn copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    let (src, dst) = (src.join(DIR), dst.join(DIR));
    let Ok(dirs) = std::fs::read_dir(&src) else {
        return Ok(());
    };
    for dir in dirs {
        let dir = dir?;
        if !dir.file_type()?.is_dir() {
            continue;
        }
        let to_dir = dst.join(dir.file_name());
        std::fs::create_dir_all(&to_dir)?;
        for object in std::fs::read_dir(dir.path())? {
            let object = object?;
            let to = to_dir.join(object.file_name());
            if to.exists() {
                continue;
            }
            if std::fs::hard_link(object.path(), &to).is_err() {
                std::fs::copy(object.path(), &to)?;
            }
        }
    }
    Ok(())
}

/// `finish` runs `gc` when the store has more loose objects than this and
/// than twice the objects left by the last `gc`. A full view build at 100k
/// files writes about 200 objects, so this is about 50 builds (a few
/// tens of MB). The second bound stops a `gc` at each command for a view
/// with more trees than this.
const GC_THRESHOLD: usize = 10_000;

/// `gc` keeps an object written less than this long ago. A command reads
/// a view tree outside the working-copy lock (`jj layer-diff` builds and
/// reads the view of another commit), so a new unreferenced tree can be
/// in use.
pub(crate) const GC_GRACE: Duration = Duration::from_secs(600);

/// File in the store directory: the object count after the last `gc`.
const GC_LEFT: &str = "gc-left";

/// `GC_THRESHOLD`, or `JJ_LAYER_VIEW_GC_THRESHOLD` for tests.
fn gc_threshold() -> usize {
    std::env::var("JJ_LAYER_VIEW_GC_THRESHOLD")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(GC_THRESHOLD)
}

/// The loose objects of the store: Git ID and path.
fn objects(dir: &Path) -> std::io::Result<Vec<(TreeId, PathBuf)>> {
    let mut out = Vec::new();
    let dirs = match std::fs::read_dir(dir) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for fan in dirs {
        let fan = fan?;
        let prefix = fan.file_name();
        let Some(prefix) = prefix.to_str().filter(|p| p.len() == 2) else {
            continue;
        };
        if !fan.file_type()?.is_dir() {
            continue;
        }
        for object in std::fs::read_dir(fan.path())? {
            let object = object?;
            let name = object.file_name();
            // gix writes a temp file in the store root, not here. Skip any
            // other name.
            let Some(id) = name
                .to_str()
                .filter(|n| n.len() == 38)
                .and_then(|n| TreeId::try_from_hex(format!("{prefix}{n}")))
            else {
                continue;
            };
            out.push((id, object.path()));
        }
    }
    Ok(out)
}

/// Whether `finish` must run `gc` on the store of `state_path`
/// (`GC_THRESHOLD`).
pub(crate) fn needs_gc(state_path: &Path) -> std::io::Result<bool> {
    let dir = state_path.join(DIR);
    let count = objects(&dir)?.len();
    let left: usize = std::fs::read_to_string(dir.join(GC_LEFT))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    Ok(count > gc_threshold().max(left.saturating_mul(2)))
}

/// What a `gc` did.
pub(crate) struct GcStats {
    /// Objects left in the store.
    pub(crate) left: usize,
    pub(crate) removed: usize,
}

/// Remove each loose object of the store of `state_path` that no tree of
/// `roots` reaches and that is older than `grace`. The caller holds the
/// working-copy lock, so no command of this workspace changes the state
/// meanwhile. The walk reads trees through `store`: a tree not in the
/// view store (for example from before the view store) comes from the
/// backend. Only objects of the view store go.
pub(crate) async fn gc(
    store: &Arc<Store>,
    state_path: &Path,
    roots: impl IntoIterator<Item = TreeId>,
    grace: Duration,
) -> Result<GcStats, Box<dyn std::error::Error + Send + Sync>> {
    let dir = state_path.join(DIR);
    let all = objects(&dir)?;
    if all.is_empty() {
        return Ok(GcStats {
            left: 0,
            removed: 0,
        });
    }
    let mut reached = HashSet::new();
    let mut todo: Vec<(RepoPathBuf, TreeId)> = roots
        .into_iter()
        .map(|id| (RepoPathBuf::root(), id))
        .collect();
    while let Some((path, id)) = todo.pop() {
        if id == *store.empty_tree_id() || !reached.insert(id.clone()) {
            continue;
        }
        let tree = store.backend().read_tree(&path, &id).await?;
        for entry in tree.entries() {
            if let TreeValue::Tree(sub) = entry.value() {
                todo.push((path.join(entry.name()), sub.clone()));
            }
        }
    }
    let (mut left, mut removed) = (0, 0);
    for (id, path) in all {
        if reached.contains(&id) {
            left += 1;
            continue;
        }
        if !grace.is_zero() {
            // A time in the future counts as new.
            let age = std::fs::metadata(&path)?
                .modified()?
                .elapsed()
                .unwrap_or_default();
            if age < grace {
                left += 1;
                continue;
            }
        }
        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    // A lost write only makes the next `gc` come sooner.
    let _ = std::fs::write(dir.join(GC_LEFT), format!("{left}\n"));
    Ok(GcStats { left, removed })
}

struct ViewBackend {
    repo: Arc<Store>,
    /// `None`: the backend has no Git tree IDs, so trees go to it.
    local: Option<gix::odb::loose::Store>,
}

impl fmt::Debug for ViewBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewBackend")
            .field("repo", &self.repo.backend().name())
            .field("local", &self.local.as_ref().map(|s| s.path().to_owned()))
            .finish()
    }
}

impl ViewBackend {
    fn inner(&self) -> &dyn Backend {
        self.repo.backend()
    }

    fn read_local(&self, id: &TreeId) -> BackendResult<Option<Tree>> {
        let Some(local) = &self.local else {
            return Ok(None);
        };
        let read_err = |e: Box<dyn std::error::Error + Send + Sync>| BackendError::ReadObject {
            object_type: "tree".into(),
            hash: id.hex(),
            source: e,
        };
        let oid = gix::ObjectId::try_from(id.as_bytes()).map_err(|e| read_err(e.into()))?;
        let mut buf = Vec::new();
        let Some(data) = local
            .try_find(&oid, &mut buf)
            .map_err(|e| read_err(Box::new(e)))?
        else {
            return Ok(None);
        };
        let tree = gix::objs::TreeRef::from_bytes(data.data, gix::hash::Kind::Sha1)
            .map_err(|e| read_err(Box::new(e)))?;
        let mut entries = Vec::with_capacity(tree.entries.len());
        for e in tree.entries {
            let name = std::str::from_utf8(e.filename)
                .map_err(|e| read_err(e.into()))
                .and_then(|s| RepoPathComponentBuf::new(s).map_err(|e| read_err(e.into())))?;
            let bytes = e.oid.as_bytes();
            let file = |executable| TreeValue::File {
                id: FileId::from_bytes(bytes),
                executable,
                copy_id: CopyId::placeholder(),
            };
            let value = match e.mode.kind() {
                EntryKind::Tree => TreeValue::Tree(TreeId::from_bytes(bytes)),
                EntryKind::Blob => file(false),
                EntryKind::BlobExecutable => file(true),
                EntryKind::Link => TreeValue::Symlink(SymlinkId::from_bytes(bytes)),
                EntryKind::Commit => TreeValue::GitSubmodule(CommitId::from_bytes(bytes)),
            };
            entries.push((name, value));
        }
        // Git sorts a directory as if its name ended in "/".
        entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        Ok(Some(Tree::from_sorted_entries(entries)))
    }

    /// Write `contents` as a loose Git tree. `None`: the tree must go to
    /// the backend.
    fn write_local(&self, contents: &Tree) -> BackendResult<Option<TreeId>> {
        let Some(local) = &self.local else {
            return Ok(None);
        };
        let mut entries = Vec::new();
        for entry in contents.entries() {
            let (kind, bytes) = match entry.value() {
                TreeValue::File {
                    id,
                    executable,
                    copy_id,
                } => {
                    if *copy_id != CopyId::placeholder() {
                        return Ok(None);
                    }
                    let kind = if *executable {
                        EntryKind::BlobExecutable
                    } else {
                        EntryKind::Blob
                    };
                    (kind, id.as_bytes())
                }
                TreeValue::Symlink(id) => (EntryKind::Link, id.as_bytes()),
                TreeValue::Tree(id) => (EntryKind::Tree, id.as_bytes()),
                TreeValue::GitSubmodule(id) => (EntryKind::Commit, id.as_bytes()),
            };
            let write_err =
                |e: Box<dyn std::error::Error + Send + Sync>| BackendError::WriteObject {
                    object_type: "tree",
                    source: e,
                };
            entries.push(Entry {
                mode: kind.into(),
                filename: BString::from(entry.name().as_internal_str()),
                oid: gix::ObjectId::try_from(bytes).map_err(|e| write_err(e.into()))?,
            });
        }
        entries.sort_unstable();
        let oid =
            local
                .write(&gix::objs::Tree { entries })
                .map_err(|e| BackendError::WriteObject {
                    object_type: "tree",
                    source: Box::new(e),
                })?;
        Ok(Some(TreeId::from_bytes(oid.as_bytes())))
    }
}

#[async_trait]
impl Backend for ViewBackend {
    fn name(&self) -> &str {
        self.inner().name()
    }

    fn commit_id_length(&self) -> usize {
        self.inner().commit_id_length()
    }

    fn change_id_length(&self) -> usize {
        self.inner().change_id_length()
    }

    fn root_commit_id(&self) -> &CommitId {
        self.inner().root_commit_id()
    }

    fn root_change_id(&self) -> &ChangeId {
        self.inner().root_change_id()
    }

    fn empty_tree_id(&self) -> &TreeId {
        self.inner().empty_tree_id()
    }

    fn concurrency(&self) -> usize {
        self.inner().concurrency()
    }

    async fn read_file(
        &self,
        path: &RepoPath,
        id: &FileId,
    ) -> BackendResult<Pin<Box<dyn AsyncRead + Send>>> {
        self.inner().read_file(path, id).await
    }

    async fn write_file(
        &self,
        path: &RepoPath,
        contents: &mut (dyn AsyncRead + Send + Unpin),
    ) -> BackendResult<FileId> {
        self.inner().write_file(path, contents).await
    }

    async fn read_symlink(&self, path: &RepoPath, id: &SymlinkId) -> BackendResult<String> {
        self.inner().read_symlink(path, id).await
    }

    async fn write_symlink(&self, path: &RepoPath, target: &str) -> BackendResult<SymlinkId> {
        self.inner().write_symlink(path, target).await
    }

    async fn read_copy(&self, id: &CopyId) -> BackendResult<CopyHistory> {
        self.inner().read_copy(id).await
    }

    async fn write_copy(&self, copy: &CopyHistory) -> BackendResult<CopyId> {
        self.inner().write_copy(copy).await
    }

    async fn get_related_copies(&self, copy_id: &CopyId) -> BackendResult<Vec<RelatedCopy>> {
        self.inner().get_related_copies(copy_id).await
    }

    async fn read_tree(&self, path: &RepoPath, id: &TreeId) -> BackendResult<Tree> {
        if id == self.empty_tree_id() {
            return Ok(Tree::default());
        }
        match self.read_local(id)? {
            Some(tree) => Ok(tree),
            None => self.inner().read_tree(path, id).await,
        }
    }

    async fn write_tree(&self, path: &RepoPath, contents: &Tree) -> BackendResult<TreeId> {
        if contents.is_empty() {
            return Ok(self.empty_tree_id().clone());
        }
        match self.write_local(contents)? {
            Some(id) => Ok(id),
            None => self.inner().write_tree(path, contents).await,
        }
    }

    async fn read_commit(&self, id: &CommitId) -> BackendResult<Commit> {
        self.inner().read_commit(id).await
    }

    async fn write_commit(
        &self,
        contents: Commit,
        sign_with: Option<&mut SigningFn>,
    ) -> BackendResult<(CommitId, Commit)> {
        self.inner().write_commit(contents, sign_with).await
    }

    fn get_copy_records(
        &self,
        paths: Option<&[RepoPathBuf]>,
        root: &CommitId,
        head: &CommitId,
    ) -> BackendResult<BoxStream<'_, BackendResult<CopyRecord>>> {
        self.inner().get_copy_records(paths, root, head)
    }

    async fn gc(&self, _heads: &[CommitId], _keep_newer: SystemTime) -> BackendResult<()> {
        // jj runs gc on the repo store, never on this one.
        Ok(())
    }
}
