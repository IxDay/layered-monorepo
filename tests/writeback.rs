//! Write-back of a live view (src/writeback.rs) on the fixture repo. Each
//! test edits the view of a layer, maps the edit to repo changes, applies
//! them, and checks the new view and `layer check`. Case IDs B1-B9 are the
//! Josh cases of docs/josh.md §4.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use layer::git::Git;
use layer::model::{Blobs, Repo};
use layer::writeback::{Change, RepoChange, write_back};

struct Fx {
    _tmp: tempfile::TempDir,
    git: Git,
}

fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ok = Command::new("nu")
        .arg(root.join("fixtures/build.nu"))
        .arg(&repo)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "fixtures/build.nu failed");
    Fx {
        _tmp: tmp,
        git: Git::new(repo),
    }
}

impl Fx {
    fn hash(&self, content: &[u8]) -> String {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(self.git.dir())
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(content).unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn read(&self, oid: &str) -> String {
        let mut cat = self.git.cat_file().unwrap();
        String::from_utf8(cat.read(oid).unwrap()).unwrap()
    }

    fn load(&self, files: BTreeMap<String, String>) -> Repo {
        let mut cat = self.git.cat_file().unwrap();
        let mut repo = Repo::load(files, &mut cat).unwrap();
        repo.load_contribs(&mut cat).unwrap();
        repo
    }
}

#[derive(Debug)]
struct Outcome {
    /// Repo changes: `put <path> <content>`, `delete <path>`.
    plan: Vec<String>,
    refused: Vec<String>,
    /// Paths where the new view differs from the edited view.
    revealed: Vec<String>,
    /// `layer check` codes after the change.
    check: Vec<String>,
    /// New view: path -> (source, kind, content).
    view: BTreeMap<String, (String, String, String)>,
}

/// Edit the view of `layer`: `Some(content)` writes, `None` deletes.
fn edit(fx: &Fx, layer: &str, edits: &[(&str, Option<&str>)]) -> Outcome {
    let files = fx.git.ls_tree("HEAD").unwrap();
    let repo = fx.load(files.clone());
    let before = repo.view(layer, &mut Vec::new());

    let mut changes = BTreeMap::new();
    let mut want: BTreeMap<String, String> = before
        .iter()
        .map(|(p, e)| (p.clone(), e.oid.clone()))
        .collect();
    for (path, content) in edits {
        let change = match content {
            Some(c) => Change::Put(fx.hash(format!("{c}\n").as_bytes())),
            None => Change::Delete,
        };
        match &change {
            Change::Put(oid) => want.insert(path.to_string(), oid.clone()),
            Change::Delete => want.remove(*path),
        };
        changes.insert(path.to_string(), change);
    }

    let mut cat = fx.git.cat_file().unwrap();
    let plan = write_back(&repo, layer, &changes, &mut cat).unwrap();
    let refused = plan.refused.iter().map(|d| d.to_string()).collect();

    let mut lines = Vec::new();
    let mut after = files;
    for (path, change) in &plan.changes {
        match change {
            RepoChange::Put { oid, .. } => {
                lines.push(format!("put {path} {}", fx.read(oid).trim_end()));
                after.insert(path.clone(), oid.clone());
            }
            RepoChange::Bytes(b) => {
                let text = String::from_utf8(b.clone()).unwrap();
                lines.push(format!("put {path} {}", text.trim_end()));
                after.insert(path.clone(), fx.hash(b));
            }
            RepoChange::Delete => {
                lines.push(format!("delete {path}"));
                after.remove(path);
            }
        }
    }

    let repo = fx.load(after);
    let view = repo.view(layer, &mut Vec::new());
    let mut revealed: Vec<String> = want
        .iter()
        .filter(|(p, oid)| view.get(*p).map(|e| &e.oid) != Some(*oid))
        .map(|(p, _)| p.clone())
        .collect();
    revealed.extend(view.keys().filter(|p| !want.contains_key(*p)).cloned());
    let check = repo
        .check()
        .iter()
        .map(|d| format!("{} {} {}", d.code, d.layer, d.path))
        .collect();
    let view = view
        .into_iter()
        .map(|(p, e)| {
            let content = fx.read(&e.oid).trim_end().to_string();
            (p, (e.source, e.kind.to_string(), content))
        })
        .collect();
    Outcome {
        plan: lines,
        refused,
        revealed,
        check,
        view,
    }
}

const W1: &str = "W1 platform core/config.yaml";

fn shows(o: &Outcome, path: &str, source: &str, kind: &str, content: &str) {
    let got = o
        .view
        .get(path)
        .unwrap_or_else(|| panic!("{path} not in view"));
    assert_eq!(
        (got.0.as_str(), got.1.as_str(), got.2.as_str()),
        (source, kind, content),
        "{path}"
    );
}

/// The contrib.toml line of a whiteout or override with the blob of `content`.
fn record(fx: &Fx, kind: &str, path: &str, from: &str, content: &str) -> String {
    let base = fx.hash(format!("{content}\n").as_bytes());
    format!("[[{kind}]]\npath = \"{path}\"\nfrom = \"{from}\"\nbase = \"{base}\"")
}

#[test]
fn no_edit_no_change() {
    let fx = fixture();
    let o = edit(&fx, "product", &[]);
    assert!(o.plan.is_empty() && o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn edit_own_file() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("product/main.txt", Some("v2"))]);
    assert_eq!(o.plan, ["put product/main.txt v2"]);
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn edit_writable_lower_file_goes_to_owner() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("platform/server.txt", Some("v2"))]);
    assert_eq!(o.plan, ["put platform/server.txt v2"]);
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn b1_edit_override_goes_to_its_layer_and_stays_stale() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/config.yaml", Some("log: none"))]);
    assert_eq!(
        o.plan,
        ["put platform/.layer/tree/core/config.yaml log: none"]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
    // B9: the base does not move, so the override stays stale.
    assert_eq!(o.check, [W1]);
}

