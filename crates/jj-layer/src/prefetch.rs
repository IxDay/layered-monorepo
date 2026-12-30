//! A layer workspace on a partial Git clone (spec §3.5, docs/jj.md §8).
//!
//! jj's Git backend has no lazy fetch: a missing blob is
//! `BackendError::ObjectNotFound`, and gix has no promisor fetch. So
//! before the working copy builds or checks out a view, it lists the blobs
//! that the view needs from tree objects and fetches the missing ones
//! with `layer::git::Git::prefetch`, as a Git tree clone does (`git fetch
//! --filter=blob:none --stdin`). An include level whose `LAYER.toml` is
//! not local costs one request, which also takes the blobs of the closure
//! layers found so far. gix finds the new pack without a reopen: on a
//! miss, its object store looks for new packs.
//!
//! Nothing happens in a repo without a promisor remote, or on another
//! backend.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures::StreamExt as _;
use jj_lib::backend::{TreeId, TreeValue};
use jj_lib::merge::Merge;
use jj_lib::merged_tree::MergedTree;
use jj_lib::object_id::ObjectId as _;
use jj_lib::repo_path::RepoPathBuf;
use jj_lib::store::Store;
use layer::git::Git;
use layer::model::{
    LAYER_FILE, LayerToml, entered_layers, entered_of, layer_candidates, layer_file_id, prefix,
};

use crate::wc::{
    BoxError, all_closure_entries, closure_entries, closure_ids, closure_matcher, log_line,
    read_blob, verify, view_reads,
};

/// The Git directory behind the store, if the backend is Git.
pub(crate) fn git_dir(store: &Store) -> Option<PathBuf> {
    jj_lib::git::get_git_backend(store)
        .ok()
        .map(|b| b.git_repo_path().to_path_buf())
}

/// Git of the store if it is a partial clone (a promisor remote).
fn promisor(store: &Store) -> Option<Git> {
    let git = Git::new(git_dir(store)?);
    let (code, _) = git
        .run_code(&[
            "config",
            "--get-regexp",
            r"^(remote\..*\.promisor|extensions\.partialclone)$",
        ])
        .ok()?;
    (code == 0).then_some(git)
}

/// A Git rebase runs in the Git directory `dir` (a colocated repo).
pub(crate) fn rebase_running(dir: &Path) -> bool {
    ["rebase-merge", "rebase-apply"]
        .iter()
        .any(|d| dir.join(d).exists())
}

fn blob_ids(value: &Merge<Option<TreeValue>>, out: &mut BTreeSet<String>) {
    for term in value.iter().flatten() {
        match term {
            TreeValue::File { id, .. } => out.insert(id.hex()),
            TreeValue::Symlink(id) => out.insert(id.hex()),
            _ => false,
        };
    }
}

/// Whether the directory `d` of `tree` has a `LAYER.toml` (cached).
async fn is_layer_dir(
    tree: &MergedTree,
    cache: &mut HashMap<String, bool>,
    d: &str,
) -> Result<bool, BoxError> {
    if let Some(b) = cache.get(d) {
        return Ok(*b);
    }
    let file = format!("{}{LAYER_FILE}", prefix(d));
    let found = match RepoPathBuf::from_internal_string(&file) {
        Ok(p) => tree.path_value(&p).await?.is_present(),
        Err(_) => false,
    };
    cache.insert(d.to_string(), found);
    Ok(found)
}

/// Whether the view of `closure` reads the blob at `p`: the metadata of
/// a closure layer (`view_reads`), or an own file of a closure layer (the
/// owner is the deepest layer directory above the path).
async fn needed(
    tree: &MergedTree,
    cache: &mut HashMap<String, bool>,
    closure: &BTreeSet<String>,
    p: &str,
) -> Result<bool, BoxError> {
    if view_reads(p, closure) {
        return Ok(true);
    }
    for d in layer_candidates(p).into_iter().skip(1) {
        if is_layer_dir(tree, cache, &d).await? {
            let meta = format!("{}.layer/", prefix(&d));
            return Ok(closure.contains(&d) && !p.starts_with(&meta));
        }
    }
    Ok(false)
}

/// Add to `out` the blobs of the view that the layers `ids` bring: their
/// metadata and their own files. Reads tree objects only, and none below
/// a nested layer outside `ids` (`closure_entries`).
async fn layer_blobs(
    tree: &MergedTree,
    cache: &mut HashMap<String, bool>,
    ids: &BTreeSet<String>,
    out: &mut BTreeSet<String>,
) -> Result<(), BoxError> {
    let mut found = BTreeSet::new();
    for (path, value) in closure_entries(tree, ids).await? {
        if needed(tree, cache, ids, path.as_internal_file_string()).await? {
            blob_ids(&value, &mut found);
        }
    }
    if verify() {
        let mut all = BTreeSet::new();
        for (path, value) in all_closure_entries(tree, ids).await? {
            if needed(tree, cache, ids, path.as_internal_file_string()).await? {
                blob_ids(&value, &mut all);
            }
        }
        if all != found {
            return Err(format!(
                "JJ_LAYER_VERIFY_VIEW: the pruned walk needs other blobs than a walk of all of \
                 the closure directories: {:?}",
                all.symmetric_difference(&found).collect::<Vec<_>>()
            )
            .into());
        }
    }
    out.append(&mut found);
    Ok(())
}

