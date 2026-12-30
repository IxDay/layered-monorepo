//! End-to-end: clone the fixture with `jj-layer`, add a `product` layer
//! workspace, edit files on disk, let jj snapshot, then check the commit.
//! After each snapshot the files on disk must equal `layer view` of the new
//! commit. Case IDs B1-B9 are the Josh cases of docs/josh.md §4.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use common::*;

const W1: &str = "W1 platform core/config.yaml";

#[test]
fn b0_check_out_shows_the_view() {
    let ws = Ws::new("product");
    ws.assert_disk_is_view("product");
    assert_eq!(
        ws.read("core/config.yaml").unwrap(),
        "log: json\nworkers: 4\nport: 8080"
    );
    assert_eq!(ws.read("core/legacy.txt"), None);
    assert!(ws.summary().is_empty());
}

#[test]
fn b1_b2_b3_edits_go_to_the_contributing_layer() {
    let ws = Ws::new("product");
    ws.write("core/config.yaml", "log: none");
    ws.write("core/branding/logo.txt", "new logo");
    ws.write("core/conf.d/20-product.conf", "product=2");
    ws.write("product/main.txt", "v2");
    assert_eq!(
        ws.summary(),
        [
            "M platform/.layer/tree/core/config.yaml",
            "M product/.layer/tree/core/branding/logo.txt",
            "M product/.layer/tree/core/conf.d/20-product.conf",
            "M product/main.txt",
        ]
    );
    assert_eq!(
        ws.show("platform/.layer/tree/core/config.yaml"),
        "log: none"
    );
    // B9: the override base does not move, so it stays stale.
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_view("product");
}

const B4_WARNING: &str = "Warning: Layer product refused these edits. They are not in the commit:\n  \
     E9 core/conf.d/10-core.conf: core is read-only in this view\n";

const REFUSED_HINT: &str = "Hint: Run `jj layer-restore` to put back the view at these paths, or \
     undo the edits by hand. Both `jj layer-restore` and a check-out keep a copy of each refused \
     file in .jj/working_copy/refused/.\n";

#[test]
fn b4_edit_of_read_only_lower_file_is_refused() {
    let ws = Ws::new("product");
    ws.write("core/conf.d/10-core.conf", "core=2");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("{B4_WARNING}{REFUSED_HINT}")),
        "{err}"
    );
    // The edit stays on disk and out of the commit.
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=2");
    assert_eq!(ws.show("core/conf.d/10-core.conf"), "core=1");
    // Undo by hand: jj is clean again.
    ws.write("core/conf.d/10-core.conf", "core=1");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(ws.summary().is_empty());
    ws.assert_disk_is_view("product");
}

#[test]
fn refused_edit_warns_on_each_command_and_exits_zero() {
    let ws = Ws::new("product");
    ws.write("core/conf.d/10-core.conf", "core=2");
    for args in [&["log", "-r", "@"][..], &["status"], &["file", "list"]] {
        let out = ws.jj(&ws.dir(), args);
        assert_eq!(out.status.code(), Some(0), "jj {args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(B4_WARNING), "jj {args:?}: {err}");
    }
    let status = ws.ok(&ws.dir(), &["status"]);
    assert!(
        status.contains("Untracked paths:\n? core/conf.d/10-core.conf"),
        "{status}"
    );
    // Nothing reached a commit.
    assert!(ws.summary().is_empty());
}

#[test]
fn refused_edit_is_put_back_by_a_check_out() {
    let ws = Ws::new("product");
    ws.write("core/conf.d/10-core.conf", "core=2");
    // `@` has no change at the path, so `jj restore` has nothing to do.
    let out = ws.jj(&ws.dir(), &["restore", "core/conf.d/10-core.conf"]);
    assert!(out.status.success());
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=2");
    // A check-out puts back the lower content.
    ws.ok(&ws.dir(), &["abandon"]);
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    ws.assert_disk_is_view("product");
}

#[test]
fn restore_puts_back_refused_edit_with_other_changes() {
    let ws = Ws::new("product");
    ws.write("product/main.txt", "v2");
    ws.write("core/conf.d/10-core.conf", "core=2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    // `jj restore` rewrites `@`, so jj checks it out.
    ws.ok(&ws.dir(), &["restore"]);
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
    assert!(ws.summary().is_empty());
    ws.assert_disk_is_view("product");
}

#[test]
fn allowed_edit_lands_next_to_a_refused_one() {
    let ws = Ws::new("product");
    ws.write("core/conf.d/20-product.conf", "product=2");
    ws.write("core/conf.d/10-core.conf", "core=2");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "M product/.layer/tree/core/conf.d/20-product.conf\n"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains(B4_WARNING));
    assert_eq!(
        ws.show("product/.layer/tree/core/conf.d/20-product.conf"),
        "product=2"
    );
    assert_eq!(ws.show("core/conf.d/10-core.conf"), "core=1");
    // A commit takes the allowed edit only. Its check-out of the new `@`
    // puts back the view and keeps a copy of the refused file.
    let out = ws.jj(&ws.dir(), &["commit", "-m", "product: conf"]);
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("replaced refused edits"), "{err}");
    let old = ws.ok(
        &ws.dir(),
        &[
            "file",
            "show",
            "-r",
            "@-",
            "root-file:core/conf.d/10-core.conf",
        ],
    );
    assert_eq!(old, "core=1\n");
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    let copy = ws
        .dir()
        .join(".jj/working_copy/refused/core/conf.d/10-core.conf");
    assert_eq!(fs::read_to_string(copy).unwrap(), "core=2\n");
    ws.assert_disk_is_view("product");
}

#[test]
fn b5_new_file_in_lower_dropin_dir_is_a_dropin() {
    let ws = Ws::new("product");
    ws.write("core/conf.d/30-new.conf", "new=1");
    assert_eq!(
        ws.summary(),
        ["A product/.layer/tree/core/conf.d/30-new.conf"]
    );
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_view("product");
}

#[test]
fn b6_recreate_whited_out_file_is_kept() {
    let ws = Ws::new("product");
    ws.write("core/legacy.txt", "new feature");
    assert_eq!(
        ws.summary(),
        [
            "M product/.layer/contrib.toml",
            "A product/.layer/tree/core/legacy.txt",
        ]
    );
    let contrib = ws.show("product/.layer/contrib.toml");
    assert!(
        contrib.starts_with("[[override]]\npath = \"core/legacy.txt\""),
        "{contrib}"
    );
    assert!(!contrib.contains("whiteout"), "{contrib}");
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_view("product");
}

#[test]
fn b7_delete_override_removes_file_and_record() {
    let ws = Ws::new("product");
    ws.rm("core/config.yaml");
    assert_eq!(
        ws.summary(),
        [
            "D platform/.layer/contrib.toml",
            "D platform/.layer/tree/core/config.yaml",
        ]
    );
    assert!(ws.check().is_empty());
    // The lower file shows again on disk.
    assert_eq!(
        ws.read("core/config.yaml").unwrap(),
        "log: text\nworkers: 4\nport: 9090"
    );
    ws.assert_disk_is_view("product");
    // A second delete is refused: core is read-only, no implicit whiteout.
    ws.rm("core/config.yaml");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "D platform/.layer/contrib.toml\nD platform/.layer/tree/core/config.yaml\n"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("  E9 core/config.yaml: "));
}

#[test]
fn b8_delete_slot_fill_brings_back_the_default() {
    let ws = Ws::new("product");
    ws.rm("core/branding/logo.txt");
    assert_eq!(
        ws.summary(),
        ["D product/.layer/tree/core/branding/logo.txt"]
    );
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "default logo");
    ws.assert_disk_is_view("product");
}

#[test]
fn delete_read_only_lower_file_is_refused() {
    let ws = Ws::new("product");
    ws.rm("core/conf.d/10-core.conf");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(B4_WARNING), "{err}");
    // A check-out puts the file back.
    ws.ok(&ws.dir(), &["abandon"]);
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    assert!(ws.summary().is_empty());
    ws.assert_disk_is_view("product");
}

/// Edits of own files and contributions, then switches between the
/// commits: each snapshot and check-out updates the view incrementally,
/// and `JJ_LAYER_VERIFY_VIEW` checks it against a full build.
fn switch_between_commits(ws: &Ws, remap: bool, own: &str) {
    let (dropin, gone) = ("core/conf.d/30-new.conf", "core/conf.d/20-product.conf");
    ws.write("core/config.yaml", "log: none");
    ws.write(dropin, "new=1");
    ws.write(own, "v2");
    ws.rm(gone);
    ws.ok(&ws.dir(), &["commit", "-m", "two"]);
    ws.write("core/config.yaml", "log: text");
    ws.ok(&ws.dir(), &["commit", "-m", "three"]);
    let (two, three) = (
        ["edit", "description(substring:two)"],
        ["edit", "description(substring:three)"],
    );
    for args in [["new", "main"], two, three, ["new", "main"]] {
        ws.ok(&ws.dir(), &args);
        if remap {
            ws.assert_disk_is_remapped_view("product");
        } else {
            ws.assert_disk_is_view("product");
        }
    }
    assert_eq!(ws.read(dropin), None);
    ws.ok(&ws.dir(), &["edit", "description(substring:three)"]);
    assert_eq!(ws.read("core/config.yaml").unwrap(), "log: text");
    assert_eq!(ws.read(own).unwrap(), "v2");
    assert_eq!(ws.read(gone), None);
}

#[test]
fn switch_between_commits_updates_the_view() {
    let ws = Ws::new("product");
    switch_between_commits(&ws, false, "product/main.txt");
}

#[test]
fn switch_between_commits_updates_the_remapped_view() {
    let ws = Ws::remapped("product");
    switch_between_commits(&ws, true, "main.txt");
}

#[test]
fn commit_and_new_keep_the_view() {
    let ws = Ws::new("product");
    ws.write("core/conf.d/30-new.conf", "new=1");
    ws.ok(&ws.dir(), &["commit", "-m", "product: add drop-in"]);
    ws.assert_disk_is_view("product");
    ws.ok(&ws.dir(), &["new", "main"]);
    assert_eq!(ws.read("core/conf.d/30-new.conf"), None);
    ws.assert_disk_is_view("product");
    ws.ok(&ws.dir(), &["undo"]);
    assert_eq!(ws.read("core/conf.d/30-new.conf").unwrap(), "new=1");
    ws.assert_disk_is_view("product");
}

#[test]
fn same_content_keeps_each_file_mode() {
    use std::os::unix::fs::PermissionsExt;
    let ws = Ws::new("product");
    ws.write("product/run.sh", "echo hi");
    ws.write("core/conf.d/30-run.sh", "echo hi");
    let p = ws.dir().join("product/run.sh");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        ws.summary(),
        [
            "A product/.layer/tree/core/conf.d/30-run.sh",
            "A product/run.sh"
        ]
    );
    let commit = ws.ok(
        &ws.dir(),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    let git = ws.git(commit.trim());
    let mode = |path: &str| {
        let out = git.run(&["ls-tree", commit.trim(), path]).unwrap();
        String::from_utf8(out).unwrap()[..6].to_string()
    };
    assert_eq!(mode("product/run.sh"), "100755");
    assert_eq!(mode("product/.layer/tree/core/conf.d/30-run.sh"), "100644");
}

