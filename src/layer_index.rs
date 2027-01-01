//! The layer index of a tree (spec §3.5): the `LAYER.toml` path of each
//! layer and a value for it (the blob ID), keyed by the tree ID. The Git
//! tree clone keeps it in `.git/layer-index`, a jj layer workspace in
//! `.jj/working_copy/layer_index`. Each client updates it from the diff of
//! the old and the new tree, so a full tree walk runs only the first time.
//!
//! File format: `tree <id>`, then one `<value> <LAYER.toml path>` line per
//! layer. Neither the tree ID nor a value has a space or a newline.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::model::layer_file_id;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerIndex {
    pub tree: String,
    /// `LAYER.toml` path to value, for each layer.
    pub files: BTreeMap<String, String>,
}

impl LayerIndex {
    /// The index of `tree` from changed paths: `files` holds the path and
    /// value of each file that can be a `LAYER.toml`. Other paths are
    /// dropped. A layer directory name with a newline fails (E8): the file
    /// has one line per layer.
    pub fn new(tree: String, files: BTreeMap<String, String>) -> Result<Self> {
        let files: BTreeMap<String, String> = files
            .into_iter()
            .filter(|(p, _)| layer_file_id(p).is_some())
            .collect();
        if let Some(p) = files.keys().find(|p| p.contains(['\n', '\r'])) {
            bail!("E8 {p:?}: newline in a layer directory name: not supported");
        }
        Ok(Self { tree, files })
    }

    /// The index in the file at `path`. None: no file, or not an index as
    /// `write` makes it (the caller then walks the tree). A cut or bad
    /// file is not an index: the incremental update keeps its entries
    /// across tree changes.
    pub fn read(path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        let body = text.strip_suffix('\n')?;
        let mut lines = body.split('\n');
        let tree = lines.next()?.strip_prefix("tree ")?.to_string();
        let mut files = BTreeMap::new();
        for l in lines {
            let (value, p) = l.split_once(' ')?;
            if layer_file_id(p).is_none() || p.contains('\r') {
                return None;
            }
            files.insert(p.to_string(), value.to_string());
        }
        Some(Self { tree, files })
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let mut text = format!("tree {}\n", self.tree);
        for (p, value) in &self.files {
            text.push_str(&format!("{value} {p}\n"));
        }
        write_atomic(path, text.as_bytes())
    }

    /// The layer IDs.
    pub fn ids(&self) -> BTreeSet<String> {
        self.files.keys().filter_map(|p| layer_file_id(p)).collect()
    }
}

/// Replace a file in one step: write a temporary file, then rename it.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut f = fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_layer_files_and_round_trips() {
        let files = [
            ("LAYER.toml", "a"),
            ("x/LAYER.toml", "b"),
            ("x/.layer/tree/y/LAYER.toml", "c"),
            ("x/y.txt", "d"),
        ]
        .map(|(p, v)| (p.to_string(), v.to_string()));
        let index = LayerIndex::new("t1".into(), files.into_iter().collect()).unwrap();
        let ids: Vec<String> = index.ids().into_iter().collect();
        assert_eq!(ids, [".", "x"]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layer-index");
        index.write(&path).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "tree t1\na LAYER.toml\nb x/LAYER.toml\n"
        );
        assert_eq!(LayerIndex::read(&path), Some(index));
        assert_eq!(LayerIndex::read(&dir.path().join("none")), None);
    }

    #[test]
    fn refuses_a_newline_in_a_layer_name() {
        let files = [("a\nb/LAYER.toml".to_string(), "v".to_string())];
        let err = LayerIndex::new("t".into(), files.into_iter().collect()).unwrap_err();
        assert!(err.to_string().starts_with("E8 "), "{err}");
    }
}
