//! The jj operation descriptions that the layer walk (`OpLayers` in
//! `wc.rs`) reads. jj-cli keeps some facts only in the description: the
//! target of `jj undo`, `jj redo` and `jj op restore`, and the operation
//! that `jj op revert` reverts. The texts come from jj-cli and jj-lib
//! 0.48.0, which `Cargo.toml` pins (`=0.48.0`). A jj bump must keep this
//! table true: `tests/e2e.rs` (`op_descriptions_match_jj`) runs each
//! command and fails if jj writes another text.
//!
//! Std only: `tests/e2e.rs` includes this file with `#[path]`.

/// What an operation did, from its description.
#[derive(Debug, PartialEq, Eq)]
pub enum OpDesc<'a> {
    /// `jj undo`: the view of operation `target` (always the full view).
    Undo(&'a str),
    /// `jj redo`: the view of operation `target` (always the full view).
    Redo(&'a str),
    /// `jj op restore`: the parts of the view of `target` that `--what`
    /// selects.
    Restore(&'a str),
    /// `jj op revert`: the inverse of operation `reverted`, for the parts
    /// that `--what` selects.
    Revert(&'a str),
    /// `jj workspace rename`. The View change gives the names: the
    /// description quotes them as revset symbols.
    Rename,
    /// jj-lib's "add workspace '<symbol>'".
    AddWorkspace(&'a str),
    Other,
}

/// Reads the text after a prefix.
type Rest = fn(&str) -> Option<OpDesc<'_>>;

/// Description prefixes, in match order. Each value after the prefix is a
/// full hex operation ID (or a quoted workspace symbol).
pub const PATTERNS: [(&str, Rest); 6] = [
    // jj-cli src/commands/undo.rs `UNDO_OP_DESC_PREFIX`.
    ("undo: restore to operation ", |v| {
        op_id(v).map(OpDesc::Undo)
    }),
    // jj-cli src/commands/redo.rs `REDO_OP_DESC_PREFIX`.
    ("redo: restore to operation ", |v| {
        op_id(v).map(OpDesc::Redo)
    }),
    // jj-cli src/commands/operation/restore.rs `cmd_op_restore`.
    ("restore to operation ", |v| op_id(v).map(OpDesc::Restore)),
    // jj-cli src/commands/operation/revert.rs `tx_description`.
    ("revert operation ", |v| op_id(v).map(OpDesc::Revert)),
    // jj-cli src/commands/workspace/rename.rs.
    ("Renamed workspace ", |_| Some(OpDesc::Rename)),
    // jj-lib src/workspace.rs `init_workspace_with_existing_repo`.
    ("add workspace ", |v| {
        v.strip_prefix('\'')?
            .strip_suffix('\'')
            .map(OpDesc::AddWorkspace)
    }),
];

/// A full operation ID: 128 hex digits (jj's BLAKE2b-512).
fn op_id(v: &str) -> Option<&str> {
    (v.len() == 128 && v.bytes().all(|b| b.is_ascii_hexdigit())).then_some(v)
}

pub fn parse(desc: &str) -> OpDesc<'_> {
    PATTERNS
        .iter()
        .find_map(|(prefix, f)| desc.strip_prefix(prefix).and_then(f))
        .unwrap_or(OpDesc::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Texts as jj 0.48.0 writes them (`jj op log -T description`).
    const ID: &str = "977fb23b9dd9e8746e7a1ab92313595fe15816f952c290e36d0a9399cda39c5f67198e5d3d7ab7dc779681e5ad93c25d1d932c58ef402e0fa8e169286fba877e";

    #[test]
    fn undo() {
        assert_eq!(
            parse(&format!("undo: restore to operation {ID}")),
            OpDesc::Undo(ID)
        );
    }

    #[test]
    fn redo() {
        assert_eq!(
            parse(&format!("redo: restore to operation {ID}")),
            OpDesc::Redo(ID)
        );
    }

    #[test]
    fn restore() {
        assert_eq!(
            parse(&format!("restore to operation {ID}")),
            OpDesc::Restore(ID)
        );
    }

    #[test]
    fn revert() {
        assert_eq!(parse(&format!("revert operation {ID}")), OpDesc::Revert(ID));
    }

    #[test]
    fn rename() {
        assert_eq!(parse("Renamed workspace 'ws' to 'ws2'"), OpDesc::Rename);
    }

    #[test]
    fn add_workspace() {
        assert_eq!(parse("add workspace 'ws'"), OpDesc::AddWorkspace("ws"));
        assert_eq!(
            parse("add workspace '\"a b\"'"),
            OpDesc::AddWorkspace("\"a b\"")
        );
    }

    #[test]
    fn other_texts_are_other() {
        for desc in [
            "",
            "new empty commit",
            "restore to operation abc",
            &format!("undo: restore to operation {ID} extra"),
            &format!("undo operation {ID}"),
            "add workspace ws",
            "layer-switch: workspace ws shows platform",
        ] {
            assert_eq!(parse(desc), OpDesc::Other, "{desc:?}");
        }
    }
}
