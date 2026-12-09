//! Rules of spec §4 on in-memory trees. A fake blob ID is the content itself.

use std::collections::BTreeMap;

use anyhow::Result;
use layer::model::{Blobs, Repo};

struct Mem;

impl Blobs for Mem {
    fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        Ok(oid.as_bytes().to_vec())
    }
}

fn repo(files: &[(&str, &str)]) -> Repo {
    let files: BTreeMap<String, String> = files
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    let mut repo = Repo::load(files, &mut Mem).unwrap();
    repo.load_contribs(&mut Mem).unwrap();
    repo
}

fn codes(repo: &Repo) -> Vec<String> {
    repo.check()
        .iter()
        .map(|d| format!("{} {} {}", d.code, d.layer, d.path))
        .collect()
}

const CORE: (&str, &str) = (
    "core/LAYER.toml",
    "slots = [\"core/slot\"]\ndropins = [\"core/d\"]\nsealed = [\"core/sealed\"]",
);
const TOP: (&str, &str) = ("top/LAYER.toml", "include = [\"core\"]");

#[test]
fn e1_target_outside_closure() {
    let r = repo(&[
        CORE,
        ("other/LAYER.toml", ""),
        ("core/a", "a"),
        ("other/.layer/tree/core/slot", "x"),
    ]);
    assert_eq!(codes(&r), ["E1 other core/slot"]);
}

#[test]
fn e1_target_in_own_layer() {
    let r = repo(&[CORE, TOP, ("top/a", "a"), ("top/.layer/tree/top/a", "x")]);
    assert_eq!(codes(&r), ["E1 top top/a"]);
}

#[test]
fn e2_sealed_and_layer_file() {
    let r = repo(&[
        CORE,
        TOP,
        ("core/sealed", "s"),
        ("top/.layer/tree/core/sealed", "x"),
        ("top/.layer/tree/core/LAYER.toml", "x"),
    ]);
    assert_eq!(codes(&r), ["E2 top core/LAYER.toml", "E2 top core/sealed"]);
}

#[test]
fn e3_override_without_record() {
    let r = repo(&[CORE, TOP, ("core/a", "a"), ("top/.layer/tree/core/a", "x")]);
    assert_eq!(codes(&r), ["E3 top core/a"]);
}

#[test]
fn e4_new_file_outside_dropin() {
    let r = repo(&[CORE, TOP, ("top/.layer/tree/core/new", "x")]);
    assert_eq!(codes(&r), ["E4 top core/new"]);
}

#[test]
fn e5_whiteout_of_missing_path() {
    let contrib = "[[whiteout]]\npath = \"core/gone\"\nbase = \"x\"";
    let r = repo(&[CORE, TOP, ("top/.layer/contrib.toml", contrib)]);
    assert_eq!(codes(&r), ["E5 top core/gone"]);
}

#[test]
fn e6_unordered_contributions() {
    let r = repo(&[
        CORE,
        ("a/LAYER.toml", "include = [\"core\"]"),
        ("b/LAYER.toml", "include = [\"core\"]"),
        ("top/LAYER.toml", "include = [\"a\", \"b\"]"),
        ("core/slot", "default"),
        ("a/.layer/tree/core/slot", "from a"),
        ("b/.layer/tree/core/slot", "from b"),
    ]);
    assert_eq!(codes(&r), ["E6 top core/slot"]);
}

#[test]
fn higher_layer_wins() {
    let r = repo(&[
        CORE,
        ("mid/LAYER.toml", "include = [\"core\"]"),
        ("top/LAYER.toml", "include = [\"mid\"]"),
        ("core/slot", "default"),
        ("mid/.layer/tree/core/slot", "from mid"),
        ("top/.layer/tree/core/slot", "from top"),
    ]);
    assert!(codes(&r).is_empty());
    let view = r.view("top", &mut Vec::new());
    assert_eq!(view["core/slot"].source, "top");
    assert_eq!(r.view("mid", &mut Vec::new())["core/slot"].source, "mid");
}

