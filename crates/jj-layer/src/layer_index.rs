//! The layer index of a layer workspace (`layer::layer_index`): the layer
//! directories of a commit tree, cached in `.jj/working_copy/layer_index`
//! and keyed by the tree ID. `jj layer-ls` reads it. When the commit has
//! another tree, the diff of the two trees updates it: `MergedTree::diff`
//! skips equal subtrees, so the cost is O(changes). A full tree walk runs
//! only the first time, or when the old tree is not readable.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use futures::StreamExt as _;
use jj_lib::backend::TreeId;
use jj_lib::matchers::EverythingMatcher;
use jj_lib::merged_tree::MergedTree;
use jj_lib::object_id::ObjectId as _;
use layer::layer_index::LayerIndex;
use layer::model::layer_file_id;

use crate::wc::{BoxError, log_line, value_key};

/// The file in the working-copy state directory.
const FILE: &str = "layer_index";

/// The index key of a tree: its tree ID, or one ID per term of a
/// conflicted tree, with a comma between them.
fn key(tree: &MergedTree) -> String {
    let ids: Vec<String> = tree.tree_ids().iter().map(|id| id.hex()).collect();
    ids.join(",")
}

/// The `LAYER.toml` files of `tree`, from `old` (the files of the resolved
/// tree `old_key`) and the diff of the two trees. None if the old tree is
/// not readable.
async fn since(
    tree: &MergedTree,
    old_key: &str,
    mut files: BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    let old = MergedTree::resolved(tree.store().clone(), TreeId::try_from_hex(old_key)?);
    let mut diff = old.diff(tree, &EverythingMatcher);
    while let Some(e) = diff.next().await {
        let p = e.path.as_internal_file_string();
        let after = e.values.ok()?.after;
        if layer_file_id(p).is_none() {
            continue;
        }
        if after.is_present() {
            files.insert(p.to_string(), value_key(&after));
        } else {
            files.remove(p);
        }
    }
    Some(files)
}

/// The `LAYER.toml` files of `tree`, from a walk of all its trees.
async fn walk(tree: &MergedTree) -> Result<BTreeMap<String, String>, BoxError> {
    let mut files = BTreeMap::new();
    let mut entries = tree.entries_matching(&EverythingMatcher);
    while let Some((p, value)) = entries.next().await {
        let p = p.as_internal_file_string();
        if layer_file_id(p).is_some() {
            files.insert(p.to_string(), value_key(&value?));
        }
    }
    Ok(files)
}

/// The layer IDs of `tree`, from the layer index of the working copy whose
/// state is in `state_path`. With `save`, an index of another tree is
/// replaced by the index of `tree`.
pub(crate) async fn layer_ids(
    state_path: &Path,
    tree: &MergedTree,
    save: bool,
) -> Result<BTreeSet<String>, BoxError> {
    let path = state_path.join(FILE);
    let key = key(tree);
    let old = LayerIndex::read(&path);
    let diffed = match old {
        Some(i) if i.tree == key => {
            log_line("layer index: same tree");
            return Ok(i.ids());
        }
        Some(i) if !i.tree.contains(',') => since(tree, &i.tree, i.files).await,
        _ => None,
    };
    let files = match diffed {
        Some(files) => {
            log_line("layer index: diff");
            files
        }
        None => {
            log_line("layer index: walk");
            walk(tree).await?
        }
    };
    let index = LayerIndex::new(key, files).map_err(|e| e.to_string())?;
    if save {
        index.write(&path).map_err(|e| e.to_string())?;
    }
    Ok(index.ids())
}