#[test]
fn commit_without_the_layer_has_an_empty_view() {
    let ws = Ws::new("product");
    ws.ok(&ws.dir(), &["new", "root()"]);
    let mut files = BTreeMap::new();
    disk(&ws.dir(), &ws.dir(), &mut files);
    assert!(files.is_empty(), "{files:?}");
    // An edit there is refused, not lost.
    ws.write("x.txt", "x");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("  E1 x.txt: "));
    ws.ok(&ws.dir(), &["new", "main"]);
    let copy = ws.dir().join(".jj/working_copy/refused/x.txt");
    assert_eq!(fs::read_to_string(copy).unwrap(), "x\n");
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_add_refuses_an_unknown_layer() {
    let ws = Ws::new("product");
    let mono = ws.tmp.path().join("mono");
    let out = ws.jj(&mono, &["layer-add", "../nope", "nope"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown layer nope"), "{err}");
    assert!(!ws.tmp.path().join("nope").exists());
}

#[test]
fn layer_whiteout_hides_a_read_only_file() {
    let ws = Ws::new("product");
    // A pending edit is snapshotted first and stays in `@`.
    ws.write("product/main.txt", "v2");
    ws.ok(&ws.dir(), &["layer-whiteout", "core/conf.d/10-core.conf"]);
    assert_eq!(
        ws.summary(),
        ["M product/.layer/contrib.toml", "M product/main.txt"]
    );
    let contrib = ws.show("product/.layer/contrib.toml");
    assert!(
        contrib.contains("[[whiteout]]\npath = \"core/conf.d/10-core.conf\""),
        "{contrib}"
    );
    assert_eq!(ws.read("core/conf.d/10-core.conf"), None);
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_override_forks_a_read_only_file() {
    let ws = Ws::new("product");
    // The path is a view path, relative to the current directory.
    let cwd = ws.dir().join("core/conf.d");
    let out = ws.jj(&cwd, &["layer-override", "10-core.conf"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(
        status.contains(
            "override\tcore/conf.d/10-core.conf\tproduct/.layer/tree/core/conf.d/10-core.conf"
        ),
        "{status}"
    );
    assert_eq!(
        ws.summary(),
        [
            "M product/.layer/contrib.toml",
            "A product/.layer/tree/core/conf.d/10-core.conf",
        ]
    );
    // The edit that B4 refuses now goes to the override.
    ws.write("core/conf.d/10-core.conf", "core=2");
    ws.summary();
    assert_eq!(
        ws.show("product/.layer/tree/core/conf.d/10-core.conf"),
        "core=2"
    );
    assert_eq!(ws.show("core/conf.d/10-core.conf"), "core=1");
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_override_copies_the_content_of_a_middle_override() {
    let ws = Ws::new("product");
    // platform overrides core/config.yaml: the view shows its content.
    let platform = ws.show("platform/.layer/tree/core/config.yaml");
    assert_eq!(ws.read("core/config.yaml").unwrap(), platform);
    ws.ok(&ws.dir(), &["layer-override", "core/config.yaml"]);
    assert_eq!(
        ws.summary(),
        [
            "M product/.layer/contrib.toml",
            "A product/.layer/tree/core/config.yaml",
        ]
    );
    assert_eq!(ws.show("product/.layer/tree/core/config.yaml"), platform);
    let (repo, _) = ws.repo();
    let base = &repo.files["platform/.layer/tree/core/config.yaml"];
    let contrib = ws.show("product/.layer/contrib.toml");
    let rec = format!(
        "[[override]]\npath = \"core/config.yaml\"\nfrom = \"platform\"\nbase = \"{base}\""
    );
    assert!(contrib.starts_with(&rec), "{contrib}");
    // The change of core is below platform: only platform is stale.
    assert_eq!(ws.check(), [W1]);
    ws.write("core/config.yaml", "log: debug");
    assert_eq!(
        ws.summary(),
        [
            "M product/.layer/contrib.toml",
            "A product/.layer/tree/core/config.yaml",
        ]
    );
    assert_eq!(
        ws.show("product/.layer/tree/core/config.yaml"),
        "log: debug"
    );
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_whiteout_replaces_a_slot_fill_and_override_brings_it_back() {
    let ws = Ws::new("product");
    ws.ok(&ws.dir(), &["layer-whiteout", "core/branding/logo.txt"]);
    assert_eq!(
        ws.summary(),
        [
            "M product/.layer/contrib.toml",
            "D product/.layer/tree/core/branding/logo.txt",
        ]
    );
    assert_eq!(ws.read("core/branding/logo.txt"), None);
    ws.assert_disk_is_view("product");
    // An override of a slot is a slot fill with the default content.
    ws.ok(&ws.dir(), &["layer-override", "core/branding/logo.txt"]);
    assert_eq!(
        ws.summary(),
        ["M product/.layer/tree/core/branding/logo.txt"]
    );
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "default logo");
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_override_and_whiteout_refusals() {
    let ws = Ws::new("product");
    let cases = [
        (
            "layer-whiteout",
            "core/LICENSE",
            "E2\tproduct\tcore/LICENSE",
        ),
        (
            "layer-override",
            "core/LICENSE",
            "E2\tproduct\tcore/LICENSE",
        ),
        (
            "layer-whiteout",
            "product/main.txt",
            "E1\tproduct\tproduct/main.txt",
        ),
        (
            "layer-override",
            "core/nope.txt",
            "E4\tproduct\tcore/nope.txt",
        ),
        (
            "layer-whiteout",
            "core/conf.d/20-product.conf",
            "E5\tproduct\tcore/conf.d/20-product.conf",
        ),
        (
            "layer-whiteout",
            "core/legacy.txt",
            "product already whites out core/legacy.txt",
        ),
        (
            "layer-override",
            "core/conf.d/20-product.conf",
            "E4\tproduct\tcore/conf.d/20-product.conf",
        ),
    ];
    for (cmd, path, want) in cases {
        let out = ws.jj(&ws.dir(), &[cmd, path]);
        assert_eq!(out.status.code(), Some(1), "{cmd} {path}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(want), "{cmd} {path}: {err}");
    }
    assert!(ws.summary().is_empty());
    // A workspace without the layer working copy has no layer.
    let out = ws.jj(
        &ws.tmp.path().join("mono"),
        &["layer-whiteout", "core/legacy.txt"],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not a layer workspace"), "{err}");
}

const CONF: &str = "core/conf.d/20-product.conf";
const CONF_TREE: &str = "product/.layer/tree/core/conf.d/20-product.conf";

#[test]
fn conflict_in_a_contribution_shows_with_markers_and_resolves() {
    let ws = Ws::new("product");
    let b = ws.conflict(&[
        (CONF_TREE, "product=A", "product=B"),
        ("product/main.txt", "main A", "main B"),
    ]);
    // The check-out of a conflicted commit works.
    ws.ok(&ws.dir(), &["new", &b]);
    assert_eq!(ws.conflicts(), [CONF_TREE, "product/main.txt"]);
    let text = ws.read(CONF).unwrap();
    assert!(text.contains("<<<<<<<"), "{text}");
    assert!(
        text.contains("product=A") && text.contains("product=B"),
        "{text}"
    );
    assert!(ws.read("product/main.txt").unwrap().contains("<<<<<<<"));
    // An edit that keeps the markers keeps the conflict at the repo path.
    let p = ws.dir().join(CONF);
    let edited = fs::read_to_string(&p)
        .unwrap()
        .replace("product=B", "product=C");
    fs::write(&p, edited).unwrap();
    assert_eq!(ws.summary(), [format!("M {CONF_TREE}")]);
    assert_eq!(ws.conflicts(), [CONF_TREE, "product/main.txt"]);
    assert!(ws.show(CONF_TREE).contains("product=C"));
    assert!(ws.read(CONF).unwrap().contains("product=C"));
    // A resolution in the view resolves the repo path.
    ws.write(CONF, "product=3");
    ws.write("product/main.txt", "main 3");
    ws.summary();
    assert!(ws.conflicts().is_empty());
    assert_eq!(ws.show(CONF_TREE), "product=3");
    assert_eq!(ws.show("product/main.txt"), "main 3");
    ws.assert_disk_is_view("product");
}

#[test]
fn conflicted_contrib_toml_refuses_the_view() {
    let ws = Ws::new("product");
    let contrib = "product/.layer/contrib.toml";
    let before = ws.files();
    let old = ws.show(contrib);
    let with = |path: &str| format!("{old}\n[[whiteout]]\npath = \"{path}\"\nbase = \"x\"");
    let b = ws.conflict(&[(
        contrib,
        &with("core/conf.d/10-core.conf"),
        &with("core/config.yaml"),
    )]);
    let out = ws.jj(&ws.dir(), &["new", &b]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "product/.layer/contrib.toml has a conflict, and the view of layer product needs it"
        ),
        "{err}"
    );
    // The disk keeps the old view.
    assert_eq!(ws.files(), before);
    // Resolve in the full workspace, then move this one there.
    let mono = ws.mono();
    ws.ok(&mono, &["new", &b, "-m", "resolve"]);
    let resolved = format!("{}\n", with("core/conf.d/10-core.conf"));
    fs::write(mono.join(contrib), resolved).unwrap();
    let fixed = ws.id(&mono, "@");
    ws.ok(&ws.dir(), &["--ignore-working-copy", "new", &fixed]);
    ws.ok(&ws.dir(), &["workspace", "update-stale"]);
    assert_eq!(ws.read("core/conf.d/10-core.conf"), None);
    ws.assert_disk_is_view("product");
}

#[test]
fn conflict_outside_the_closure_does_not_change_the_view() {
    let ws = Ws::new("platform");
    let before = ws.files();
    let b = ws.conflict(&[
        ("product/main.txt", "main A", "main B"),
        (
            "product/LAYER.toml",
            "include = [\"platform/web\"]",
            "include = [\"platform\"]",
        ),
        ("product/.layer/contrib.toml", "", "# b"),
    ]);
    ws.ok(&ws.dir(), &["new", &b]);
    assert_eq!(ws.files(), before);
    ws.write("platform/server.txt", "v2");
    assert_eq!(ws.summary(), ["M platform/server.txt"]);
    assert_eq!(
        ws.conflicts(),
        [
            "product/.layer/contrib.toml",
            "product/LAYER.toml",
            "product/main.txt"
        ]
    );
    assert_eq!(ws.read("platform/server.txt").unwrap(), "v2");
}

/// Snapshot; return stderr. Fails if the command fails.
fn stderr_of(ws: &Ws, args: &[&str]) -> String {
    let out = ws.jj(&ws.dir(), args);
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "jj {args:?}: {err}");
    err
}

#[test]
fn layer_restore_clears_a_refused_edit() {
    let ws = Ws::new("product");
    ws.write("product/main.txt", "v2");
    ws.write("core/conf.d/10-core.conf", "core=2");
    let err = stderr_of(&ws, &["layer-restore", "core/conf.d/10-core.conf"]);
    assert!(err.contains("replaced refused edits"), "{err}");
    assert!(err.contains("Restored core/conf.d/10-core.conf"), "{err}");
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    let copy = ws
        .dir()
        .join(".jj/working_copy/refused/core/conf.d/10-core.conf");
    assert_eq!(fs::read_to_string(copy).unwrap(), "core=2\n");
    // The refusal is gone; the allowed edit stays.
    assert_eq!(stderr_of(&ws, &["diff", "--summary"]), "");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    assert_eq!(ws.read("product/main.txt").unwrap(), "v2");
    ws.assert_disk_is_view("product");
    let err = stderr_of(&ws, &["layer-restore"]);
    assert!(err.contains("Nothing to restore."), "{err}");
}

#[test]
fn layer_restore_brings_back_a_deleted_file() {
    let ws = Ws::new("product");
    ws.rm("core/conf.d/10-core.conf");
    // E4: a new file in a read-only layer, outside a drop-in directory.
    ws.write("core/new.txt", "new");
    let err = stderr_of(&ws, &["layer-restore"]);
    assert!(err.contains("Restored core/conf.d/10-core.conf"), "{err}");
    assert!(err.contains("Restored core/new.txt"), "{err}");
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    assert_eq!(ws.read("core/new.txt"), None);
    let copy = ws.dir().join(".jj/working_copy/refused/core/new.txt");
    assert_eq!(fs::read_to_string(copy).unwrap(), "new\n");
    assert_eq!(stderr_of(&ws, &["diff", "--summary"]), "");
    assert!(ws.summary().is_empty());
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_log_shows_only_commits_of_the_closure() {
    // Closure of `platform`: platform and core, not the nested platform/web.
    let ws = Ws::new("platform");
    let mono = ws.tmp.path().join("mono");
    for (path, msg) in [
        ("product/main.txt", "touch product"),
        ("platform/web/app.txt", "touch web"),
        ("core/LICENSE", "touch core"),
        (
            "platform/.layer/tree/core/config.yaml",
            "touch platform meta",
        ),
    ] {
        fs::write(mono.join(path), "changed\n").unwrap();
        ws.ok(&mono, &["commit", "-m", msg]);
    }
    let template = &["--no-graph", "-T", "description.first_line() ++ \"\\n\""];
    let log = ws.ok(&ws.dir(), &[&["layer-log"][..], template].concat());
    assert_eq!(
        log,
        "touch platform meta\ntouch core\ncore: change port\nfixture: initial layers\n"
    );
    // `-r` limits the revisions before the layer filter.
    let args = [&["layer-log", "-r", "::@"][..], template].concat();
    assert_eq!(
        ws.ok(&ws.dir(), &args),
        "core: change port\nfixture: initial layers\n"
    );
    // Paths after `--` are view paths.
    let args = [&["layer-log"][..], template, &["--", "core/LICENSE"]].concat();
    assert_eq!(
        ws.ok(&ws.dir(), &args),
        "touch core\nfixture: initial layers\n"
    );
    // The root of the view is the whole closure.
    let args = [&["layer-log"][..], template, &["--", "."]].concat();
    assert_eq!(ws.ok(&ws.dir(), &args), log);
    let revset = ws.ok(&ws.dir(), &["layer-log", "--print-revset", "-r", "all()"]);
    assert_eq!(
        revset,
        "(all()) & files(root:\"core\" | (root:\"platform\" ~ (root:\"platform/web\")))\n"
    );
    // The printed revset works as a `revset-aliases` entry in stock `jj log`.
    let files = ws.ok(&ws.dir(), &["layer-log", "--print-revset"]);
    let alias = format!("revset-aliases.'layer()'='{}'", files.trim_end());
    let args = [&["log", "--config", &alias, "-r", "layer()"][..], template].concat();
    assert_eq!(ws.ok(&ws.dir(), &args), log);
    // The full workspace is not a layer workspace.
    let out = ws.jj(&mono, &["layer-log"]);
    assert!(!out.status.success());
}

#[test]
fn layer_override_of_a_conflicted_file_is_refused() {
    let ws = Ws::new("product");
    let path = "core/conf.d/10-core.conf";
    let b = ws.conflict(&[(path, "core=A", "core=B")]);
    ws.ok(&ws.dir(), &["new", &b]);
    let out = ws.jj(&ws.dir(), &["layer-override", path]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("resolve the conflict first"), "{err}");
    assert!(ws.summary().is_empty());
    assert_eq!(ws.conflicts(), [path]);
}

#[test]
fn layer_commands_refuse_a_conflicted_contrib_toml() {
    let ws = Ws::new("product");
    let contrib = "product/.layer/contrib.toml";
    let old = ws.show(contrib);
    let with = |path: &str| format!("{old}\n[[whiteout]]\npath = \"{path}\"\nbase = \"x\"");
    let b = ws.conflict(&[(
        contrib,
        &with("core/conf.d/10-core.conf"),
        &with("core/config.yaml"),
    )]);
    // The view cannot show `@`; the commands run without a snapshot.
    let skip = "--ignore-working-copy";
    ws.ok(&ws.dir(), &[skip, "new", &b]);
    for args in [
        &[skip, "layer-whiteout", "core/config.yaml"][..],
        &[skip, "layer-override", "core/conf.d/10-core.conf"],
        &[skip, "layer-restore"],
    ] {
        let out = ws.jj(&ws.dir(), args);
        assert_eq!(out.status.code(), Some(1), "jj {args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("product/.layer/contrib.toml has a conflict"),
            "jj {args:?}: {err}"
        );
    }
    // `@` is not rewritten: the conflict is still there.
    let diff = ws.ok(&ws.dir(), &[skip, "diff", "--summary"]);
    assert_eq!(diff, "");
    let list = ws.ok(&ws.dir(), &[skip, "resolve", "--list"]);
    assert!(list.starts_with(contrib), "{list}");
}

// Remapped view (spec §4.6): `layer-add --remap` shows the own files of
// the layer at the root, and each included layer at its layer ID.

#[test]
fn remap_add_shows_own_files_at_the_root() {
    let ws = Ws::remapped("product");
    assert_eq!(ws.read("main.txt").unwrap(), "product main");
    assert!(ws.read("LAYER.toml").unwrap().contains("platform/web"));
    assert!(!ws.dir().join("product").exists());
    assert_eq!(
        ws.read("core/config.yaml").unwrap(),
        "log: json\nworkers: 4\nport: 8080"
    );
    assert_eq!(ws.read("platform/web/app.txt").unwrap(), "web app");
    assert_eq!(ws.read("core/legacy.txt"), None);
    assert!(ws.summary().is_empty());
    ws.assert_disk_is_remapped_view("product");
    let state = fs::read_to_string(ws.dir().join(".jj/working_copy/layer_state")).unwrap();
    assert!(state.contains("\nremap true\n"), "{state}");
}

#[test]
fn remap_edits_land_at_repo_paths() {
    let ws = Ws::remapped("product");
    ws.write("main.txt", "v2");
    ws.write("sub/new.txt", "new");
    ws.write("core/config.yaml", "log: none");
    ws.write("core/conf.d/30-new.conf", "n=1");
    ws.write("platform/server.txt", "v2");
    assert_eq!(
        ws.summary(),
        [
            "M platform/.layer/tree/core/config.yaml",
            "M platform/server.txt",
            "A product/.layer/tree/core/conf.d/30-new.conf",
            "M product/main.txt",
            "A product/sub/new.txt",
        ]
    );
    assert_eq!(ws.show("product/main.txt"), "v2");
    ws.assert_disk_is_remapped_view("product");
    // A delete of an override uncovers the lower file at the same path.
    ws.rm("core/config.yaml");
    ws.summary();
    assert!(
        ws.read("core/config.yaml")
            .unwrap()
            .starts_with("log: text")
    );
    ws.assert_disk_is_remapped_view("product");
}

#[test]
fn remap_refuses_a_read_only_edit_at_its_view_path() {
    let ws = Ws::remapped("product");
    ws.write("main.txt", "v2");
    ws.write("core/conf.d/10-core.conf", "core=2");
    let err = stderr_of(&ws, &["diff", "--summary"]);
    assert!(
        err.contains(&format!("{B4_WARNING}{REFUSED_HINT}")),
        "{err}"
    );
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=2");
    let err = stderr_of(&ws, &["layer-restore", "core/conf.d/10-core.conf"]);
    assert!(err.contains("Restored core/conf.d/10-core.conf"), "{err}");
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    assert_eq!(stderr_of(&ws, &["diff", "--summary"]), "");
    ws.assert_disk_is_remapped_view("product");
}

#[test]
fn remap_refuses_a_path_with_no_repo_path() {
    // The real directory of `platform/web` is under the included
    // `platform`, but the remap shows its files at the root.
    let ws = Ws::remapped("platform/web");
    assert_eq!(ws.read("app.txt").unwrap(), "web app");
    assert_eq!(ws.read("platform/server.txt").unwrap(), "platform server");
    ws.write("platform/web/x.txt", "x");
    let err = stderr_of(&ws, &["diff", "--summary"]);
    assert!(
        err.contains(
            "E1 platform/web/x.txt: platform/web/x.txt has no repo path: the remap shows \
             platform/web/x.txt at x.txt"
        ),
        "{err}"
    );
    assert!(ws.summary().is_empty());
    assert_eq!(ws.read("platform/web/x.txt").unwrap(), "x");
    stderr_of(&ws, &["layer-restore"]);
    assert_eq!(ws.read("platform/web/x.txt"), None);
    ws.assert_disk_is_remapped_view("platform/web");
}

#[test]
fn remap_layer_override_and_whiteout_take_view_paths() {
    let ws = Ws::remapped("product");
    let cwd = ws.dir().join("core/conf.d");
    let out = ws.jj(&cwd, &["layer-override", "10-core.conf"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(
        status.contains(
            "override\tcore/conf.d/10-core.conf\tproduct/.layer/tree/core/conf.d/10-core.conf"
        ),
        "{status}"
    );
    ws.write("core/conf.d/10-core.conf", "core=2");
    ws.summary();
    assert_eq!(
        ws.show("product/.layer/tree/core/conf.d/10-core.conf"),
        "core=2"
    );
    ws.ok(&ws.dir(), &["layer-whiteout", "platform/server.txt"]);
    assert_eq!(ws.read("platform/server.txt"), None);
    let contrib = ws.show("product/.layer/contrib.toml");
    assert!(
        contrib.contains("[[whiteout]]\npath = \"platform/server.txt\""),
        "{contrib}"
    );
    ws.assert_disk_is_remapped_view("product");
    // An own file maps to `product/main.txt`: E1, own layer.
    let out = ws.jj(&ws.dir(), &["layer-override", "main.txt"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("product/main.txt"), "{err}");
}

#[test]
fn remap_add_refuses_a_colliding_own_path() {
    let ws = Ws::new("product");
    ws.write("product/core/x.txt", "x");
    let out = ws.jj(&ws.dir(), &["layer-add", "../ws2", "product", "--remap"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("product/core/x.txt of layer product would show at core/x.txt"),
        "{err}"
    );
    assert!(!ws.tmp.path().join("ws2").exists());
}

#[test]
fn state_file_without_remap_loads_as_no_remap() {
    let ws = Ws::new("product");
    let file = ws.dir().join(".jj/working_copy/layer_state");
    let state = fs::read_to_string(&file).unwrap();
    assert!(state.contains("\nremap false\n"), "{state}");
    fs::write(&file, state.replace("remap false\n", "")).unwrap();
    ws.write("product/main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    ws.assert_disk_is_view("product");
}

const INCREMENTAL: &str = "view incremental";
const SMALL_WRITE_BACK: &str = "write-back incremental";

#[test]
fn layer_override_whiteout_and_removal_patch_the_view() {
    let ws = Ws::new("product");
    ws.view_log();
    ws.ok(&ws.dir(), &["layer-override", "core/conf.d/10-core.conf"]);
    assert_eq!(ws.view_log(), [INCREMENTAL]);
    ws.assert_disk_is_view("product");
    ws.ok(&ws.dir(), &["layer-whiteout", "platform/server.txt"]);
    assert_eq!(ws.view_log(), [INCREMENTAL]);
    assert_eq!(ws.read("platform/server.txt"), None);
    ws.assert_disk_is_view("product");
    // A delete of the override file removes the file and its record.
    ws.write("core/conf.d/10-core.conf", "core=2");
    ws.summary();
    ws.view_log();
    ws.rm("core/conf.d/10-core.conf");
    assert_eq!(ws.summary(), ["M product/.layer/contrib.toml"]);
    assert_eq!(ws.view_log(), [SMALL_WRITE_BACK, INCREMENTAL]);
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    ws.assert_disk_is_view("product");
    // Undo brings back the override: the check-out patches the view too.
    ws.ok(&ws.dir(), &["undo"]);
    assert_eq!(ws.view_log(), [INCREMENTAL]);
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=2");
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_toml_change_of_owners_or_readonly_patches_the_view() {
    let ws = Ws::new("product");
    ws.view_log();
    ws.write(
        "product/LAYER.toml",
        "include  = [\"platform/web\"]\nreadonly = [\"platform/web\"]\nowners   = [\"@product-team\", \"@other\"]",
    );
    assert_eq!(ws.summary(), ["M product/LAYER.toml"]);
    assert_eq!(ws.view_log(), [SMALL_WRITE_BACK, INCREMENTAL]);
    ws.assert_disk_is_view("product");
    // `slots` decides which contributions are valid: the contributions at
    // the changed slot are re-resolved (none here).
    ws.write(
        "product/LAYER.toml",
        "include  = [\"platform/web\"]\nslots    = [\"product/main.txt\"]",
    );
    ws.summary();
    assert_eq!(
        ws.view_and_patch_log(),
        (
            vec![SMALL_WRITE_BACK.to_string(), INCREMENTAL.to_string()],
            vec!["view patch: 1 paths".to_string()]
        )
    );
    ws.assert_disk_is_view("product");
}

/// The view log of the last commands, and the number of paths of each
/// incremental update. Fails unless each view update was incremental.
fn patched(ws: &Ws) -> Vec<usize> {
    let (log, patch) = ws.view_and_patch_log();
    assert!(
        log.iter()
            .all(|l| l == INCREMENTAL || l.starts_with("write-back")),
        "{log:?}"
    );
    patch
        .iter()
        .map(|l| {
            let n = l.strip_prefix("view patch: ").unwrap();
            n.strip_suffix(" paths").unwrap().parse().unwrap()
        })
        .collect()
}

#[test]
fn include_added_and_removed_patch_the_view() {
    let ws = Ws::new("product");
    ws.view_log();
    // vault comes into the closure: its own files, and its override of
    // core/legacy.txt, which the whiteout of product (above it) hides.
    ws.write(
        "product/LAYER.toml",
        "include  = [\"platform/web\", \"vault\"]",
    );
    assert_eq!(ws.summary(), ["M product/LAYER.toml"]);
    assert_eq!(patched(&ws), [6]);
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
    assert_eq!(ws.read("core/legacy.txt"), None);
    ws.assert_disk_is_view("product");
    // vault leaves again.
    ws.write("product/LAYER.toml", "include  = [\"platform/web\"]");
    ws.summary();
    assert_eq!(patched(&ws), [6]);
    assert_eq!(ws.read("vault/keys.txt"), None);
    ws.assert_disk_is_view("product");
    // All included layers leave: the contributions of product to them
    // are no longer valid (E1).
    ws.write("product/LAYER.toml", "include  = []");
    ws.summary();
    assert_eq!(patched(&ws).len(), 1);
    assert_eq!(ws.read("core/config.yaml"), None);
    assert_eq!(ws.read("platform/web/app.txt"), None);
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
    ws.assert_disk_is_view("product");
    // Undo brings them back: the check-out patches the view too.
    ws.ok(&ws.dir(), &["undo"]);
    assert_eq!(patched(&ws).len(), 1);
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "product logo");
    ws.assert_disk_is_view("product");
}

#[test]
fn include_of_a_layer_with_an_override_patches_the_view() {
    // vault overrides core/legacy.txt, which the view of platform shows.
    let ws = Ws::new("platform");
    assert_eq!(ws.read("core/legacy.txt").unwrap(), "old feature");
    ws.view_log();
    ws.write(
        "platform/LAYER.toml",
        "include  = [\"core\", \"vault\"]\nreadonly = [\"core\"]",
    );
    assert_eq!(ws.summary(), ["M platform/LAYER.toml"]);
    assert_eq!(patched(&ws), [6]);
    assert_eq!(ws.read("core/legacy.txt").unwrap(), "vault legacy");
    ws.assert_disk_is_view("platform");

    // A lower layer includes vault: platform/web and product, above it,
    // get it in their closure. The whiteout of product still wins.
    let ws = Ws::new("product");
    let other = ws.commit_on_main(
        "web includes vault",
        &[(
            "platform/web/LAYER.toml",
            "include  = [\"platform\", \"vault\"]",
        )],
    );
    ws.view_log();
    ws.ok(&ws.dir(), &["new", &other]);
    assert_eq!(patched(&ws).len(), 1);
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
    assert_eq!(ws.read("core/legacy.txt"), None);
    ws.assert_disk_is_view("product");
}

#[test]
fn sealed_path_added_and_removed_patches_the_view() {
    let ws = Ws::new("product");
    let core = ws.show("core/LAYER.toml");
    // A sealed path makes the slot fill of product invalid (E2).
    let sealed = core.replace(
        "sealed   = [\"core/LICENSE\"]",
        "sealed   = [\"core/LICENSE\", \"core/branding\"]",
    );
    assert_ne!(sealed, core);
    let other = ws.commit_on_main("seal branding", &[("core/LAYER.toml", sealed.trim_end())]);
    ws.view_log();
    ws.ok(&ws.dir(), &["new", &other]);
    assert_eq!(patched(&ws), [3]);
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "default logo");
    ws.assert_disk_is_view("product");
    // Back on main: the sealed path is gone, the slot fill is back.
    ws.ok(&ws.dir(), &["new", "main"]);
    assert_eq!(patched(&ws), [3]);
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "product logo");
    ws.assert_disk_is_view("product");
}

#[test]
fn include_change_with_file_edits_patches_the_view() {
    let ws = Ws::new("product");
    ws.view_log();
    ws.write(
        "product/LAYER.toml",
        "include  = [\"platform/web\", \"vault\"]",
    );
    ws.write("product/main.txt", "v2");
    ws.write("core/conf.d/20-product.conf", "product=2");
    ws.rm("core/branding/logo.txt");
    assert_eq!(
        ws.summary(),
        [
            "D product/.layer/tree/core/branding/logo.txt",
            "M product/.layer/tree/core/conf.d/20-product.conf",
            "M product/LAYER.toml",
            "M product/main.txt",
        ]
    );
    assert_eq!(patched(&ws).len(), 1);
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "default logo");
    ws.assert_disk_is_view("product");
}

#[test]
fn closure_change_falls_back_where_it_cannot_be_bounded() {
    // A remapped view: the map follows the closure.
    let ws = Ws::remapped("product");
    ws.view_log();
    ws.write("LAYER.toml", "include  = [\"platform/web\", \"vault\"]");
    assert_eq!(ws.summary(), ["M product/LAYER.toml"]);
    assert_eq!(
        ws.view_log(),
        [
            SMALL_WRITE_BACK,
            "view full: the closure of a remapped view changed"
        ]
    );
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
    ws.assert_disk_is_remapped_view("product");

    // A new layer comes into the closure: a new `LAYER.toml` changes the
    // owner of paths.
    let ws = Ws::new("product");
    let mono = ws.mono();
    ws.ok(&mono, &["new", "main", "-m", "new layer"]);
    fs::create_dir(mono.join("extra")).unwrap();
    fs::write(mono.join("extra/LAYER.toml"), "include = []\n").unwrap();
    let include = "include  = [\"platform/web\", \"extra\"]\n";
    fs::write(mono.join("product/LAYER.toml"), include).unwrap();
    let other = ws.id(&mono, "@");
    ws.view_log();
    ws.ok(&ws.dir(), &["new", &other]);
    assert_eq!(
        ws.view_log(),
        ["view full: a LAYER.toml was added or removed"]
    );
    assert_eq!(ws.read("extra/LAYER.toml").unwrap(), "include = []");
    ws.assert_disk_is_view("product");
}

#[test]
fn metadata_change_outside_the_closure_patches_the_view() {
    let ws = Ws::new("platform");
    let other = ws.commit_on_main(
        "product metadata",
        &[
            ("product/LAYER.toml", "include = [\"platform\"]"),
            ("product/.layer/contrib.toml", ""),
        ],
    );
    ws.view_log();
    ws.ok(&ws.dir(), &["new", &other]);
    assert_eq!(ws.view_log(), [INCREMENTAL]);
    ws.assert_disk_is_view("platform");
}

#[test]
fn whiteout_record_of_a_directory_keeps_the_directory() {
    let ws = Ws::new("product");
    let contrib = "product/.layer/contrib.toml";
    let old = ws.show(contrib);
    let records = format!("{old}\n[[whiteout]]\npath = \"core/conf.d\"\nbase = \"x\"");
    let other = ws.commit_on_main("directory record", &[(contrib, &records)]);
    ws.view_log();
    ws.ok(&ws.dir(), &["new", &other]);
    assert_eq!(ws.view_log(), [INCREMENTAL]);
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    ws.assert_disk_is_view("product");
}

/// `jj layer-add ../ws2 --from .` in `ws`; return its stderr. The helpers
/// then use `ws2`.
fn add_from(ws: &Ws) -> String {
    let err = stderr_of(ws, &["layer-add", "../ws2", "--from", "."]);
    ws.name.set("ws2");
    err
}

fn commit_id(ws: &Ws, rev: &str) -> String {
    ws.ok(
        &ws.dir(),
        &["log", "--no-graph", "-r", rev, "-T", "commit_id"],
    )
}

/// `layer-add --from` clones only on macOS (APFS); elsewhere it falls back
/// to a normal check-out with the same result.
const CLONES: bool = cfg!(target_os = "macos");

#[test]
fn layer_add_from_clones_a_clean_workspace() {
    let ws = Ws::new("product");
    let out = ws.jj(
        &ws.dir(),
        &["layer-add", "../ws2", "platform", "--from", "."],
    );
    assert!(
        !out.status.success(),
        "a layer that differs from the source"
    );
    let err = add_from(&ws);
    assert_eq!(err.contains("(cloned "), CLONES, "{err}");
    let status = ws.ok(&ws.dir(), &["status"]);
    assert!(
        status.contains("The working copy has no changes"),
        "{status}"
    );
    assert_eq!(commit_id(&ws, "@-"), commit_id(&ws, "main"));
    ws.assert_disk_is_view("product");
    // jj tracks the cloned files.
    ws.write("product/main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    ws.name.set("ws");
    assert!(ws.summary().is_empty());
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
}

#[test]
fn layer_add_from_a_source_with_changes_checks_out() {
    let ws = Ws::new("product");
    ws.write("product/main.txt", "v2");
    let err = add_from(&ws);
    assert!(err.contains("no clone: the source @ has changes"), "{err}");
    assert!(ws.summary().is_empty());
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_add_from_a_source_with_refused_edits_checks_out() {
    let ws = Ws::new("product");
    ws.write("core/conf.d/10-core.conf", "core=2");
    let err = add_from(&ws);
    assert!(
        err.contains("no clone: the source has refused edits"),
        "{err}"
    );
    assert!(ws.summary().is_empty());
    assert_eq!(ws.read("core/conf.d/10-core.conf").unwrap(), "core=1");
    ws.assert_disk_is_view("product");
}

#[test]
fn chmod_of_an_override_with_the_lower_content_keeps_the_override() {
    use std::os::unix::fs::PermissionsExt;
    let ws = Ws::new("product");
    let path = "core/conf.d/10-core.conf";
    ws.ok(&ws.dir(), &["layer-override", path]);
    // The override has the lower content. A mode change alone is not an
    // edit back to the lower file: the override stays, with the new mode.
    let p = ws.dir().join(path);
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        ws.summary(),
        [
            "M product/.layer/contrib.toml",
            "A product/.layer/tree/core/conf.d/10-core.conf"
        ]
    );
    let mode = fs::metadata(&p).unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111);
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_add_from_keeps_the_sparse_patterns() {
    // Clean source: a clone. Source with changes: a check-out. Both copy
    // the sparse patterns of the source, as `jj workspace add` does.
    for changes in [false, true] {
        let ws = Ws::new("product");
        ws.ok(&ws.dir(), &["sparse", "set", "--clear", "--add", "product"]);
        if changes {
            ws.write("product/main.txt", "v2");
        }
        let err = add_from(&ws);
        assert_eq!(err.contains("(cloned "), CLONES && !changes, "{err}");
        assert_eq!(ws.ok(&ws.dir(), &["sparse", "list"]), "product\n");
        let files: Vec<String> = ws.files().into_keys().collect();
        assert_eq!(files, ["product/LAYER.toml", "product/main.txt"]);
    }
}

const PARALLEL: &str = "checkout parallel: ";

/// `jj layer-add ../<name> product` in `mono`, with `JJ_LAYER_VIEW_LOG`
/// cleared. The helpers then use `<name>`.
fn add_ws(ws: &Ws, name: &'static str) {
    ws.ok(&ws.mono(), &["layer-add", &format!("../{name}"), "product"]);
    ws.name.set(name);
    ws.view_log();
}

fn logged(ws: &Ws, line: &str) -> bool {
    let log = ws.view_log();
    let found = log.iter().any(|l| l.starts_with(line));
    if !found {
        eprintln!("view log: {log:?}");
    }
    found
}

#[test]
fn first_check_out_writes_the_view_in_parallel() {
    let ws = Ws::new("product");
    add_ws(&ws, "ws2");
    // JJ_LAYER_VERIFY_VIEW=1: jj's own snapshot of the disk is the view.
    ws.ok(&ws.dir(), &["new", "main"]);
    assert!(logged(&ws, PARALLEL));
    let status = ws.ok(&ws.dir(), &["status"]);
    assert!(
        status.contains("The working copy has no changes"),
        "{status}"
    );
    assert!(!ws.dir().join(".jj/working_copy/parallel_checkout").exists());
    ws.assert_disk_is_view("product");
    // jj tracks the written files.
    ws.write("product/main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
}

#[test]
fn parallel_check_out_keeps_modes_and_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let ws = Ws::new("product");
    let mono = ws.mono();
    ws.ok(&mono, &["new", "main", "-m", "modes"]);
    let run = mono.join("product/run.sh");
    fs::write(&run, "echo hi\n").unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("main.txt", mono.join("product/link")).unwrap();
    let modes = ws.id(&mono, "@");
    ws.ok(&mono, &["new"]);
    add_ws(&ws, "ws2");
    ws.ok(&ws.dir(), &["new", &modes]);
    assert!(logged(&ws, PARALLEL));
    let mode = |p: &str| {
        let m = fs::metadata(ws.dir().join(p)).unwrap();
        m.permissions().mode() & 0o777
    };
    assert_eq!(mode("product/run.sh"), 0o755);
    assert_eq!(mode("product/main.txt"), 0o644);
    let link = ws.dir().join("product/link");
    assert!(link.symlink_metadata().unwrap().is_symlink());
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("main.txt"));
    assert!(ws.summary().is_empty());
}

#[test]
fn conflicted_view_falls_back_to_the_jj_check_out() {
    let ws = Ws::new("product");
    let b = ws.conflict(&[("product/main.txt", "main A", "main B")]);
    add_ws(&ws, "ws2");
    ws.ok(&ws.dir(), &["new", &b]);
    assert!(logged(&ws, "checkout jj: the view has a conflict"));
    assert!(ws.read("product/main.txt").unwrap().contains("<<<<<<<"));
    assert_eq!(ws.conflicts(), ["product/main.txt"]);
}

#[test]
fn parallel_check_out_never_writes_over_a_file() {
    let ws = Ws::new("product");
    add_ws(&ws, "ws2");
    // An ignored file: the snapshot before the check-out leaves it alone.
    let info = ws.tmp.path().join("mono/.jj/repo/store/git/info");
    fs::create_dir_all(&info).unwrap();
    fs::write(info.join("exclude"), "/product/main.txt\n").unwrap();
    ws.write("product/main.txt", "mine");
    ws.ok(&ws.dir(), &["new", "main"]);
    assert!(logged(&ws, "checkout jj: the directory has files"));
    assert_eq!(ws.read("product/main.txt").unwrap(), "mine");
    assert_eq!(ws.read("core/conf.d/20-product.conf").unwrap(), "product=1");
}

/// Two view files whose names differ only in case. On a file system that
/// ignores case (APFS by default), the second write fails: the parallel
/// path removes what it wrote and jj's check-out runs.
#[test]
fn failed_parallel_write_cleans_up_and_falls_back() {
    let ws = Ws::new("product");
    let fixture = ws.tmp.path().join("fixture");
    let file = |p: &str| format!("M 100644 inline {p}\ndata 3\n{}\n\n", &p[8..10]);
    let script = format!(
        "commit refs/heads/case\ncommitter t <t@example.invalid> 1767398400 +0000\ndata 4\ncase\n\
         from refs/heads/main\n{}{}",
        file("product/Ab.txt"),
        file("product/ab.txt")
    );
    let mut child = Command::new("git")
        // Else git folds the two names into one on such a file system.
        .args([
            "-C",
            fixture.to_str().unwrap(),
            "-c",
            "core.ignorecase=false",
        ])
        .args(["fast-import", "--quiet"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write as _;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    ws.ok(&ws.mono(), &["git", "fetch"]);
    add_ws(&ws, "ws2");
    ws.ok(&ws.dir(), &["new", "case@origin"]);
    let log = ws.view_log();
    let fell_back = log.iter().any(|l| l.starts_with("checkout jj: write: "));
    assert!(
        fell_back || log.iter().any(|l| l.starts_with(PARALLEL)),
        "{log:?}"
    );
    assert!(!ws.dir().join(".jj/working_copy/parallel_checkout").exists());
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
    if !fell_back {
        ws.assert_disk_is_view("product");
    }
}

#[test]
fn one_thread_uses_the_jj_check_out() {
    let ws = Ws::new("product");
    add_ws(&ws, "ws2");
    let out = Command::new(bin())
        .current_dir(ws.dir())
        .args(["new", "main"])
        .env("JJ_CONFIG", ws.tmp.path().join("jj.toml"))
        .env("JJ_LAYER_VIEW_LOG", ws.tmp.path().join("view.log"))
        .env("JJ_LAYER_CHECKOUT_THREADS", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(logged(&ws, "checkout jj: 1 thread"));
    ws.assert_disk_is_view("product");
    assert!(ws.summary().is_empty());
}

const CORE_CONF: &str = "core/conf.d/10-core.conf";
const PLATFORM_RW: &str = "include  = [\"core\"]\nowners   = [\"@platform-team\"]";

/// After a refused edit at `CORE_CONF`, `@` makes `core` writable. The
/// refused file must not reach a commit, on each later snapshot.
fn assert_refused_edit_stays_out(ws: &Ws) {
    for _ in 0..2 {
        assert_eq!(ws.summary(), ["M platform/LAYER.toml"]);
        assert_eq!(ws.show(CORE_CONF), "core=1");
    }
}

#[test]
fn refused_edit_stays_refused_after_a_layer_toml_edit_in_the_view() {
    let ws = Ws::new("product");
    ws.write(CORE_CONF, "core=2");
    assert!(stderr_of(&ws, &["status"]).contains(B4_WARNING));
    // `platform` is writable in this view: its `LAYER.toml` edit lands and
    // makes `core` writable.
    ws.write("platform/LAYER.toml", PLATFORM_RW);
    let err = stderr_of(&ws, &["status"]);
    assert!(err.contains(B4_WARNING), "{err}");
    // The refused file did not change: it stays out of the commit, with a
    // note that the rules allow it now.
    let err = stderr_of(&ws, &["status"]);
    assert!(
        err.contains(&format!("  E9 {CORE_CONF}: {NOW_ALLOWED}\n")),
        "{err}"
    );
    assert_refused_edit_stays_out(&ws);
    assert_eq!(ws.read(CORE_CONF).unwrap(), "core=2");
    // An edit after the warning is a new decision: it lands.
    ws.write(CORE_CONF, "core=3");
    assert_eq!(stderr_of(&ws, &["status"]), "");
    assert_eq!(
        ws.summary(),
        [format!("M {CORE_CONF}"), "M platform/LAYER.toml".into()]
    );
    assert_eq!(ws.show(CORE_CONF), "core=3");
    ws.assert_disk_is_view("product");
}

const NOW_ALLOWED: &str = "refused before, and the file did not change since. The rules allow \
     the edit now: edit the file again to commit it, or run `jj layer-restore`";

#[test]
fn refused_edit_stays_refused_until_layer_restore() {
    let ws = Ws::new("product");
    ws.write(CORE_CONF, "core=2");
    ws.write("platform/LAYER.toml", PLATFORM_RW);
    assert!(stderr_of(&ws, &["status"]).contains(B4_WARNING));
    assert!(stderr_of(&ws, &["status"]).contains(NOW_ALLOWED));
    let err = stderr_of(&ws, &["layer-restore"]);
    assert!(err.contains(&format!("Restored {CORE_CONF}")), "{err}");
    assert_eq!(stderr_of(&ws, &["status"]), "");
    // The same content again, after the restore: a new edit, so it lands.
    ws.write(CORE_CONF, "core=2");
    assert_eq!(stderr_of(&ws, &["status"]), "");
    assert_eq!(ws.show(CORE_CONF), "core=2");
    ws.assert_disk_is_view("product");
}

#[test]
fn refused_edit_does_not_land_after_a_layer_toml_change_from_a_full_workspace() {
    let ws = Ws::new("product");
    ws.write(CORE_CONF, "core=2");
    assert!(stderr_of(&ws, &["status"]).contains(B4_WARNING));
    // `mono` makes `core` writable in the `@` of the layer workspace.
    let commit = ws.ok(
        &ws.dir(),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    let mono = ws.mono();
    ws.ok(&mono, &["edit", &commit]);
    fs::write(mono.join("platform/LAYER.toml"), PLATFORM_RW).unwrap();
    ws.ok(&mono, &["status"]);
    ws.ok(&mono, &["new", "main"]);
    // The update snapshots with the old rules, then checks out: the view
    // replaces the refused file, and a copy stays.
    let err = stderr_of(&ws, &["workspace", "update-stale"]);
    assert!(err.contains(B4_WARNING), "{err}");
    assert!(err.contains("replaced refused edits"), "{err}");
    assert_eq!(stderr_of(&ws, &["status"]), "");
    assert_refused_edit_stays_out(&ws);
    assert_eq!(ws.read(CORE_CONF).unwrap(), "core=1");
    let copy = ws.dir().join(".jj/working_copy/refused").join(CORE_CONF);
    assert_eq!(fs::read_to_string(copy).unwrap(), "core=2\n");
    ws.assert_disk_is_view("product");
}

#[test]
fn refused_edit_does_not_land_after_jj_edit_to_a_wider_closure() {
    let ws = Ws::new("product");
    let rw = ws.commit_on_main("core writable", &[("platform/LAYER.toml", PLATFORM_RW)]);
    ws.ok(&ws.mono(), &["new", "main"]);
    ws.write(CORE_CONF, "core=2");
    assert!(stderr_of(&ws, &["status"]).contains(B4_WARNING));
    let err = stderr_of(&ws, &["edit", &rw]);
    assert!(err.contains("replaced refused edits"), "{err}");
    assert_eq!(stderr_of(&ws, &["status"]), "");
    assert_refused_edit_stays_out(&ws);
    assert_eq!(ws.read(CORE_CONF).unwrap(), "core=1");
    let copy = ws.dir().join(".jj/working_copy/refused").join(CORE_CONF);
    assert_eq!(fs::read_to_string(copy).unwrap(), "core=2\n");
    ws.assert_disk_is_view("product");
}

// `jj layer-switch` and the layer in the operation log (docs/jj.md §5,
// item 4).

impl Ws {
    /// `layer` and `remap` lines of `layer_state` in the current workspace.
    fn state(&self) -> (String, bool) {
        let text = fs::read_to_string(self.dir().join(".jj/working_copy/layer_state")).unwrap();
        let get = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{k} ")))
                .unwrap()
                .to_string()
        };
        (get("layer"), get("remap") == "true")
    }

    /// The current operation ID.
    fn op(&self) -> String {
        self.ok(
            &self.dir(),
            &["op", "log", "--no-graph", "-n1", "-T", "id ++ \"\\n\""],
        )
        .trim()
        .to_string()
    }

    /// The disk shows `layer` and `layer_state` agrees.
    fn assert_shows(&self, layer: &str, remap: bool) {
        assert_eq!(self.state(), (layer.to_string(), remap));
        if remap {
            self.assert_disk_is_remapped_view(layer);
        } else {
            self.assert_disk_is_view(layer);
        }
    }

    /// An edit of the product slot fill: `product` maps it to its
    /// contribution, `platform` (core is read-only) refuses it.
    fn assert_edits_map_as_product(&self) {
        self.write("core/branding/logo.txt", "new logo");
        assert_eq!(
            self.summary(),
            ["M product/.layer/tree/core/branding/logo.txt"]
        );
    }
}

#[test]
fn layer_switch_and_undo_bring_back_the_old_layer() {
    let ws = Ws::new("product");
    let before = ws.id(&ws.dir(), "@");
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    ws.assert_shows("platform", false);
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "default logo");
    // Same change, new commit: the operation changes the view.
    assert_eq!(ws.id(&ws.dir(), "@"), before);
    assert!(ws.summary().is_empty());
    let attrs = ws.ok(
        &ws.dir(),
        &["op", "log", "--no-graph", "-n1", "-T", "attributes"],
    );
    assert!(attrs.contains("jj-layer:ws"), "{attrs}");
    assert!(attrs.contains("remap=false layer=platform"), "{attrs}");
    // core is read-only in the platform view.
    ws.write("core/branding/logo.txt", "new logo");
    assert!(stderr_of(&ws, &["status"]).contains("refused"));
    ws.ok(&ws.dir(), &["layer-restore"]);

    ws.ok(&ws.dir(), &["undo"]);
    ws.assert_shows("product", false);
    assert_eq!(ws.read("core/branding/logo.txt").unwrap(), "product logo");
    ws.ok(&ws.dir(), &["redo"]);
    ws.assert_shows("platform", false);
    ws.ok(&ws.dir(), &["undo"]);
    ws.assert_shows("product", false);
    ws.assert_edits_map_as_product();
}

/// The same switch again after `jj undo`, in the same second: the rewrite
/// of `@` must not give the hidden commit of the first switch.
/// `JJ_TIMESTAMP` makes the second the same on each machine.
#[test]
fn layer_switch_again_after_undo_in_the_same_second() {
    let ws = Ws::new("product");
    let ts = [("JJ_TIMESTAMP", "2030-01-01T00:00:00Z".to_string())];
    let jj = |args: &[&str]| {
        let out = ws.jj_env(&ws.dir(), args, &ts);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "jj {args:?}: {err}");
    };
    let before = ws.id(&ws.dir(), "@");
    for _ in 0..3 {
        jj(&["layer-switch", "platform"]);
        ws.assert_shows("platform", false);
        jj(&["undo"]);
        ws.assert_shows("product", false);
    }
    jj(&["redo"]);
    ws.assert_shows("platform", false);
    assert_eq!(ws.id(&ws.dir(), "@"), before);
}

#[test]
fn op_restore_brings_back_the_layer_of_the_operation() {
    let ws = Ws::new("product");
    let start = ws.op();
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let on_platform = ws.op();
    ws.ok(&ws.dir(), &["layer-switch", "product", "--remap"]);
    ws.assert_shows("product", true);
    assert_eq!(ws.read("main.txt").unwrap(), "product main");

    ws.ok(&ws.dir(), &["op", "restore", &on_platform]);
    ws.assert_shows("platform", false);
    ws.ok(&ws.dir(), &["op", "restore", &start]);
    ws.assert_shows("product", false);
    ws.assert_edits_map_as_product();
}

#[test]
fn layer_switch_toggles_remap() {
    let ws = Ws::new("product");
    ws.ok(&ws.dir(), &["layer-switch", "product", "--remap"]);
    ws.assert_shows("product", true);
    assert!(!ws.dir().join("product").exists());
    ws.write("main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    // No flag keeps the remap choice.
    let err = stderr_of(&ws, &["layer-switch", "product"]);
    assert!(err.contains("Nothing changed."), "{err}");
    ws.ok(&ws.dir(), &["layer-switch", "product", "--no-remap"]);
    ws.assert_shows("product", false);
    assert_eq!(ws.read("product/main.txt").unwrap(), "v2");
    ws.ok(&ws.dir(), &["undo"]);
    ws.assert_shows("product", true);
}

#[test]
fn layer_switch_refusals() {
    let ws = Ws::new("product");
    let out = ws.jj(&ws.dir(), &["layer-switch", "nope"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown layer nope"), "{err}");
    ws.write("core/conf.d/10-core.conf", "core=2");
    let out = ws.jj(&ws.dir(), &["layer-switch", "platform"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("refused edits"), "{err}");
    assert_eq!(ws.state(), ("product".to_string(), false));
}

#[test]
fn layers_of_two_workspaces_are_separate() {
    let ws = Ws::new("product");
    ws.ok(&ws.mono(), &["layer-add", "../ws2", "platform"]);
    ws.name.set("ws2");
    ws.ok(&ws.dir(), &["new", "main"]);
    ws.assert_shows("platform", false);
    let before_switch = ws.op();

    // A switch and its undo in ws do not touch ws2, and the reverse.
    ws.name.set("ws");
    ws.ok(&ws.dir(), &["layer-switch", "core"]);
    ws.assert_shows("core", false);
    ws.name.set("ws2");
    assert!(ws.summary().is_empty());
    ws.assert_shows("platform", false);
    ws.name.set("ws");
    ws.ok(&ws.dir(), &["undo"]);
    ws.assert_shows("product", false);
    ws.name.set("ws2");
    ws.write("platform/server.txt", "v2");
    assert_eq!(ws.summary(), ["M platform/server.txt"]);
    ws.ok(&ws.dir(), &["layer-switch", "platform/web"]);
    ws.assert_shows("platform/web", false);
    ws.name.set("ws");
    assert!(ws.summary().is_empty());
    ws.assert_shows("product", false);

    // An `op restore` in ws2 restores the layer of ws too. ws picks it up
    // at its next command.
    ws.name.set("ws");
    ws.ok(&ws.dir(), &["layer-switch", "core"]);
    ws.name.set("ws2");
    ws.ok(&ws.dir(), &["op", "restore", &before_switch]);
    ws.assert_shows("platform", false);
    ws.name.set("ws");
    assert!(ws.summary().is_empty());
    ws.assert_shows("product", false);
}

#[test]
fn concurrent_operation_keeps_the_switched_layer() {
    let ws = Ws::new("product");
    let start = ws.op();
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    // A sibling of the switch: the next command merges the two.
    ws.ok(
        &ws.mono(),
        &["--at-op", &start, "new", "main", "-m", "concurrent"],
    );
    assert!(ws.summary().is_empty());
    let parents = ws.ok(
        &ws.dir(),
        &["op", "log", "--no-graph", "-n1", "-T", "parents.len()"],
    );
    assert_eq!(parents.trim(), "2", "the head is a merge");
    ws.assert_shows("platform", false);
    ws.ok(&ws.dir(), &["layer-switch", "product"]);
    ws.assert_shows("product", false);
}

#[test]
fn walk_follows_a_workspace_rename() {
    let ws = Ws::new("product");
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let switch = ws.op();
    ws.ok(&ws.dir(), &["workspace", "rename", "ws2"]);
    ws.assert_shows("platform", false);
    // The undo goes back to the rename. The attribute before it has the
    // old name.
    ws.ok(&ws.dir(), &["layer-switch", "core"]);
    ws.ok(&ws.dir(), &["undo"]);
    ws.assert_shows("platform", false);
    // The reverted switch has the old name too.
    ws.ok(&ws.dir(), &["op", "revert", &switch]);
    ws.assert_shows("product", false);
    ws.assert_edits_map_as_product();
}

#[test]
fn undo_of_a_rename_leaves_the_working_copy() {
    // jj 0.48: after an undo of `jj workspace rename`, the view has no
    // workspace with the new name, so jj does not touch the working copy
    // (also with jj's own working copy). A redo brings it back.
    let ws = Ws::new("product");
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    ws.ok(&ws.dir(), &["workspace", "rename", "ws2"]);
    let err = stderr_of(&ws, &["undo", "--allow-cross-workspace"]);
    assert!(err.contains("no longer exists"), "{err}");
    assert_eq!(ws.state(), ("platform".to_string(), false));
    ws.ok(&ws.dir(), &["redo"]);
    ws.assert_shows("platform", false);
}

#[test]
fn op_revert_of_a_switch_brings_back_the_old_layer() {
    let ws = Ws::new("product");
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let switch = ws.op();
    ws.ok(&ws.dir(), &["op", "revert", &switch]);
    ws.assert_shows("product", false);
    ws.assert_edits_map_as_product();
}

#[test]
fn op_revert_of_an_unrelated_operation_keeps_the_layer() {
    let ws = Ws::new("product");
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let first = ws.op();
    ws.ok(&ws.mono(), &["new", "main", "-m", "unrelated"]);
    let unrelated = ws.op();
    ws.ok(&ws.dir(), &["op", "revert", &unrelated]);
    ws.assert_shows("platform", false);
    // A switch that a later switch replaced: the later one stays.
    ws.ok(&ws.dir(), &["layer-switch", "core"]);
    ws.ok(&ws.dir(), &["op", "revert", &first]);
    ws.assert_shows("core", false);
}

#[test]
fn op_restore_what_selects_the_layer() {
    let ws = Ws::new("product");
    let start = ws.op();
    // A remote-tracking change, so that a restore of only that part
    // writes an operation.
    ws.ok(
        &ws.dir(),
        &["bookmark", "untrack", "main", "--remote", "origin"],
    );
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let switch = ws.op();
    ws.ok(
        &ws.dir(),
        &["op", "restore", "--what", "remote-tracking", &start],
    );
    assert_ne!(ws.op(), switch, "the restore wrote an operation");
    ws.assert_shows("platform", false);
    ws.ok(&ws.dir(), &["op", "restore", "--what", "repo", &start]);
    ws.assert_shows("product", false);
}

#[test]
fn op_revert_what_moves_the_layer_with_at() {
    let ws = Ws::new("product");
    let start = ws.op();
    ws.ok(
        &ws.dir(),
        &["bookmark", "untrack", "main", "--remote", "origin"],
    );
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let switched = commit_id(&ws, "@");
    // This restore changes both parts: `@` (with the layer) and the
    // tracking.
    ws.ok(&ws.dir(), &["op", "restore", &start]);
    let restore = ws.op();
    ws.assert_shows("product", false);
    // jj 0.48 puts back `@` also for `--what remote-tracking`: the merge
    // of the operation's rewrites moves it. The layer moves with `@`.
    ws.ok(
        &ws.dir(),
        &["op", "revert", "--what", "remote-tracking", &restore],
    );
    assert_eq!(commit_id(&ws, "@"), switched);
    ws.assert_shows("platform", false);
    ws.ok(&ws.dir(), &["undo"]);
    ws.assert_shows("product", false);
    ws.ok(&ws.dir(), &["op", "revert", "--what", "repo", &restore]);
    assert_eq!(commit_id(&ws, "@"), switched);
    ws.assert_shows("platform", false);
}

// The operation descriptions that the walk reads (src/op_desc.rs). A jj
// bump that changes one fails this test.
#[path = "../src/op_desc.rs"]
mod op_desc;

#[test]
fn op_descriptions_match_jj() {
    use op_desc::{OpDesc, PATTERNS, parse};
    let ws = Ws::new("product");
    let last = |ws: &Ws| {
        ws.ok(
            &ws.dir(),
            &["op", "log", "--no-graph", "-n1", "-T", "description"],
        )
    };
    let mut seen = Vec::new();
    let mut check = |desc: &str, want: OpDesc| {
        assert_eq!(parse(desc), want, "{desc:?}");
        let (prefix, _) = PATTERNS.iter().find(|(p, _)| desc.starts_with(p)).unwrap();
        seen.push(*prefix);
    };

    let log = ws.ok(
        &ws.mono(),
        &["op", "log", "--no-graph", "-T", "description ++ \"\\n\""],
    );
    let add = log
        .lines()
        .find(|l| l.starts_with("add workspace"))
        .unwrap();
    check(add, OpDesc::AddWorkspace("ws"));

    let start = ws.op();
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let switch = ws.op();
    ws.ok(&ws.dir(), &["undo"]);
    check(&last(&ws), OpDesc::Undo(&start));
    ws.ok(&ws.dir(), &["redo"]);
    check(&last(&ws), OpDesc::Redo(&switch));
    ws.ok(&ws.dir(), &["op", "restore", &start]);
    check(&last(&ws), OpDesc::Restore(&start));
    ws.ok(&ws.dir(), &["op", "revert", &switch]);
    check(&last(&ws), OpDesc::Revert(&switch));
    ws.ok(&ws.dir(), &["workspace", "rename", "ws2"]);
    check(&last(&ws), OpDesc::Rename);

    for (prefix, _) in PATTERNS {
        assert!(seen.contains(&prefix), "no jj command checks {prefix:?}");
    }
}

const CONFIG: &str = "core/config.yaml";
const CONFIG_TREE: &str = "product/.layer/tree/core/config.yaml";
const PRODUCT_CONFIG: &str = "log: debug\nworkers: 4\nport: 8080";
const W1_PRODUCT: &str = "W1 product core/config.yaml";

/// product overrides `core/config.yaml` (`log: debug`) in a commit. Then
/// a commit of the full workspace sets the platform override (the
/// middle layer) to `platform`, and `@` of the layer workspace moves on
/// top. The override of product is then stale.
fn stale_product_override(ws: &Ws, platform: &str) {
    ws.ok(&ws.dir(), &["layer-override", CONFIG]);
    ws.write(CONFIG, PRODUCT_CONFIG);
    ws.ok(&ws.dir(), &["commit", "-m", "product override"]);
    let product = ws.id(&ws.dir(), "@-");
    let mono = ws.mono();
    ws.ok(&mono, &["new", &product, "-m", "platform change"]);
    fs::write(
        mono.join("platform/.layer/tree/core/config.yaml"),
        format!("{platform}\n"),
    )
    .unwrap();
    let mid = ws.id(&mono, "@");
    ws.ok(&mono, &["new"]);
    ws.ok(&ws.dir(), &["new", &mid]);
    assert_eq!(ws.check(), [W1, W1_PRODUCT]);
}

/// The record of product follows the platform override of `@`.
fn assert_product_record_is_fresh(ws: &Ws) {
    let (repo, _) = ws.repo();
    let base = &repo.files["platform/.layer/tree/core/config.yaml"];
    let contrib = ws.show("product/.layer/contrib.toml");
    let rec = format!("[[override]]\npath = \"{CONFIG}\"\nfrom = \"platform\"\nbase = \"{base}\"");
    assert!(contrib.starts_with(&rec), "{contrib}");
}

#[test]
fn layer_rebase_merges_a_middle_layer_change() {
    let ws = Ws::new("product");
    stale_product_override(&ws, "log: json\nworkers: 4\nport: 7070");
    let out = ws.jj(&ws.dir(), &["layer-rebase"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(status.contains("merged\tcore/config.yaml"), "{status}");
    assert_eq!(
        ws.summary(),
        ["M product/.layer/contrib.toml", &format!("M {CONFIG_TREE}"),]
    );
    assert_eq!(ws.show(CONFIG_TREE), "log: debug\nworkers: 4\nport: 7070");
    assert_product_record_is_fresh(&ws);
    // Only the old record of platform stays stale.
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_view("product");
    // One operation: `jj undo` brings back the stale override.
    ws.ok(&ws.dir(), &["undo"]);
    assert_eq!(ws.check(), [W1, W1_PRODUCT]);
    assert_eq!(ws.read(CONFIG).unwrap(), PRODUCT_CONFIG);
}

#[test]
fn layer_rebase_conflict_is_a_jj_conflict_and_resolves_in_the_view() {
    let ws = Ws::new("product");
    stale_product_override(&ws, "log: warn\nworkers: 4\nport: 8080");
    let out = ws.jj(&ws.dir(), &["layer-rebase", CONFIG]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(
        status.contains(
            "E7\tproduct\tcore/config.yaml\tconflict: resolve the conflict at core/config.yaml"
        ),
        "{status}"
    );
    // The commit has a jj conflict, not a file with markers.
    assert_eq!(ws.conflicts(), [CONFIG_TREE]);
    let text = ws.read(CONFIG).unwrap();
    assert!(text.contains("<<<<<<<"), "{text}");
    assert!(
        text.contains("log: debug") && text.contains("log: warn"),
        "{text}"
    );
    // The record follows platform already; the resolution lands as an
    // edit of the override.
    assert_product_record_is_fresh(&ws);
    ws.write(CONFIG, "log: warn+debug\nworkers: 4\nport: 8080");
    ws.summary();
    assert!(ws.conflicts().is_empty());
    assert_eq!(
        ws.show(CONFIG_TREE),
        "log: warn+debug\nworkers: 4\nport: 8080"
    );
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_view("product");
}

#[test]
fn remap_layer_rebase_takes_view_paths() {
    let ws = Ws::remapped("product");
    stale_product_override(&ws, "log: json\nworkers: 4\nport: 7070");
    // An own file of product maps to `product/main.txt`: no record there.
    let out = ws.jj(&ws.dir(), &["layer-rebase", "main.txt"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("product has no override or whiteout at product/main.txt"),
        "{err}"
    );
    let cwd = ws.dir().join("core");
    let out = ws.jj(&cwd, &["layer-rebase", "config.yaml"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(status.contains("merged\tcore/config.yaml"), "{status}");
    assert_eq!(ws.show(CONFIG_TREE), "log: debug\nworkers: 4\nport: 7070");
    assert_eq!(ws.check(), [W1]);
    ws.assert_disk_is_remapped_view("product");
}

#[test]
fn layer_rebase_refreshes_a_stale_whiteout_only_with_accept() {
    let ws = Ws::new("product");
    let mono = ws.mono();
    ws.ok(&mono, &["new", "main", "-m", "core change"]);
    fs::write(mono.join("core/legacy.txt"), "old feature v2\n").unwrap();
    let core = ws.id(&mono, "@");
    ws.ok(&mono, &["new"]);
    ws.ok(&ws.dir(), &["new", &core]);
    let stale = "W1 product core/legacy.txt";
    // The vault fixture layer overrides the same file, so it goes stale too.
    let vault = "W1 vault core/legacy.txt";
    assert_eq!(ws.check(), [W1, stale, vault]);
    // Without --accept: a warning that names the change, no rewrite.
    let out = ws.jj(&ws.dir(), &["layer-rebase", "core/legacy.txt"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(
        status.contains(
            "W1\tproduct\tcore/legacy.txt\tstale whiteout: the lower content changed from core "
        ),
        "{status}"
    );
    assert!(status.contains("Nothing to rebase."), "{status}");
    assert!(ws.summary().is_empty());
    // With --accept: only the record changes; the file stays hidden.
    let out = ws.jj(&ws.dir(), &["layer-rebase", "--accept", "core/legacy.txt"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(status.contains("accepted\tcore/legacy.txt"), "{status}");
    assert_eq!(ws.summary(), ["M product/.layer/contrib.toml"]);
    assert_eq!(ws.check(), [W1, vault]);
    assert_eq!(ws.read("core/legacy.txt"), None);
    ws.assert_disk_is_view("product");
}

#[test]
fn layer_diff_and_status_show_view_paths() {
    let ws = Ws::new("product");
    ws.write(CONF, "product=2");
    ws.write("core/conf.d/10-core.conf", "core=2");
    // The stock commands show the repo path of the drop-in.
    assert_eq!(ws.summary(), [format!("M {CONF_TREE}")]);
    let want = format!("M {CONF}\n");
    assert_eq!(ws.ok(&ws.dir(), &["layer-diff", "--summary"]), want);
    let git = ws.ok(&ws.dir(), &["layer-diff", "--git"]);
    assert!(
        git.contains(&format!("diff --git a/{CONF} b/{CONF}\n")) && git.contains("+product=2"),
        "{git}"
    );
    let stat = ws.ok(&ws.dir(), &["layer-diff", "--stat"]);
    assert!(
        stat.contains(CONF) && stat.contains("1 file changed"),
        "{stat}"
    );
    // A view path argument filters, relative to the current directory.
    let cwd = ws.dir().join("core");
    assert_eq!(
        ws.ok(&cwd, &["layer-diff", "--summary", "conf.d/20-product.conf"]),
        "M conf.d/20-product.conf\n"
    );
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--summary", "product"]),
        ""
    );
    let status = ws.ok(&ws.dir(), &["layer-status"]);
    assert!(status.starts_with("Layer view: product\n"), "{status}");
    assert!(
        status.contains(&format!("Working copy changes (view paths):\n{want}")),
        "{status}"
    );
    assert!(
        status.contains("Refused edits, not in @") && status.contains("M core/conf.d/10-core.conf"),
        "{status}"
    );
    // After `jj commit`, `-r` and `--from`/`--to` name the commits.
    ws.ok(&ws.dir(), &["layer-restore"]);
    ws.ok(&ws.dir(), &["commit", "-m", "drop-in"]);
    assert_eq!(ws.ok(&ws.dir(), &["layer-diff", "--summary"]), "");
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "-r", "@-", "--summary"]),
        want
    );
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--from", "@--", "--summary"]),
        want
    );
    let status = ws.ok(&ws.dir(), &["layer-status"]);
    assert!(status.contains("The view has no changes."), "{status}");
}

#[test]
fn remap_layer_diff_shows_own_files_at_the_root() {
    let ws = Ws::remapped("product");
    ws.write("main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--summary"]),
        "M main.txt\n"
    );
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--summary", "main.txt"]),
        "M main.txt\n"
    );
    let status = ws.ok(&ws.dir(), &["layer-status"]);
    assert!(
        status.starts_with("Layer view: product, remapped\n"),
        "{status}"
    );
    assert!(status.contains("\nM main.txt\n"), "{status}");
}

#[test]
fn layer_status_labels_a_conflicted_file() {
    let ws = Ws::new("product");
    let b = ws.conflict(&[(CONF_TREE, "product=A", "product=B")]);
    ws.ok(&ws.dir(), &["new", &b]);
    let status = ws.ok(&ws.dir(), &["layer-status"]);
    assert!(
        status.contains(&format!(
            "There are unresolved conflicts at these view paths:\n{CONF}"
        )),
        "{status}"
    );
    assert!(status.contains("2-sided conflict"), "{status}");
    assert!(!status.contains(CONF_TREE), "{status}");
    // The diff of the conflicted commit shows the view path too.
    let diff = ws.ok(&ws.dir(), &["layer-diff", "-r", &b, "--summary"]);
    assert_eq!(diff, format!("M {CONF}\n"));
}

#[test]
fn remap_layer_commands_take_directory_paths() {
    let ws = Ws::remapped("product");
    stale_product_override(&ws, "log: json\nworkers: 4\nport: 7070");
    // The directory of an included layer maps to itself.
    let out = ws.jj(&ws.dir(), &["layer-rebase", "core"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(status.contains("merged\tcore/config.yaml"), "{status}");
    assert_eq!(ws.check(), [W1]);
    // The root of the view means all contributions.
    let out = ws.jj(&ws.dir(), &["layer-rebase", "."]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(status.contains("Nothing to rebase."), "{status}");
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--summary", "core"]),
        format!("M {CONFIG}\n")
    );
    ws.write("core/conf.d/10-core.conf", "core=2");
    let err = stderr_of(&ws, &["layer-restore", "core"]);
    assert!(err.contains("Restored core/conf.d/10-core.conf"), "{err}");
    // A directory is no file to override, but the remap maps it.
    for op in ["layer-override", "layer-whiteout"] {
        let out = ws.jj(&ws.dir(), &[op, "platform"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(!err.contains("no repo path"), "{op}: {err}");
    }
    ws.assert_disk_is_remapped_view("product");
}

/// Stderr of a command that fails with a user error.
fn error_of(ws: &Ws, args: &[&str]) -> String {
    let out = ws.jj(&ws.dir(), args);
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "jj {args:?}: {err}");
    err
}

const PLATFORM_CONFIG: &str = "log: json\nworkers: 4\nport: 8080\n";

#[test]
fn layer_file_show_prints_the_view() {
    let ws = Ws::new("product");
    let show = |cwd: &Path, args: &[&str]| ws.ok(cwd, &[&["layer-file-show"][..], args].concat());
    // The override of platform, the slot fill and the drop-in of product.
    assert_eq!(show(&ws.dir(), &[CONFIG]), PLATFORM_CONFIG);
    assert_eq!(
        show(&ws.dir(), &["core/branding/logo.txt"]),
        "product logo\n"
    );
    assert_eq!(
        show(&ws.dir().join("core"), &["config.yaml"]),
        PLATFORM_CONFIG
    );
    // A directory prints each file of the view in it.
    assert_eq!(show(&ws.dir(), &["core/conf.d"]), "core=1\nproduct=1\n");
    // A whited-out file is not in the view.
    let err = error_of(&ws, &["layer-file-show", "core/legacy.txt"]);
    assert!(
        err.contains(
            "core/legacy.txt is not in the view of layer product: layer product whites it out"
        ),
        "{err}"
    );
    let err = error_of(&ws, &["layer-file-show", "nope.txt"]);
    assert!(
        err.contains("No such path in the view of layer product: nope.txt"),
        "{err}"
    );
    // An override of product shows its content; `-r` names the commit.
    ws.ok(&ws.dir(), &["layer-override", CONFIG]);
    ws.write(CONFIG, PRODUCT_CONFIG);
    ws.ok(&ws.dir(), &["commit", "-m", "product override"]);
    assert_eq!(
        show(&ws.dir(), &["-r", "@-", CONFIG]),
        format!("{PRODUCT_CONFIG}\n")
    );
    assert_eq!(show(&ws.dir(), &["-r", "@--", CONFIG]), PLATFORM_CONFIG);
}

#[test]
fn remap_layer_file_show_takes_view_paths() {
    let ws = Ws::remapped("product");
    let show = |p: &str| ws.ok(&ws.dir(), &["layer-file-show", p]);
    assert_eq!(show("main.txt"), "product main\n");
    assert_eq!(show(CONFIG), PLATFORM_CONFIG);
    let err = error_of(&ws, &["layer-file-show", "product/main.txt"]);
    assert!(
        err.contains("No such path in the view of layer product: product/main.txt"),
        "{err}"
    );
    let err = error_of(&ws, &["layer-file-show", "core/legacy.txt"]);
    assert!(err.contains("layer product whites it out"), "{err}");
}

#[test]
fn layer_file_show_materializes_a_conflict() {
    let ws = Ws::new("product");
    let b = ws.conflict(&[(CONF_TREE, "product=A", "product=B")]);
    // No check-out: the view of another commit.
    let text = ws.ok(&ws.dir(), &["layer-file-show", "-r", &b, CONF]);
    assert!(text.contains("<<<<<<<"), "{text}");
    assert!(
        text.contains("product=A") && text.contains("product=B"),
        "{text}"
    );
    assert!(!text.contains(CONF_TREE), "{text}");
}

/// Commits in the full workspace, one after the other.
fn commit_in_mono(ws: &Ws, commits: &[(&str, &str)]) {
    let mono = ws.mono();
    for (path, msg) in commits {
        let p = mono.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "changed\n").unwrap();
        ws.ok(&mono, &["commit", "-m", msg]);
    }
}

const LOG_TEMPLATE: [&str; 3] = ["--no-graph", "-T", "description.first_line() ++ \"\\n\""];

#[test]
fn layer_log_takes_view_paths() {
    let ws = Ws::new("product");
    commit_in_mono(
        &ws,
        &[
            ("product/main.txt", "touch main"),
            (
                "platform/.layer/tree/core/config.yaml",
                "touch platform override",
            ),
            ("product/.layer/tree/core/config.yaml", "product override"),
        ],
    );
    let log = |cwd: &Path, paths: &[&str]| {
        let args = [&["layer-log"][..], &LOG_TEMPLATE, &["--"], paths].concat();
        ws.ok(cwd, &args)
    };
    // The owner's file and each contribution of the closure for the path.
    let config =
        "product override\ntouch platform override\ncore: change port\nfixture: initial layers\n";
    assert_eq!(log(&ws.dir(), &[CONFIG]), config);
    assert_eq!(log(&ws.dir().join("core"), &["config.yaml"]), config);
    assert_eq!(
        log(&ws.dir(), &["product/main.txt"]),
        "touch main\nfixture: initial layers\n"
    );
    let revset = ws.ok(&ws.dir(), &["layer-log", "--print-revset", "--", CONFIG]);
    assert!(
        revset.contains(&format!("root:\"{CONFIG}\""))
            && revset.contains("root:\"platform/.layer/tree/core/config.yaml\"")
            && revset.contains(&format!("root:\"{CONFIG_TREE}\"")),
        "{revset}"
    );
}

#[test]
fn remap_layer_log_takes_view_paths() {
    let ws = Ws::remapped("product");
    commit_in_mono(&ws, &[("product/main.txt", "touch main")]);
    let args = [&["layer-log"][..], &LOG_TEMPLATE, &["--", "main.txt"]].concat();
    assert_eq!(
        ws.ok(&ws.dir(), &args),
        "touch main\nfixture: initial layers\n"
    );
    // An included layer keeps its paths.
    let args = [&["layer-log"][..], &LOG_TEMPLATE, &["--", CONFIG]].concat();
    assert_eq!(
        ws.ok(&ws.dir(), &args),
        "core: change port\nfixture: initial layers\n"
    );
}

#[test]
fn remap_layer_log_root_means_the_whole_view() {
    let ws = Ws::remapped("product");
    commit_in_mono(
        &ws,
        &[
            ("product/main.txt", "touch main"),
            ("core/LICENSE", "touch core"),
        ],
    );
    let log = |cwd: &Path, rest: &[&str]| {
        let args = [&["layer-log"][..], &LOG_TEMPLATE, rest].concat();
        ws.ok(cwd, &args)
    };
    // The root is the closure, not the own directory of the layer: a
    // commit of the included `core` shows.
    let all = log(&ws.dir(), &[]);
    assert_eq!(
        all,
        "touch core\ntouch main\ncore: change port\nfixture: initial layers\n"
    );
    assert_eq!(log(&ws.dir(), &["--", "."]), all);
    assert_eq!(log(&ws.dir().join("core"), &["--", ".."]), all);
    assert_eq!(log(&ws.dir(), &["--", ".", "main.txt"]), all);
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-log", "--print-revset", "--", "."]),
        ws.ok(&ws.dir(), &["layer-log", "--print-revset"])
    );
}

#[test]
fn remap_view_root_means_the_whole_view_for_each_command() {
    let ws = Ws::remapped("product");
    // The fileset commands work on the view trees: `.` is the whole view.
    let shown = ws.ok(&ws.dir(), &["layer-file-show", "."]);
    assert!(
        shown.contains("product main") && shown.contains("web app") && shown.contains("core=1"),
        "{shown}"
    );
    ws.write("main.txt", "v2");
    ws.write("core/conf.d/10-core.conf", "core=2");
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--summary", "."]),
        "M main.txt\n"
    );
    let status = ws.ok(&ws.dir(), &["layer-status", "."]);
    assert!(status.contains("core/conf.d/10-core.conf"), "{status}");
    let err = stderr_of(&ws, &["layer-restore", "."]);
    assert!(err.contains("Restored core/conf.d/10-core.conf"), "{err}");
    // A root is no file to override or white out.
    for op in ["layer-override", "layer-whiteout"] {
        let err = error_of(&ws, &[op, "."]);
        assert!(
            err.contains(". is the root of the view, not a file: name a file"),
            "{op}: {err}"
        );
    }
    ws.assert_disk_is_remapped_view("product");
}

#[test]
fn layer_diff_shows_renames_at_view_paths() {
    let ws = Ws::new("product");
    // A drop-in of product moves: the repo path is under `.layer/tree/`.
    fs::rename(
        ws.dir().join(CONF),
        ws.dir().join("core/conf.d/30-product.conf"),
    )
    .unwrap();
    let want = "R core/conf.d/{20-product.conf => 30-product.conf}\n";
    assert_eq!(ws.ok(&ws.dir(), &["layer-diff", "--summary"]), want);
    let git = ws.ok(&ws.dir(), &["layer-diff", "--git"]);
    assert!(
        git.contains(
            "rename from core/conf.d/20-product.conf\nrename to core/conf.d/30-product.conf"
        ),
        "{git}"
    );
    let status = ws.ok(&ws.dir(), &["layer-status"]);
    assert!(status.contains(want), "{status}");
}

#[test]
fn remap_layer_diff_shows_renames_at_view_paths() {
    let ws = Ws::remapped("product");
    fs::rename(ws.dir().join("main.txt"), ws.dir().join("main2.txt")).unwrap();
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--summary"]),
        "R {main.txt => main2.txt}\n"
    );
}

#[test]
fn layer_commands_follow_layer_switch() {
    let ws = Ws::new("product");
    let logo = "core/branding/logo.txt";
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let status = ws.ok(&ws.dir(), &["layer-status"]);
    assert!(status.starts_with("Layer view: platform\n"), "{status}");
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-file-show", logo]),
        "default logo\n"
    );
    ws.ok(&ws.dir(), &["undo"]);
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-file-show", logo]),
        "product logo\n"
    );
    // After a switch to a remap, the commands take remapped view paths.
    stale_product_override(&ws, "log: json\nworkers: 4\nport: 7070");
    ws.ok(&ws.dir(), &["layer-switch", "product", "--remap"]);
    let status = ws.ok(&ws.dir(), &["layer-status"]);
    assert!(
        status.starts_with("Layer view: product, remapped\n"),
        "{status}"
    );
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-file-show", "main.txt"]),
        "product main\n"
    );
    let out = ws.jj(&ws.dir(), &["layer-rebase", "core"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(status.contains("merged\tcore/config.yaml"), "{status}");
    assert_eq!(ws.check(), [W1]);
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-diff", "--summary", "core"]),
        format!("M {CONFIG}\n")
    );
    ws.assert_disk_is_remapped_view("product");
}

#[test]
fn remap_layer_rebase_refuses_an_own_dir_that_holds_an_included_layer() {
    // `app` includes `app/lib/vendor`, a layer inside its own directory
    // `app/lib`. The remap shows `app/lib` at `lib`, but the vendor files
    // at `app/lib/vendor`: `layer-rebase lib` must not select them.
    let ws = Ws::new("product");
    let mono = ws.mono();
    ws.ok(&mono, &["new", "main", "-m", "nested layer"]);
    for (path, content) in [
        ("app/LAYER.toml", "include = [\"app/lib/vendor\"]"),
        ("app/lib/main.txt", "app main"),
        ("app/lib/vendor/LAYER.toml", "include = []"),
        ("app/lib/vendor/v.txt", "v1"),
    ] {
        fs::create_dir_all(mono.join(path).parent().unwrap()).unwrap();
        fs::write(mono.join(path), format!("{content}\n")).unwrap();
    }
    let nested = ws.id(&mono, "@");
    ws.ok(&mono, &["layer-add", "../ws2", "app", "--remap"]);
    let ws2 = ws.tmp.path().join("ws2");
    ws.ok(&ws2, &["new", &nested]);
    assert_eq!(
        fs::read_to_string(ws2.join("lib/main.txt")).unwrap(),
        "app main\n"
    );
    // A whiteout by app of a vendor file, made stale by a vendor change.
    ws.ok(&ws2, &["layer-whiteout", "app/lib/vendor/v.txt"]);
    ws.ok(&ws2, &["commit", "-m", "app whiteout"]);
    let whiteout = ws.id(&ws2, "@-");
    ws.ok(&mono, &["new", &whiteout, "-m", "vendor change"]);
    fs::write(mono.join("app/lib/vendor/v.txt"), "v2\n").unwrap();
    let change = ws.id(&mono, "@");
    ws.ok(&mono, &["new"]);
    ws.ok(&ws2, &["new", &change]);
    let contrib = || {
        ws.ok(
            &ws2,
            &[
                "file",
                "show",
                "-r",
                "@",
                "root-file:app/.layer/contrib.toml",
            ],
        )
    };
    let before = contrib();

    let out = ws.jj(&ws2, &["layer-rebase", "--accept", "lib"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("lib is the directory app/lib of layer app, but layer app/lib/vendor in it"),
        "{err}"
    );
    assert_eq!(contrib(), before);
    // The vendor directory itself selects the whiteout.
    let out = ws.jj(&ws2, &["layer-rebase", "--accept", "app/lib/vendor"]);
    let status = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{status}");
    assert!(
        status.contains("accepted\tapp/lib/vendor/v.txt"),
        "{status}"
    );
    assert_ne!(contrib(), before);
    // `layer-log` maps its paths the same way.
    let out = ws.jj(&ws2, &["layer-log", "--", "lib"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("but layer app/lib/vendor in it"), "{err}");
    // The root is the whole view, also with a layer in the own directory.
    let template = &LOG_TEMPLATE[..];
    let root = ws.ok(&ws2, &[&["layer-log"][..], template, &["--", "."]].concat());
    assert_eq!(root, ws.ok(&ws2, &[&["layer-log"][..], template].concat()));
    assert!(root.contains("vendor change"), "{root}");
}

#[test]
fn remap_layer_log_maps_view_paths_from_a_subdirectory() {
    let ws = Ws::remapped("product");
    let mono = ws.mono();
    for (path, msg) in [
        ("product/main.txt", "touch product"),
        ("core/LICENSE", "touch core"),
    ] {
        fs::write(mono.join(path), "changed\n").unwrap();
        ws.ok(&mono, &["commit", "-m", msg]);
    }
    let template = &["--no-graph", "-T", "description.first_line() ++ \"\\n\""];
    let log = |cwd: &Path, paths: &[&str]| {
        ws.ok(
            cwd,
            &[&["layer-log"][..], template, &["--"], paths].concat(),
        )
    };
    // `main.txt` is `product/main.txt`; an included path keeps its path.
    assert_eq!(
        log(&ws.dir(), &["main.txt"]),
        "touch product\nfixture: initial layers\n"
    );
    assert_eq!(
        log(&ws.dir().join("core"), &["LICENSE"]),
        "touch core\nfixture: initial layers\n"
    );
}

/// `layer-add` with `fsmonitor.backend = "watchman"` from `ws`. The socket
/// does not exist, so no daemon starts: jj falls back to a full scan.
fn add_with_watchman(ws: &Ws, args: &[&str]) -> String {
    let sock = ws.tmp.path().join("no-watchman.sock");
    let config = ["--config", "fsmonitor.backend=watchman"];
    let out = ws.jj_env(
        &ws.dir(),
        &[&config[..], args].concat(),
        &[("WATCHMAN_SOCK", sock.display().to_string())],
    );
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "jj {args:?}: {err}");
    err
}

/// After the first check-out and more snapshots, `.watchmanconfig` is
/// still on disk with `content`, and no commit has it.
fn assert_watchmanconfig_stays_out(ws: &Ws, content: &str, remap: bool) {
    ws.ok(&ws.dir(), &["new", "main"]);
    let status = ws.ok(&ws.dir(), &["status"]);
    assert!(
        status.contains("The working copy has no changes") && !status.contains("watchmanconfig"),
        "{status}"
    );
    assert!(ws.summary().is_empty());
    let files = ws.ok(&ws.dir(), &["file", "list"]);
    assert!(!files.contains("watchmanconfig"), "{files}");
    let kept = fs::read_to_string(ws.dir().join(".watchmanconfig")).unwrap();
    assert_eq!(kept, content);
    if remap {
        ws.assert_disk_is_remapped_view("product");
    } else {
        ws.assert_disk_is_view("product");
    }
}

#[test]
fn layer_add_with_watchman_inside_a_checkout_writes_watchmanconfig() {
    let ws = Ws::new("product");
    // The workspaces are inside a checkout: watchman would watch all of it.
    fs::create_dir(ws.tmp.path().join(".git")).unwrap();
    let err = add_with_watchman(&ws, &["layer-add", "../ws2", "product"]);
    let outer = ws.tmp.path().canonicalize().unwrap();
    let line = format!("watchman watches this workspace, not {}\n", outer.display());
    assert!(
        err.contains("ws2/.watchmanconfig: ") && err.contains(&line),
        "{err}"
    );
    // With JJ_LAYER_TEST_WATCHMAN=1 inside a checkout, `ws` has the file
    // already, and the clone copies it.
    let cloned = ws.dir().join(".watchmanconfig").exists();
    let err = add_with_watchman(&ws, &["layer-add", "../ws3", "--from", "."]);
    assert_eq!(err.contains("ws3/.watchmanconfig: "), !cloned, "{err}");
    // In a remapped view the root is `product/`, where an edit is allowed.
    let err = add_with_watchman(&ws, &["layer-add", "../ws4", "product", "--remap"]);
    assert!(err.contains("ws4/.watchmanconfig: "), "{err}");
    for (name, remap) in [("ws2", false), ("ws3", false), ("ws4", true)] {
        ws.name.set(name);
        ws.view_log();
        assert_watchmanconfig_stays_out(&ws, "{}\n", remap);
        // The file does not stop the parallel first check-out.
        assert!(name == "ws3" || logged(&ws, PARALLEL), "{name}");
        // An edit next to it lands as usual.
        ws.write(
            if remap {
                "main.txt"
            } else {
                "product/main.txt"
            },
            "v2",
        );
        assert_eq!(ws.summary(), ["M product/main.txt"]);
    }
}

#[test]
fn layer_add_without_watchman_writes_no_watchmanconfig() {
    let ws = Ws::new("product");
    fs::create_dir(ws.tmp.path().join(".git")).unwrap();
    let off = ["--config", "fsmonitor.backend=none"];
    let err = stderr_of(
        &ws,
        &[&off[..], &["layer-add", "../ws2", "product"]].concat(),
    );
    assert!(!err.contains("watchmanconfig"), "{err}");
    assert!(!ws.tmp.path().join("ws2/.watchmanconfig").exists());
}

#[test]
fn layer_add_keeps_an_existing_watchmanconfig() {
    let ws = Ws::new("product");
    fs::create_dir(ws.tmp.path().join(".git")).unwrap();
    let mine = "{\"ignore_dirs\": [\"build\"]}\n";
    fs::create_dir(ws.tmp.path().join("ws2")).unwrap();
    fs::write(ws.tmp.path().join("ws2/.watchmanconfig"), mine).unwrap();
    let err = add_with_watchman(&ws, &["layer-add", "../ws2", "product"]);
    assert!(!err.contains("watchmanconfig"), "{err}");
    ws.name.set("ws2");
    assert_watchmanconfig_stays_out(&ws, mine, false);
}

// View trees stay in the workspace (docs/jj.md §4): no commit names them,
// so they must not reach the repo's backend. Git backend only: the checks
// read jj's Git store.

fn backend(ws: &Ws) -> std::path::PathBuf {
    ws.mono().join(".jj/repo/store/git")
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Trees in the backend that no ref reaches: trees that no commit names.
fn unreachable_trees(ws: &Ws) -> Vec<String> {
    let out = git_in(
        &backend(ws),
        &["fsck", "--unreachable", "--no-reflogs", "--no-progress"],
    );
    out.lines()
        .filter(|l| l.starts_with("unreachable tree "))
        .map(String::from)
        .collect()
}

/// Loose objects in the view store of the current workspace.
fn view_store_objects(ws: &Ws) -> usize {
    let dir = ws.dir().join(".jj/working_copy/view-store");
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(|e| fs::read_dir(e.ok()?.path()).ok())
        .map(|d| d.count())
        .sum()
}

#[test]
fn view_trees_stay_out_of_the_backend() {
    if server().is_some() {
        return;
    }
    for (ws, main) in [
        (Ws::new("product"), "product/main.txt"),
        (Ws::remapped("product"), "main.txt"),
    ] {
        assert_eq!(unreachable_trees(&ws), Vec::<String>::new(), "check-out");
        assert!(view_store_objects(&ws) > 0);
        // A snapshot with an edit, a new commit, a switch and back.
        ws.write(main, "v2");
        assert_eq!(ws.summary(), ["M product/main.txt"]);
        ws.ok(&ws.dir(), &["new"]);
        ws.ok(&ws.dir(), &["layer-switch", "platform"]);
        ws.ok(&ws.dir(), &["layer-switch", "product"]);
        ws.ok(&ws.dir(), &["new", "main"]);
        assert_eq!(unreachable_trees(&ws), Vec::<String>::new());
    }
}

#[test]
fn workspace_works_after_gc_of_the_backend() {
    if server().is_some() {
        return;
    }
    let ws = Ws::new("product");
    ws.write("product/main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    // Removes each object that no commit names.
    git_in(&backend(&ws), &["gc", "--prune=now", "--quiet"]);
    let status = ws.ok(&ws.dir(), &["status"]);
    assert!(status.contains("M product/main.txt"), "{status}");
    ws.write("core/branding/logo.txt", "new logo");
    assert_eq!(
        ws.summary(),
        [
            "M product/.layer/tree/core/branding/logo.txt",
            "M product/main.txt"
        ]
    );
    ws.ok(&ws.dir(), &["new", "main"]);
    ws.assert_disk_is_view("product");
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    ws.assert_disk_is_view("platform");
}

#[test]
fn layer_add_from_copies_the_view_store() {
    if server().is_some() {
        return;
    }
    let ws = Ws::new("product");
    let err = add_from(&ws);
    assert_eq!(err.contains("(cloned "), CLONES, "{err}");
    assert!(view_store_objects(&ws) > 0);
    // The copied tree state reads its tree from the copied view store.
    git_in(&backend(&ws), &["gc", "--prune=now", "--quiet"]);
    let status = ws.ok(&ws.dir(), &["status"]);
    assert!(
        status.contains("The working copy has no changes"),
        "{status}"
    );
    ws.write("product/main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    ws.assert_disk_is_view("product");
}

// The view store keeps only the trees of the current state (docs/jj.md
// §4): `jj layer-gc`, and a command when the store passes its threshold.

/// Edits, commits and layer switches: each leaves view trees behind.
fn churn(ws: &Ws) {
    for i in 0..4 {
        ws.write("product/main.txt", &format!("v{i}"));
        ws.write("core/branding/logo.txt", &format!("logo {i}"));
        assert_eq!(ws.summary().len(), 2);
        ws.ok(&ws.dir(), &["new"]);
        ws.ok(&ws.dir(), &["layer-switch", "platform"]);
        ws.ok(&ws.dir(), &["layer-switch", "product"]);
    }
}

fn gc_now(ws: &Ws) -> String {
    stderr_of(ws, &["layer-gc", "--now"])
}

/// Set the time of each view-store object to an hour ago, older than the
/// grace time of the automatic gc.
fn age_view_store(ws: &Ws) {
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let dir = ws.dir().join(".jj/working_copy/view-store");
    for fan in fs::read_dir(dir).unwrap() {
        let fan = fan.unwrap().path();
        if !fan.is_dir() {
            continue;
        }
        for object in fs::read_dir(fan).unwrap() {
            let file = fs::File::open(object.unwrap().path()).unwrap();
            file.set_modified(old).unwrap();
        }
    }
}

#[test]
fn layer_gc_keeps_the_trees_of_one_view() {
    let ws = Ws::new("product");
    churn(&ws);
    ws.ok(&ws.dir(), &["new", "main"]);
    let before = view_store_objects(&ws);
    let err = gc_now(&ws);
    let after = view_store_objects(&ws);
    eprintln!("view store: {before} objects before gc, {after} after");
    let removed = format!("Removed {} view trees, {after} left", before - after);
    assert!(err.contains(&removed), "{err}");
    assert!(after < before);
    // A new workspace on main has the trees of one view build.
    add_ws(&ws, "ws2");
    ws.ok(&ws.dir(), &["new", "main"]);
    gc_now(&ws);
    assert_eq!(view_store_objects(&ws), after);
    // Without --now, the new trees stay.
    ws.name.set("ws");
    churn(&ws);
    let before = view_store_objects(&ws);
    assert!(stderr_of(&ws, &["layer-gc"]).contains("Removed 0 view trees"));
    assert_eq!(view_store_objects(&ws), before);
}

#[test]
fn workspace_works_after_layer_gc() {
    let ws = Ws::new("product");
    let start = ws.op();
    churn(&ws);
    // A refused edit: the disk tree differs from the view.
    ws.write("core/conf.d/10-core.conf", "core=2");
    assert!(stderr_of(&ws, &["status"]).contains("refused"));
    gc_now(&ws);
    assert!(stderr_of(&ws, &["status"]).contains("refused"));
    ws.ok(&ws.dir(), &["layer-restore"]);
    ws.assert_disk_is_view("product");
    // A snapshot and a check-out patch the view of the last state.
    gc_now(&ws);
    ws.view_log();
    ws.write("product/main.txt", "after gc");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    assert!(logged(&ws, "view incremental"));
    ws.assert_disk_is_view("product");
    gc_now(&ws);
    ws.ok(&ws.dir(), &["new", "main"]);
    assert!(logged(&ws, "view incremental"));
    ws.assert_disk_is_view("product");
    gc_now(&ws);
    ws.ok(&ws.dir(), &["undo"]);
    assert_eq!(ws.read("product/main.txt").unwrap(), "after gc");
    ws.assert_disk_is_view("product");
    gc_now(&ws);
    ws.ok(&ws.dir(), &["op", "restore", &start]);
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
    ws.assert_shows("product", false);
    gc_now(&ws);
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    ws.assert_shows("platform", false);
    gc_now(&ws);
    ws.ok(&ws.dir(), &["undo"]);
    ws.assert_shows("product", false);
    gc_now(&ws);
    ws.assert_edits_map_as_product();
}

#[test]
fn layer_add_from_clones_after_layer_gc() {
    let ws = Ws::new("product");
    churn(&ws);
    ws.ok(&ws.dir(), &["new", "main"]);
    gc_now(&ws);
    let err = add_from(&ws);
    assert_eq!(err.contains("(cloned "), CLONES, "{err}");
    if server().is_none() {
        git_in(&backend(&ws), &["gc", "--prune=now", "--quiet"]);
    }
    gc_now(&ws);
    let status = ws.ok(&ws.dir(), &["status"]);
    assert!(
        status.contains("The working copy has no changes"),
        "{status}"
    );
    ws.assert_disk_is_view("product");
    ws.write("product/main.txt", "v2");
    assert_eq!(ws.summary(), ["M product/main.txt"]);
    ws.assert_disk_is_view("product");
}

#[test]
fn a_command_runs_gc_when_the_store_passes_the_threshold() {
    let ws = Ws::new("product");
    churn(&ws);
    let before = view_store_objects(&ws);
    age_view_store(&ws);
    let env = [("JJ_LAYER_VIEW_GC_THRESHOLD", "1".to_string())];
    ws.view_log();
    ws.write("product/main.txt", "v9");
    let out = ws.jj_env(&ws.dir(), &["diff", "--summary"], &env);
    assert!(out.status.success(), "{out:?}");
    assert!(logged(&ws, "view-store gc:"));
    let after = view_store_objects(&ws);
    eprintln!("view store: {before} objects before gc, {after} after");
    assert!(after < before);
    ws.assert_disk_is_view("product");
    // Below twice the objects left by the last gc: no gc.
    let out = ws.jj_env(&ws.dir(), &["status"], &env);
    assert!(out.status.success(), "{out:?}");
    assert!(
        !ws.view_log()
            .iter()
            .any(|l| l.starts_with("view-store gc:"))
    );
    ws.ok(&ws.dir(), &["new", "main"]);
    ws.assert_disk_is_view("product");
    ws.assert_edits_map_as_product();
}
