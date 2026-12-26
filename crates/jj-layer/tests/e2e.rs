//! End-to-end: clone the fixture with `jj-layer`, add a `product` layer
//! workspace, edit files on disk, let jj snapshot, then check the commit.
//! After each snapshot the files on disk must equal `layer view` of the new
//! commit. Case IDs B1-B9 are the Josh cases of docs/josh.md §4.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use layer::git::Git;
use layer::model::{Blobs, Repo};
use layer::remap::Remap;

const BIN: &str = env!("CARGO_BIN_EXE_jj-layer");

/// `JJ_LAYER_TEST_WATCHMAN=1` (scripts/e2e-watchman.nu): snapshot with
/// watchman.
fn watchman() -> bool {
    std::env::var_os("JJ_LAYER_TEST_WATCHMAN").is_some_and(|v| v == "1")
}

struct Ws {
    tmp: tempfile::TempDir,
    /// The workspace that the helpers use: `ws`, or another one in `tmp`.
    name: std::cell::Cell<&'static str>,
}

impl Ws {
    /// Fixture repo -> jj clone `mono` -> layer workspace `ws` on `main`.
    fn new(layer: &str) -> Self {
        Self::with(layer, &[])
    }

    /// Same, with a remapped view (spec §4.6).
    fn remapped(layer: &str) -> Self {
        Self::with(layer, &["--remap"])
    }

    fn with(layer: &str, add_args: &[&str]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = tmp.path().join("fixture");
        let ok = Command::new("nu")
            .arg(root.join("fixtures/build.nu"))
            .arg(&fixture)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "fixtures/build.nu failed");
        let mut config = "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n".to_string();
        if watchman() {
            config.push_str("[fsmonitor]\nbackend = \"watchman\"\n");
        }
        fs::write(tmp.path().join("jj.toml"), config).unwrap();
        let ws = Self {
            tmp,
            name: std::cell::Cell::new("ws"),
        };
        let fx = fixture.to_str().unwrap();
        ws.ok(
            ws.tmp.path(),
            &["git", "clone", "--no-colocate", fx, "mono"],
        );
        let mut add = vec!["layer-add", "../ws", layer];
        add.extend(add_args);
        ws.ok(&ws.tmp.path().join("mono"), &add);
        ws.ok(&ws.dir(), &["new", "main"]);
        if watchman() {
            // jj falls back to a full scan if the query fails.
            let out = ws.jj(&ws.dir(), &["--debug", "status"]);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success()
                    && err.contains("Querying Watchman for changed files")
                    && !err.contains("Failed to query filesystem monitor"),
                "watchman not used: {err}"
            );
        }
        ws
    }

    fn dir(&self) -> PathBuf {
        self.tmp.path().join(self.name.get())
    }

    fn jj(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(BIN)
            .current_dir(cwd)
            .args(args)
            .env("JJ_CONFIG", self.tmp.path().join("jj.toml"))
            // Check each incremental view and write-back against a full build.
            .env("JJ_LAYER_VERIFY_VIEW", "1")
            .env("JJ_LAYER_VIEW_LOG", self.tmp.path().join("view.log"))
            .output()
            .unwrap()
    }

    fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.jj(cwd, args);
        assert!(
            out.status.success(),
            "jj {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn write(&self, path: &str, content: &str) {
        let p = self.dir().join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, format!("{content}\n")).unwrap();
    }

    fn rm(&self, path: &str) {
        fs::remove_file(self.dir().join(path)).unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.dir().join(path))
            .ok()
            .map(|s| s.trim_end().to_string())
    }

    /// Snapshot; return the repo paths that `@` changes.
    fn summary(&self) -> Vec<String> {
        self.ok(&self.dir(), &["diff", "--summary"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn show(&self, path: &str) -> String {
        self.ok(
            &self.dir(),
            &["file", "show", "-r", "@", &format!("root-file:{path}")],
        )
        .trim_end()
        .to_string()
    }

    /// Load the `@` commit from jj's Git store with the `layer` model.
    fn repo(&self) -> (Repo, impl Blobs) {
        let commit = self.ok(
            &self.dir(),
            &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
        );
        let git = Git::new(self.tmp.path().join("mono/.jj/repo/store/git"));
        let files = git.ls_tree(commit.trim()).unwrap();
        let mut blobs = git.cat_file().unwrap();
        let mut repo = Repo::load(files, &mut blobs).unwrap();
        repo.load_contribs(&mut blobs).unwrap();
        (repo, blobs)
    }

    fn check(&self) -> Vec<String> {
        let (repo, _) = self.repo();
        repo.check()
            .iter()
            .map(|d| format!("{} {} {}", d.code, d.layer, d.path))
            .collect()
    }

    /// The files on disk equal `layer view <layer>` of `@`.
    fn assert_disk_is_view(&self, layer: &str) {
        self.assert_disk_is(layer, Remap::identity());
    }

    /// The files on disk equal `layer view <layer>` of `@`, remapped.
    fn assert_disk_is_remapped_view(&self, layer: &str) {
        let (repo, _) = self.repo();
        self.assert_disk_is(layer, Remap::new(&repo, layer).unwrap());
    }

    fn assert_disk_is(&self, layer: &str, remap: Remap) {
        let (repo, mut blobs) = self.repo();
        let want: BTreeMap<String, String> = repo
            .view(layer, &mut Vec::new())
            .into_iter()
            .map(|(p, e)| {
                let content = String::from_utf8(blobs.read(&e.oid).unwrap()).unwrap();
                (remap.to_view(&p).unwrap(), content)
            })
            .collect();
        let mut got = BTreeMap::new();
        disk(&self.dir(), &self.dir(), &mut got);
        assert_eq!(got, want);
    }
}

fn disk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.file_name().unwrap() == ".jj" {
            continue;
        }
        if p.is_dir() {
            disk(root, &p, out);
        } else {
            let rel = p.strip_prefix(root).unwrap().to_str().unwrap().to_string();
            out.insert(rel, fs::read_to_string(&p).unwrap());
        }
    }
}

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
    let git = Git::new(ws.tmp.path().join("mono/.jj/repo/store/git"));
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