#[test]
fn b2_edit_slot_fill() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/branding/logo.txt", Some("new"))]);
    assert_eq!(
        o.plan,
        ["put product/.layer/tree/core/branding/logo.txt new"]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn b3_edit_dropin() {
    let fx = fixture();
    let o = edit(
        &fx,
        "product",
        &[("core/conf.d/20-product.conf", Some("p=2"))],
    );
    assert_eq!(
        o.plan,
        ["put product/.layer/tree/core/conf.d/20-product.conf p=2"]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn b4_edit_read_only_lower_file_is_refused() {
    let fx = fixture();
    let o = edit(
        &fx,
        "product",
        &[("core/conf.d/10-core.conf", Some("core=2"))],
    );
    assert!(o.plan.is_empty());
    assert_eq!(
        o.refused,
        ["E9\tproduct\tcore/conf.d/10-core.conf\tcore is read-only in this view"]
    );
}

#[test]
fn b5_new_file_in_lower_dropin_dir_is_a_dropin_of_the_layer() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/conf.d/30-new.conf", Some("n=1"))]);
    assert_eq!(
        o.plan,
        ["put product/.layer/tree/core/conf.d/30-new.conf n=1"]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
    shows(&o, "core/conf.d/30-new.conf", "product", "dropin", "n=1");
    assert_eq!(o.check, [W1]);
}

#[test]
fn b6_recreate_whited_out_file_becomes_an_override() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/legacy.txt", Some("new feature"))]);
    let rec = record(&fx, "override", "core/legacy.txt", "core", "old feature");
    assert_eq!(
        o.plan,
        [
            format!("put product/.layer/contrib.toml {rec}"),
            "put product/.layer/tree/core/legacy.txt new feature".into(),
        ]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
    shows(&o, "core/legacy.txt", "product", "override", "new feature");
    assert_eq!(o.check, [W1]);
}

#[test]
fn b6_recreate_with_lower_content_only_drops_the_whiteout() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/legacy.txt", Some("old feature"))]);
    assert_eq!(o.plan, ["delete product/.layer/contrib.toml"]);
    assert!(o.refused.is_empty() && o.revealed.is_empty());
    shows(&o, "core/legacy.txt", "core", "own", "old feature");
}

#[test]
fn b7_delete_override_removes_file_and_record() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/config.yaml", None)]);
    assert_eq!(
        o.plan,
        [
            "delete platform/.layer/contrib.toml",
            "delete platform/.layer/tree/core/config.yaml",
        ]
    );
    assert!(o.refused.is_empty());
    // The lower file shows again; a second delete is refused (core is read-only).
    assert_eq!(o.revealed, ["core/config.yaml"]);
    shows(
        &o,
        "core/config.yaml",
        "core",
        "own",
        "log: text\nworkers: 4\nport: 9090",
    );
    assert!(o.check.is_empty(), "{:?}", o.check);
}

#[test]
fn b8_delete_slot_fill_brings_back_the_default() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/branding/logo.txt", None)]);
    assert_eq!(
        o.plan,
        ["delete product/.layer/tree/core/branding/logo.txt"]
    );
    assert_eq!(o.revealed, ["core/branding/logo.txt"]);
    shows(&o, "core/branding/logo.txt", "core", "own", "default logo");
}

