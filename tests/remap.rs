//! Remapped view paths (spec §4.6, src/remap.rs) on in-memory trees.

use std::collections::BTreeMap;

use anyhow::Result;
use layer::model::{Blobs, Repo};
use layer::remap::Remap;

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

/// The fixture shape: product > platform/web > platform > core.
fn layers() -> Repo {
    repo(&[
        ("core/LAYER.toml", ""),
        ("core/a", "a"),
        ("platform/LAYER.toml", "include = [\"core\"]"),
        ("platform/s", "s"),
        ("platform/web/LAYER.toml", "include = [\"platform\"]"),
        ("platform/web/app", "w"),
        ("product/LAYER.toml", "include = [\"platform/web\"]"),
        ("product/main", "m"),
        ("product/sub/x", "x"),
    ])
}

fn both_ways(map: &Remap, repo_path: &str, view_path: &str) {
    assert_eq!(map.to_view(repo_path).unwrap(), view_path, "{repo_path}");
    assert_eq!(map.to_repo(view_path).unwrap(), repo_path, "{view_path}");
}

#[test]
fn remap_puts_own_files_at_root_and_includes_at_their_id() {
    let r = layers();
    let map = Remap::new(&r, "product").unwrap();
    both_ways(&map, "product/LAYER.toml", "LAYER.toml");
    both_ways(&map, "product/main", "main");
    both_ways(&map, "product/sub/x", "sub/x");
    both_ways(&map, "product/.layer/tree/core/a", ".layer/tree/core/a");
    both_ways(&map, "core/a", "core/a");
    both_ways(&map, "platform/s", "platform/s");
    both_ways(&map, "platform/web/app", "platform/web/app");
    // A new file maps the same way.
    both_ways(&map, "product/new/file", "new/file");
    both_ways(&map, "core/new", "core/new");
}

#[test]
fn remap_is_a_bijection_on_the_view() {
    let r = layers();
    for layer in ["product", "platform/web", "platform", "core"] {
        let map = Remap::new(&r, layer).unwrap();
        let view = r.view(layer, &mut Vec::new());
        let mut seen = BTreeMap::new();
        for path in view.keys() {
            let v = map.to_view(path).unwrap();
            assert_eq!(map.to_repo(&v).unwrap(), *path, "{layer} {path}");
            assert!(seen.insert(v.clone(), path).is_none(), "{layer} {v}");
        }
    }
}

#[test]
fn remap_of_a_layer_with_an_included_parent_layer() {
    let r = layers();
    let map = Remap::new(&r, "platform/web").unwrap();
    both_ways(&map, "platform/web/app", "app");
    both_ways(&map, "platform/s", "platform/s");
    // The real directory of the layer is empty in the remapped view.
    let e = map.to_repo("platform/web/app").unwrap_err().to_string();
    assert!(
        e.contains("the remap shows platform/web/app at app, not at platform/web/app"),
        "{e}"
    );
}

#[test]
fn identity_and_root_layer_keep_paths() {
    let r = repo(&[("LAYER.toml", ""), ("a", "a"), ("core/LAYER.toml", "")]);
    for map in [Remap::identity(), Remap::new(&r, ".").unwrap()] {
        assert!(map.is_identity());
        both_ways(&map, "a", "a");
        both_ways(&map, "core/x", "core/x");
    }
}

#[test]
fn remap_refuses_a_closure_with_the_root_layer() {
    let r = repo(&[("LAYER.toml", ""), ("top/LAYER.toml", "include = [\".\"]")]);
    let e = Remap::new(&r, "top").unwrap_err().to_string();
    assert!(e.contains("includes the root layer"), "{e}");
}