/// Fetch the blobs that the view of `layer` (a layer ID or an entered
/// set) in `tree` needs, if the repo is a partial clone: the metadata of
/// the closure layers that the model reads (`view_reads`: `LAYER.toml`,
/// `contrib.toml`, `.layer/tree/`), and the own files of the closure
/// layers. No metadata of a nested layer outside the closure: the tree
/// path tells that it is a layer, and the view needs no more.
///
/// The closure walk reads the `LAYER.toml` of each include level. The
/// trees are local, so the blobs of a closure layer are known before its
/// `LAYER.toml` is read. A request for a missing `LAYER.toml` also takes
/// the blobs of the closure layers found so far (spec §3.5). So a check-out
/// makes one request for each include level whose `LAYER.toml` is not
/// local, plus one if other blobs are still missing after the walk.
///
/// With `since`, a tree whose view blobs are all present, only the paths
/// that differ from it (unless the closure differs). Returns the number
/// of blobs it fetched.
pub(crate) async fn prefetch_view(
    tree: &MergedTree,
    layer: &str,
    since: Option<&MergedTree>,
) -> Result<usize, BoxError> {
    let store = tree.store();
    let key = git_dir(store)
        .zip(tree.tree_ids().as_resolved().cloned())
        .map(|(dir, id)| (dir, id, layer.to_string()));
    if key.as_ref().is_some_and(|k| done().contains(k)) {
        return Ok(0);
    }
    let Some(git) = promisor(store) else {
        done().extend(key);
        return Ok(0);
    };
    let (mut requests, mut fetched) = (0, 0);
    let mut fetch = |oids: &BTreeSet<String>| -> Result<(), BoxError> {
        let oids: Vec<String> = oids.iter().cloned().collect();
        let missing = git.missing(&oids).map_err(|e| e.to_string())?;
        if !missing.is_empty() {
            git.prefetch(&missing).map_err(|e| e.to_string())?;
            requests += 1;
            fetched += missing.len();
        }
        Ok(())
    };
    let mut cache = HashMap::new();
    // The blobs already asked for, and the blobs for the next request.
    let (mut asked, mut pending) = (BTreeSet::new(), BTreeSet::new());

    // The closure, one include level at a time (as `closure_ids` walks).
    let mut closure = BTreeSet::new();
    let mut level = entered_layers(layer);
    while !level.is_empty() {
        let mut files = Vec::new();
        let mut new = BTreeSet::new();
        for id in level {
            if closure.contains(&id) || new.contains(&id) {
                continue;
            }
            let file = format!("{}{LAYER_FILE}", prefix(&id));
            if layer_file_id(&file).as_deref() != Some(id.as_str()) {
                continue;
            }
            let Ok(path) = RepoPathBuf::from_internal_string(&file) else {
                continue;
            };
            match tree.path_value(&path).await?.into_resolved() {
                Ok(Some(TreeValue::File { id: blob, .. })) => files.push((path, blob)),
                Ok(None) => continue,
                // A symlink or a conflict: `closure_ids` reads no include.
                _ => {}
            }
            new.insert(id);
        }
        // Without `since`, all blobs of the new layers go in the next
        // request.
        if since.is_none() {
            layer_blobs(tree, &mut cache, &new, &mut pending).await?;
        }
        closure.extend(new);
        let oids: Vec<String> = files.iter().map(|(_, b)| b.hex()).collect();
        let missing = git.missing(&oids).map_err(|e| e.to_string())?;
        if !missing.is_empty() {
            pending.extend(oids);
            pending.retain(|o| !asked.contains(o));
            fetch(&pending)?;
            asked.append(&mut pending);
        }
        let mut next = Vec::new();
        for (path, blob) in files {
            let cfg = LayerToml::parse(&read_blob(store, &path, &blob).await?).unwrap_or_default();
            next.extend(cfg.include);
        }
        level = next;
    }

    if let Some(old) = since {
        // The blobs of the layers in both closures are local, except at
        // the paths that differ. A layer that came into the closure brings
        // all of its blobs.
        let mut old_closure = closure_ids(old, layer).await.unwrap_or_default();
        old_closure.retain(|i| entered_of(i).is_none());
        let both: BTreeSet<String> = closure.intersection(&old_closure).cloned().collect();
        let matcher = closure_matcher(&both)?;
        let mut diff = old.diff(tree, &matcher);
        while let Some(e) = diff.next().await {
            let after = e.values?.after;
            let p = e.path.as_internal_file_string();
            if needed(tree, &mut cache, &closure, p).await? {
                blob_ids(&after, &mut pending);
            }
        }
        let entered = closure.difference(&old_closure).cloned().collect();
        layer_blobs(tree, &mut cache, &entered, &mut pending).await?;
    }
    pending.retain(|o| !asked.contains(o));
    fetch(&pending)?;
    log_line(&format!(
        "prefetch: {} blobs, {fetched} missing, {requests} requests",
        asked.len() + pending.len()
    ));
    done().extend(key);
    Ok(fetched)
}

/// The (Git directory, tree, view) of each `prefetch_view` that ended in
/// this process: the blobs of that view are local. `jj layer-enter` asks
/// for the same view before its operation and in the switch of `finish`.
fn done() -> std::sync::MutexGuard<'static, BTreeSet<(PathBuf, TreeId, String)>> {
    static DONE: Mutex<BTreeSet<(PathBuf, TreeId, String)>> = Mutex::new(BTreeSet::new());
    DONE.lock().unwrap_or_else(|e| e.into_inner())
}