impl Ws {
    fn mono(&self) -> PathBuf {
        self.tmp.path().join("mono")
    }

    fn id(&self, cwd: &Path, rev: &str) -> String {
        self.ok(cwd, &["log", "--no-graph", "-r", rev, "-T", "change_id"])
    }

    /// In the full workspace `mono`: two commits on `main` write `files`
    /// (path, side A, side B), then B is rebased onto A. Returns B, a
    /// commit with a conflict at each path.
    fn conflict(&self, files: &[(&str, &str, &str)]) -> String {
        let mono = self.mono();
        let put = |side_a: bool| {
            for (path, a, b) in files {
                let content = if side_a { a } else { b };
                fs::write(mono.join(path), format!("{content}\n")).unwrap();
            }
        };
        self.ok(&mono, &["new", "main", "-m", "side A"]);
        let a = self.id(&mono, "@");
        put(true);
        self.ok(&mono, &["new", "main", "-m", "side B"]);
        let b = self.id(&mono, "@");
        put(false);
        self.ok(&mono, &["rebase", "-r", "@", "-o", &a]);
        b
    }

    /// Repo paths with a conflict in `@`.
    fn conflicts(&self) -> Vec<String> {
        let out = self.jj(&self.dir(), &["resolve", "--list"]);
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(str::to_string)
            .collect()
    }

    fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        disk(&self.dir(), &self.dir(), &mut files);
        files
    }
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
    // Paths after `--` go to `jj log`.
    let args = [&["layer-log"][..], template, &["--", "core/LICENSE"]].concat();
    assert_eq!(
        ws.ok(&ws.dir(), &args),
        "touch core\nfixture: initial layers\n"
    );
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

impl Ws {
    /// Lines of `JJ_LAYER_VIEW_LOG` since the last call: how each view
    /// update and write-back ran.
    fn view_log(&self) -> Vec<String> {
        let file = self.tmp.path().join("view.log");
        let text = fs::read_to_string(&file).unwrap_or_default();
        let _ = fs::remove_file(&file);
        text.lines().map(str::to_string).collect()
    }

    /// In the full workspace `mono`: a commit on `main` that writes
    /// `files`. Returns its change ID.
    fn commit_on_main(&self, msg: &str, files: &[(&str, &str)]) -> String {
        let mono = self.mono();
        self.ok(&mono, &["new", "main", "-m", msg]);
        for (path, content) in files {
            fs::write(mono.join(path), format!("{content}\n")).unwrap();
        }
        self.id(&mono, "@")
    }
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
    // `slots` decides which contributions are valid: a full build.
    ws.write(
        "product/LAYER.toml",
        "include  = [\"platform/web\"]\nslots    = [\"product/main.txt\"]",
    );
    ws.summary();
    assert_eq!(
        ws.view_log(),
        [
            SMALL_WRITE_BACK,
            "view full: a LAYER.toml field that the view reads changed"
        ]
    );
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
    assert!(err.contains("(cloned "), "{err}");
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
    let out = Command::new(BIN)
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