#[test]
fn remap_refuses_an_own_path_that_collides_with_an_include() {
    let r = repo(&[
        ("core/LAYER.toml", ""),
        ("lib/x/LAYER.toml", ""),
        ("top/LAYER.toml", "include = [\"core\", \"lib/x\"]"),
    ]);
    let map = Remap::new(&r, "top").unwrap();
    for (own, view) in [
        ("top/core/a", "core/a"), // inside an included layer
        ("top/core", "core"),     // a file where the layer directory is
        ("top/lib", "lib"),       // a file where a parent directory is
    ] {
        let e = map.to_view(own).unwrap_err().to_string();
        assert!(e.contains(&format!("would show at {view}")), "{e}");
    }
    // A sibling of a nested include is fine.
    both_ways(&map, "top/lib/y", "lib/y");
    // A view path whose repo path collides has no repo path: `lib` holds
    // own files of top and the included lib/x.
    let e = map.to_repo("lib").unwrap_err().to_string();
    assert!(e.contains("lib has no repo path"), "{e}");
    // The directory of an included layer is its own repo path.
    both_ways(&map, "core", "core");
}

#[test]
fn remap_refuses_a_path_outside_the_closure() {
    let r = layers();
    let map = Remap::new(&r, "platform").unwrap();
    let e = map.to_view("product/main").unwrap_err().to_string();
    assert!(e.contains("outside the closure of layer platform"), "{e}");
}

#[test]
fn remap_maps_directories() {
    let r = layers();
    let map = Remap::new(&r, "product").unwrap();
    both_ways(&map, "core", "core");
    both_ways(&map, "platform", "platform");
    both_ways(&map, "platform/web", "platform/web");
    both_ways(&map, "product/sub", "sub");
    both_ways(&map, "product", "");
    // In a remapped platform/web, its real directory is no view path.
    let map = Remap::new(&r, "platform/web").unwrap();
    both_ways(&map, "platform", "platform");
    assert_eq!(map.to_view("platform/web").unwrap(), "");
    assert!(map.to_repo("platform/web").is_err());
}

#[test]
fn remap_from_a_clone_tree_equals_the_repo_remap() {
    let r = layers();
    for layer in ["product", "platform/web", "platform"] {
        let map = Remap::new(&r, layer).unwrap();
        // The tree of a remapped Josh clone: closure files at view paths.
        let clone: BTreeMap<String, String> = r
            .files
            .iter()
            .filter_map(|(p, oid)| Some((map.to_view(p).ok()?, oid.clone())))
            .collect();
        let from = Remap::from_clone(layer, &clone, &mut Mem).unwrap();
        for v in clone.keys() {
            assert_eq!(from.to_repo(v).unwrap(), map.to_repo(v).unwrap(), "{v}");
        }
    }
    let e = Remap::from_clone("product", &r.files, &mut Mem)
        .unwrap_err()
        .to_string();
    assert!(e.contains("not a remapped clone of product"), "{e}");
}

#[test]
fn dir_to_repo_refuses_an_own_dir_that_holds_an_included_layer() {
    // Found by tests/properties.rs (remap bijection). `s0` shows the own
    // files of l0 under it, but l0/s0/n3 shows at l0/s0/n3. The repo
    // directory l0/s0 holds both, so `layer rebase s0` selected the
    // contributions to l0/s0/n3.
    let r = repo(&[
        ("l0/LAYER.toml", "include = [\"l0/s0/n3\"]"),
        ("l0/s0/f1", "f"),
        ("l0/s0/n3/LAYER.toml", ""),
        ("l0/s0/n3/f0", "n"),
    ]);
    let map = Remap::new(&r, "l0").unwrap();
    both_ways(&map, "l0/s0/f1", "s0/f1");
    both_ways(&map, "l0/s0/n3/f0", "l0/s0/n3/f0");
    let e = map.dir_to_repo("s0").unwrap_err().to_string();
    assert!(e.contains("layer l0/s0/n3 in it shows at l0/s0/n3"), "{e}");
    assert_eq!(map.dir_to_repo("l0").unwrap(), "l0");
    assert_eq!(map.dir_to_repo("l0/s0/n3").unwrap(), "l0/s0/n3");
}
