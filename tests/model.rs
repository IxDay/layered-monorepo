//! Rules of spec §4 on in-memory trees. A fake blob ID is the content itself.

use std::collections::BTreeMap;

use anyhow::Result;
use layer::explicit::{self, Op};
use layer::model::{
    Blobs, Cone, LayerToml, Repo, check_paths, cone_for, containing_layer, entered_id,
    entered_layers, entered_of, glob_escape, is_reserved, layer_candidates, layer_file_id,
    layers_under, sparse_patterns_for, sparse_rule, writable_from,
};
use layer::rebase;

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

fn over(path: &str, base: &str) -> String {
    format!("[[override]]\npath = \"{path}\"\nfrom = \"core\"\nbase = \"{base}\"\n")
}

fn white(path: &str, base: &str) -> String {
    format!("[[whiteout]]\npath = \"{path}\"\nfrom = \"core\"\nbase = \"{base}\"\n")
}

/// core/a and core/b for top, with `contrib` plus a stale override of
/// core/c as top's `contrib.toml`. top overrides core/a with "mine" when
/// `file` is set.
fn dup_repo(contrib: &str, file: bool) -> Repo {
    let contrib = format!("{contrib}{}", over("core/c", "c"));
    let mut files = vec![
        CORE,
        TOP,
        ("core/a", "a"),
        ("core/b", "b"),
        ("core/c", "c2"),
        ("top/.layer/tree/core/c", "cc"),
        ("top/.layer/contrib.toml", &contrib),
    ];
    if file {
        files.push(("top/.layer/tree/core/a", "mine"));
    }
    repo(&files)
}

fn top_record(r: &Repo, path: &str) -> Option<layer::model::Record> {
    let c = r.layers["top"].contribs.iter().find(|c| c.target == path);
    c.unwrap().record.clone()
}

/// Spec §4.1: two override records for one path are E8 at the path. The
/// view keeps the override file; the path has no W1 and no rebase.
/// Records of other paths in the file keep their rules (W1 of core/c).
#[test]
fn e8_two_override_records_for_one_path() {
    let c = [over("core/a", "old"), over("core/a", "a")].concat();
    let r = dup_repo(&c, true);
    assert_eq!(codes(&r), ["E8 top core/a", "W1 top core/c"]);
    let d = r.check().into_iter().find(|d| d.code == "E8").unwrap();
    assert_eq!(
        d.msg,
        "2 records for one path in top/.layer/contrib.toml (override, override): keep one"
    );
    let view = r.view("top", &mut Vec::new());
    assert_eq!(view["core/a"].source, "top");
    assert_eq!(view["core/a"].oid, "mine");
    assert!(!view["core/a"].stale);
    assert_eq!(top_record(&r, "core/a"), None);
    let err = rebase::plan(&r, "top", &["core/a".into()], false).unwrap_err();
    assert!(err.to_string().starts_with("E8\ttop\tcore/a\t"), "{err}");
    // A rebase of all paths leaves core/a alone and rebases core/c.
    let plan = rebase::plan(&r, "top", &[], false).unwrap();
    let targets: Vec<&str> = plan.steps.iter().map(|s| s.target.as_str()).collect();
    assert_eq!(targets, ["core/c"]);
}

/// Two whiteout records for one path: E8, and the path stays hidden.
#[test]
fn e8_two_whiteout_records_for_one_path() {
    let c = [white("core/b", "b"), white("core/b", "old")].concat();
    let r = dup_repo(&c, false);
    assert_eq!(codes(&r), ["E8 top core/b", "W1 top core/c"]);
    assert!(!r.view("top", &mut Vec::new()).contains_key("core/b"));
    assert_eq!(top_record(&r, "core/b"), None);
    assert_eq!(
        r.layers["top"]
            .contribs
            .iter()
            .filter(|c| c.target == "core/b")
            .count(),
        1
    );
}

/// An override and a whiteout record for one path: E8 at the path. The
/// view is as before: the override file wins; without it, the whiteout
/// wins (and the override record has no file: E8 at the file).
#[test]
fn e8_override_and_whiteout_records_for_one_path() {
    let c = [over("core/a", "a"), white("core/a", "a")].concat();
    let r = dup_repo(&c, true);
    assert_eq!(codes(&r), ["E8 top core/a", "W1 top core/c"]);
    let d = r.check().into_iter().find(|d| d.code == "E8").unwrap();
    assert!(d.msg.ends_with("(override, whiteout): keep one"), "{d}");
    assert_eq!(r.view("top", &mut Vec::new())["core/a"].oid, "mine");

    let r = dup_repo(&c, false);
    assert_eq!(
        codes(&r),
        [
            "E8 top core/a",
            "E8 top top/.layer/contrib.toml",
            "W1 top core/c"
        ]
    );
    assert!(!r.view("top", &mut Vec::new()).contains_key("core/a"));
}

/// Equal records count as one: the same result as one record.
#[test]
fn equal_records_count_as_one() {
    let one = [over("core/a", "a"), white("core/b", "old")].concat();
    let twice = [one.clone(), one.clone()].concat();
    let r1 = dup_repo(&one, true);
    let r2 = dup_repo(&twice, true);
    assert_eq!(codes(&r1), ["W1 top core/b", "W1 top core/c"]);
    assert_eq!(r2.check(), r1.check());
    assert_eq!(
        r2.view("top", &mut Vec::new()),
        r1.view("top", &mut Vec::new())
    );
    assert_eq!(top_record(&r2, "core/a"), top_record(&r1, "core/a"));
}

/// A rebase of a record with equal copies writes one record, so it does
/// not make a duplicate with the old base.
#[test]
fn rebase_of_equal_records_writes_one() {
    let r = top_mine_then(&[("mid/.layer/tree/core/a", Some("B2"))]);
    let file = r.files["top/.layer/contrib.toml"].clone();
    let r = changed(
        &files_of(&r),
        &[("top/.layer/contrib.toml", Some(&format!("{file}{file}")))],
    );
    assert_eq!(codes(&r), ["W1 top core/a"]);
    let plan = rebase_plan(&r, &[], false).unwrap();
    let after = apply_rebase(&r, &plan, "mine2");
    assert!(codes(&after).is_empty(), "{:?}", codes(&after));
    assert_eq!(
        after.files["top/.layer/contrib.toml"],
        "[[override]]\npath = \"core/a\"\nfrom = \"mid\"\nbase = \"B2\"\n"
    );
}