#[test]
fn delete_dropin() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/conf.d/20-product.conf", None)]);
    assert_eq!(
        o.plan,
        ["delete product/.layer/tree/core/conf.d/20-product.conf"]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn delete_read_only_lower_file_is_refused() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/conf.d/10-core.conf", None)]);
    assert!(o.plan.is_empty());
    assert_eq!(
        o.refused,
        ["E9\tproduct\tcore/conf.d/10-core.conf\tcore is read-only in this view"]
    );
}

#[test]
fn delete_writable_lower_or_own_file_deletes_it() {
    let fx = fixture();
    let o = edit(
        &fx,
        "product",
        &[("platform/server.txt", None), ("product/main.txt", None)],
    );
    assert_eq!(
        o.plan,
        ["delete platform/server.txt", "delete product/main.txt"]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn delete_sealed_file_of_read_only_layer_is_refused() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/LICENSE", None)]);
    assert!(o.plan.is_empty());
    assert_eq!(
        o.refused,
        ["E9\tproduct\tcore/LICENSE\tcore is read-only in this view"]
    );
}

#[test]
fn new_file_outside_dropin_dir_of_read_only_layer_is_refused() {
    let fx = fixture();
    let o = edit(&fx, "product", &[("core/new.txt", Some("x"))]);
    assert!(o.plan.is_empty());
    assert_eq!(
        o.refused,
        ["E4\tproduct\tcore/new.txt\tnew file in core outside a drop-in directory"]
    );
}

#[test]
fn new_file_in_writable_layer_is_an_own_file() {
    let fx = fixture();
    let o = edit(
        &fx,
        "product",
        &[
            ("product/new.txt", Some("x")),
            ("platform/new.txt", Some("y")),
        ],
    );
    assert_eq!(o.plan, ["put platform/new.txt y", "put product/new.txt x"]);
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn layer_dir_and_outside_paths_are_refused() {
    let fx = fixture();
    let o = edit(
        &fx,
        "product",
        &[("product/.layer/x", Some("x")), ("other/x", Some("x"))],
    );
    assert!(o.plan.is_empty());
    assert_eq!(
        o.refused,
        [
            "E1\tproduct\tother/x\tpath is outside the closure",
            "E9\tproduct\tproduct/.layer/x\tthe .layer directory is not part of a view",
        ]
    );
}

#[test]
fn edit_override_in_the_view_of_its_own_layer() {
    let fx = fixture();
    let o = edit(&fx, "platform", &[("core/config.yaml", Some("log: none"))]);
    assert_eq!(
        o.plan,
        ["put platform/.layer/tree/core/config.yaml log: none"]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
}

#[test]
fn one_edit_of_each_kind_together() {
    let fx = fixture();
    let o = edit(
        &fx,
        "product",
        &[
            ("core/config.yaml", Some("log: none")),
            ("core/branding/logo.txt", Some("new")),
            ("core/conf.d/30-new.conf", Some("n=1")),
            ("core/legacy.txt", Some("back")),
            ("platform/server.txt", None),
        ],
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty(), "{o:?}");
    assert_eq!(o.check, [W1]);
}

struct Mem;

impl Blobs for Mem {
    fn read(&mut self, oid: &str) -> anyhow::Result<Vec<u8>> {
        Ok(oid.as_bytes().to_vec())
    }
}

#[test]
fn edit_contribution_of_read_only_layer_is_refused() {
    let files: BTreeMap<String, String> = [
        ("core/LAYER.toml", "slots = [\"core/slot\"]"),
        ("core/slot", "default"),
        ("mid/LAYER.toml", "include = [\"core\"]"),
        ("mid/.layer/tree/core/slot", "mid fill"),
        (
            "top/LAYER.toml",
            "include = [\"mid\"]\nreadonly = [\"mid\"]",
        ),
    ]
    .iter()
    .map(|(p, c)| (p.to_string(), c.to_string()))
    .collect();
    let mut repo = Repo::load(files, &mut Mem).unwrap();
    repo.load_contribs(&mut Mem).unwrap();
    let changes = BTreeMap::from([("core/slot".to_string(), Change::Put("x".into()))]);
    let plan = write_back(&repo, "top", &changes, &mut Mem).unwrap();
    assert!(plan.changes.is_empty());
    assert_eq!(
        plan.refused
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>(),
        ["E9\ttop\tcore/slot\tmid is read-only in this view"]
    );
}

#[test]
fn edit_override_back_to_lower_content_drops_it() {
    let fx = fixture();
    let lower = "log: text\nworkers: 4\nport: 9090";
    let o = edit(&fx, "product", &[("core/config.yaml", Some(lower))]);
    assert_eq!(
        o.plan,
        [
            "delete platform/.layer/contrib.toml",
            "delete platform/.layer/tree/core/config.yaml",
        ]
    );
    assert!(o.refused.is_empty() && o.revealed.is_empty());
    shows(&o, "core/config.yaml", "core", "own", lower);
    assert!(o.check.is_empty(), "{:?}", o.check);
}

#[test]
fn mode_change_of_override_with_lower_content_keeps_it() {
    // A mode-only change (same blob as the view) is not an edit back to
    // the lower content: the override stays, with the new mode.
    let files: BTreeMap<String, String> = [
        ("core/LAYER.toml", ""),
        ("core/a", "a"),
        ("top/LAYER.toml", "include = [\"core\"]"),
        ("top/.layer/tree/core/a", "a"),
        (
            "top/.layer/contrib.toml",
            "[[override]]\npath = \"core/a\"\nbase = \"a\"",
        ),
    ]
    .iter()
    .map(|(p, c)| (p.to_string(), c.to_string()))
    .collect();
    let mut repo = Repo::load(files, &mut Mem).unwrap();
    repo.load_contribs(&mut Mem).unwrap();
    let changes = BTreeMap::from([("core/a".to_string(), Change::Put("a".into()))]);
    let plan = write_back(&repo, "top", &changes, &mut Mem).unwrap();
    assert!(plan.refused.is_empty(), "{:?}", plan.refused);
    let put = RepoChange::Put {
        oid: "a".into(),
        from: "core/a".into(),
    };
    assert_eq!(
        plan.changes,
        BTreeMap::from([("top/.layer/tree/core/a".to_string(), put)])
    );
}

#[test]
fn nested_layer_dir_name_is_an_own_file() {
    // Only `<owner>/.layer/` is hidden, in the view and in write-back.
    let fx = fixture();
    let o = edit(&fx, "product", &[("product/sub/.layer/x", Some("x"))]);
    assert_eq!(o.plan, ["put product/sub/.layer/x x"]);
    assert!(o.refused.is_empty() && o.revealed.is_empty());
    shows(&o, "product/sub/.layer/x", "product", "own", "x");
}

#[test]
fn sealed_file_of_writable_layer_is_edited_in_place() {
    // Sealed limits contributions only (spec §2): the owner may edit it.
    let files: BTreeMap<String, String> = [
        ("core/LAYER.toml", "sealed = [\"core/sealed\"]"),
        ("core/sealed", "s"),
        ("top/LAYER.toml", "include = [\"core\"]"),
    ]
    .iter()
    .map(|(p, c)| (p.to_string(), c.to_string()))
    .collect();
    let mut repo = Repo::load(files, &mut Mem).unwrap();
    repo.load_contribs(&mut Mem).unwrap();
    for (change, want) in [
        (
            Change::Put("x".into()),
            RepoChange::Put {
                oid: "x".into(),
                from: "core/sealed".into(),
            },
        ),
        (Change::Delete, RepoChange::Delete),
    ] {
        let changes = BTreeMap::from([("core/sealed".to_string(), change)]);
        let plan = write_back(&repo, "top", &changes, &mut Mem).unwrap();
        assert!(plan.refused.is_empty(), "{:?}", plan.refused);
        assert_eq!(
            plan.changes,
            BTreeMap::from([("core/sealed".to_string(), want)])
        );
    }
}

#[test]
fn same_content_on_an_override_equal_to_the_lower_file_keeps_it() {
    // Found by tests/properties.rs (no-edit identity). A fresh explicit
    // override has the lower content. A put of that same content (a
    // mode-only change in a live view) dropped the override.
    let files: BTreeMap<String, String> = [
        ("core/LAYER.toml", ""),
        ("core/f", "own"),
        ("top/LAYER.toml", "include = [\"core\"]"),
        (
            "top/.layer/contrib.toml",
            "[[override]]\npath = \"core/f\"\nfrom = \"core\"\nbase = \"own\"\n",
        ),
        ("top/.layer/tree/core/f", "own"),
    ]
    .iter()
    .map(|(p, c)| (p.to_string(), c.to_string()))
    .collect();
    let mut repo = Repo::load(files, &mut Mem).unwrap();
    repo.load_contribs(&mut Mem).unwrap();
    let changes = BTreeMap::from([("core/f".to_string(), Change::Put("own".into()))]);
    let plan = write_back(&repo, "top", &changes, &mut Mem).unwrap();
    assert!(plan.refused.is_empty(), "{:?}", plan.refused);
    assert_eq!(
        plan.changes,
        BTreeMap::from([(
            "top/.layer/tree/core/f".to_string(),
            RepoChange::Put {
                oid: "own".into(),
                from: "core/f".into(),
            }
        )])
    );
}