#[test]
fn e8_bad_configs() {
    let r = repo(&[
        (
            "a/LAYER.toml",
            "include = [\"b\", \"nope\"]\nreadonly = [\"c\"]\nslots = [\"b/x\"]",
        ),
        ("b/LAYER.toml", "include = [\"a\"]"),
        ("c/LAYER.toml", "unknown = 1"),
    ]);
    let got = codes(&r);
    assert_eq!(
        got.iter().filter(|c| c.starts_with("E8 a ")).count(),
        4,
        "{got:?}"
    );
    assert!(
        got.contains(&"E8 b b/LAYER.toml".to_string()),
        "cycle seen from b: {got:?}"
    );
    assert!(got.contains(&"E8 c c/LAYER.toml".to_string()), "{got:?}");
}

#[test]
fn readonly_wins_on_any_path() {
    let r = repo(&[
        ("core/LAYER.toml", ""),
        (
            "mid/LAYER.toml",
            "include = [\"core\"]\nreadonly = [\"core\"]",
        ),
        ("top/LAYER.toml", "include = [\"mid\", \"core\"]"),
    ]);
    let w = r.writable("top");
    assert!(
        w.contains("top") && w.contains("mid") && !w.contains("core"),
        "{w:?}"
    );
}

#[test]
fn nested_layer_and_root_patterns() {
    let r = repo(&[
        ("LAYER.toml", ""),
        ("a/LAYER.toml", "include = [\"a/b/c\"]"),
        ("a/b/LAYER.toml", ""),
        ("a/b/c/LAYER.toml", ""),
        ("x/LAYER.toml", ""),
    ]);
    assert_eq!(r.sparse_patterns("a"), ["/a/", "!/a/b/", "/a/b/c/"]);
    assert_eq!(
        r.sparse_patterns("."),
        ["/*", "!/a/", "!/x/", "!/a/b/", "!/a/b/c/"]
    );
    assert_eq!(r.owner("a/b/f"), Some("a/b"));
    assert_eq!(r.owner("README"), Some("."));
}

#[test]
fn josh_filter_root_and_nested_layers() {
    let r = repo(&[
        ("LAYER.toml", ""),
        ("a/LAYER.toml", "include = [\"a/b/c\"]"),
        ("a/b/LAYER.toml", ""),
        ("a/b/c/LAYER.toml", ""),
        ("x/LAYER.toml", "include = [\".\"]"),
    ]);
    let mut diags = Vec::new();
    assert_eq!(
        r.josh_filter("a", false, &mut diags).unwrap(),
        ":[::a/:exclude[::a/b/,::a/b/c/],::a/b/c/:exclude[::a/b/c/.layer/]]"
    );
    assert_eq!(
        r.josh_filter("x", false, &mut diags).unwrap(),
        ":[:/:exclude[::.layer/,::a/,::a/b/,::a/b/c/,::x/],::x/]"
    );
    assert!(diags.is_empty());
}

#[test]
fn josh_filter_rejects_reserved_characters() {
    for id in ["a b", "a\tb"] {
        let r = repo(&[(format!("{id}/LAYER.toml").as_str(), "")]);
        assert!(r.josh_filter(id, false, &mut Vec::new()).is_err(), "{id:?}");
    }
}

#[test]
fn josh_filter_e6_path_is_neither_cut_nor_mapped() {
    let r = repo(&[
        CORE,
        ("a/LAYER.toml", "include = [\"core\"]"),
        ("b/LAYER.toml", "include = [\"core\"]"),
        ("top/LAYER.toml", "include = [\"a\", \"b\"]"),
        ("core/slot", "default"),
        ("a/.layer/tree/core/slot", "from a"),
        ("b/.layer/tree/core/slot", "from b"),
    ]);
    let mut diags = Vec::new();
    let filter = r.josh_filter("top", true, &mut diags).unwrap();
    assert_eq!(diags.iter().map(|d| d.code).collect::<Vec<_>>(), ["E6"]);
    assert!(!filter.contains("core/slot"), "{filter}");
}