/// The hooks load only the `LAYER.toml` and `.layer/` files plus the
/// `check_paths`. `check` must give the same result as with all files.
#[test]
fn check_needs_only_layer_files_and_check_paths() {
    let over = "[[override]]\npath = \"core/a\"\nbase = \"a\"\n\
                [[override]]\npath = \"core/old\"\nbase = \"old\"\n\
                [[override]]\npath = \"core/norec\"\nbase = \"x\"\n\
                [[whiteout]]\npath = \"core/b\"\nfrom = \"core\"\nbase = \"b\"\n\
                [[whiteout]]\npath = \"core/gone\"\nbase = \"x\"\n\
                [[whiteout]]\npath = \"./core/c\"\nbase = \"c\"\n\
                [[whiteout]]\npath = \"core/../core/c\"\nbase = \"c\"";
    let all = [
        ("LAYER.toml", ""),
        (".layer/tree/core/d/root.conf", "r"),
        CORE,
        TOP,
        ("mid/LAYER.toml", "include = [\"core\"]"),
        ("top/sub/LAYER.toml", "include = [\"mid\"]"),
        ("core/a", "a"),
        ("core/b", "b"),
        ("core/c", "c"),
        ("core/old", "changed"),
        ("core/slot", "default"),
        ("core/sealed", "s"),
        ("core/d/1.conf", "1"),
        ("core/src/x.txt", "x"),
        ("top/own.txt", "own"),
        ("top/.layer/contrib.toml", over),
        ("top/.layer/tree/core/a", "<<<<<<< ours\n"),
        ("top/.layer/tree/core/old", "mine"),
        ("top/.layer/tree/core/slot", "fill"),
        ("top/.layer/tree/core/sealed", "x"),
        ("top/.layer/tree/core/d/2.conf", "2"),
        ("top/.layer/tree/core/d/1.conf", "x"),
        ("top/.layer/tree/core/new", "x"),
        ("top/.layer/tree/top/own.txt", "x"),
        ("mid/.layer/tree/core/slot", "mid"),
        ("top/sub/.layer/tree/core/slot", "sub"),
        ("top/sub/.layer/contrib.toml", "bad = ["),
    ];
    let full = repo(&all);
    let meta: BTreeMap<String, String> = all
        .iter()
        .filter(|(p, _)| layer_file_id(p).is_some() || is_reserved(p))
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    let mut files = meta.clone();
    for p in check_paths(&meta, &mut Mem).unwrap() {
        if let Some((_, c)) = all.iter().find(|(q, _)| *q == p) {
            files.insert(p, c.to_string());
        }
    }
    assert!(!files.contains_key("core/src/x.txt"));
    let mut part = Repo::load(files, &mut Mem).unwrap();
    part.load_contribs(&mut Mem).unwrap();
    let got = full.check();
    assert!(got.len() > 10, "{got:?}");
    assert_eq!(part.check(), got);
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
fn closure_fileset_cuts_nested_layers() {
    let r = repo(&[
        ("LAYER.toml", ""),
        ("a/LAYER.toml", "include = [\"a/b/c\"]"),
        ("a/b/LAYER.toml", ""),
        ("a/b/c/LAYER.toml", ""),
        ("x/LAYER.toml", "include = [\".\"]"),
    ]);
    // A layer below a nested layer is not named: the nested layer cuts it.
    assert_eq!(
        r.closure_fileset("a"),
        "(root:\"a\" ~ (root:\"a/b\")) | root:\"a/b/c\""
    );
    assert_eq!(
        r.closure_fileset("x"),
        "(all() ~ (root:\"a\" | root:\"x\")) | root:\"x\""
    );
    assert_eq!(r.closure_fileset("nope"), "none()");
    // The same fileset without the layers below the top nested layers.
    let pruned = repo(&[
        ("LAYER.toml", ""),
        ("a/LAYER.toml", ""),
        ("x/LAYER.toml", "include = [\".\"]"),
    ]);
    assert_eq!(pruned.closure_fileset("x"), r.closure_fileset("x"));
}

#[test]
fn target_fileset_adds_the_contribution_path_of_each_closure_layer() {
    let r = repo(&[
        ("LAYER.toml", ""),
        ("a/LAYER.toml", "include = [\"b\"]"),
        ("b/LAYER.toml", ""),
        ("x/LAYER.toml", "include = [\".\"]"),
    ]);
    assert_eq!(
        r.target_fileset("a", &["b/f".to_string()]),
        "root:\"b/f\" | root:\"a/.layer/tree/b/f\" | root:\"b/.layer/tree/b/f\""
    );
    // The root layer keeps its contributions in `.layer/tree/`.
    assert_eq!(
        r.target_fileset("x", &["f".to_string()]),
        "root:\"f\" | root:\".layer/tree/f\" | root:\"x/.layer/tree/f\""
    );
    assert_eq!(r.target_fileset("a", &[String::new()]), "all()");
    assert_eq!(r.target_fileset("a", &[]), "none()");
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
        r.josh_filter("a", false, false, &mut diags).unwrap(),
        ":[::a/:exclude[::a/b/,::a/b/c/],::a/b/c/]"
    );
    assert_eq!(
        r.josh_filter("x", false, false, &mut diags).unwrap(),
        ":[:/:exclude[::a/,::a/b/,::a/b/c/,::x/],::x/]"
    );
    assert!(diags.is_empty());
}

#[test]
fn josh_filter_remap_puts_the_layer_at_the_root() {
    let r = repo(&[
        ("LAYER.toml", ""),
        ("a/LAYER.toml", "include = [\"a/b/c\"]"),
        ("a/b/LAYER.toml", ""),
        ("a/b/c/LAYER.toml", ""),
        ("x/LAYER.toml", "include = [\".\"]"),
    ]);
    let mut diags = Vec::new();
    assert_eq!(
        r.josh_filter("a", false, true, &mut diags).unwrap(),
        ":[:/a:exclude[::b/,::b/c/],::a/b/c/]"
    );
    // The root layer is already at the root.
    assert_eq!(
        r.josh_filter(".", false, true, &mut diags).unwrap(),
        r.josh_filter(".", false, false, &mut diags).unwrap()
    );
    // Spec §4.6: no remap when the closure includes the root layer.
    assert!(r.josh_filter("x", false, true, &mut diags).is_err());
    assert!(diags.is_empty());
}

#[test]
fn josh_filter_remap_refuses_a_colliding_own_path() {
    let r = repo(&[
        ("core/LAYER.toml", ""),
        ("top/LAYER.toml", "include = [\"core\"]"),
        ("top/core/x", "x"),
    ]);
    let e = r
        .josh_filter("top", false, true, &mut Vec::new())
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("top/core/x of layer top would show at core/x"),
        "{e}"
    );
}

