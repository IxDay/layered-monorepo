//! A layer workspace on a partial Git clone (spec §3.5, docs/jj.md §8).
//!
//! jj's Git backend has no lazy fetch: a missing blob is
//! `BackendError::ObjectNotFound`, and gix has no promisor fetch. So
//! before the working copy builds or checks out a view, it lists the blobs
//! that the view needs from tree objects and fetches the missing ones in
//! one request, as `layer::git::Git::prefetch` does for a Git tree clone
//! (`git fetch --filter=blob:none --stdin`). The `LAYER.toml` files of the
//! closure come first, one request per include level. gix finds the new
//! pack without a reopen: on a miss, its object store looks for new packs.
//!
//! Nothing happens in a repo without a promisor remote, or on another
//! backend.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use futures::StreamExt as _;
use jj_lib::backend::TreeValue;
use jj_lib::merge::Merge;
use jj_lib::merged_tree::MergedTree;
use jj_lib::object_id::ObjectId as _;
use jj_lib::repo_path::RepoPathBuf;
use jj_lib::store::Store;
use layer::git::Git;
use layer::model::{
    LAYER_FILE, LayerToml, entered_layers, entered_of, layer_candidates, layer_file_id, prefix,
};

use crate::wc::{BoxError, closure_ids, closure_matcher, log_line, read_blob, view_reads};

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

/// Fetch the blobs that the view of `layer` (a layer ID or an entered
/// set) in `tree` needs, if the repo is a partial clone: the metadata of
/// the closure layers that the model reads (`view_reads`: `LAYER.toml`,
/// `contrib.toml`, `.layer/tree/`), and the own files of the closure
/// layers. Also the `LAYER.toml` of each nested layer in the closure
/// directories: the view does not read it, but an enter of that layer
/// reads it first (one request per include level), and in this request
/// it costs no extra round trip (docs/jj.md §8.6.1). With `since`, a tree
/// whose view blobs are all present, only the paths that differ from it
/// (unless the closure differs). Returns the number of blobs it fetched.
pub(crate) async fn prefetch_view(
    tree: &MergedTree,
    layer: &str,
    since: Option<&MergedTree>,
) -> Result<usize, BoxError> {
    let store = tree.store();
    let Some(git) = promisor(store) else {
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
    let mut asked = BTreeSet::new();

    // The closure, one include level at a time (as `closure_ids` walks).
    let mut closure = BTreeSet::new();
    let mut level = entered_layers(layer);
    while !level.is_empty() {
        let mut files = Vec::new();
        for id in level {
            if closure.contains(&id) {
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
                Ok(Some(TreeValue::File { id: blob, .. })) => files.push((id, path, blob)),
                Ok(None) => {}
                // A symlink or a conflict: `closure_ids` reads no include.
                _ => {
                    closure.insert(id);
                }
            }
        }
        let oids = files.iter().map(|(_, _, b)| b.hex()).collect();
        fetch(&oids)?;
        asked.extend(oids);
        let mut next = Vec::new();
        for (id, path, blob) in files {
            let cfg = LayerToml::parse(&read_blob(store, &path, &blob).await?).unwrap_or_default();
            closure.insert(id);
            next.extend(cfg.include);
        }
        level = next;
    }

    let mut oids = BTreeSet::new();
    let mut is_layer: HashMap<String, bool> = HashMap::new();
    let mut layer_dir = async |d: &str| -> Result<bool, BoxError> {
        if let Some(b) = is_layer.get(d) {
            return Ok(*b);
        }
        let file = format!("{}{LAYER_FILE}", prefix(d));
        let found = match RepoPathBuf::from_internal_string(&file) {
            Ok(p) => tree.path_value(&p).await?.is_present(),
            Err(_) => false,
        };
        is_layer.insert(d.to_string(), found);
        Ok(found)
    };
    let matcher = closure_matcher(&closure)?;
    let mut entries = Vec::new();
    let same_closure = match since {
        Some(old) => {
            closure_ids(old, layer).await.ok().map(|mut ids| {
                ids.retain(|i| entered_of(i).is_none());
                ids
            }) == Some(closure.clone())
        }
        None => false,
    };
    match since.filter(|_| same_closure) {
        Some(old) => {
            let mut diff = old.diff(tree, &matcher);
            while let Some(e) = diff.next().await {
                entries.push((e.path, e.values?.after));
            }
        }
        None => {
            let mut all = tree.entries_matching(&matcher);
            while let Some((path, value)) = all.next().await {
                entries.push((path, value?));
            }
        }
    }
    for (path, value) in entries {
        let p = path.as_internal_file_string();
        // The metadata of the closure, the own files of its layers, and the
        // `LAYER.toml` of each nested layer (see the doc comment).
        let needed = if view_reads(p, &closure) || layer_file_id(p).is_some() {
            true
        } else {
            // The owner: the deepest layer directory above the path.
            let mut owner = None;
            for d in layer_candidates(p).into_iter().skip(1) {
                if layer_dir(&d).await? {
                    owner = Some(d);
                    break;
                }
            }
            owner.is_some_and(|o| {
                closure.contains(&o) && !p.starts_with(&format!("{}.layer/", prefix(&o)))
            })
        };
        if needed {
            blob_ids(&value, &mut oids);
        }
    }
    let oids: BTreeSet<String> = oids.difference(&asked).cloned().collect();
    fetch(&oids)?;
    log_line(&format!(
        "prefetch: {} blobs, {fetched} missing, {requests} requests",
        asked.len() + oids.len()
    ));
    Ok(fetched)
}