#[test]
fn josh_filter_rejects_reserved_characters() {
    for id in ["a b", "a\tb"] {
        let r = repo(&[(format!("{id}/LAYER.toml").as_str(), "")]);
        assert!(
            r.josh_filter(id, false, false, &mut Vec::new()).is_err(),
            "{id:?}"
        );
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
    let filter = r.josh_filter("top", true, false, &mut diags).unwrap();
    assert_eq!(diags.iter().map(|d| d.code).collect::<Vec<_>>(), ["E6"]);
    assert!(!filter.contains("core/slot"), "{filter}");
}

/// Apply an explicit plan (spec §4.5) to an in-memory tree, then reload.
fn contribute(files: &[(&str, &str)], layer: &str, path: &str, op: Op) -> Result<Repo> {
    let r = repo(files);
    let plan = explicit::plan(&r, layer, path, op)?;
    let mut files = r.files.clone();
    match &plan.content {
        Some(oid) => files.insert(plan.tree.clone(), oid.clone()),
        None => files.remove(&plan.tree),
    };
    let file = plan.contrib_file();
    let old = files.get(&file).map(|c| c.as_bytes().to_vec());
    match plan.rewrite_contrib(old.as_deref())? {
        Some(bytes) => files.insert(file, String::from_utf8(bytes)?),
        None => files.remove(&file),
    };
    let mut out = Repo::load(files, &mut Mem)?;
    out.load_contribs(&mut Mem)?;
    Ok(out)
}

fn refusal(files: &[(&str, &str)], layer: &str, path: &str, op: Op) -> String {
    contribute(files, layer, path, op)
        .err()
        .unwrap()
        .to_string()
}

fn kind_of(r: &Repo, layer: &str, path: &str) -> Option<String> {
    r.view(layer, &mut Vec::new())
        .get(path)
        .map(|e| format!("{} {}", e.source, e.kind))
}

fn files_of(r: &Repo) -> Vec<(&str, &str)> {
    r.files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect()
}

const FILES: &[(&str, &str)] = &[
    CORE,
    TOP,
    ("core/a", "a"),
    ("core/slot", "default"),
    ("core/sealed", "s"),
    ("core/d/10", "ten"),
    ("top/b", "b"),
    ("top/.layer/tree/core/d/20", "twenty"),
];
const WHITEOUT_A: &str = "[[whiteout]]\npath = \"core/a\"\nfrom = \"core\"\nbase = \"a\"\n";
const OVERRIDE_A: &str = "[[override]]\npath = \"core/a\"\nfrom = \"core\"\nbase = \"a\"\n";

#[test]
fn explicit_whiteout_hides_lower_file_with_base() {
    let r = contribute(FILES, "top", "core/a", Op::Whiteout).unwrap();
    assert!(codes(&r).is_empty(), "{:?}", codes(&r));
    assert_eq!(kind_of(&r, "top", "core/a"), None);
    assert_eq!(r.files["top/.layer/contrib.toml"], WHITEOUT_A);
    // A file in a drop-in directory of the owner can be whited out too.
    let r = contribute(FILES, "top", "core/d/10", Op::Whiteout).unwrap();
    assert!(codes(&r).is_empty());
    assert_eq!(kind_of(&r, "top", "core/d/10"), None);
}

#[test]
fn explicit_override_copies_lower_file_with_base() {
    let r = contribute(FILES, "top", "core/a", Op::Override).unwrap();
    assert!(codes(&r).is_empty());
    assert_eq!(kind_of(&r, "top", "core/a").unwrap(), "top override");
    assert_eq!(r.files["top/.layer/tree/core/a"], "a");
    assert_eq!(r.files["top/.layer/contrib.toml"], OVERRIDE_A);
}

#[test]
fn explicit_override_of_slot_is_a_slot_fill_without_record() {
    let r = contribute(FILES, "top", "core/slot", Op::Override).unwrap();
    assert!(codes(&r).is_empty());
    assert_eq!(kind_of(&r, "top", "core/slot").unwrap(), "top slot");
    assert!(!r.files.contains_key("top/.layer/contrib.toml"));
}

#[test]
fn explicit_whiteout_of_slot_follows_spec_order() {
    // Spec §4.2: the whiteout row comes before the slot row.
    let r = contribute(FILES, "top", "core/slot", Op::Whiteout).unwrap();
    assert!(codes(&r).is_empty());
    assert_eq!(kind_of(&r, "top", "core/slot"), None);
}

#[test]
fn explicit_whiteout_replaces_own_override_and_back() {
    let mut files = FILES.to_vec();
    files.push(("top/.layer/tree/core/a", "mine"));
    files.push(("top/.layer/contrib.toml", OVERRIDE_A));
    let r = contribute(&files, "top", "core/a", Op::Whiteout).unwrap();
    assert!(codes(&r).is_empty(), "{:?}", codes(&r));
    assert!(!r.files.contains_key("top/.layer/tree/core/a"));
    assert_eq!(r.files["top/.layer/contrib.toml"], WHITEOUT_A);

    let r = contribute(&files_of(&r), "top", "core/a", Op::Override).unwrap();
    assert!(codes(&r).is_empty());
    assert_eq!(kind_of(&r, "top", "core/a").unwrap(), "top override");
    assert_eq!(r.files["top/.layer/contrib.toml"], OVERRIDE_A);
}

#[test]
fn explicit_refusals() {
    let o = Op::Override;
    let w = Op::Whiteout;
    let cases = [
        ("top", "top/b", w, "E1\ttop\ttop/b\t"),
        ("core", "top/b", o, "E1\tcore\ttop/b\t"),
        ("top", "core/sealed", w, "E2\ttop\tcore/sealed\t"),
        ("top", "core/sealed", o, "E2\ttop\tcore/sealed\t"),
        ("top", "core/LAYER.toml", w, "E2\ttop\tcore/LAYER.toml\t"),
        ("top", "core/new", o, "E4\ttop\tcore/new\t"),
        ("top", "core/new", w, "E5\ttop\tcore/new\t"),
        // A drop-in has no lower file: delete it instead.
        ("top", "core/d/20", w, "E5\ttop\tcore/d/20\t"),
        ("top", "core/d/20", o, "E4\ttop\tcore/d/20\t"),
    ];
    for (layer, path, op, want) in cases {
        let got = refusal(FILES, layer, path, op);
        assert!(got.starts_with(want), "{layer} {path} {op:?}: {got}");
    }
    let mut files = FILES.to_vec();
    files.push(("top/.layer/contrib.toml", WHITEOUT_A));
    assert_eq!(
        refusal(&files, "top", "core/a", w),
        "top already whites out core/a"
    );
    let mut files = FILES.to_vec();
    files.push(("top/.layer/tree/core/slot", "fill"));
    let got = refusal(&files, "top", "core/slot", o);
    assert!(
        got.starts_with("top already contributes core/slot"),
        "{got}"
    );
}

// core owns `core/a` = A, mid overrides it with B, top includes mid.
const MID: (&str, &str) = ("mid/LAYER.toml", "include = [\"core\"]");
const TOP_MID: (&str, &str) = ("top/LAYER.toml", "include = [\"mid\"]");
const MID_OVERRIDE: (&str, &str) = (
    "mid/.layer/contrib.toml",
    "[[override]]\npath = \"core/a\"\nfrom = \"core\"\nbase = \"A\"\n",
);

fn chain() -> Vec<(&'static str, &'static str)> {
    vec![
        CORE,
        MID,
        TOP_MID,
        ("core/a", "A"),
        ("mid/.layer/tree/core/a", "B"),
        MID_OVERRIDE,
    ]
}

/// `files` with some paths changed (`None`: deleted), loaded.
fn changed(files: &[(&str, &str)], change: &[(&str, Option<&str>)]) -> Repo {
    let mut files: BTreeMap<&str, &str> = files.iter().copied().collect();
    for (p, c) in change {
        match c {
            Some(c) => files.insert(p, c),
            None => files.remove(p),
        };
    }
    repo(&files.into_iter().collect::<Vec<_>>())
}

/// `chain()` plus the override of top that `layer override` makes, then
/// `change`.
fn top_override_then(change: &[(&str, Option<&str>)]) -> Repo {
    let r = contribute(&chain(), "top", "core/a", Op::Override).unwrap();
    changed(&files_of(&r), change)
}

fn top_stale(r: &Repo) -> bool {
    let c = r.layers["top"]
        .contribs
        .iter()
        .find(|c| c.target == "core/a");
    c.unwrap().stale
}

fn lower(r: &Repo) -> (String, Option<String>, String) {
    let l = r.lower("top", "core/a").unwrap();
    (l.source, l.oid, l.path)
}

#[test]
fn explicit_override_copies_the_visible_content() {
    let r = contribute(&chain(), "top", "core/a", Op::Override).unwrap();
    assert!(codes(&r).is_empty(), "{:?}", codes(&r));
    // The view of top showed B (of mid), not A (of core).
    assert_eq!(r.files["top/.layer/tree/core/a"], "B");
    assert_eq!(
        r.files["top/.layer/contrib.toml"],
        "[[override]]\npath = \"core/a\"\nfrom = \"mid\"\nbase = \"B\"\n"
    );
    let r = contribute(&chain(), "top", "core/a", Op::Whiteout).unwrap();
    assert!(codes(&r).is_empty(), "{:?}", codes(&r));
    assert_eq!(
        r.files["top/.layer/contrib.toml"],
        "[[whiteout]]\npath = \"core/a\"\nfrom = \"mid\"\nbase = \"B\"\n"
    );
}

#[test]
fn stale_when_the_middle_layer_changes_its_override() {
    let r = top_override_then(&[("mid/.layer/tree/core/a", Some("B2"))]);
    assert!(top_stale(&r));
    assert_eq!(codes(&r), ["W1 top core/a"]);
    // `layer rebase` merges base B with B2.
    let want = (
        "mid".into(),
        Some("B2".into()),
        "mid/.layer/tree/core/a".into(),
    );
    assert_eq!(lower(&r), want);
}

#[test]
fn stale_when_the_middle_layer_drops_its_override() {
    let r = top_override_then(&[
        ("mid/.layer/tree/core/a", None),
        ("mid/.layer/contrib.toml", None),
    ]);
    assert!(top_stale(&r));
    assert_eq!(codes(&r), ["W1 top core/a"]);
    // `layer rebase` merges base B with A of core.
    assert_eq!(
        lower(&r),
        ("core".into(), Some("A".into()), "core/a".into())
    );
}

#[test]
fn owner_change_under_a_middle_override_is_not_stale_above() {
    let r = top_override_then(&[("core/a", Some("A2"))]);
    // mid saw A: its override is stale. top saw only B: not stale.
    assert!(!top_stale(&r));
    assert_eq!(codes(&r), ["W1 mid core/a"]);
}

#[test]
fn old_record_without_from_follows_the_owner() {
    // An old record of top: its base is the file of core, whatever mid shows.
    let mut files = chain();
    files.push(("top/.layer/tree/core/a", "mine"));
    files.push((
        "top/.layer/contrib.toml",
        "[[override]]\npath = \"core/a\"\nbase = \"A\"\n",
    ));
    assert!(codes(&repo(&files)).is_empty());
    let r = changed(&files, &[("mid/.layer/tree/core/a", Some("B2"))]);
    assert!(!top_stale(&r));
    let r = changed(&files, &[("core/a", Some("A2"))]);
    assert!(top_stale(&r));
    assert_eq!(codes(&r), ["W1 mid core/a", "W1 top core/a"]);
}

#[test]
fn explicit_refuses_unordered_or_whited_out_lower_content() {
    // x and y are unordered and both override core/a below top.
    let rec = "[[override]]\npath = \"core/a\"\nbase = \"A\"\n";
    let files = [
        CORE,
        ("x/LAYER.toml", "include = [\"core\"]"),
        ("y/LAYER.toml", "include = [\"core\"]"),
        ("top/LAYER.toml", "include = [\"x\", \"y\"]"),
        ("core/a", "A"),
        ("x/.layer/tree/core/a", "X"),
        ("x/.layer/contrib.toml", rec),
        ("y/.layer/tree/core/a", "Y"),
        ("y/.layer/contrib.toml", rec),
    ];
    let got = refusal(&files, "top", "core/a", Op::Override);
    assert!(got.starts_with("E6\ttop\tcore/a\t"), "{got}");
    // mid whites out core/a: the view of top has no file there.
    let whiteout = "[[whiteout]]\npath = \"core/a\"\nbase = \"A\"\n";
    let r = changed(
        &chain(),
        &[
            ("mid/.layer/tree/core/a", None),
            ("mid/.layer/contrib.toml", Some(whiteout)),
        ],
    );
    let got = refusal(&files_of(&r), "top", "core/a", Op::Override);
    assert!(got.starts_with("top\tcore/a\tmid whites out"), "{got}");
}

/// Plan a rebase of top (spec §4.4).
fn rebase_plan(r: &Repo, paths: &[&str], accept: bool) -> Result<rebase::Plan> {
    let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
    rebase::plan(r, "top", &paths, accept)
}

/// Apply a rebase plan; `merged` is the result of each 3-way merge.
fn apply_rebase(r: &Repo, plan: &rebase::Plan, merged: &str) -> Repo {
    let mut files = r.files.clone();
    for s in &plan.steps {
        if matches!(s.action, rebase::Action::Merge { .. }) {
            files.insert(s.tree.clone(), merged.to_string());
        }
    }
    let file = plan.contrib_file();
    let new = plan.rewrite_contrib(files[&file].as_bytes()).unwrap();
    files.insert(file, String::from_utf8(new).unwrap());
    let mut out = Repo::load(files, &mut Mem).unwrap();
    out.load_contribs(&mut Mem).unwrap();
    out
}

/// `chain()` plus an override of top with content `mine`, from mid, base B.
fn top_mine_then(change: &[(&str, Option<&str>)]) -> Repo {
    let r = top_override_then(&[("top/.layer/tree/core/a", Some("mine"))]);
    changed(&files_of(&r), change)
}

fn skipped(plan: &rebase::Plan) -> Vec<String> {
    plan.skipped.iter().map(|d| d.to_string()).collect()
}

/// The records to rewrite must be the planned ones (an uncommitted
/// change of `contrib.toml` is an error, not a silent skip).
#[test]
fn rebase_refuses_a_contrib_toml_with_other_records() {
    let r = top_mine_then(&[("mid/.layer/tree/core/a", Some("B2"))]);
    let plan = rebase_plan(&r, &[], false).unwrap();
    let file = &r.files[&plan.contrib_file()];
    assert!(plan.rewrite_contrib(file.as_bytes()).is_ok());
    let other = file.replace("base = \"B\"", "base = \"Z\"");
    assert_ne!(&other, file);
    let err = plan.rewrite_contrib(other.as_bytes()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "the override record of core/a is not the one the rebase was planned from"
    );
    let err = plan.rewrite_contrib(b"").unwrap_err();
    assert_eq!(err.to_string(), "no override record of core/a");
}

#[test]
fn rebase_merges_a_middle_layer_change() {
    let r = top_mine_then(&[("mid/.layer/tree/core/a", Some("B2"))]);
    let plan = rebase_plan(&r, &[], false).unwrap();
    assert!(plan.skipped.is_empty());
    let [step] = &plan.steps[..] else {
        panic!("{plan:?}")
    };
    assert_eq!(
        step.action,
        rebase::Action::Merge {
            base: "B".into(),
            lower: "B2".into(),
            lower_path: "mid/.layer/tree/core/a".into(),
            ours: "mine".into(),
        }
    );
    assert_eq!(step.tree, "top/.layer/tree/core/a");
    assert_eq!(step.report("top", false), "merged\tcore/a");
    // A clean merge: the new record follows B2, nothing is stale.
    let after = apply_rebase(&r, &plan, "mine2");
    assert!(codes(&after).is_empty(), "{:?}", codes(&after));
    assert_eq!(
        after.files["top/.layer/contrib.toml"],
        "[[override]]\npath = \"core/a\"\nfrom = \"mid\"\nbase = \"B2\"\n"
    );
}

#[test]
fn rebase_conflict_keeps_the_new_record_and_reports_e7() {
    let r = top_mine_then(&[("mid/.layer/tree/core/a", Some("B2"))]);
    let plan = rebase_plan(&r, &["core/a"], false).unwrap();
    assert_eq!(
        plan.steps[0].report("top", true),
        "E7\ttop\tcore/a\tconflict"
    );
    // Content with markers: E7 until a user resolves it, no W1.
    let markers = "<<<<<<< override\nmine\n=======\nB2\n>>>>>>> lower\n";
    let after = apply_rebase(&r, &plan, markers);
    assert_eq!(codes(&after), ["E7 top core/a"]);
}

#[test]
fn rebase_follows_the_owner_when_the_middle_layer_drops_its_override() {
    let r = top_mine_then(&[
        ("mid/.layer/tree/core/a", None),
        ("mid/.layer/contrib.toml", None),
    ]);
    let plan = rebase_plan(&r, &[], false).unwrap();
    let step = &plan.steps[0];
    assert!(
        matches!(&step.action, rebase::Action::Merge { base, lower, lower_path, .. }
            if base == "B" && lower == "A" && lower_path == "core/a"),
        "{step:?}"
    );
    assert_eq!(step.new.from.as_deref(), Some("core"));
    assert!(codes(&apply_rebase(&r, &plan, "mine")).is_empty());
}

#[test]
fn rebase_of_a_source_change_only_changes_from() {
    // mid drops its override, and core now has the same content B.
    let r = top_mine_then(&[
        ("mid/.layer/tree/core/a", None),
        ("mid/.layer/contrib.toml", None),
        ("core/a", Some("B")),
    ]);
    assert!(top_stale(&r));
    let plan = rebase_plan(&r, &[], false).unwrap();
    assert_eq!(plan.steps[0].action, rebase::Action::Source);
    let after = apply_rebase(&r, &plan, "unused");
    assert!(codes(&after).is_empty());
    assert_eq!(after.files["top/.layer/tree/core/a"], "mine");
    assert_eq!(
        after.files["top/.layer/contrib.toml"],
        "[[override]]\npath = \"core/a\"\nfrom = \"core\"\nbase = \"B\"\n"
    );
}

#[test]
fn rebase_of_a_stale_whiteout_needs_accept() {
    let r = contribute(&chain(), "top", "core/a", Op::Whiteout).unwrap();
    let r = changed(&files_of(&r), &[("mid/.layer/tree/core/a", Some("B2"))]);
    assert_eq!(codes(&r), ["W1 top core/a"]);
    // Without accept: no step, and a W1 that names the change.
    let plan = rebase_plan(&r, &[], false).unwrap();
    assert!(plan.steps.is_empty());
    assert_eq!(
        skipped(&plan),
        [
            "W1\ttop\tcore/a\tstale whiteout: the lower content changed from mid B to mid B2; \
          review it, then rebase it with --accept"
        ]
    );
    // With accept: only the record changes.
    let plan = rebase_plan(&r, &["core/a"], true).unwrap();
    assert!(plan.skipped.is_empty());
    assert_eq!(plan.steps[0].action, rebase::Action::Accept);
    assert_eq!(
        plan.steps[0].report("top", false),
        "accepted\tcore/a\twhiteout now hides mid B2"
    );
    let after = apply_rebase(&r, &plan, "unused");
    assert!(codes(&after).is_empty(), "{:?}", codes(&after));
    assert_eq!(kind_of(&after, "top", "core/a"), None);
    assert_eq!(
        after.files["top/.layer/contrib.toml"],
        "[[whiteout]]\npath = \"core/a\"\nfrom = \"mid\"\nbase = \"B2\"\n"
    );
}

#[test]
fn rebase_of_an_old_whiteout_keeps_it_old() {
    let mut files = chain();
    files.push((
        "top/.layer/contrib.toml",
        "[[whiteout]]\npath = \"core/a\"\nbase = \"A\"\n",
    ));
    let r = changed(&files, &[("core/a", Some("A2"))]);
    let plan = rebase_plan(&r, &[], true).unwrap();
    assert_eq!(plan.steps[0].action, rebase::Action::Accept);
    let after = apply_rebase(&r, &plan, "unused");
    assert_eq!(
        after.files["top/.layer/contrib.toml"],
        "[[whiteout]]\npath = \"core/a\"\nbase = \"A2\"\n"
    );
    assert_eq!(codes(&after), ["W1 mid core/a"]);
}

#[test]
fn rebase_skips_a_path_that_a_lower_layer_whites_out() {
    let whiteout = "[[whiteout]]\npath = \"core/a\"\nfrom = \"core\"\nbase = \"A\"\n";
    let r = top_mine_then(&[
        ("mid/.layer/tree/core/a", None),
        ("mid/.layer/contrib.toml", Some(whiteout)),
    ]);
    let plan = rebase_plan(&r, &[], true).unwrap();
    assert!(plan.steps.is_empty());
    assert_eq!(
        skipped(&plan),
        ["W1\ttop\tcore/a\tstale override: mid whites out the path below; review by hand"]
    );
}

#[test]
fn rebase_paths_select_targets() {
    let r = top_mine_then(&[("mid/.layer/tree/core/a", Some("B2"))]);
    // A directory above the target matches it.
    assert_eq!(rebase_plan(&r, &["core"], false).unwrap().steps.len(), 1);
    let err = rebase_plan(&r, &["core/b"], false).unwrap_err();
    assert_eq!(err.to_string(), "top has no override or whiteout at core/b");
    // A target that is not stale gives no step.
    let r = top_mine_then(&[]);
    assert!(
        rebase_plan(&r, &["core/a"], false)
            .unwrap()
            .steps
            .is_empty()
    );
}

fn names(list: &[&str]) -> std::collections::BTreeSet<String> {
    list.iter().map(|s| s.to_string()).collect()
}

const SECRET: (&str, &str) = (
    "vault/LAYER.toml",
    "include = [\"core\"]\nreaders = [\"@vault\"]",
);

#[test]
fn e11_public_layer_includes_secret_layer() {
    let r = repo(&[CORE, SECRET, ("pub/LAYER.toml", "include = [\"vault\"]")]);
    assert_eq!(codes(&r), ["E11 pub pub/LAYER.toml"]);
    // A secret layer may include a secret layer.
    let r = repo(&[
        CORE,
        SECRET,
        (
            "top/LAYER.toml",
            "include = [\"vault\"]\nreaders = [\"@top\"]",
        ),
    ]);
    assert!(codes(&r).is_empty(), "{:?}", codes(&r));
}

#[test]
fn nested_layer_of_a_secret_layer_is_secret() {
    let r = repo(&[
        CORE,
        SECRET,
        ("vault/sub/LAYER.toml", "readers = [\"@sub\"]"),
        ("vault/sub2/LAYER.toml", ""),
    ]);
    assert!(!r.is_secret("core"));
    assert!(r.is_secret("vault/sub2"));
    // Every readers list on the path must be met.
    assert!(r.can_read("vault/sub2", &names(&["@vault"])));
    assert!(!r.can_read("vault/sub", &names(&["@sub"])));
    assert!(r.can_read("vault/sub", &names(&["@sub", "@vault"])));
}

#[test]
fn readable_layers_need_a_readable_closure() {
    let r = repo(&[
        CORE,
        SECRET,
        (
            "top/LAYER.toml",
            "include = [\"vault\"]\nreaders = [\"@top\"]",
        ),
    ]);
    assert_eq!(r.readable_layers(&names(&[])), ["core"]);
    assert_eq!(r.readable_layers(&names(&["@vault"])), ["core", "vault"]);
    // top is readable by @top, but its closure has vault.
    assert_eq!(r.readable_layers(&names(&["@top"])), ["core"]);
    assert_eq!(
        r.readable_layers(&names(&["@top", "@vault"])),
        ["core", "top", "vault"]
    );
}

/// Blobs by path, as bytes: the blob ID of a file is its path.
struct Bytes(BTreeMap<String, Vec<u8>>);

impl Blobs for Bytes {
    fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        Ok(self.0[oid].clone())
    }
}

fn repo_bytes(files: &[(&str, &[u8])]) -> Repo {
    let mut b = Bytes(
        files
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_vec()))
            .collect(),
    );
    let ids = b.0.keys().map(|p| (p.clone(), p.clone())).collect();
    Repo::load(ids, &mut b).unwrap()
}

/// A secret `LAYER.toml` broken three ways: invalid TOML, a byte that is
/// not UTF-8 (in a comment), a field of the wrong type.
fn broken_secret() -> [(&'static str, Vec<u8>); 3] {
    let ok = "include = [\"core\"]\nreaders = [\"@vault\"]\n";
    let mut non_utf8 = format!("# team \n{ok}").into_bytes();
    non_utf8.insert(7, 0xff);
    [
        (
            "invalid TOML",
            format!("{ok}readers = [\"@vault\"\n").into_bytes(),
        ),
        ("non-UTF-8 byte", non_utf8),
        (
            "wrong type",
            format!("{ok}owners = \"@vault\"\n").into_bytes(),
        ),
    ]
}

/// Spec §2 rule 9: nobody may read a layer whose `LAYER.toml` does not
/// parse, nor a layer below it. A layer that includes it is hidden too,
/// and gets E11 if it is not secret.
#[test]
fn bad_config_is_read_by_nobody() {
    for (how, bad) in broken_secret() {
        let r = repo_bytes(&[
            (CORE.0, CORE.1.as_bytes()),
            ("vault/LAYER.toml", &bad),
            ("vault/sub/LAYER.toml", b""),
            ("pub/LAYER.toml", b"include = [\"vault\"]"),
        ]);
        assert!(
            r.diags
                .iter()
                .any(|d| d.code == "E8" && d.path == "vault/LAYER.toml"),
            "{how}: {:?}",
            r.diags
        );
        assert!(r.layers["vault"].bad, "{how}");
        assert!(r.is_secret("vault") && r.is_secret("vault/sub"), "{how}");
        let lists: [&[&str]; 3] = [&[], &["@vault"], &["@vault", "@sub", "@pub"]];
        for list in lists {
            let n = names(list);
            assert!(!r.can_read("vault", &n), "{how} {list:?}");
            assert!(!r.can_read("vault/sub", &n), "{how} {list:?}");
            assert_eq!(r.readable_layers(&n), ["core"], "{how} {list:?}");
        }
        assert!(
            r.diags
                .iter()
                .any(|d| d.code == "E11" && d.layer == "pub" && d.msg.contains("vault")),
            "{how}: {:?}",
            r.diags
        );
    }
}

/// Spec §8: in the server hooks, a layer that the new tip breaks keeps
/// its readers and owners of the base. Bad at the base too, or not at
/// the base: nobody reads it.
#[test]
fn bad_config_keeps_the_readers_of_the_base() {
    let ok = "include = [\"core\"]\nowners = [\"@o\"]\nreaders = [\"@vault\"]";
    for (how, bad) in broken_secret() {
        let tip = || repo_bytes(&[(CORE.0, CORE.1.as_bytes()), ("vault/LAYER.toml", &bad)]);
        let base = repo_bytes(&[
            (CORE.0, CORE.1.as_bytes()),
            ("vault/LAYER.toml", ok.as_bytes()),
        ]);
        let mut r = tip();
        r.keep_base_readers(&base);
        assert!(r.can_read("vault", &names(&["@vault"])), "{how}");
        assert!(!r.can_read("vault", &names(&[])), "{how}");
        assert_eq!(r.resolved_owners("vault"), names(&["@o"]), "{how}");
        for base in [tip(), repo_bytes(&[(CORE.0, CORE.1.as_bytes())])] {
            let mut r = tip();
            r.keep_base_readers(&base);
            assert!(!r.can_read("vault", &names(&["@vault"])), "{how}");
        }
    }
}

/// Spec §3.5: the layer of a path is the deepest layer directory at or
/// above it, the path itself included.
#[test]
fn tree_containing_layer() {
    let ids = names(&["org", "org/b", "org/b/crates/c1"]);
    let of = |p: &str| containing_layer(p, |d| ids.contains(d));
    assert_eq!(of("org/b").as_deref(), Some("org/b"));
    assert_eq!(of("org/b/crates").as_deref(), Some("org/b"));
    assert_eq!(
        of("org/b/crates/c1/src/x.rs").as_deref(),
        Some("org/b/crates/c1")
    );
    assert_eq!(of("org/b/crates/c10").as_deref(), Some("org/b"));
    assert_eq!(of("org/README.md").as_deref(), Some("org"));
    assert_eq!(of("other"), None);
    assert_eq!(of(""), None);
    let root = names(&["."]);
    assert_eq!(
        containing_layer("x/y", |d| root.contains(d)).as_deref(),
        Some(".")
    );
    assert_eq!(layer_candidates("a/b"), ["a/b", "a", "."]);
}

/// Spec §3.5, `layer ls`: the layers at or below a path, with their state.
#[test]
fn tree_layers_under_a_path() {
    let ids = names(&[
        "org",
        "org/b",
        "org/b/crates/c1",
        "org/b/crates/c10",
        "org/bb",
    ]);
    let entered = vec!["org/b".to_string()];
    let closure = names(&["org/b", "org/b/crates/c1"]);
    let ls = |p: &str| layers_under(&ids, &entered, &closure, p);
    assert_eq!(
        ls("org/b"),
        [
            ("entered", "org/b"),
            ("closure", "org/b/crates/c1"),
            ("out", "org/b/crates/c10"),
        ]
    );
    assert_eq!(ls("org/b/"), ls("org/b"));
    assert_eq!(ls("org/b/crates/c1"), [("closure", "org/b/crates/c1")]);
    assert_eq!(ls("org/b/crates/c"), []);
    assert_eq!(ls("org/b/b.txt"), []);
    assert_eq!(ls("").len(), 5);
    assert_eq!(ls("."), ls(""));
    let root = names(&["."]);
    assert_eq!(layers_under(&root, &[], &names(&[]), ""), [("out", ".")]);
}

/// Blobs of a fake tree, except `hidden`: a read of one fails.
struct Without(&'static [&'static str]);

impl Blobs for Without {
    fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        anyhow::ensure!(!self.0.contains(&oid), "read of {oid}");
        Ok(oid.as_bytes().to_vec())
    }
}

/// `Repo::load_with`: the view of a layer reads the metadata of its
/// closure only. A nested layer outside the closure still owns its files.
#[test]
fn load_with_reads_only_the_closure_metadata() {
    const NESTED: &str = "include = [\"top\"]\nslots = [\"top/nested/x\"]";
    const RECORDS: &str = "[[override]]\npath = \"top/b\"\nbase = \"b\"";
    let files = [
        CORE,
        TOP,
        ("core/a", "a"),
        ("core/slot", "s"),
        ("top/b", "b"),
        ("top/.layer/tree/core/slot", "top slot"),
        ("top/nested/LAYER.toml", NESTED),
        ("top/nested/x", "x"),
        ("top/nested/.layer/contrib.toml", RECORDS),
        ("top/nested/.layer/tree/top/b", "nested b"),
    ];
    let full = repo(&files);
    let closure = full.closure("top").clone();
    assert_eq!(closure, names(&["core", "top"]));
    let map = files
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    let mut blobs = Without(&[NESTED, RECORDS, "nested b"]);
    let mut part = Repo::load_with(map, &mut blobs, |id| closure.contains(id)).unwrap();
    part.load_contribs(&mut blobs).unwrap();
    assert_eq!(
        part.view("top", &mut Vec::new()),
        full.view("top", &mut Vec::new())
    );
    assert_eq!(part.writable("top"), full.writable("top"));
    assert_eq!(part.owner("top/nested/x"), Some("top/nested"));
    assert!(part.layers["top/nested"].contribs.is_empty());
}

/// Spec §3.5: the patterns select the own files of each layer of the set;
/// a nested layer outside the set is excluded, a deeper rule wins.
#[test]
fn tree_sparse_patterns_for_entered_layers() {
    let ids = names(&[
        "org",
        "org/a",
        "org/b",
        "org/b/crates/c1",
        "org/b/crates/c2",
    ]);
    let pats = |set: &[&str]| sparse_patterns_for(&ids, &names(set));
    assert_eq!(pats(&[]), Vec::<String>::new());
    assert_eq!(pats(&["org/a"]), ["/org/a/"]);
    assert_eq!(
        pats(&["org/b"]),
        ["/org/b/", "!/org/b/crates/c1/", "!/org/b/crates/c2/"]
    );
    assert_eq!(
        pats(&["org/b", "org/b/crates/c2"]),
        ["/org/b/", "!/org/b/crates/c1/", "/org/b/crates/c2/"]
    );
    assert_eq!(pats(&["org/b/crates/c1"]), ["/org/b/crates/c1/"]);
    assert_eq!(
        pats(&["org"]),
        [
            "/org/",
            "!/org/a/",
            "!/org/b/",
            "!/org/b/crates/c1/",
            "!/org/b/crates/c2/"
        ]
    );
}

/// The subdirectories of a fake tree, given its directories.
fn subdirs_of<'a>(dirs: &'a [&'a str]) -> impl Fn(&str) -> Vec<String> + 'a {
    move |d: &str| {
        let pre = if d == "." {
            String::new()
        } else {
            format!("{d}/")
        };
        dirs.iter()
            .filter_map(|x| x.strip_prefix(&pre))
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .map(|rest| rest.to_string())
            .collect()
    }
}

const DIRS: &[&str] = &[
    "org",
    "org/a",
    "org/tools",
    "org/b",
    "org/b/src",
    "org/b/src/x",
    "org/b/.layer",
    "org/b/crates",
    "org/b/crates/c1",
    "org/b/crates/c1/src",
    "org/b/crates/c2",
];

fn cone(set: &[&str]) -> (Cone, Vec<String>) {
    let ids = names(&[
        "org",
        "org/a",
        "org/b",
        "org/b/crates/c1",
        "org/b/crates/c2",
    ]);
    let sub = subdirs_of(DIRS);
    let mut asked = Vec::new();
    let c = cone_for(&ids, &names(set), |d| {
        asked.push(d.to_string());
        Ok(sub(d))
    })
    .unwrap();
    asked.sort();
    (c, asked)
}

/// Spec §3.5, cone mode: a nested layer outside the set is left out by
/// listing its sibling directories; the directories on the way are
/// parents (their direct files only).
#[test]
fn tree_cone_lists_siblings_of_excluded_layers() {
    let (c, asked) = cone(&[]);
    assert_eq!(c, Cone::default());
    assert!(asked.is_empty());
    assert_eq!(c.file(), "/*\n!/*/\n");

    let (c, asked) = cone(&["org/a"]);
    assert_eq!(c.recursive, names(&["org/a"]));
    assert_eq!(c.parents, names(&[".", "org"]));
    assert!(asked.is_empty(), "no tree read for a leaf: {asked:?}");
    assert_eq!(c.file(), "/*\n!/*/\n/org/\n!/org/*/\n/org/a/\n");

    let (c, asked) = cone(&["org/b"]);
    assert_eq!(c.recursive, names(&["org/b/.layer", "org/b/src"]));
    assert_eq!(c.parents, names(&[".", "org", "org/b", "org/b/crates"]));
    assert_eq!(
        asked,
        ["org/b", "org/b/crates"],
        "only the way to c1 and c2"
    );
    assert_eq!(
        c.file(),
        "/*\n!/*/\n/org/\n!/org/*/\n/org/b/\n!/org/b/*/\n/org/b/crates/\n!/org/b/crates/*/\n\
         /org/b/.layer/\n/org/b/src/\n"
    );
    assert!(c.shows("org/b/b.txt"));
    assert!(c.shows("org/b/crates/README.md"));
    assert!(c.shows("org/b/src/x/y.rs"));
    assert!(
        c.shows("org/README.md"),
        "a direct file of a directory above"
    );
    assert!(c.shows("top.txt"), "the top directory always shows");
    assert!(!c.shows("org/b/crates/c1/lib.rs"));
    assert!(!c.shows("org/a/a.txt"));
    assert!(!c.shows("org/tools/t.sh"));

    let (c, _) = cone(&["org/b", "org/b/crates/c1", "org/b/crates/c2"]);
    assert_eq!(c.recursive, names(&["org/b"]));
    assert_eq!(c.parents, names(&[".", "org"]));

    let (c, _) = cone(&["org/b/crates/c2"]);
    assert_eq!(c.recursive, names(&["org/b/crates/c2"]));
    assert_eq!(c.parents, names(&[".", "org", "org/b", "org/b/crates"]));

    // org: each nested layer is out, its other directory is in.
    let (c, asked) = cone(&["org"]);
    assert_eq!(c.recursive, names(&["org/tools"]));
    assert_eq!(c.parents, names(&[".", "org"]));
    assert_eq!(asked, ["org"]);
}

#[test]
fn tree_cone_of_the_root_layer() {
    let ids = names(&[".", "a"]);
    let sub = subdirs_of(&["a", "b", "b/c"]);
    let c = cone_for(&ids, &names(&["."]), |d| Ok(sub(d))).unwrap();
    assert_eq!(c.recursive, names(&["b"]));
    assert_eq!(c.parents, names(&["."]));
    assert_eq!(c.file(), "/*\n!/*/\n/b/\n");
    let c = cone_for(&ids, &names(&[".", "a"]), |d| Ok(sub(d))).unwrap();
    assert_eq!(c.file(), "/*\n");
    assert!(c.shows("a/x/y"));
}

/// Glob characters in a layer name are literal in the patterns of both
/// modes; a newline is E8.
#[test]
fn tree_patterns_escape_glob_characters() {
    assert_eq!(glob_escape(r"a*b?[c]\d"), r"a\*b\?\[c]\\d");
    assert_eq!(sparse_rule("x*"), r"/x\*/");
    let ids = names(&["o", "o/a*"]);
    assert_eq!(
        sparse_patterns_for(&ids, &names(&["o"])),
        ["/o/", r"!/o/a\*/"]
    );
    let c = cone_for(&ids, &names(&["o/a*"]), |_| Ok(Vec::new())).unwrap();
    assert_eq!(c.file(), "/*\n!/*/\n/o/\n!/o/*/\n/o/a\\*/\n");
    let r = repo(&[("a\nb/LAYER.toml", ""), ("ok/LAYER.toml", "")]);
    assert!(
        r.diags
            .iter()
            .any(|d| d.code == "E8" && d.layer == "a\nb" && d.msg.contains("newline")),
        "{:?}",
        r.diags
    );
}

/// Spec §3.5: in a tree clone, the entered layers together follow spec §3
/// rule 2: a layer that one include path marks read-only is read-only.
#[test]
fn tree_writable_from_entered_layers() {
    let cfg = |text: &str| LayerToml::parse(text.as_bytes()).unwrap();
    let cfgs: BTreeMap<String, LayerToml> = [
        ("c1", cfg("")),
        ("c2", cfg("include = [\"c1\"]\nreadonly = [\"c1\"]\n")),
        ("e", cfg("include = [\"c1\"]\n")),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let w = |starts: &[&str]| {
        let starts: Vec<String> = starts.iter().map(|s| s.to_string()).collect();
        writable_from(&starts, |l| cfgs.get(l))
    };
    assert_eq!(w(&["c2"]), names(&["c2"]));
    assert_eq!(w(&["e"]), names(&["c1", "e"]));
    assert_eq!(
        w(&["c2", "e"]),
        names(&["c2", "e"]),
        "most restrictive wins"
    );
    assert_eq!(w(&["nope"]), names(&[]));
}

/// `Repo::writable` before it used `writable_from` (Phase 1 E9 rules).
fn old_writable(r: &Repo, id: &str) -> std::collections::BTreeSet<String> {
    let mut readonly = std::collections::BTreeSet::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = vec![(id.to_string(), false)];
    while let Some((cur, ro)) = stack.pop() {
        if !seen.insert((cur.clone(), ro)) {
            continue;
        }
        if ro {
            readonly.insert(cur.clone());
        }
        if let Some(layer) = r.layers.get(&cur) {
            for inc in layer
                .cfg
                .include
                .iter()
                .filter(|i| r.layers.contains_key(*i))
            {
                stack.push((inc.clone(), ro || layer.cfg.readonly.contains(inc)));
            }
        }
    }
    r.closure(id)
        .iter()
        .filter(|l| !readonly.contains(*l))
        .cloned()
        .collect()
}

/// The Phase 1 writable set did not change, on edge cases: a diamond with
/// one read-only path, a cycle back to the start through a read-only
/// include (E8), a self include, an unknown include, the root layer, and
/// an unknown layer.
#[test]
fn writable_is_unchanged_for_phase_1() {
    let r = repo(&[
        ("LAYER.toml", "include = [\"a\"]\nreadonly = [\"a\"]\n"),
        (
            "a/LAYER.toml",
            "include = [\"b\", \"c\"]\nreadonly = [\"b\"]\n",
        ),
        ("b/LAYER.toml", ""),
        ("c/LAYER.toml", "include = [\"b\"]\n"),
        ("d/LAYER.toml", "include = [\"e\"]\n"),
        ("e/LAYER.toml", "include = [\"d\"]\nreadonly = [\"d\"]\n"),
        (
            "f/LAYER.toml",
            "include = [\"f\", \"nope\"]\nreadonly = [\"nope\"]\n",
        ),
        ("a/x/LAYER.toml", "include = [\"a\"]\n"),
    ]);
    for id in [".", "a", "b", "c", "d", "e", "f", "a/x", "nope"] {
        assert_eq!(r.writable(id), old_writable(&r, id), "{id}");
    }
    assert_eq!(r.writable("a"), names(&["a", "c"]));
    // e marks d read-only, and the read-only mark goes on to e again.
    assert_eq!(r.writable("d"), names(&[]), "read-only through the cycle");
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn entered_id_round_trip() {
    assert_eq!(entered_id(&ids(&["a"])), "a");
    assert_eq!(entered_of("a"), None);
    for set in [ids(&[]), ids(&["a", "b c"]), ids(&["b", "a", "a"])] {
        let id = entered_id(&set);
        let mut want = set.clone();
        want.sort();
        want.dedup();
        assert_eq!(entered_layers(&id), want, "{id:?}");
    }
}

/// Spec §3.5: the view of an entered set is the view of a layer that
/// includes each entered layer. A higher layer wins at a path; two
/// entered layers that do not include each other give E6 at a path that
/// both contribute to.
#[test]
fn view_of_an_entered_set() {
    let mut r = repo(&[
        CORE,
        TOP,
        ("core/a", "a"),
        ("core/slot", "default"),
        ("top/t", "t"),
        ("top/.layer/tree/core/slot", "top fill"),
        ("mid/LAYER.toml", "include = [\"core\"]"),
        ("mid/m", "m"),
        ("mid/.layer/tree/core/slot", "mid fill"),
        ("side/LAYER.toml", "include = [\"core\"]"),
        ("side/s", "s"),
    ]);
    let both = entered_id(&ids(&["side", "top"]));
    r.add_entered(&both);
    let mut diags = Vec::new();
    let view: Vec<(String, String)> = r
        .view(&both, &mut diags)
        .into_iter()
        .map(|(p, e)| (p, e.oid))
        .collect();
    assert!(diags.is_empty(), "{diags:?}");
    let want: Vec<(String, String)> = [
        ("core/LAYER.toml", CORE.1),
        ("core/a", "a"),
        ("core/slot", "top fill"),
        ("side/LAYER.toml", "include = [\"core\"]"),
        ("side/s", "s"),
        ("top/LAYER.toml", TOP.1),
        ("top/t", "t"),
    ]
    .iter()
    .map(|(p, c)| (p.to_string(), c.to_string()))
    .collect();
    assert_eq!(view, want);
    // `mid` and `top` both fill the slot, and neither includes the other.
    let unordered = entered_id(&ids(&["mid", "top"]));
    r.add_entered(&unordered);
    let mut diags = Vec::new();
    let view = r.view(&unordered, &mut diags);
    assert_eq!(view["core/slot"].oid, "default");
    let e6: Vec<String> = diags
        .iter()
        .map(|d| format!("{} {}", d.code, d.path))
        .collect();
    assert_eq!(e6, ["E6 core/slot"]);
    assert!(diags[0].msg.contains("mid") && diags[0].msg.contains("top"));
}

/// Spec §3.5: each entered layer is writable, and a closure layer is
/// read-only if an include path from an entered layer marks it so.
#[test]
fn writable_of_an_entered_set() {
    let mut r = repo(&[
        CORE,
        (
            "ro/LAYER.toml",
            "include = [\"core\", \"side\"]\nreadonly = [\"core\", \"side\"]",
        ),
        ("side/LAYER.toml", "include = [\"core\"]"),
    ]);
    let set = entered_id(&ids(&["ro", "side"]));
    r.add_entered(&set);
    assert_eq!(r.writable(&set), names(&["ro", "side"]));
    // One layer: `side` is read-only through `ro`.
    assert_eq!(r.writable("ro"), names(&["ro"]));
}
